//! Zstandard frame decoder (RFC 8878), without dictionaries. Content checksums are
//! skipped because every caller verifies the result with SHA-1.

use crate::{copy_match, le16, le32};

/// Reads bits from the end of a slice towards its start.
struct Back<'a> {
    src: &'a [u8],
    /// Bits left; goes negative when more bits are taken than there are.
    pos: isize,
}

impl<'a> Back<'a> {
    fn new(src: &'a [u8]) -> Option<Self> {
        let last = *src.last()?;
        if last == 0 {
            return None;
        }
        Some(Back { src, pos: src.len() as isize * 8 - last.leading_zeros() as isize - 1 })
    }

    /// The next bits, aligned to the top. At least 57 are valid; missing ones are zero.
    #[inline(always)]
    fn window(&self) -> u64 {
        if self.pos <= 0 {
            return 0;
        }
        let end = (self.pos as usize).div_ceil(8);
        let spare = (end * 8 - self.pos as usize) as u32;
        let raw = if end >= 8 {
            // SAFETY: `end <= src.len()` because `pos` starts inside `src` and only falls.
            unsafe { (self.src.as_ptr().add(end - 8) as *const u64).read_unaligned() }.to_le()
        } else {
            self.src[..end].iter().fold(0, |v, &b| v >> 8 | (b as u64) << 56)
        };
        raw << spare
    }

    #[inline(always)]
    fn take(&mut self, n: u32) -> u32 {
        let v = top(self.window(), n);
        self.pos -= n as isize;
        v
    }
}

#[inline(always)]
fn top(w: u64, n: u32) -> u32 {
    (w >> 1 >> (63 - n)) as u32
}

#[derive(Clone, Copy, Default)]
struct Cell {
    base: u32,
    next: u16,
    extra: u8,
    bits: u8,
}

/// FSE decoding table; `base`/`extra` turn the symbol straight into a value.
#[derive(Default)]
struct Fse {
    cells: Vec<Cell>,
    log: u32,
}

/// Reads normalized counts. Returns the accuracy log and the number of bytes used.
fn read_counts(src: &[u8], counts: &mut [i16], max_log: u32) -> Option<(u32, usize, usize)> {
    let mut b = crate::bits::Bits::new(src);
    b.refill();
    let log = b.take(4) + 5;
    if log > max_log {
        return None;
    }
    let mut left = 1i32 << log;
    let mut n = 0;
    while left > 0 {
        b.refill();
        let bits = 32 - (left as u32 + 1).leading_zeros();
        let low = b.peek() as u32 & ((1 << (bits - 1)) - 1);
        let limit = (1u32 << bits) - 2 - left as u32;
        let v = if low < limit {
            b.skip(bits - 1);
            low
        } else {
            let v = b.take(bits);
            if v >= 1 << (bits - 1) { v - limit } else { v }
        };
        let p = v as i32 - 1;
        left -= p.abs();
        *counts.get_mut(n)? = p as i16;
        n += 1;
        // Runs of absent symbols come in groups of up to three.
        let mut more = p == 0;
        while more {
            b.refill();
            let r = b.take(2);
            for _ in 0..r {
                *counts.get_mut(n)? = 0;
                n += 1;
            }
            more = r == 3;
        }
    }
    let used = b.byte_pos();
    (left == 0 && used <= src.len()).then_some((log, used, n))
}

