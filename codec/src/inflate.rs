use crate::bits::Bits;
use crate::{copy_match, le32};

const FAST: u32 = 10;

/// Canonical Huffman code: direct lookup for short codes, bit by bit for long ones.
struct Huff {
    fast: [u16; 1 << FAST],
    count: [u16; 16],
    syms: [u16; 288],
}

impl Huff {
    fn new(lens: &[u8]) -> Option<Huff> {
        let mut h = Huff { fast: [0; 1 << FAST], count: [0; 16], syms: [0; 288] };
        for &l in lens {
            h.count[l as usize] += 1;
        }
        h.count[0] = 0;
        let (mut code, mut index) = ([0u32; 16], [0u16; 16]);
        for i in 1..16 {
            code[i] = (code[i - 1] + h.count[i - 1] as u32) << 1;
            index[i] = index[i - 1] + h.count[i - 1];
            if code[i] + h.count[i] as u32 > 1 << i {
                return None;
            }
        }
        for (s, &l) in lens.iter().enumerate().filter(|x| *x.1 != 0) {
            let l = l as usize;
            h.syms[index[l] as usize] = s as u16;
            index[l] += 1;
            if l as u32 <= FAST {
                let first = code[l].reverse_bits() >> (32 - l);
                for i in (first as usize..1 << FAST).step_by(1 << l) {
                    h.fast[i] = (s as u16) << 4 | l as u16;
                }
            }
            code[l] += 1;
        }
        Some(h)
    }

    #[inline(always)]
    fn get(&self, b: &mut Bits) -> Option<usize> {
        let e = self.fast[b.peek() as usize & ((1 << FAST) - 1)];
        if e != 0 {
            b.skip(e as u32 & 15);
            return Some((e >> 4) as usize);
        }
        self.slow(b)
    }

    #[cold]
    fn slow(&self, b: &mut Bits) -> Option<usize> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        let bits = b.peek();
        for l in 1..16 {
            code |= (bits >> (l - 1) & 1) as i32;
            let n = self.count[l as usize] as i32;
            if code - n < first {
                b.skip(l);
                return Some(self.syms[(index + code - first) as usize] as usize);
            }
            index += n;
            first = (first + n) << 1;
            code <<= 1;
        }
        None
    }
}

const LEN_BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_BITS: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const ORDER: [u8; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// Raw DEFLATE. `dst` must have exactly the size of the decompressed data.
pub fn inflate(src: &[u8], dst: &mut [u8]) -> Option<()> {
    let mut b = Bits::new(src);
    let mut at = 0;
    loop {
        b.refill();
        let last = b.take(1) != 0;
        let (lit, dist) = match b.take(2) {
            0 => {
                let p = b.byte_pos();
                let head = src.get(p..p + 4)?;
                let n = u16::from_le_bytes([head[0], head[1]]);
                if n != !u16::from_le_bytes([head[2], head[3]]) {
                    return None;
                }
                let n = n as usize;
                dst.get_mut(at..at + n)?.copy_from_slice(src.get(p + 4..p + 4 + n)?);
                at += n;
                b.seek(p + 4 + n);
                if last {
                    break;
                }
                continue;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                (Huff::new(&l)?, Huff::new(&[5; 30])?)
            }
            2 => {
                let (nl, nd, nc) = (b.take(5) as usize + 257, b.take(5) as usize + 1, b.take(4) as usize + 4);
                if nl > 286 || nd > 30 {
                    return None;
                }
                let mut cl = [0u8; 19];
                for &o in &ORDER[..nc] {
                    b.refill();
                    cl[o as usize] = b.take(3) as u8;
                }
                let cl = Huff::new(&cl)?;
                let mut lens = [0u8; 316];
                let mut i = 0;
                while i < nl + nd {
                    b.refill();
                    let (v, n) = match cl.get(&mut b)? {
                        16 => (*lens.get(i.checked_sub(1)?)?, 3 + b.take(2)),
                        17 => (0, 3 + b.take(3)),
                        18 => (0, 11 + b.take(7)),
                        s => (s as u8, 1),
                    };
                    let end = i + n as usize;
                    if end > nl + nd {
                        return None;
                    }
                    lens[i..end].fill(v);
                    i = end;
                }
                (Huff::new(&lens[..nl])?, Huff::new(&lens[nl..nl + nd])?)
            }
            _ => return None,
        };
        loop {
            b.refill();
            let mut s = lit.get(&mut b)?;
            // Up to three literals fit in one refill (3 * 15 bits).
            if s < 256 {
                *dst.get_mut(at)? = s as u8;
                at += 1;
                s = lit.get(&mut b)?;
                if s < 256 {
                    *dst.get_mut(at)? = s as u8;
                    at += 1;
                    continue;
                }
                b.refill();
            }
            if s == 256 {
                break;
            }
            let s = s - 257;
            let len = *LEN_BASE.get(s)? as usize + b.take(LEN_BITS[s] as u32) as usize;
            let d = dist.get(&mut b)?;
            let d = if d < 4 {
                d + 1
            } else {
                let extra = (d as u32 >> 1) - 1;
                b.refill();
                ((2 + (d & 1)) << extra) + 1 + b.take(extra) as usize
            };
            if d > at || len > dst.len() - at {
                return None;
            }
            copy_match(dst, at, d, len);
            at += len;
        }
        if last || b.overrun() {
            break;
        }
    }
    (at == dst.len() && !b.overrun()).then_some(())
}

/// One gzip member. The output size comes from the trailer and is capped at `max`.
pub fn gunzip(src: &[u8], max: usize) -> Option<Vec<u8>> {
    let head = src.get(..10)?;
    if head[..3] != [0x1F, 0x8B, 8] {
        return None;
    }
    let mut at = 10;
    if head[3] & 4 != 0 {
        at += 2 + crate::le16(src.get(at..at + 2)?) as usize;
    }
    for flag in [8, 16] {
        if head[3] & flag != 0 {
            at += src.get(at..)?.iter().position(|&b| b == 0)? + 1;
        }
    }
    at += (head[3] & 2) as usize;
    let size = le32(src.get(src.len().checked_sub(4)?..)?) as usize;
    if size > max {
        return None;
    }
    let mut out = vec![0; size];
    inflate(src.get(at..src.len() - 8)?, &mut out)?;
    Some(out)
}
