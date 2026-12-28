//! Steam depot manifests: which files a depot has and which chunks they are made of.

use crate::bail;
use crate::err::Res;
use crate::pb::{self, Fields, Pb};

#[cfg_attr(not(unix), allow(dead_code))]
pub const EXECUTABLE: u32 = 32 | 128;
pub const DIRECTORY: u32 = 64;
pub const SYMLINK: u32 = 512;

const PAYLOAD: u32 = 0x71F6_17D0;
const METADATA: u32 = 0x1F48_12BE;
const SIGNATURE: u32 = 0x1B81_B817;
const END: u32 = 0x32C4_15AB;

/// Real chunks are about 1 MB; this only guards against forged sizes.
const MAX_CHUNK: u32 = 64 << 20;

pub type Sha = [u8; 20];

#[derive(Default, Clone)]
pub struct Manifest {
    pub depot: u32,
    pub gid: u64,
    pub created: u32,
    pub files: Vec<File>,
}

#[derive(Default, Clone)]
pub struct File {
    /// Relative path with `/` separators, checked to stay inside the target folder.
    pub path: String,
    pub size: u64,
    pub flags: u32,
    pub sha: Sha,
    pub chunks: Vec<Chunk>,
    pub link: String,
}

#[derive(Default, Clone, Copy)]
pub struct Chunk {
    pub sha: Sha,
    pub off: u64,
    pub len: u32,
    pub packed: u32,
}

impl Manifest {
    /// Reads a manifest, either bare or in the zip wrapper the CDN uses. The depot key
    /// is only needed when the file names are encrypted.
    pub fn parse(data: &[u8], key: Option<&[u8; 32]>) -> Res<Manifest> {
        if data.starts_with(b"PK") {
            let Some((_, inner)) = crate::zip::unzip(data, |_| true)?.pop() else {
                bail!("empty manifest archive");
            };
            return Self::parse(&inner, key);
        }
        let (mut payload, mut meta) = (&[][..], &[][..]);
        let mut rest = data;
        while let Some((magic, r)) = word(rest).filter(|x| x.0 != END) {
            let Some((len, r)) = word(r) else { break };
            let Some((body, r)) = r.split_at_checked(len as usize) else { bail!("the manifest is cut off") };
            match magic {
                PAYLOAD => payload = body,
                METADATA => meta = body,
                SIGNATURE => {}
                _ => bail!("not a Steam manifest"),
            }
            rest = r;
        }
        if meta.is_empty() {
            bail!("not a Steam manifest");
        }
        let encrypted = pb::num(meta, 4) != 0;
        let crc = pb::num(meta, if encrypted { 8 } else { 9 }) as u32;
        if crc != 0 && crc != codec::crc32(&[&(payload.len() as u32).to_le_bytes(), payload]) {
            bail!("the manifest is damaged (checksum mismatch)");
        }
        let aes = match key {
            Some(k) if encrypted => Some(codec::Aes::new(k)),
            None if encrypted => bail!("file names are encrypted and there is no key for this depot"),
            _ => None,
        };
        let mut m = Manifest {
            depot: pb::num(meta, 1) as u32,
            gid: pb::num(meta, 2),
            created: pb::num(meta, 3) as u32,
            files: Vec::new(),
        };
        for f in Fields(payload).filter(|f| f.id == 1) {
            m.files.push(File::parse(f.bytes, aes.as_ref())?);
        }
        Ok(m)
    }

    /// Writes the bare format with readable file names.
    pub fn serialize(&self) -> Vec<u8> {
        let mut payload = Pb::default();
        for f in &self.files {
            let mut p = Pb::default().bytes(1, &f.path).num(2, f.size).num(3, f.flags as u64).bytes(5, f.sha);
            for c in &f.chunks {
                let c = Pb::default().bytes(1, c.sha).num(3, c.off).num(4, c.len as u64).num(5, c.packed as u64);
                p = p.bytes(6, c.0);
            }
            if !f.link.is_empty() {
                p = p.bytes(7, &f.link);
            }
            payload = payload.bytes(1, p.0);
        }
        let payload = payload.0;
        let crc = codec::crc32(&[&(payload.len() as u32).to_le_bytes(), &payload]);
        let meta = Pb::default().num(1, self.depot as u64).num(2, self.gid).num(3, self.created as u64).num(9, crc as u64);
        let mut out = Vec::with_capacity(payload.len() + 100);
        for (magic, body) in [(PAYLOAD, &payload), (METADATA, &meta.0)] {
            out.extend_from_slice(&magic.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(body);
        }
        out.extend_from_slice(&END.to_le_bytes());
        out
    }
}

fn word(b: &[u8]) -> Option<(u32, &[u8])> {
    let (w, rest) = b.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*w), rest))
}

