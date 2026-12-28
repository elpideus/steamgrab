//! `check <lzma|zstd|deflate|gzip> <packed> <original>`: decodes, compares and times it.
//! `check sums <file>`: prints the SHA-1 and hashing/AES speeds.
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let read = |i: usize| std::fs::read(&a[i]).unwrap();
    let packed = read(1);
    let speed = |t: Instant, n: usize| n as f64 / 1e6 / t.elapsed().as_secs_f64();
    if a[0] == "sums" {
        let t = Instant::now();
        let h = codec::sha1(&packed);
        println!("{} {:.0} MB/s", h.map(|b| format!("{b:02x}")).concat(), speed(t, packed.len()));
        let mut buf = packed[..packed.len() & !15].to_vec();
        let t = Instant::now();
        let _ = codec::Aes::new(&[1; 32]).decrypt(&mut buf);
        println!("aes {:.0} MB/s", speed(t, buf.len()));
        return;
    }
    let want = read(2);
    let mut out = vec![0; want.len()];
    let t = Instant::now();
    let ok = match a[0].as_str() {
        "lzma" => codec::lzma(&packed[..5], &packed[13..], &mut out),
        "zstd" => codec::zstd(&packed, &mut out),
        "deflate" => codec::inflate(&packed, &mut out),
        _ => codec::gunzip(&packed, want.len()).map(|v| out = v),
    };
    let mbs = speed(t, want.len());
    println!("{:<8}{:>9} {:<5} {mbs:.0} MB/s", a[0], want.len(), if ok.is_some() && out == want { "ok" } else { "WRONG" });
    // Damaged input must fail cleanly, never panic or read out of bounds.
    for i in 0..200usize {
        let mut bad = packed[..packed.len().min(60_000)].to_vec();
        let n = bad.len();
        if n < 20 {
            break;
        }
        bad[(i * 7919) % n] ^= 1 << (i % 8);
        if i % 3 == 0 {
            bad.truncate((i * 104_729) % n)
        }
        let mut out = vec![0; want.len().min(300_000)];
        let _ = match a[0].as_str() {
            "lzma" => bad.get(..13).and_then(|_| codec::lzma(&bad[..5], &bad[13..], &mut out)),
            "zstd" => codec::zstd(&bad, &mut out),
            "deflate" => codec::inflate(&bad, &mut out),
            _ => codec::gunzip(&bad, 1 << 20).map(drop),
        };
    }
}
