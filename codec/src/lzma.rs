use crate::{copy_match, le32};

struct Range<'a> {
    src: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl Range<'_> {
    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < 1 << 24 {
            self.range <<= 8;
            self.code = self.code << 8 | *self.src.get(self.pos).unwrap_or(&0) as u32;
            self.pos += 1;
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16) -> bool {
        self.normalize();
        let v = *p as u32;
        let bound = (self.range >> 11) * v;
        if self.code < bound {
            self.range = bound;
            *p = (v + ((2048 - v) >> 5)) as u16;
            false
        } else {
            self.range -= bound;
            self.code -= bound;
            *p = (v - (v >> 5)) as u16;
            true
        }
    }

    /// Same as `bit`, without a branch on the (hard to predict) result.
    #[inline(always)]
    fn bit_flat(&mut self, p: &mut u16) -> u32 {
        self.normalize();
        let v = *p as u32;
        let bound = (self.range >> 11) * v;
        let zero = 0u32.wrapping_sub((self.code < bound) as u32); // all ones for a 0 bit
        self.range = (bound & zero) | ((self.range - bound) & !zero);
        self.code -= bound & !zero;
        // 0 bit: v += (2048 - v) >> 5; 1 bit: v -= v >> 5
        *p = (v as i32 + (((((2048 - 31) & zero) + 31) as i32 - v as i32) >> 5)) as u16;
        zero.wrapping_add(1)
    }

    /// Bit tree, most significant bit first. `p` has `1 << bits` entries.
    #[inline(always)]
    fn tree(&mut self, p: &mut [u16], bits: u32) -> usize {
        let mut m = 1usize;
        for _ in 0..bits {
            m = m << 1 | self.bit_flat(&mut p[m]) as usize;
        }
        m - (1 << bits)
    }

    #[inline(always)]
    fn tree_reverse(&mut self, p: &mut [u16], bits: u32) -> usize {
        let (mut m, mut v) = (1usize, 0);
        for i in 0..bits {
            let b = self.bit_flat(&mut p[m]) as usize;
            m = m << 1 | b;
            v |= b << i;
        }
        v
    }

    fn direct(&mut self, bits: u32) -> usize {
        let mut v = 0;
        for _ in 0..bits {
            self.normalize();
            self.range >>= 1;
            let zero = 0u32.wrapping_sub((self.code < self.range) as u32);
            self.code -= self.range & !zero;
            v = v << 1 | zero.wrapping_add(1) as usize;
        }
        v
    }
}

const HALF: u16 = 1024;

struct Len {
    choice: [u16; 2],
    low: [[u16; 8]; 16],
    mid: [[u16; 8]; 16],
    high: [u16; 256],
}

impl Len {
    fn new() -> Len {
        Len { choice: [HALF; 2], low: [[HALF; 8]; 16], mid: [[HALF; 8]; 16], high: [HALF; 256] }
    }

    #[inline(always)]
    fn get(&mut self, r: &mut Range, ps: usize) -> usize {
        if !r.bit(&mut self.choice[0]) {
            2 + r.tree(&mut self.low[ps & 15], 3)
        } else if !r.bit(&mut self.choice[1]) {
            10 + r.tree(&mut self.mid[ps & 15], 3)
        } else {
            18 + r.tree(&mut self.high, 8)
        }
    }
}

/// Raw LZMA1 stream. `dst` must have exactly the size of the decompressed data.
pub fn lzma(props: &[u8], src: &[u8], dst: &mut [u8]) -> Option<()> {
    let p = *props.first()? as usize;
    if p >= 225 || props.len() < 5 {
        return None;
    }
    let (lc, lp, pb) = (p % 9, p / 9 % 5, p / 45);
    if lc + lp > 4 {
        return None; // the LZMA2 limit; Steam uses lc=3, lp=0
    }
    if *src.first()? != 0 {
        return None;
    }
    let mut r = Range { src, pos: 5, range: !0, code: le32(src.get(1..5)?).swap_bytes() };

    let mut lits = vec![[HALF; 0x300]; 1 << (lc + lp)];
    let mut is_match = [[HALF; 16]; 12];
    let mut is_rep = [HALF; 12];
    let mut is_rep0 = [HALF; 12];
    let mut is_rep1 = [HALF; 12];
    let mut is_rep2 = [HALF; 12];
    let mut is_rep0_long = [[HALF; 16]; 12];
    let mut slots = [[HALF; 64]; 4];
    let mut spec = [HALF; 128];
    let mut align = [HALF; 16];
    let (mut len_match, mut len_rep) = (Len::new(), Len::new());

    let mut state = 0usize;
    let mut rep = [1usize; 4];
    let mut at = 0;
    let (pmask, lmask) = ((1 << pb) - 1, (1 << lp) - 1);

    while at < dst.len() {
        // Never true (state is always < 12), but it removes bounds checks below.
        if state >= 12 {
            return None;
        }
        let ps = at & pmask & 15;
        if !r.bit(&mut is_match[state][ps]) {
            let prev = if at > 0 { dst[at - 1] as usize } else { 0 };
            let probs = &mut lits[(at & lmask) << lc | prev >> (8 - lc)];
            let mut m = 1usize;
            if state >= 7 {
                // After a match: code the literal against the byte the match would continue with.
                let mut mb = (*dst.get(at.checked_sub(rep[0])?)? as usize) << 1;
                let mut offs = 0x100;
                for _ in 0..8 {
                    let mbit = mb & offs;
                    let b = r.bit_flat(&mut probs[(offs + mbit + m) & 0x3FF]) as usize;
                    m = m << 1 | b;
                    offs = if b != 0 { mbit } else { offs ^ mbit };
                    mb <<= 1;
                }
            } else {
                for _ in 0..8 {
                    m = m << 1 | r.bit_flat(&mut probs[m]) as usize;
                }
            }
            dst[at] = m as u8;
            at += 1;
            state = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 4, 5][state];
            continue;
        }
        let len;
        if r.bit(&mut is_rep[state]) {
            if !r.bit(&mut is_rep0[state]) {
                if !r.bit(&mut is_rep0_long[state][ps]) {
                    dst[at] = *dst.get(at.checked_sub(rep[0])?)?;
                    at += 1;
                    state = if state < 7 { 9 } else { 11 };
                    continue;
                }
            } else {
                let i = if !r.bit(&mut is_rep1[state]) {
                    1
                } else if !r.bit(&mut is_rep2[state]) {
                    2
                } else {
                    3
                };
                rep[..=i].rotate_right(1);
            }
            len = len_rep.get(&mut r, ps);
            state = if state < 7 { 8 } else { 11 };
        } else {
            len = len_match.get(&mut r, ps);
            state = if state < 7 { 7 } else { 10 };
            let slot = r.tree(&mut slots[(len - 2).min(3)], 6);
            let dist = if slot < 4 {
                slot
            } else {
                let bits = (slot as u32 >> 1) - 1;
                let base = (2 | slot & 1) << bits;
                if slot < 14 {
                    // The trees for slots 4..14 are packed back to back.
                    base + r.tree_reverse(&mut spec[base - slot..], bits)
                } else {
                    let hi = r.direct(bits - 4) << 4;
                    base + hi + r.tree_reverse(&mut align, 4)
                }
            };
            rep = [dist + 1, rep[0], rep[1], rep[2]];
        }
        // An end marker (dist 0xFFFFFFFF) before the data is complete fails here too.
        if rep[0] > at {
            return None;
        }
        let len = len.min(dst.len() - at);
        copy_match(dst, at, rep[0], len);
        at += len;
    }
    (r.pos <= src.len()).then_some(())
}