impl File {
    fn parse(msg: &[u8], aes: Option<&codec::Aes>) -> Res<File> {
        let mut f = File::default();
        let mut end = 0;
        for x in Fields(msg) {
            match x.id {
                1 => f.path = safe_path(&name(x.bytes, aes)?)?,
                2 => f.size = x.num,
                3 => f.flags = x.num as u32,
                5 => f.sha = x.bytes.try_into().unwrap_or_default(),
                6 => {
                    let mut c = Chunk::default();
                    for y in Fields(x.bytes) {
                        match y.id {
                            1 => c.sha = y.bytes.try_into()?,
                            3 => c.off = y.num,
                            4 => c.len = u32::try_from(y.num)?,
                            5 => c.packed = u32::try_from(y.num)?,
                            _ => {}
                        }
                    }
                    if c.len > MAX_CHUNK || c.packed > MAX_CHUNK {
                        bail!("the manifest has an impossible chunk size");
                    }
                    end = end.max(c.off.saturating_add(c.len as u64));
                    f.chunks.push(c);
                }
                7 => f.link = name(x.bytes, aes)?.replace('\\', "/"),
                _ => {}
            }
        }
        if f.path.is_empty() || end > f.size {
            bail!("the manifest has an invalid file entry");
        }
        Ok(f)
    }
}

fn name(raw: &[u8], aes: Option<&codec::Aes>) -> Res<String> {
    let mut buf;
    let mut plain = raw;
    if let Some(aes) = aes {
        buf = unbase64(raw);
        plain = match aes.decrypt(&mut buf) {
            Some((_, p)) => p,
            None => bail!("the depot key does not fit this manifest"),
        };
    }
    let end = plain.iter().position(|&b| b == 0).unwrap_or(plain.len());
    Ok(String::from_utf8_lossy(&plain[..end]).into_owned())
}

/// Normalizes a path from a manifest and refuses anything that could leave the folder.
fn safe_path(raw: &str) -> Res<String> {
    let mut out = String::with_capacity(raw.len());
    for part in raw.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." || cfg!(windows) && special_on_windows(part) {
            bail!("the manifest has an unsafe path: {raw:?}");
        }
        if !out.is_empty() {
            out.push('/');
        } else if part.eq_ignore_ascii_case(crate::download::STATE_DIR) {
            bail!("the manifest has a reserved path: {raw:?}");
        }
        out.push_str(part);
    }
    Ok(out)
}

/// Whether Windows would open something else than a file of that name: it gives a meaning to
/// colons, drops trailing dots and spaces, and has device names that work in every folder.
fn special_on_windows(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = match stem.as_bytes() {
        b"CON" | b"PRN" | b"AUX" | b"NUL" | b"CONIN$" | b"CONOUT$" => true,
        [b'C', b'O', b'M', n] | [b'L', b'P', b'T', n] => n.is_ascii_digit(),
        _ => false,
    };
    device || part.contains(':') || part.ends_with(['.', ' '])
}

fn unbase64(src: &[u8]) -> Vec<u8> {
    let (mut out, mut acc, mut n) = (Vec::with_capacity(src.len() * 3 / 4), 0u32, 0);
    for &c in src {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue, // padding and line breaks
        };
        acc = acc << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside() {
        assert_eq!(safe_path("a\\b/c.txt").unwrap(), "a/b/c.txt");
        assert_eq!(safe_path("/etc//./x").unwrap(), "etc/x");
        for bad in ["..", "a/../b", "..\\x", "a\\..", ".steamgrab/x"] {
            assert!(safe_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_windows_treats_specially() {
        for bad in ["C:", "a.txt:x", "x.", "x ", "nul", "NUL.txt", "Con .a.b", "com1", "LPT9.log"] {
            assert!(special_on_windows(bad), "{bad}");
        }
        for good in ["a.txt", ".hidden", "console.txt", "com10", "comx", "null", "auxiliary.dll", "data.nul"] {
            assert!(!special_on_windows(good), "{good}");
        }
        assert_eq!(safe_path("bin/nul.txt").is_err(), cfg!(windows));
    }

    #[test]
    fn round_trip() {
        let chunk = Chunk { sha: [3; 20], off: 5, len: 10, packed: 7 };
        let file = File { path: "d/f".into(), size: 15, flags: 32, sha: [9; 20], chunks: vec![chunk], link: String::new() };
        let m = Manifest { depot: 7, gid: u64::MAX - 5, created: 1, files: vec![file] };
        let mut raw = m.serialize();
        let n = Manifest::parse(&raw, None).unwrap();
        assert_eq!((n.depot, n.gid, n.created), (7, u64::MAX - 5, 1));
        let (a, b) = (&m.files[0], &n.files[0]);
        assert_eq!((&a.path, a.size, a.flags, a.sha), (&b.path, b.size, b.flags, b.sha));
        assert_eq!((b.chunks[0].sha, b.chunks[0].off, b.chunks[0].len), ([3; 20], 5, 10));
        raw[12] ^= 1;
        assert!(Manifest::parse(&raw, None).is_err());
    }
}