impl Fse {
    fn build(&mut self, counts: &[i16], log: u32, value: impl Fn(usize) -> Option<(u32, u8)>) -> Option<()> {
        let size = 1usize << log;
        self.log = log;
        self.cells.clear();
        self.cells.resize(size, Cell::default());
        let mut syms = [0u8; 512];
        let mut next = [0u16; 256];
        let mut high = size;
        for (s, &c) in counts.iter().enumerate() {
            if c == -1 {
                high -= 1;
                syms[high] = s as u8;
                next[s] = 1;
            } else {
                next[s] = c as u16;
            }
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mut p = 0;
        for (s, &c) in counts.iter().enumerate() {
            for _ in 0..c.max(0) {
                syms[p] = s as u8;
                loop {
                    p = (p + step) & (size - 1);
                    if p < high {
                        break;
                    }
                }
            }
        }
        for (cell, &s) in self.cells.iter_mut().zip(&syms) {
            let n = next[s as usize] as u32;
            next[s as usize] += 1;
            let bits = log - (31 - n.leading_zeros());
            let (base, extra) = value(s as usize)?;
            *cell = Cell { base, extra, bits: bits as u8, next: ((n << bits) - size as u32) as u16 };
        }
        Some(())
    }

    #[inline(always)]
    fn at(&self, state: usize) -> Cell {
        debug_assert!(state < self.cells.len());
        // SAFETY: `build` only creates states below the table size, initial states are
        // read with exactly `log` bits, and `next + bits` stays below the table size.
        unsafe { *self.cells.get_unchecked(state) }
    }
}

#[derive(Default)]
struct Huff {
    /// Symbol in the high byte, code length in the low byte.
    cells: Vec<u16>,
    log: u32,
}

impl Huff {
    /// Reads the tree description and returns the bytes it used.
    fn read(&mut self, src: &[u8]) -> Option<usize> {
        let head = *src.first()? as usize;
        let mut w = [0u8; 256];
        let mut n = 0;
        let used;
        if head >= 128 {
            n = head - 127;
            used = 1 + n.div_ceil(2);
            let body = src.get(1..used)?;
            for i in 0..n {
                w[i] = body[i / 2] >> (4 * (i & 1 ^ 1)) & 15;
            }
        } else {
            used = 1 + head;
            let body = src.get(1..used)?;
            let mut counts = [0i16; 13];
            let (log, at, syms) = read_counts(body, &mut counts, 6)?;
            let mut t = Fse::default();
            t.build(&counts[..syms], log, |s| Some((s as u32, 0)))?;
            let mut b = Back::new(&body[at..])?;
            let mut st = [b.take(log) as usize, b.take(log) as usize];
            if b.pos < 0 {
                return None;
            }
            // Two states take turns until the stream runs dry, then the other one is flushed.
            for i in 0.. {
                let c = t.at(st[i & 1]);
                *w.get_mut(n)? = c.base as u8;
                n += 1;
                if b.pos < c.bits as isize {
                    *w.get_mut(n)? = t.at(st[i & 1 ^ 1]).base as u8;
                    n += 1;
                    break;
                }
                st[i & 1] = c.next as usize + b.take(c.bits as u32) as usize;
            }
        }
        // The last weight is implied: it fills the sum up to a power of two.
        let sum: u32 = w[..n].iter().map(|&x| 1u32 << x >> 1).sum();
        if sum == 0 || n > 255 {
            return None;
        }
        let log = 32 - sum.leading_zeros();
        let rest = (1 << log) - sum;
        if log > 11 || !rest.is_power_of_two() {
            return None;
        }
        w[n] = rest.trailing_zeros() as u8 + 1;
        n += 1;
        self.log = log;
        self.cells.clear();
        for weight in 1..=log as u8 {
            for (s, _) in w[..n].iter().enumerate().filter(|x| *x.1 == weight) {
                let bits = log as u16 + 1 - weight as u16;
                self.cells.resize(self.cells.len() + (1 << (weight - 1)), (s as u16) << 8 | bits);
            }
        }
        (self.cells.len() == 1 << log).then_some(used)
    }

    fn stream(&self, src: &[u8], out: &mut [u8]) -> Option<()> {
        let mut b = Back::new(src)?;
        let shift = 64 - self.log;
        let cells = &self.cells[..1 << self.log];
        let (fives, rest) = out.as_chunks_mut::<5>();
        for five in fives {
            let mut w = b.window();
            let mut used = 0;
            for o in five {
                // SAFETY: the index has `log` bits and the table has `1 << log` cells.
                let c = unsafe { *cells.get_unchecked((w >> shift) as usize) };
                *o = (c >> 8) as u8;
                w <<= c & 63;
                used += (c & 63) as isize;
            }
            b.pos -= used;
        }
        for o in rest {
            let c = cells[(b.window() >> shift) as usize];
            *o = (c >> 8) as u8;
            b.pos -= (c & 63) as isize;
        }
        (b.pos == 0).then_some(())
    }
}

const LL: [(u16, u8); 36] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 0),
    (12, 0),
    (13, 0),
    (14, 0),
    (15, 0),
    (16, 1),
    (18, 1),
    (20, 1),
    (22, 1),
    (24, 2),
    (28, 2),
    (32, 3),
    (40, 3),
    (48, 4),
    (64, 6),
    (128, 7),
    (256, 8),
    (512, 9),
    (1024, 10),
    (2048, 11),
    (4096, 12),
    (8192, 13),
    (16384, 14),
    (32768, 15),
    (0, 16), // base 65536 does not fit and is patched in `ll_value`
];
const ML: [(u16, u8); 21] = [
    (35, 1),
    (37, 1),
    (39, 1),
    (41, 1),
    (43, 2),
    (47, 2),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 5),
    (131, 7),
    (259, 8),
    (515, 9),
    (1027, 10),
    (2051, 11),
    (4099, 12),
    (8195, 13),
    (16387, 14),
    (32771, 15),
    (3, 16), // 65539
];

