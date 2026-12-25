//! Paths: from a playlist's text to the card and back.

use orpheus_meta::text::CodePage;

/// Longest path handled, in UTF-8 bytes. FAT and exFAT allow 255
/// characters a name; music trees stay far below this.
pub const MAX: usize = 508;

/// An absolute path of the card: `""` is the root, `/Music/a.mp3` a file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Path {
    b: [u8; MAX],
    len: u16,
}

impl Default for Path {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for Path {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self.as_str(), f)
    }
}

/// Why an entry names no file of the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// An internet address or a network share.
    Address,
    /// Longer than [`MAX`].
    Long,
    /// `..` above the root, a NUL, or nothing at all.
    Malformed,
}

/// Where the last name's slash is. (Bytes: `str`'s own searches are 0.5 KB
/// of code more in the firmware.)
pub(crate) fn slash(s: &str) -> Option<usize> {
    s.as_bytes().iter().rposition(|&b| b == b'/')
}

/// A folder without the slash at its end.
fn bare(s: &str) -> &str {
    s.strip_suffix('/').unwrap_or(s)
}

impl Path {
    #[must_use]
    pub const fn new() -> Self {
        Self { b: [0; MAX], len: 0 }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        // Only whole characters are ever pushed.
        core::str::from_utf8(&self.b[..usize::from(self.len)]).unwrap_or("")
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Append text as it is; `false`, and nothing appended, if it does not
    /// fit.
    pub fn push_str(&mut self, s: &str) -> bool {
        let a = usize::from(self.len);
        let Some(to) = self.b.get_mut(a..a + s.len()) else { return false };
        to.copy_from_slice(s.as_bytes());
        self.len += s.len() as u16;
        true
    }

    fn push_char(&mut self, c: char) -> bool {
        self.push_str(c.encode_utf8(&mut [0; 4]))
    }

    /// Append `/name`.
    pub fn push(&mut self, name: &str) -> bool {
        let keep = self.len;
        if self.push_str("/") && self.push_str(name) {
            return true;
        }
        self.len = keep;
        false
    }

    /// Drop the last name; `false` at the root.
    pub fn pop(&mut self) -> bool {
        let Some(i) = slash(self.as_str()) else { return false };
        self.len = i as u16;
        true
    }

    /// The last name.
    #[must_use]
    pub fn name(&self) -> &str {
        let s = self.as_str();
        s.get(slash(s).map_or(0, |i| i + 1)..).unwrap_or("")
    }

    /// End the name being written (what follows the last `/`): `.` and
    /// nothing go, `..` goes up.
    fn end_name(&mut self) -> bool {
        match self.name() {
            "" | "." => self.pop(),
            ".." => self.pop() && self.pop(),
            _ => true,
        }
    }
}

/// The path a playlist in the folder `folder` (absolute, `""` for the root)
/// means by `raw`:
///
/// * both slashes part names;
/// * a leading slash, or a drive letter (`D:\Music\a.mp3`; the card once
///   was that drive), starts at the card's root, all else at `folder`;
/// * `file:` addresses are decoded; other addresses and network shares
///   name nothing on the card;
/// * text that is not UTF-8 is read in the code page `cp`.
pub fn resolve(folder: &str, raw: &[u8], cp: CodePage, out: &mut Path) -> Result<(), Unusable> {
    out.clear();
    let mut raw = raw.trim_ascii();
    let mut percent = false;
    let mut root = false;
    if let Some(colon) = raw.iter().position(|&b| b == b':')
        && colon > 1
        && raw[..colon].iter().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(b))
    {
        if !raw[..colon].eq_ignore_ascii_case(b"file") {
            return Err(Unusable::Address);
        }
        raw = &raw[colon + 1..];
        percent = true;
        root = true;
        // `file:///x`, `file://localhost/x`, `file:/x`.
        if let Some(r) = raw.strip_prefix(b"//") {
            let host = r.iter().position(|&b| b == b'/').ok_or(Unusable::Malformed)?;
            if host != 0 && !r[..host].eq_ignore_ascii_case(b"localhost") {
                return Err(Unusable::Address);
            }
            raw = &r[host..];
        }
    } else if raw.starts_with(b"\\\\") || raw.starts_with(b"//") {
        return Err(Unusable::Address);
    }
    // A drive letter, `/D:/` in an address.
    let d = if percent { raw.strip_prefix(b"/").unwrap_or(raw) } else { raw };
    if let [l, b':', rest @ ..] = d
        && l.is_ascii_alphabetic()
    {
        raw = rest;
        root = true;
    }
    if raw.is_empty() {
        return Err(Unusable::Malformed);
    }
    root |= matches!(raw[0], b'/' | b'\\');
    if !root && !out.push_str(bare(folder)) {
        return Err(Unusable::Long);
    }
    if !out.push_str("/") {
        return Err(Unusable::Long);
    }
    let bytes = Percent { b: raw, on: percent };
    // Decided over the whole text, not letter by letter.
    let utf8 = is_utf8(bytes.clone());
    let mut chars = bytes;
    let mut dir = true;
    while let Some(c) = if utf8 { next_utf8(&mut chars) } else { chars.next().map(|b| cp.decode(b)) } {
        if c == '\0' {
            return Err(Unusable::Malformed);
        }
        let ok = if c == '/' || c == '\\' {
            if !out.end_name() {
                return Err(Unusable::Malformed);
            }
            dir = true;
            out.push_str("/")
        } else {
            dir = false;
            out.push_char(c)
        };
        if !ok {
            return Err(Unusable::Long);
        }
    }
    // A name must be left, and be a file's.
    if dir || matches!(out.name(), "." | "..") {
        return Err(Unusable::Malformed);
    }
    Ok(())
}

