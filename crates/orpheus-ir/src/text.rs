//! Text helpers without `core::fmt`: tokens, numbers, and a writer into a
//! byte buffer.

/// The number `s`: decimal, or hexadecimal after `0x`.
#[must_use]
pub fn number(s: &[u8]) -> Option<u64> {
    match s {
        [b'0', b'x' | b'X', hex @ ..] => radix(hex, 16),
        _ => radix(s, 10),
    }
}

/// The number `s` in base `r` (10 or 16), digits only.
#[must_use]
pub fn radix(s: &[u8], r: u32) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    s.iter().try_fold(0u64, |a, &c| {
        let d = char::from(c).to_digit(r)?;
        a.checked_mul(u64::from(r))?.checked_add(u64::from(d))
    })
}

/// `s` without spaces at its ends.
#[must_use]
pub fn trim(s: &[u8]) -> &[u8] {
    s.trim_ascii()
}

/// Whether `a` and `b` are the same letters and digits, ignoring case and
/// everything else except `+` and `-`.
#[must_use]
pub fn same_name(a: &[u8], b: &[u8]) -> bool {
    let keep = |c: &u8| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'-' || !c.is_ascii();
    let mut x = a.iter().copied().filter(keep).map(|c| c.to_ascii_lowercase());
    let mut y = b.iter().copied().filter(keep).map(|c| c.to_ascii_lowercase());
    loop {
        match (x.next(), y.next()) {
            (None, None) => return true,
            (p, q) if p == q => {}
            _ => return false,
        }
    }
}

/// Lines of a text with the offset each starts at (`\n`, `\r\n`; the line
/// end not included).
#[derive(Clone, Debug)]
pub struct Lines<'a> {
    text: &'a [u8],
    pos: usize,
}

impl<'a> Lines<'a> {
    /// The lines from offset `pos` on.
    #[must_use]
    pub fn new(text: &'a [u8], pos: usize) -> Lines<'a> {
        Lines { text, pos }
    }

    /// Offset of the next line.
    #[must_use]
    pub fn pos(&self) -> usize {
        self.pos
    }
}

impl<'a> Iterator for Lines<'a> {
    type Item = (usize, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let rest = self.text.get(self.pos..).filter(|r| !r.is_empty())?;
        let start = self.pos;
        let n = rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
        self.pos = start + n + 1;
        let line = rest.get(..n)?;
        Some((start, line.strip_suffix(b"\r").unwrap_or(line)))
    }
}

/// Words of `s` separated by white space.
pub fn words(s: &[u8]) -> impl Iterator<Item = &[u8]> {
    s.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty())
}

/// Writes text into a buffer; what does not fit is not written and makes
/// [`Out::done`] fail.
#[derive(Debug)]
pub struct Out<'a> {
    buf: &'a mut [u8],
    n: usize,
    full: bool,
}

impl<'a> Out<'a> {
    pub fn new(buf: &'a mut [u8]) -> Out<'a> {
        Out { buf, n: 0, full: false }
    }

    pub fn bytes(&mut self, s: &[u8]) {
        match self.buf.get_mut(self.n..self.n + s.len()) {
            Some(d) if !self.full => {
                d.copy_from_slice(s);
                self.n += s.len();
            }
            _ => self.full = true,
        }
    }

    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    pub fn num(&mut self, v: u32) {
        let mut d = [0u8; 10];
        let mut i = d.len();
        let mut v = v;
        loop {
            i -= 1;
            d[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.bytes(&d[i..]);
    }

    /// `v` in capital hexadecimal digits.
    pub fn hex(&mut self, v: u64) {
        let digits = (64 - (v | 1).leading_zeros()).div_ceil(4);
        for i in (0..digits).rev() {
            self.bytes(&[b"0123456789ABCDEF"[(v >> (4 * i) & 15) as usize]]);
        }
    }

    /// The length written; `None` if it did not all fit.
    #[must_use]
    pub fn done(self) -> Option<usize> {
        (!self.full).then_some(self.n)
    }
}

/// `f` on the characters of a button's `name` as shown: `KEY_VOLUMEUP` and
/// `BTN_1` lose their prefix, names in capitals get small letters after
/// the first, `_` becomes a space.
pub fn pretty(name: &str, mut f: impl FnMut(char)) {
    let s = name.strip_prefix("KEY_").or_else(|| name.strip_prefix("BTN_")).unwrap_or(name);
    // Short capitals are abbreviations (TV, HDMI).
    let shout = s.len() > 4 && !s.bytes().any(|c| c.is_ascii_lowercase());
    let stripped = s.len() != name.len();
    let mut first = true;
    for c in s.chars() {
        let c = if c == '_' { ' ' } else { c };
        f(if (shout || stripped) && !first { c.to_ascii_lowercase() } else { c });
        first = c == ' ';
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::string::String;
    use std::vec::Vec;

    #[test]
    fn numbers() {
        assert_eq!(number(b"38000"), Some(38_000));
        assert_eq!(number(b"0x4E87"), Some(0x4E87));
        assert_eq!(number(b"0xFFFFFFFFFFFFFFFF"), Some(u64::MAX));
        for bad in [&b""[..], b"0x", b"-1", b"12a", b"0x10000000000000000", b"99999999999999999999999"] {
            assert_eq!(number(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn lines_with_offsets() {
        let t = b"a\r\nbc\n\nd";
        let v: Vec<_> = Lines::new(t, 0).collect();
        assert_eq!(v, [(0, &b"a"[..]), (3, b"bc"), (6, b""), (7, b"d")]);
        assert_eq!(Lines::new(t, 99).next(), None);
    }

    #[test]
    fn out_never_writes_past_the_end() {
        let mut b = [0u8; 5];
        let mut o = Out::new(&mut b);
        o.num(4_294);
        o.str("ab");
        o.str("c");
        assert_eq!(o.done(), None);
        let mut o = Out::new(&mut b);
        o.num(0);
        assert_eq!(o.done(), Some(1));
    }

    #[test]
    fn shown_names() {
        let p = |s: &str| {
            let mut o = String::new();
            pretty(s, |c| o.push(c));
            o
        };
        assert_eq!(p("KEY_VOLUMEUP"), "Volumeup");
        assert_eq!(p("KEY_0"), "0");
        assert_eq!(p("KEY_CHANNEL_UP"), "Channel Up");
        assert_eq!(p("HDMI"), "HDMI");
        assert_eq!(p("POWER OFF"), "Power Off");
        assert_eq!(p("Vol+"), "Vol+");
    }

    #[test]
    fn names_compare_loosely() {
        assert!(same_name(b"KEY_VOLUME UP", b"keyvolumeup"));
        assert!(!same_name(b"Vol+", b"Vol-"));
        assert!(!same_name(b"Vol", b"Volume"));
    }
}
