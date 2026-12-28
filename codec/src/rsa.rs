//! RSA public-key operations. Only public values are ever used, so plain
//! shift-and-add arithmetic is enough: one login needs a handful of multiplications.

/// `a = a * 2 + add (mod n)`, big-endian limbs of equal length, `a < n`.
fn double_add(a: &mut [u32], add: Option<&[u32]>, n: &[u32]) {
    let shl = |a: &mut [u32]| {
        let mut c = 0;
        for x in a.iter_mut().rev() {
            (*x, c) = (*x << 1 | c, *x >> 31);
        }
        c
    };
    let c = shl(a);
    reduce(a, c, n);
    if let Some(b) = add {
        let mut c = 0u64;
        for (x, y) in a.iter_mut().zip(b).rev() {
            c += *x as u64 + *y as u64;
            *x = c as u32;
            c >>= 32;
        }
        reduce(a, c as u32, n);
    }
}

fn reduce(a: &mut [u32], carry: u32, n: &[u32]) {
    if carry != 0 || &*a >= n {
        let mut borrow = 0i64;
        for (x, y) in a.iter_mut().zip(n).rev() {
            borrow += *x as i64 - *y as i64;
            *x = borrow as u32;
            borrow >>= 32;
        }
    }
}

fn mul(a: &[u32], b: &[u32], n: &[u32]) -> Vec<u32> {
    let mut r = vec![0; n.len()];
    for limb in a {
        for bit in (0..32).rev() {
            double_add(&mut r, (limb >> bit & 1 != 0).then_some(b), n);
        }
    }
    r
}

fn limbs(b: &[u8], len: usize) -> Vec<u32> {
    let mut v = vec![0u8; len * 4 - b.len()];
    v.extend_from_slice(b);
    v.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// `m ^ e mod n`, with a result as long as `n`. `None` if the input is out of range.
pub fn public_op(n: &[u8], e: u32, m: &[u8]) -> Option<Vec<u8>> {
    if n.first().is_none_or(|&b| b == 0) || m.len() > n.len() || e == 0 {
        return None;
    }
    let len = n.len().div_ceil(4);
    let (nl, base) = (limbs(n, len), limbs(m, len));
    if base >= nl {
        return None;
    }
    let mut r = base.clone();
    for bit in (0..31 - e.leading_zeros()).rev() {
        r = mul(&r, &r, &nl);
        if e >> bit & 1 != 0 {
            r = mul(&r, &base, &nl);
        }
    }
    let bytes: Vec<u8> = r.iter().flat_map(|x| x.to_be_bytes()).collect();
    Some(bytes[len * 4 - n.len()..].to_vec())
}

/// PKCS#1 v1.5. `random` fills the padding and must give fresh random bytes.
pub fn encrypt_pkcs1(n: &[u8], e: u32, msg: &[u8], random: impl Fn(&mut [u8])) -> Option<Vec<u8>> {
    let k = n.len();
    if msg.len() + 11 > k {
        return None;
    }
    let mut em = vec![0u8; k];
    em[1] = 2;
    for b in &mut em[2..k - msg.len() - 1] {
        while *b == 0 {
            random(std::slice::from_mut(b));
        }
    }
    em[k - msg.len()..].copy_from_slice(msg);
    public_op(n, e, &em)
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: &str = "d7109fcbc000ec442b054c45297cc75df38c6f4d0b5f12356dcd07fb60218629219c3bfdd460a9776222f4fdf7da04ab4e95df8e3e7bf801788e56bc194bbc91";
    /// Computed with Python: pow(m, 65537, n).
    const C: &str = "02ade536e334017f742d0a9e51858c184ea61e64f8ef1fb2a9772308faa9dae9b85d773e31eadc8d30aef823d2efa3347a81e20e449998d73a513156d1c947a5";

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }

    #[test]
    fn known_answer() {
        let m: Vec<u8> = (1..64).collect();
        assert_eq!(public_op(&hex(N), 65537, &m).unwrap(), hex(C));
        assert!(public_op(&hex(N), 65537, &[255; 64]).is_none());
    }

    #[test]
    fn pkcs1_padding() {
        // With an exponent of 1 the padded message comes out as it is.
        let next = std::cell::Cell::new(0u8);
        let random = |b: &mut [u8]| b.fill(next.replace(next.get().wrapping_add(1) % 5));
        let em = encrypt_pkcs1(&hex(N), 1, b"secret", random).unwrap();
        assert_eq!((&em[..2], &em[57..]), (&[0, 2][..], &b"\0secret"[..]));
        assert!(em[2..57].iter().all(|&b| b != 0));
        assert!(encrypt_pkcs1(&hex(N), 1, &[1; 54], random).is_none());
    }
}
