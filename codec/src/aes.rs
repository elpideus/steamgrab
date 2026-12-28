//! AES-256 in the ECB and CBC forms Steam uses. AES-NI when present, tables otherwise.

const fn xtime(x: u8) -> u8 {
    x << 1 ^ if x & 0x80 != 0 { 0x1B } else { 0 }
}

const SBOX: [u8; 256] = {
    let mut s = [0u8; 256];
    // p runs through all non-zero field elements, q through their inverses.
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p ^= xtime(p);
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        s[p as usize] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
};

const INV: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    t
};

/// SubBytes + MixColumns for one byte in the top row.
static TE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = SBOX[i];
        let s2 = xtime(s);
        t[i] = u32::from_be_bytes([s2, s, s, s2 ^ s]);
        i += 1;
    }
    t
};

/// InvSubBytes + InvMixColumns for one byte in the top row.
static TD: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = INV[i];
        let s2 = xtime(s);
        let s4 = xtime(s2);
        let s8 = xtime(s4);
        t[i] = u32::from_be_bytes([s8 ^ s4 ^ s2, s8 ^ s, s8 ^ s4 ^ s, s8 ^ s2 ^ s]);
        i += 1;
    }
    t
};

static S: [u8; 256] = SBOX;
static SI: [u8; 256] = INV;

pub struct Aes {
    enc: [u32; 60],
    /// Round keys of the equivalent inverse cipher, which is also what AES-NI expects.
    dec: [u32; 60],
}

fn sub_word(w: u32) -> u32 {
    u32::from_be_bytes(w.to_be_bytes().map(|b| S[b as usize]))
}

fn load(b: &[u8]) -> [u32; 4] {
    std::array::from_fn(|i| u32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]))
}

fn store(s: [u32; 4]) -> [u8; 16] {
    let mut out = [0; 16];
    for (o, w) in out.as_chunks_mut::<4>().0.iter_mut().zip(s) {
        o.copy_from_slice(&w.to_be_bytes());
    }
    out
}

/// `step` is how the columns are walked by ShiftRows: 1 to encrypt, 3 to decrypt.
#[inline(always)]
fn rounds(k: &[u32; 60], t: &[u32; 256], sbox: &[u8; 256], step: usize, block: &[u8]) -> [u8; 16] {
    let mut s = load(block);
    for i in 0..4 {
        s[i] ^= k[i];
    }
    for r in 1..14 {
        s = std::array::from_fn(|i| {
            t[(s[i] >> 24) as usize]
                ^ t[(s[(i + step) & 3] >> 16 & 255) as usize].rotate_right(8)
                ^ t[(s[(i + 2) & 3] >> 8 & 255) as usize].rotate_right(16)
                ^ t[(s[(i + 3 * step) & 3] & 255) as usize].rotate_right(24)
                ^ k[r * 4 + i]
        });
    }
    store(std::array::from_fn(|i| {
        u32::from_be_bytes([
            sbox[(s[i] >> 24) as usize],
            sbox[(s[(i + step) & 3] >> 16 & 255) as usize],
            sbox[(s[(i + 2) & 3] >> 8 & 255) as usize],
            sbox[(s[(i + 3 * step) & 3] & 255) as usize],
        ]) ^ k[56 + i]
    }))
}

impl Aes {
    pub fn new(key: &[u8; 32]) -> Aes {
        let mut enc = [0u32; 60];
        enc[..4].copy_from_slice(&load(&key[..16]));
        enc[4..8].copy_from_slice(&load(&key[16..]));
        let mut rcon = 1u8;
        for i in 8..60 {
            let mut t = enc[i - 1];
            if i % 8 == 0 {
                t = sub_word(t.rotate_left(8)) ^ (rcon as u32) << 24;
                rcon = xtime(rcon);
            } else if i % 8 == 4 {
                t = sub_word(t);
            }
            enc[i] = enc[i - 8] ^ t;
        }
        let mut dec = [0u32; 60];
        for i in 0..60 {
            let w = enc[(14 - i / 4) * 4 + i % 4];
            dec[i] = if (4..56).contains(&i) {
                // InvMixColumns, expressed through the decryption table.
                let b = sub_word(w).to_be_bytes();
                TD[b[0] as usize]
                    ^ TD[b[1] as usize].rotate_right(8)
                    ^ TD[b[2] as usize].rotate_right(16)
                    ^ TD[b[3] as usize].rotate_right(24)
            } else {
                w
            };
        }
        Aes { enc, dec }
    }

    fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        rounds(&self.enc, &TE, &S, 1, block)
    }

    fn decrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        rounds(&self.dec, &TD, &SI, 3, block)
    }

    /// The reverse of `decrypt`. Only tests need it; the linker drops it from the program.
    pub fn encrypt(&self, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let mut out = self.encrypt_block(iv).to_vec();
        self.cbc_encrypt(iv, data, &mut out);
        out
    }

    fn cbc_encrypt(&self, iv: &[u8; 16], data: &[u8], out: &mut Vec<u8>) {
        let mut prev = *iv;
        let pad = 16 - data.len() % 16;
        for i in (0..data.len() + pad).step_by(16) {
            let mut block = [pad as u8; 16];
            let part = &data[i.min(data.len())..(i + 16).min(data.len())];
            block[..part.len()].copy_from_slice(part);
            for (b, p) in block.iter_mut().zip(prev) {
                *b ^= p;
            }
            prev = self.encrypt_block(&block);
            out.extend_from_slice(&prev);
        }
    }

    /// Decrypts Steam's symmetric format in place: an ECB-encrypted IV, then CBC data
    /// with PKCS#7 padding. Returns the IV and the plain part of `buf`.
    pub fn decrypt<'a>(&self, buf: &'a mut [u8]) -> Option<([u8; 16], &'a mut [u8])> {
        if buf.len() < 32 || !buf.len().is_multiple_of(16) {
            return None;
        }
        let (iv, data) = buf.split_first_chunk_mut::<16>()?;
        let iv = self.decrypt_block(iv);
        self.cbc_decrypt(iv, data);
        let pad = *data.last()? as usize;
        let len = data.len();
        if pad == 0 || pad > 16 || data[len - pad..].iter().any(|&b| b as usize != pad) {
            return None;
        }
        Some((iv, &mut data[..len - pad]))
    }

    fn cbc_decrypt(&self, iv: [u8; 16], data: &mut [u8]) {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("aes") {
            // SAFETY: the needed CPU feature was just checked.
            return unsafe { ni::cbc_decrypt(&self.dec, iv, data) };
        }
        self.cbc_decrypt_soft(iv, data)
    }

    fn cbc_decrypt_soft(&self, mut prev: [u8; 16], data: &mut [u8]) {
        for block in data.as_chunks_mut::<16>().0 {
            let cipher = *block;
            *block = self.decrypt_block(block);
            for (b, p) in block.iter_mut().zip(prev) {
                *b ^= p;
            }
            prev = cipher;
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod ni {
    use std::arch::x86_64::*;

    #[target_feature(enable = "aes,sse2")]
    pub unsafe fn cbc_decrypt(dec: &[u32; 60], iv: [u8; 16], data: &mut [u8]) {
        let bytes: [u32; 60] = dec.map(u32::to_be);
        // SAFETY: `bytes` holds fifteen 16-byte round keys, `iv` one block, and every
        // load and store below stays inside a chunk of `data`.
        unsafe {
            let k: [__m128i; 15] = std::array::from_fn(|i| _mm_loadu_si128(bytes.as_ptr().add(i * 4) as *const __m128i));
            let mut prev = _mm_loadu_si128(iv.as_ptr() as *const __m128i);
            let (wide, rest) = data.as_chunks_mut::<128>();
            for chunk in wide {
                let p = chunk.as_mut_ptr() as *mut __m128i;
                let c: [__m128i; 8] = std::array::from_fn(|i| _mm_loadu_si128(p.add(i)));
                let mut b = c;
                for x in &mut b {
                    *x = _mm_xor_si128(*x, k[0]);
                }
                for key in &k[1..14] {
                    for x in &mut b {
                        *x = _mm_aesdec_si128(*x, *key);
                    }
                }
                for i in 0..8 {
                    let x = _mm_aesdeclast_si128(b[i], k[14]);
                    _mm_storeu_si128(p.add(i), _mm_xor_si128(x, prev));
                    prev = c[i];
                }
            }
            for chunk in rest.as_chunks_mut::<16>().0 {
                let p = chunk.as_mut_ptr() as *mut __m128i;
                let c = _mm_loadu_si128(p);
                let mut x = _mm_xor_si128(c, k[0]);
                for key in &k[1..14] {
                    x = _mm_aesdec_si128(x, *key);
                }
                _mm_storeu_si128(p, _mm_xor_si128(_mm_aesdeclast_si128(x, k[14]), prev));
                prev = c;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fips_197_vector() {
        let aes = Aes::new(&std::array::from_fn(|i| i as u8));
        let plain: [u8; 16] = std::array::from_fn(|i| i as u8 * 0x11);
        let cipher = aes.encrypt_block(&plain);
        assert_eq!(cipher[..8], [0x8e, 0xa2, 0xb7, 0xca, 0x51, 0x67, 0x45, 0xbf]);
        assert_eq!(aes.decrypt_block(&cipher), plain);
    }

    #[test]
    fn cbc_round_trip_soft_and_dispatch() {
        let aes = Aes::new(&[7; 32]);
        for len in [0usize, 1, 15, 16, 17, 127, 128, 500, 4099] {
            let plain: Vec<u8> = (0..len).map(|i| (i * 31) as u8).collect();
            let iv = [9u8; 16];
            let mut out = aes.encrypt(&iv, &plain);
            let mut soft = out[16..].to_vec();
            aes.cbc_decrypt_soft(iv, &mut soft);
            assert_eq!(soft[..len], plain[..]);
            let (iv2, data) = aes.decrypt(&mut out).unwrap();
            assert_eq!((iv2, &*data), (iv, &plain[..]));
        }
    }
}
