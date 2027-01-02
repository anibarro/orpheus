//! RFC 4648 Base32 (the alphabet of `otpauth://` secrets).

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A character outside the alphabet (after ignoring case, spaces,
    /// hyphens and trailing padding).
    InvalidChar,
    /// The decoded value does not fit the output buffer.
    TooLong,
    /// Padding in the middle, or a length no encoder produces.
    BadLength,
}

fn value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a'),
        b'2'..=b'7' => Some(c - b'2' + 26),
        _ => None,
    }
}

/// Decode `text` into `out`; returns the number of bytes. Case is ignored;
/// spaces and hyphens (as in secrets printed in groups) are skipped; `=`
/// padding is accepted only at the end and is optional.
pub fn decode(text: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut n = 0usize;
    let mut chars = 0usize;
    let mut padding = false;
    for &c in text {
        if c == b' ' || c == b'-' {
            continue;
        }
        if c == b'=' {
            padding = true;
            continue;
        }
        if padding {
            return Err(Error::BadLength);
        }
        let v = value(c).ok_or(Error::InvalidChar)?;
        chars += 1;
        acc = (acc << 5) | u32::from(v);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            if n == out.len() {
                return Err(Error::TooLong);
            }
            out[n] = (acc >> bits) as u8;
            n += 1;
            acc &= (1 << bits) - 1;
        }
    }
    // Valid unpadded lengths mod 8 are 0, 2, 4, 5, 7.
    if matches!(chars % 8, 1 | 3 | 6) {
        return Err(Error::BadLength);
    }
    Ok(n)
}

/// How far a secret being typed has come ([`check`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    /// Nothing but spaces, hyphens or padding.
    Empty,
    /// Decodes to this many bytes.
    Complete(usize),
    /// A number of characters no encoder produces: one or more are missing.
    Partial,
    /// Decodes to more than `max` bytes.
    TooLong,
    /// A character outside the alphabet, or padding inside.
    Bad,
}

/// Look at base32 text as [`decode`] does, without decoding it anywhere:
/// what the user has typed of a secret of at most `max` bytes.
#[must_use]
pub fn check(text: &[u8], max: usize) -> Typed {
    let mut chars = 0usize;
    let mut padding = false;
    for &c in text {
        match c {
            b' ' | b'-' => {}
            b'=' => padding = true,
            _ if padding || value(c).is_none() => return Typed::Bad,
            _ => chars += 1,
        }
    }
    let bytes = chars * 5 / 8;
    if chars == 0 {
        Typed::Empty
    } else if bytes > max {
        Typed::TooLong
    } else if matches!(chars % 8, 1 | 3 | 6) {
        Typed::Partial
    } else {
        Typed::Complete(bytes)
    }
}

/// Encode `data` without padding into `out`; returns the number of
/// characters, or `None` if `out` is too small.
pub fn encode(data: &[u8], out: &mut [u8]) -> Option<usize> {
    let need = (data.len() * 8).div_ceil(5);
    if out.len() < need {
        return None;
    }
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut n = 0;
    for &b in data {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out[n] = ALPHABET[((acc >> bits) & 31) as usize];
            n += 1;
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out[n] = ALPHABET[((acc << (5 - bits)) & 31) as usize];
        n += 1;
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `check` and `decode` agree on every text of these alphabets.
    #[test]
    fn check_agrees_with_decode() {
        let mut x = 1u64;
        let mut seen = [0u32; 5];
        for round in 0..20_000 {
            let set: &[u8] = if round % 4 == 0 { b"aZ27 -=18!" } else { b"abcXYZ234567 -" };
            let mut t = std::vec::Vec::new();
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            for i in 0..(x >> 33) % 40 {
                t.push(set[((x >> (i % 50)) % set.len() as u64) as usize]);
            }
            let mut out = [0u8; 16];
            let k = match (check(&t, 16), decode(&t, &mut out)) {
                (Typed::Empty, Ok(0)) => 0,
                (Typed::Complete(n), Ok(m)) if n == m => 1,
                (Typed::Partial, Err(Error::BadLength)) => 2,
                (Typed::TooLong, Err(Error::TooLong)) => 3,
                (Typed::Bad, Err(_)) => 4,
                other => panic!("{:?}: {other:?}", std::string::String::from_utf8_lossy(&t)),
            };
            seen[k] += 1;
        }
        assert!(seen.iter().all(|&n| n > 0), "{seen:?}");
    }

    #[test]
    fn rfc4648_vectors() {
        let v: [(&[u8], &[u8]); 7] = [
            (b"", b""),
            (b"f", b"MY======"),
            (b"fo", b"MZXQ===="),
            (b"foo", b"MZXW6==="),
            (b"foob", b"MZXW6YQ="),
            (b"fooba", b"MZXW6YTB"),
            (b"foobar", b"MZXW6YTBOI======"),
        ];
        for (plain, enc) in v {
            let mut out = [0u8; 16];
            let n = decode(enc, &mut out).unwrap();
            assert_eq!(&out[..n], plain);
            let mut e = [0u8; 16];
            let m = encode(plain, &mut e).unwrap();
            let unpadded: &[u8] = &enc[..enc.iter().position(|&c| c == b'=').unwrap_or(enc.len())];
            assert_eq!(&e[..m], unpadded);
        }
    }

    #[test]
    fn encode_needs_the_room() {
        let mut out = [0u8; 8];
        assert_eq!(encode(b"fooba", &mut out[..7]), None);
        assert_eq!(encode(b"fooba", &mut out), Some(8));
    }

    #[test]
    fn lenient_input_and_errors() {
        let mut out = [0u8; 32];
        let n = decode(b"gezd gnbv-gy3t qojq gezd gnbv gy3t qojq", &mut out).unwrap();
        assert_eq!(&out[..n], b"12345678901234567890");
        assert_eq!(decode(b"MZ1W", &mut out), Err(Error::InvalidChar));
        assert_eq!(decode(b"MY=A", &mut out), Err(Error::BadLength));
        assert_eq!(decode(b"M", &mut out), Err(Error::BadLength));
        assert_eq!(decode(b"MZXW6YTB", &mut [0u8; 4]), Err(Error::TooLong));
    }
}
