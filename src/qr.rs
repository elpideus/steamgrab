//! QR codes for short texts: byte mode, error correction level L, versions 1 to 5.

/// Data and error correction codewords per version.
const SIZES: [(usize, usize); 5] = [(19, 7), (34, 10), (55, 15), (80, 20), (108, 26)];

pub struct Qr {
    pub size: usize,
    dark: Vec<bool>,
    /// Modules that belong to a fixed pattern.
    fixed: Vec<bool>,
}

fn gf_mul(a: u8, b: u8) -> u8 {
    (0..8).rev().fold(0u8, |r, i| (r << 1) ^ ((r >> 7) * 0x1D) ^ ((b >> i & 1) * a))
}

/// Reed-Solomon remainder of `data`.
fn ecc(data: &[u8], n: usize) -> Vec<u8> {
    let mut generator = vec![0u8; n];
    generator[n - 1] = 1;
    let mut root = 1;
    for _ in 0..n {
        for i in 0..n {
            generator[i] = gf_mul(generator[i], root) ^ generator.get(i + 1).copied().unwrap_or(0);
        }
        root = gf_mul(root, 2);
    }
    let mut rem = vec![0u8; n];
    for b in data {
        let f = b ^ rem[0];
        rem.rotate_left(1);
        rem[n - 1] = 0;
        rem.iter_mut().zip(&generator).for_each(|(r, g)| *r ^= gf_mul(*g, f));
    }
    rem
}

impl Qr {
    pub fn new(text: &str) -> Option<Qr> {
        let version = SIZES.iter().position(|s| text.len() + 2 <= s.0)?;
        let (cap, ec) = SIZES[version];
        // Mode 4, 8-bit length, the text, a terminator, all shifted by half a byte.
        let mut half = vec![4, text.len() as u8 >> 4, text.len() as u8 & 15];
        half.extend(text.bytes().flat_map(|b| [b >> 4, b & 15]));
        half.push(0);
        let mut words: Vec<u8> = half.chunks(2).map(|c| c[0] << 4 | c[1]).collect();
        for pad in [0xEC, 0x11].into_iter().cycle().take(cap - words.len()) {
            words.push(pad);
        }
        words.extend(ecc(&words, ec));

        let size = 21 + version * 4;
        let mut q = Qr { size, dark: vec![false; size * size], fixed: vec![false; size * size] };
        for i in 0..size {
            q.set(6, i, i % 2 == 0);
            q.set(i, 6, i % 2 == 0);
        }
        let far = size as i32 - 4;
        for (cx, cy) in [(3, 3), (far, 3), (3, far)] {
            q.square(cx, cy, 4, |d| d != 2 && d != 4);
        }
        if version > 0 {
            q.square(far - 3, far - 3, 2, |d| d != 1);
        }
        // Format: level L with mask 0, protected by a BCH code. The same for every code made here.
        let format = 0b111_0111_1100_0100u32;
        for i in 0..15 {
            let on = format >> i & 1 != 0;
            let (x, y) = match i {
                0..6 => (8, i),
                6 | 7 => (8, i + 1),
                8 => (7, 8),
                _ => (14 - i, 8),
            };
            q.set(x, y, on);
            if i < 8 { q.set(size - 1 - i, 8, on) } else { q.set(8, size - 15 + i, on) }
        }
        q.set(8, size - 8, true);

        // Data runs in two-module columns, right to left, alternating up and down.
        let mut bits = words.iter().flat_map(|w| (0..8).rev().map(move |i| w >> i & 1 != 0));
        let columns = (0..size).rev().filter(|&x| x != 6).collect::<Vec<_>>();
        for (n, pair) in columns.chunks(2).enumerate() {
            for i in 0..size {
                let y = if n % 2 == 0 { size - 1 - i } else { i };
                for &x in pair {
                    if !q.fixed[y * size + x] {
                        q.dark[y * size + x] = bits.next().unwrap_or(false) ^ ((x + y) % 2 == 0);
                    }
                }
            }
        }
        Some(q)
    }

    fn set(&mut self, x: usize, y: usize, on: bool) {
        self.dark[y * self.size + x] = on;
        self.fixed[y * self.size + x] = true;
    }

    fn square(&mut self, cx: i32, cy: i32, r: i32, on: impl Fn(i32) -> bool) {
        let inside = 0..self.size as i32;
        for y in cy - r..=cy + r {
            for x in cx - r..=cx + r {
                if inside.contains(&x) && inside.contains(&y) {
                    self.set(x as usize, y as usize, on((x - cx).abs().max((y - cy).abs())));
                }
            }
        }
    }

    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.size + x]
    }

    /// Two modules per character, in fixed colors so that it scans on any terminal theme.
    pub fn render(&self) -> String {
        const QUIET: usize = 3;
        let dark = |x: usize, y: usize| {
            let inside = |v: usize| v >= QUIET && v < self.size + QUIET;
            inside(x) && inside(y) && self.is_dark(x - QUIET, y - QUIET)
        };
        let full = self.size + QUIET * 2;
        let mut s = String::new();
        for y in (0..full).step_by(2) {
            s += "  \x1b[38;5;16;48;5;231m";
            for x in 0..full {
                s.push(match (dark(x, y), dark(x, y + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    _ => ' ',
                });
            }
            s += "\x1b[0m\n";
        }
        s
    }
}
