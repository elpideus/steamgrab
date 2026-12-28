//! Everything needed to turn a Steam depot chunk back into file data.
//! Decoders write into an exactly sized slice and return `None` on bad input.

mod aes;
mod bits;
mod inflate;
mod lzma;
mod rsa;
mod sha1;
mod sums;
mod zstd;

pub use aes::Aes;
pub use inflate::{gunzip, inflate};
pub use lzma::lzma;
pub use rsa::{encrypt_pkcs1, public_op};
pub use sha1::{sha1, sha1_parts};
pub use sums::{adler32, crc32};
pub use zstd::zstd;

pub(crate) fn le16(b: &[u8]) -> u32 {
    u16::from_le_bytes([b[0], b[1]]) as u32
}

pub(crate) fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Unpacks a decrypted depot chunk (zstd, LZMA or zip container) into `dst`.
pub fn unpack_chunk(src: &[u8], dst: &mut [u8]) -> Option<()> {
    let n = src.len();
    match src.get(..4)? {
        // "VSZa", crc32, <zstd frame>, crc32, size, 4 unknown bytes, "zsv"
        b"VSZa" => {
            let body = src.get(8..n.checked_sub(15)?)?;
            (le32(&src[n - 11..]) as usize == dst.len()).then_some(())?;
            zstd(body, dst)
        }
        // "VZa", crc32, 5 property bytes, <raw LZMA>, crc32, size, "zv"
        [b'V', b'Z', b'a', _] => {
            let body = src.get(12..n.checked_sub(10)?)?;
            (le32(&src[n - 6..]) as usize == dst.len()).then_some(())?;
            lzma(&src[7..12], body, dst)
        }
        b"PK\x03\x04" => {
            let head = src.get(..30)?;
            let at = 30 + le16(&head[26..]) as usize + le16(&head[28..]) as usize;
            let body = src.get(at..)?;
            match le16(&head[8..]) {
                0 => dst.copy_from_slice(body.get(..dst.len())?),
                8 => return inflate(body, dst),
                _ => return None,
            }
            Some(())
        }
        _ => None,
    }
}

/// Copies an LZ match inside `out`. The caller guarantees `0 < dist <= at`
/// and `at + len <= out.len()`.
#[inline(always)]
pub(crate) fn copy_match(out: &mut [u8], at: usize, dist: usize, len: usize) {
    debug_assert!(dist > 0 && dist <= at && at + len <= out.len());
    if dist >= 16 && at + len + 16 <= out.len() {
        // SAFETY: each step reads 16 bytes that lie fully behind the write
        // position (dist >= 16), and the last write ends before `out.len()`.
        unsafe {
            let base = out.as_mut_ptr();
            let mut done = 0;
            while done < len {
                let to = base.add(at + done);
                let v = (to.sub(dist) as *const u128).read_unaligned();
                (to as *mut u128).write_unaligned(v);
                done += 16;
            }
        }
    } else if dist >= len {
        out.copy_within(at - dist..at - dist + len, at);
    } else if dist == 1 {
        let b = out[at - 1];
        out[at..at + len].fill(b);
    } else {
        for i in at..at + len {
            out[i] = out[i - dist];
        }
    }
}