fn ll_value(s: usize) -> Option<(u32, u8)> {
    let (b, e) = *LL.get(s)?;
    Some((b as u32 + if s == 35 { 65536 } else { 0 }, e))
}

fn ml_value(s: usize) -> Option<(u32, u8)> {
    if s < 32 {
        return Some((s as u32 + 3, 0));
    }
    let (b, e) = *ML.get(s - 32)?;
    Some((b as u32 + if s == 52 { 65536 } else { 0 }, e))
}

fn of_value(s: usize) -> Option<(u32, u8)> {
    (s < 32).then(|| (1 << s, s as u8))
}

const LL_DEFAULT: [i16; 36] =
    [4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1];
const OF_DEFAULT: [i16; 29] = [1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1];
const ML_DEFAULT: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];

type Value = fn(usize) -> Option<(u32, u8)>;

/// The three sequence code tables: default counts, their log, the largest log, symbol values.
const CODES: [(&[i16], u32, u32, Value); 3] =
    [(&LL_DEFAULT, 6, 9, ll_value), (&OF_DEFAULT, 5, 8, of_value), (&ML_DEFAULT, 6, 9, ml_value)];

#[derive(Default)]
struct State {
    huff: Huff,
    fse: [Fse; 3],
    lits: Vec<u8>,
}

impl State {
    /// Decodes the literals section into `self.lits` and returns the bytes it used.
    fn literals(&mut self, src: &[u8]) -> Option<usize> {
        let head = *src.first()? as usize;
        let (kind, format) = (head & 3, head >> 2 & 3);
        if kind < 2 {
            let (at, size) = match format {
                1 => (2, le16(src.get(..2)?) as usize >> 4),
                3 => (3, (le16(src.get(..2)?) as usize | (*src.get(2)? as usize) << 16) >> 4),
                _ => (1, head >> 3),
            };
            self.lits.clear();
            if kind == 1 {
                self.lits.resize(size.min(1 << 17), *src.get(at)?);
                return Some(at + 1);
            }
            self.lits.extend_from_slice(src.get(at..at + size)?);
            return Some(at + size);
        }
        let (at, bits) = [(3, 10), (3, 10), (4, 14), (5, 18)][format];
        let v = src.get(..at)?.iter().rev().fold(0u64, |v, &b| v << 8 | b as u64) >> 4;
        let size = (v & ((1 << bits) - 1)) as usize;
        let packed = (v >> bits) as usize;
        if size > 1 << 17 {
            return None;
        }
        let mut body = src.get(at..at + packed)?;
        if kind == 2 {
            body = &body[self.huff.read(body)?..];
        } else if self.huff.log == 0 {
            return None;
        }
        self.lits.clear();
        self.lits.resize(size, 0);
        if format == 0 {
            self.huff.stream(body, &mut self.lits)?;
        } else {
            let (jump, mut rest) = body.split_at_checked(6)?;
            let mut outs = self.lits.chunks_mut(size.div_ceil(4).max(1));
            for i in 0..4 {
                let n = if i < 3 { le16(&jump[i * 2..]) as usize } else { rest.len() };
                let (part, next) = rest.split_at_checked(n)?;
                self.huff.stream(part, outs.next()?)?;
                rest = next;
            }
        }
        Some(at + packed)
    }