/// The bytes of a path, `%41` decoded in an address.
#[derive(Clone)]
struct Percent<'a> {
    b: &'a [u8],
    on: bool,
}

impl Iterator for Percent<'_> {
    type Item = u8;
    fn next(&mut self) -> Option<u8> {
        if self.on
            && let [b'%', h, l, rest @ ..] = self.b
            && let (Some(h), Some(l)) = ((*h as char).to_digit(16), (*l as char).to_digit(16))
        {
            self.b = rest;
            return Some((h << 4 | l) as u8);
        }
        let (&c, rest) = self.b.split_first()?;
        self.b = rest;
        Some(c)
    }
}

fn is_utf8(mut it: Percent<'_>) -> bool {
    loop {
        if it.clone().next().is_none() {
            return true;
        }
        if next_utf8(&mut it).is_none() {
            return false;
        }
    }
}

/// The next character; `None` at the end or where the bytes are not UTF-8.
fn next_utf8(it: &mut Percent<'_>) -> Option<char> {
    let first = it.next()?;
    let n = match first {
        0..=0x7F => return Some(first as char),
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return None,
    };
    let mut b = [first, 0, 0, 0];
    for x in &mut b[1..n] {
        *x = it.next()?;
    }
    core::str::from_utf8(&b[..n]).ok()?.chars().next()
}

/// How a playlist in `folder` names the file `target` (both absolute, as
/// [`resolve`] makes them): `../Music/a.mp3`, at the start of `out`; its
/// length, or `None` if it does not fit or there is no name. Other players
/// and computers resolve it wherever the card is mounted.
pub fn relative_to(folder: &str, target: &str, out: &mut [u8]) -> Option<usize> {
    let (f, t) = (bare(folder).as_bytes(), target.as_bytes());
    let mut f = f.strip_prefix(b"/").unwrap_or(f);
    let mut t = t.strip_prefix(b"/").unwrap_or(t);
    // The last name of the target is the file's, never a folder's.
    while !f.is_empty() {
        let n = f.iter().position(|&b| b == b'/').unwrap_or(f.len());
        if t.get(n) != Some(&b'/') || t[..n] != f[..n] {
            break;
        }
        f = f.get(n + 1..).unwrap_or(&[]);
        t = &t[n + 1..];
    }
    if matches!(t.last(), None | Some(b'/')) {
        return None;
    }
    let mut len = 0;
    let mut put = |s: &[u8]| {
        out.get_mut(len..len + s.len())?.copy_from_slice(s);
        len += s.len();
        Some(())
    };
    if !f.is_empty() {
        for _ in 0..=f.iter().filter(|&&b| b == b'/').count() {
            put(b"../")?;
        }
    } else if matches!(t[0], b'#' | b' ') || t.iter().take_while(|&&b| b != b'/').any(|&b| b == b':') {
        // A name that starts like a comment or an address stays a path.
        put(b"./")?;
    }
    put(t)?;
    Some(len)
}

