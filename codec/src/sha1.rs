const INIT: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];

pub fn sha1(data: &[u8]) -> [u8; 20] {
    sha1_parts(&[data])
}

/// SHA-1 over several slices, as if they were joined.
pub fn sha1_parts(parts: &[&[u8]]) -> [u8; 20] {
    let mut st = INIT;
    let mut tail = [0u8; 128];
    let mut fill = 0;
    let mut total = 0u64;
    for part in parts {
        let mut p = *part;
        total += p.len() as u64;
        if fill > 0 {
            let n = p.len().min(64 - fill);
            tail[fill..fill + n].copy_from_slice(&p[..n]);
            fill += n;
            p = &p[n..];
            if fill < 64 {
                continue;
            }
            compress(&mut st, &tail[..64]);
        }
        let whole = p.len() & !63;
        compress(&mut st, &p[..whole]);
        fill = p.len() - whole;
        tail[..fill].copy_from_slice(&p[whole..]);
    }
    let end = if fill < 56 { 64 } else { 128 };
    tail[fill] = 0x80;
    tail[fill + 1..end - 8].fill(0);
    tail[end - 8..end].copy_from_slice(&(total * 8).to_be_bytes());
    compress(&mut st, &tail[..end]);
    let mut out = [0; 20];
    for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(st) {
        o.copy_from_slice(&s.to_be_bytes());
    }
    out
}

fn compress(st: &mut [u32; 5], blocks: &[u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("sha") && std::is_x86_feature_detected!("ssse3") {
        // SAFETY: the needed CPU features were just checked.
        return unsafe { ni::compress(st, blocks) };
    }
    soft(st, blocks)
}

fn soft(st: &mut [u32; 5], blocks: &[u8]) {
    for block in blocks.as_chunks::<64>().0 {
        let mut w = [0u32; 16];
        for (w, b) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *w = u32::from_be_bytes(*b);
        }
        let [mut a, mut b, mut c, mut d, mut e] = *st;
        for i in 0..80 {
            if i >= 16 {
                w[i & 15] = (w[(i + 13) & 15] ^ w[(i + 8) & 15] ^ w[(i + 2) & 15] ^ w[i & 15]).rotate_left(1);
            }
            let (f, k) = match i / 20 {
                0 => (d ^ (b & (c ^ d)), 0x5A82_7999),
                1 => (b ^ c ^ d, 0x6ED9_EBA1),
                2 => ((b & c) | (d & (b | c)), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(w[i & 15]);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (s, v) in st.iter_mut().zip([a, b, c, d, e]) {
            *s = s.wrapping_add(v);
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod ni {
    use std::arch::x86_64::*;

    #[target_feature(enable = "sha,ssse3,sse2")]
    pub unsafe fn compress(st: &mut [u32; 5], blocks: &[u8]) {
        let swap = _mm_set_epi64x(0x0001_0203_0405_0607, 0x0809_0A0B_0C0D_0E0F);
        let mut abcd = _mm_set_epi32(st[0] as i32, st[1] as i32, st[2] as i32, st[3] as i32);
        let mut e = _mm_set_epi32(st[4] as i32, 0, 0, 0);
        for block in blocks.as_chunks::<64>().0 {
            let p = block.as_ptr() as *const __m128i;
            // SAFETY: `block` holds exactly four 16-byte lanes.
            let mut w = unsafe {
                [
                    _mm_shuffle_epi8(_mm_loadu_si128(p), swap),
                    _mm_shuffle_epi8(_mm_loadu_si128(p.add(1)), swap),
                    _mm_shuffle_epi8(_mm_loadu_si128(p.add(2)), swap),
                    _mm_shuffle_epi8(_mm_loadu_si128(p.add(3)), swap),
                ]
            };
            // `cur` is ABCD after the latest group, `old` the one before it (E comes from it).
            let mut old = abcd;
            let mut cur = _mm_sha1rnds4_epu32(abcd, _mm_add_epi32(e, w[0]), 0);
            macro_rules! group {
                ($f:literal, $wk:expr) => {{
                    let wk = $wk;
                    let next = _mm_sha1rnds4_epu32(cur, _mm_sha1nexte_epu32(old, wk), $f);
                    old = cur;
                    cur = next;
                }};
            }
            macro_rules! sched {
                ($f:literal, $i:expr) => {{
                    let n = _mm_xor_si128(_mm_sha1msg1_epu32(w[$i & 3], w[($i + 1) & 3]), w[($i + 2) & 3]);
                    w[$i & 3] = _mm_sha1msg2_epu32(n, w[($i + 3) & 3]);
                    group!($f, w[$i & 3]);
                }};
            }
            group!(0, w[1]);
            group!(0, w[2]);
            group!(0, w[3]);
            sched!(0, 0);
            sched!(1, 1);
            sched!(1, 2);
            sched!(1, 3);
            sched!(1, 0);
            sched!(1, 1);
            sched!(2, 2);
            sched!(2, 3);
            sched!(2, 0);
            sched!(2, 1);
            sched!(2, 2);
            sched!(3, 3);
            sched!(3, 0);
            sched!(3, 1);
            sched!(3, 2);
            sched!(3, 3);
            abcd = _mm_add_epi32(abcd, cur);
            e = _mm_sha1nexte_epu32(old, e);
        }
        let mut out = [0u32; 4];
        // SAFETY: both targets are 16 bytes long.
        unsafe {
            _mm_storeu_si128(out.as_mut_ptr() as *mut __m128i, abcd);
            st[..4].copy_from_slice(&[out[3], out[2], out[1], out[0]]);
            _mm_storeu_si128(out.as_mut_ptr() as *mut __m128i, e);
        }
        st[4] = out[3];
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn soft_matches_dispatch() {
        let data: Vec<u8> = (0..64 * 9u32).map(|i| ((i * 7) ^ (i >> 3)) as u8).collect();
        let (mut a, mut b) = (super::INIT, super::INIT);
        super::soft(&mut a, &data);
        super::compress(&mut b, &data);
        assert_eq!(a, b);
    }
}
