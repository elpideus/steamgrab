/// Forward bit reader, least significant bit first. Reading past the end gives zeros;
/// `overrun` tells whether that happened.
pub struct Bits<'a> {
    src: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    pub fn new(src: &'a [u8]) -> Self {
        Bits { src, pos: 0, buf: 0, n: 0 }
    }

    /// Makes at least 56 bits available.
    #[inline(always)]
    pub fn refill(&mut self) {
        if let Some(b) = self.src.get(self.pos..).and_then(|s| s.first_chunk::<8>()) {
            self.buf |= u64::from_le_bytes(*b) << self.n;
            self.pos += (63 - self.n as usize) >> 3;
            self.n |= 56;
        } else {
            while self.n < 56 {
                self.buf |= (*self.src.get(self.pos).unwrap_or(&0) as u64) << self.n;
                self.pos += 1;
                self.n += 8;
            }
        }
    }

    #[inline(always)]
    pub fn peek(&self) -> u64 {
        self.buf
    }

    #[inline(always)]
    pub fn skip(&mut self, n: u32) {
        self.buf >>= n;
        self.n -= n;
    }

    #[inline(always)]
    pub fn take(&mut self, n: u32) -> u32 {
        let v = self.buf & ((1 << n) - 1);
        self.skip(n);
        v as u32
    }

    /// Index of the first byte whose bits are all unread.
    pub fn byte_pos(&self) -> usize {
        self.pos - (self.n / 8) as usize
    }

    pub fn overrun(&self) -> bool {
        self.byte_pos() > self.src.len()
    }

    /// Continues reading at byte `pos`.
    pub fn seek(&mut self, pos: usize) {
        *self = Bits { pos, ..Bits::new(self.src) };
    }
}