/// [`relative_to`] into a [`Path`].
pub fn relative(folder: &str, target: &str, out: &mut Path) -> bool {
    let n = relative_to(folder, target, &mut out.b);
    out.len = n.unwrap_or(0) as u16;
    n.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use CodePage::Windows1252 as W;

    #[track_caller]
    fn ok(folder: &str, raw: &[u8], want: &str) {
        let mut p = Path::new();
        assert_eq!(resolve(folder, raw, W, &mut p), Ok(()));
        assert_eq!(p.as_str(), want);
    }

    #[track_caller]
    fn no(folder: &str, raw: &[u8], want: Unusable) {
        assert_eq!(resolve(folder, raw, W, &mut Path::new()), Err(want));
    }

    #[test]
    fn relative_paths() {
        ok("/Lists", b"a.mp3", "/Lists/a.mp3");
        ok("", b"a.mp3", "/a.mp3");
        ok("/Lists/", b"./x/../a.mp3", "/Lists/a.mp3");
        ok("/Lists", b"..\\Music\\Ann\\a.mp3", "/Music/Ann/a.mp3");
        ok("/Lists", b"x//y.mp3", "/Lists/x/y.mp3");
        ok("/Lists", "Ünï/…/ö.mp3".as_bytes(), "/Lists/Ünï/…/ö.mp3");
    }

    #[test]
    fn absolute_paths() {
        ok("/Lists", b"/Music/a.mp3", "/Music/a.mp3");
        ok("/Lists", b"\\Music\\a.mp3", "/Music/a.mp3");
        ok("/Lists", b"D:\\Music\\a.mp3", "/Music/a.mp3");
        ok("/Lists", b"d:/Music/a.mp3", "/Music/a.mp3");
        ok("/Lists", b"file:///Music/a%20b%C3%A9.mp3", "/Music/a bé.mp3");
        ok("/Lists", b"file:///E:/Music/a.mp3", "/Music/a.mp3");
        ok("/Lists", b"FILE://localhost/a.mp3", "/a.mp3");
        ok("/Lists", b"100%.mp3", "/Lists/100%.mp3");
    }

    #[test]
    fn code_page() {
        ok("/L", b"Caf\xE9 \x96 1.mp3", "/L/Café – 1.mp3");
        ok("/L", b"file:///Caf%E9.mp3", "/Café.mp3");
    }

    #[test]
    fn unusable_entries() {
        no("/L", b"http://host/a.mp3", Unusable::Address);
        no("/L", b"\\\\nas\\music\\a.mp3", Unusable::Address);
        no("/L", b"file://nas/a.mp3", Unusable::Address);
        no("/L", b"../../a.mp3", Unusable::Malformed);
        no("/L", b"..", Unusable::Malformed);
        no("/L", b"x/", Unusable::Malformed);
        no("/L", b"C:", Unusable::Malformed);
        no("/L", b"", Unusable::Malformed);
        no("/L", b"a\0b", Unusable::Malformed);
        no("/L", &[b'a'; 508], Unusable::Long);
    }

    #[test]
    fn written_paths_resolve_to_their_file() {
        for (folder, target, want) in [
            ("/Playlists", "/Music/Ann/a.mp3", "../Music/Ann/a.mp3"),
            ("/Playlists", "/Playlists/a.mp3", "a.mp3"),
            ("/Music/Lists", "/Music/Ann/a.mp3", "../Ann/a.mp3"),
            ("", "/Music/a.mp3", "Music/a.mp3"),
            ("/P", "/P/#1.mp3", "./#1.mp3"),
            ("/a", "/a", "../a"),
            ("/.orpheus/test/Playlists", "/a.mp3", "../../../a.mp3"),
        ] {
            let mut r = Path::new();
            assert!(relative(folder, target, &mut r));
            assert_eq!(r.as_str(), want);
            ok(folder, r.as_str().as_bytes(), target);
        }
    }
}
