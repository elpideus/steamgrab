//! The small part of Protocol Buffers that Steam messages need.

#[derive(Default)]
pub struct Pb(pub Vec<u8>);

impl Pb {
    pub fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    pub fn num(mut self, field: u32, v: u64) -> Pb {
        self.varint((field << 3) as u64);
        self.varint(v);
        self
    }

    pub fn fixed64(mut self, field: u32, v: u64) -> Pb {
        self.varint((field << 3 | 1) as u64);
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn fixed32(mut self, field: u32, v: u32) -> Pb {
        self.varint((field << 3 | 5) as u64);
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn bytes(mut self, field: u32, v: impl AsRef<[u8]>) -> Pb {
        let v = v.as_ref();
        self.varint((field << 3 | 2) as u64);
        self.varint(v.len() as u64);
        self.0.extend_from_slice(v);
        self
    }
}

/// One decoded field: numbers in `num`, everything length-prefixed in `bytes`.
pub struct Field<'a> {
    pub id: u32,
    pub num: u64,
    pub bytes: &'a [u8],
}

/// Iterates over the fields of a message and stops at the first malformed one.
pub struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0;
        for shift in (0..64).step_by(7) {
            let (&b, rest) = self.0.split_first()?;
            self.0 = rest;
            v |= (b as u64 & 0x7F) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }

    fn cut(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = Field<'a>;

    fn next(&mut self) -> Option<Field<'a>> {
        let tag = self.varint()?;
        let mut f = Field { id: (tag >> 3) as u32, num: 0, bytes: &[] };
        match tag & 7 {
            0 => f.num = self.varint()?,
            1 => f.num = u64::from_le_bytes(self.cut(8)?.try_into().ok()?),
            2 => {
                let n = self.varint()?;
                f.bytes = self.cut(usize::try_from(n).ok()?)?;
            }
            5 => f.num = u32::from_le_bytes(self.cut(4)?.try_into().ok()?) as u64,
            _ => return None,
        }
        Some(f)
    }
}

/// First number stored in `field`, or 0.
pub fn num(msg: &[u8], field: u32) -> u64 {
    Fields(msg).find(|f| f.id == field).map_or(0, |f| f.num)
}

/// First byte string stored in `field`, or nothing.
pub fn bytes(msg: &[u8], field: u32) -> &[u8] {
    Fields(msg).find(|f| f.id == field).map_or(&[], |f| f.bytes)
}

pub fn text(msg: &[u8], field: u32) -> String {
    String::from_utf8_lossy(bytes(msg, field)).into_owned()
}
