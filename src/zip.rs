use crate::err::Res;

fn le(b: &[u8], at: usize, n: usize) -> Option<usize> {
    Some(b.get(at..at + n)?.iter().rev().fold(0, |v, &x| v << 8 | x as usize))
}

/// Unpacks the members whose name passes `want`.
pub fn unzip(data: &[u8], want: impl Fn(&str) -> bool) -> Res<Vec<(String, Vec<u8>)>> {
    read(data, want).ok_or("damaged or unsupported zip file".into())
}

fn read(data: &[u8], want: impl Fn(&str) -> bool) -> Option<Vec<(String, Vec<u8>)>> {
    let from = data.len().saturating_sub(65_557);
    let end = from + data[from..].windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let (count, mut at) = (le(data, end + 10, 2)?, le(data, end + 16, 4)?);
    let mut out = Vec::new();
    for _ in 0..count {
        if data.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (method, crc) = (le(data, at + 10, 2)?, le(data, at + 16, 4)?);
        let (packed, size) = (le(data, at + 20, 4)?, le(data, at + 24, 4)?);
        let (nlen, xlen, clen) = (le(data, at + 28, 2)?, le(data, at + 30, 2)?, le(data, at + 32, 2)?);
        let local = le(data, at + 42, 4)?;
        let name = String::from_utf8_lossy(data.get(at + 46..at + 46 + nlen)?).into_owned();
        at += 46 + nlen + xlen + clen;
        if !want(&name) {
            continue;
        }
        // 1 GB is far above any manifest and keeps a forged size from exhausting memory.
        if size > 1 << 30 {
            return None;
        }
        let body = local + 30 + le(data, local + 26, 2)? + le(data, local + 28, 2)?;
        let body = data.get(body..body + packed)?;
        let file = match method {
            0 => body.to_vec(),
            8 => {
                let mut v = vec![0; size];
                codec::inflate(body, &mut v)?;
                v
            }
            _ => return None,
        };
        if codec::crc32(&[&file]) as usize != crc {
            return None;
        }
        out.push((name, file));
    }
    Some(out)
}