    fn block(&mut self, src: &[u8], rep: &mut [usize; 3], dst: &mut [u8], mut at: usize) -> Option<usize> {
        let mut src = &src[self.literals(src)?..];
        let (b0, b1) = (*src.first()? as usize, src.get(1).map_or(0, |&b| b as usize));
        let (count, used) = match b0 {
            0..128 => (b0, 1),
            128..255 => ((b0 - 128) << 8 | b1, 2),
            _ => (le16(src.get(1..3)?) as usize + 0x7F00, 3),
        };
        src = &src[used..];
        let mut lit = 0;
        if count > 0 {
            let modes = *src.first()?;
            src = &src[1..];
            for (i, (default, log, max_log, value)) in CODES.into_iter().enumerate() {
                let t = &mut self.fse[i];
                match modes >> (6 - 2 * i) & 3 {
                    0 => t.build(default, log, value)?,
                    1 => {
                        let (base, extra) = value(*src.first()? as usize)?;
                        t.log = 0;
                        t.cells = vec![Cell { base, extra, ..Default::default() }];
                        src = &src[1..];
                    }
                    2 => {
                        let mut counts = [0i16; 256];
                        let (log, used, n) = read_counts(src, &mut counts, max_log)?;
                        t.build(&counts[..n], log, value)?;
                        src = &src[used..];
                    }
                    _ if t.cells.is_empty() => return None,
                    _ => {}
                }
            }
            let mut b = Back::new(src)?;
            let [ll, of, ml] = &self.fse;
            let mut s = [b.take(ll.log) as usize, b.take(of.log) as usize, b.take(ml.log) as usize];
            for i in 0..count {
                let (l, o, m) = (ll.at(s[0]), of.at(s[1]), ml.at(s[2]));
                let code = o.base as usize + b.take(o.extra as u32) as usize;
                // 16 + 16 bits of lengths and 9 + 9 + 8 bits of states can exceed one window.
                let mut w = b.window();
                let len = m.base as usize + top(w, m.extra as u32) as usize;
                w <<= m.extra;
                let run = l.base as usize + top(w, l.extra as u32) as usize;
                b.pos -= (m.extra + l.extra) as isize;
                if i + 1 < count {
                    let mut w = b.window();
                    s[0] = l.next as usize + top(w, l.bits as u32) as usize;
                    w <<= l.bits;
                    s[2] = m.next as usize + top(w, m.bits as u32) as usize;
                    w <<= m.bits;
                    s[1] = o.next as usize + top(w, o.bits as u32) as usize;
                    b.pos -= (l.bits + m.bits + o.bits) as isize;
                }
                if b.pos < 0 {
                    return None;
                }
                let dist = if code > 3 {
                    *rep = [code - 3, rep[0], rep[1]];
                    code - 3
                } else {
                    let i = code - 1 + (run == 0) as usize;
                    let d = if i == 3 { rep[0] - 1 } else { rep[i] };
                    match i {
                        0 => {}
                        1 => *rep = [d, rep[0], rep[2]],
                        _ => *rep = [d, rep[0], rep[1]],
                    }
                    d
                };
                let from = self.lits.get(lit..lit + run)?;
                lit += run;
                let room = dst.len() - at;
                if run + len > room || dist == 0 || dist > at + run {
                    return None;
                }
                if run <= 16 && room >= 16 && lit - run + 16 <= self.lits.len() {
                    // SAFETY: 16 bytes are readable in `lits` and writable in `dst`.
                    unsafe {
                        let v = (from.as_ptr() as *const u128).read_unaligned();
                        (dst.as_mut_ptr().add(at) as *mut u128).write_unaligned(v);
                    }
                } else {
                    dst[at..at + run].copy_from_slice(from);
                }
                at += run;
                copy_match(dst, at, dist, len);
                at += len;
            }
            if b.pos != 0 {
                return None;
            }
        }
        let tail = &self.lits[lit..];
        dst.get_mut(at..at + tail.len())?.copy_from_slice(tail);
        Some(at + tail.len())
    }
}

/// Zstandard data. `dst` must have exactly the size of the decompressed data.
pub fn zstd(mut src: &[u8], dst: &mut [u8]) -> Option<()> {
    let mut at = 0;
    let mut st = State::default();
    while !src.is_empty() {
        let magic = le32(src.get(..4)?);
        src = &src[4..];
        if magic & !15 == 0x184D_2A50 {
            src = src.get(4 + le32(src.get(..4)?) as usize..)?;
            continue;
        }
        if magic != 0xFD2F_B528 {
            return None;
        }
        let desc = *src.first()? as usize;
        let single = desc >> 5 & 1;
        let size_len = [single, 2, 4, 8][desc >> 6];
        if desc & 0b1011 != 0 {
            return None; // reserved bit or dictionary
        }
        src = src.get(1 + (1 - single) + size_len..)?;
        // History does not cross frames; matches are limited to this frame's output.
        let out = &mut dst[at..];
        let mut pos = 0;
        let mut rep = [1, 4, 8];
        st.huff.log = 0;
        st.fse.iter_mut().for_each(|t| t.cells.clear());
        loop {
            let head = src.get(..3)?;
            let head = le16(head) as usize | (head[2] as usize) << 16;
            src = &src[3..];
            let size = head >> 3;
            match head >> 1 & 3 {
                0 => {
                    out.get_mut(pos..pos + size)?.copy_from_slice(src.get(..size)?);
                    src = &src[size..];
                    pos += size;
                }
                1 => {
                    out.get_mut(pos..pos + size)?.fill(*src.first()?);
                    src = &src[1..];
                    pos += size;
                }
                2 => {
                    pos = st.block(src.get(..size)?, &mut rep, out, pos)?;
                    src = &src[size..];
                }
                _ => return None,
            }
            if head & 1 != 0 {
                break;
            }
        }
        src = src.get(desc & 4..)?;
        at += pos;
    }
    (at == dst.len()).then_some(())
}
