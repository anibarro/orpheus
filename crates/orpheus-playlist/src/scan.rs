//! The parser: one line at a time from a window of the file.

use orpheus_meta::text::{CodePage, Encoding, Text};

/// Bytes the caller offers per step (or the rest of the file). A longer
/// line is not a path the card can hold; its entry is marked
/// [`Entry::clipped`] and the rest of the line is skipped.
pub const WINDOW: usize = 1024;

/// What a playlist file is, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// `.m3u` and `.m3u8`: a path a line, `#` lines about them.
    M3u,
    /// `.pls`: `FileN=`, `TitleN=`, `LengthN=`.
    Pls,
    /// `.cue`: tracks inside the files it names.
    Cue,
}

impl Format {
    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        let ext = name.rsplit_once('.')?.1;
        if ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8") {
            Some(Self::M3u)
        } else if ext.eq_ignore_ascii_case("pls") {
            Some(Self::Pls)
        } else if ext.eq_ignore_ascii_case("cue") {
            Some(Self::Cue)
        } else {
            None
        }
    }
}

/// A stretch of the playlist file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub off: u32,
    pub len: u16,
}

impl Span {
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Its bytes in a window that starts at `base` (empty if outside).
    #[must_use]
    pub fn of(self, win: &[u8], base: u32) -> &[u8] {
        let Some(a) = self.off.checked_sub(base) else { return &[] };
        let a = a as usize;
        win.get(a..a + usize::from(self.len)).unwrap_or(&[])
    }
}

/// One entry of a playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Entry {
    /// Where a new scan finds this entry with everything about it (not for
    /// CUE, whose tracks need the lines above them).
    pub from: u32,
    /// The path as written.
    pub path: Span,
    /// The title as written; empty: none.
    pub title: Span,
    /// The line that carries the title (`#EXTINF:`), for a removal.
    pub info: Span,
    /// Length in seconds the list states; 0: none.
    pub seconds: u32,
    /// CUE: where the track starts in the file.
    pub start_ms: u32,
    /// The line is longer than any path of the card.
    pub clipped: bool,
}

impl Entry {
    pub const NONE: Entry = Entry {
        from: 0,
        path: Span { off: 0, len: 0 },
        title: Span { off: 0, len: 0 },
        info: Span { off: 0, len: 0 },
        seconds: 0,
        start_ms: 0,
        clipped: false,
    };
}

/// What a step found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// An entry. Its path is in the window offered (M3U; for PLS and CUE an
    /// earlier line: read it again).
    Entry(Entry),
    /// A line without an entry.
    Line,
    /// The window holds no whole line: offer the file from [`Scan::at`].
    More,
    /// The file is done.
    End,
}

/// The scan's state (`Copy`, small: kept between pieces of work).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scan {
    fmt: Format,
    /// The place in the file of the next line.
    at: u32,
    /// Inside a line longer than the window.
    skipping: bool,
    /// The entry being put together.
    cur: Entry,
    /// M3U: an `#EXTINF` line waits for its path. PLS: `cur` waits for its
    /// title. CUE: inside a TRACK that has no INDEX 01 yet.
    open: bool,
    /// PLS: the entry's number. CUE: unused.
    number: u32,
}

impl Scan {
    /// The start of an M3U.
    pub const START: Scan =
        Scan { fmt: Format::M3u, at: 0, skipping: false, cur: Entry::NONE, open: false, number: 0 };

    #[must_use]
    pub fn new(fmt: Format) -> Self {
        Self::from(fmt, 0)
    }

    /// A scan that starts at an [`Entry::from`].
    #[must_use]
    pub fn from(fmt: Format, at: u32) -> Self {
        Self { fmt, at, skipping: false, cur: Entry::default(), open: false, number: 0 }
    }

    /// The offset the next window starts at.
    #[must_use]
    pub fn at(&self) -> u32 {
        self.at
    }

    #[must_use]
    pub fn format(&self) -> Format {
        self.fmt
    }

    /// The next line. `win` holds the file from [`Scan::at`]; `last`: the
    /// file ends where it ends. A window shorter than [`WINDOW`] that is
    /// not the last one gives [`Step::More`] for a line it cuts.
    pub fn step(&mut self, win: &[u8], last: bool) -> Step {
        if win.is_empty() {
            return if last { self.finish() } else { Step::More };
        }
        let nl = win.iter().position(|&b| b == b'\n' || b == b'\r');
        let (len, used) = match nl {
            Some(n) => (n, n + 1),
            None if last => (win.len(), win.len()),
            None if win.len() < WINDOW => return Step::More,
            None => {
                // Longer than any line that means something.
                let first = !core::mem::replace(&mut self.skipping, true);
                let base = self.at;
                self.at = self.at.saturating_add(win.len() as u32);
                return if first { self.long(win, base) } else { Step::Line };
            }
        };
        let base = self.at;
        self.at = self.at.saturating_add(used as u32);
        if core::mem::take(&mut self.skipping) {
            return Step::Line;
        }
        let mut l = Line { b: &win[..len], off: base };
        if base == 0 && l.b.starts_with(&[0xEF, 0xBB, 0xBF]) {
            l = l.skip(3);
        }
        let l = l.trim();
        if l.b.is_empty() {
            return Step::Line;
        }
        match self.fmt {
            Format::M3u => self.m3u(l),
            Format::Pls => self.pls(l),
            Format::Cue => self.cue(l),
        }
    }

    /// The first window of an overlong line: a path nothing on the card
    /// can have still is a row of the list.
    fn long(&mut self, win: &[u8], base: u32) -> Step {
        if self.fmt != Format::M3u || win[0] == b'#' {
            return Step::Line;
        }
        let from = if core::mem::take(&mut self.open) { self.cur.from } else { base };
        let e = Entry {
            from,
            path: Span { off: base, len: win.len().min(WINDOW) as u16 },
            clipped: true,
            ..self.cur
        };
        self.cur = Entry::default();
        Step::Entry(e)
    }

    fn finish(&mut self) -> Step {
        if self.fmt == Format::Pls && core::mem::take(&mut self.open) {
            return Step::Entry(core::mem::take(&mut self.cur));
        }
        Step::End
    }

    fn m3u(&mut self, l: Line<'_>) -> Step {
        if l.b[0] != b'#' {
            let from = if core::mem::take(&mut self.open) { self.cur.from } else { l.off };
            let e = Entry { from, path: l.span(), ..self.cur };
            self.cur = Entry::default();
            return Step::Entry(e);
        }
        if let Some(r) = l.after(b"#EXTINF:") {
            // `#EXTINF:123 key="v",Artist - Title`; -1: no length.
            let comma = r.b.iter().position(|&b| b == b',').unwrap_or(r.b.len());
            self.cur = Entry {
                from: l.off,
                title: r.skip((comma + 1).min(r.b.len())).trim().span(),
                info: l.span(),
                seconds: decimal(r.b).unwrap_or(0),
                ..Entry::default()
            };
            self.open = true;
        } else if l.after(b"#EXT").is_none() {
            // A comment (a removed entry is one) parts a title from the
            // paths after it.
            self.cur = Entry::default();
            self.open = false;
        }
        Step::Line
    }

    fn pls(&mut self, l: Line<'_>) -> Step {
        let Some(eq) = l.b.iter().position(|&b| b == b'=') else { return Step::Line };
        let (key, val) = (&l.b[..eq], l.skip(eq + 1).trim());
        let digits = key.iter().position(u8::is_ascii_digit).unwrap_or(key.len());
        let Some(n) = decimal(&key[digits..]) else { return Step::Line };
        let word = &key[..digits];
        if word.eq_ignore_ascii_case(b"File") {
            let done = core::mem::replace(
                &mut self.cur,
                Entry { from: l.off, path: val.span(), ..Entry::default() },
            );
            self.number = n;
            if core::mem::replace(&mut self.open, true) {
                return Step::Entry(done);
            }
        } else if self.open && n == self.number {
            if word.eq_ignore_ascii_case(b"Title") {
                self.cur.title = val.span();
            } else if word.eq_ignore_ascii_case(b"Length") {
                self.cur.seconds = decimal(val.b).unwrap_or(0);
            }
        }
        Step::Line
    }

    fn cue(&mut self, l: Line<'_>) -> Step {
        if let Some(r) = l.word(b"FILE") {
            // FILE "name" WAVE; without quotes the type is the last word.
            let name = r.quoted().unwrap_or_else(|| {
                let end = r.b.iter().rposition(|b| b.is_ascii_whitespace()).unwrap_or(r.b.len());
                Line { b: &r.b[..end], off: r.off }.trim()
            });
            self.cur = Entry { from: l.off, path: name.span(), ..Entry::default() };
            self.open = false;
        } else if l.word(b"TRACK").is_some() {
            self.cur.title = Span::default();
            self.cur.start_ms = 0;
            self.open = !self.cur.path.is_empty();
        } else if let Some(r) = l.word(b"TITLE") {
            // Above the first TRACK it is the disc's.
            if self.open {
                self.cur.title = r.quoted().unwrap_or(r).span();
            }
        } else if let Some(r) = l.word(b"INDEX")
            && self.open
            && decimal(r.b) == Some(1)
        {
            let digits = r.b.iter().take_while(|b| b.is_ascii_digit()).count();
            if let Some(ms) = msf(r.skip(digits).trim().b) {
                self.open = false;
                return Step::Entry(Entry { start_ms: ms, ..self.cur });
            }
        }
        Step::Line
    }
}

/// A line (or a part of one) and where it is in the file.
#[derive(Clone, Copy)]
struct Line<'a> {
    b: &'a [u8],
    off: u32,
}

impl<'a> Line<'a> {
    fn skip(self, n: usize) -> Self {
        Self { b: &self.b[n..], off: self.off + n as u32 }
    }

    fn trim(self) -> Self {
        let b = self.b.trim_ascii_start();
        Self { b: b.trim_ascii_end(), off: self.off + (self.b.len() - b.len()) as u32 }
    }

    fn span(self) -> Span {
        Span { off: self.off, len: self.b.len() as u16 }
    }

    /// The rest after `p` (any case).
    fn after(self, p: &[u8]) -> Option<Self> {
        let head = self.b.get(..p.len())?;
        head.eq_ignore_ascii_case(p).then(|| self.skip(p.len()))
    }

    /// The rest after the command word `w`.
    fn word(self, w: &[u8]) -> Option<Self> {
        let r = self.after(w)?;
        (r.b.first()?.is_ascii_whitespace()).then(|| r.trim())
    }

    /// What stands between the first quote and the last.
    fn quoted(self) -> Option<Line<'a>> {
        let r = self.after(b"\"")?;
        let end = r.b.iter().rposition(|&b| b == b'"')?;
        Some(Self { b: &r.b[..end], off: r.off })
    }
}

/// The number `b` starts with (more digits than a `u32` holds: its
/// largest value).
fn decimal(b: &[u8]) -> Option<u32> {
    let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
    (n > 0)
        .then(|| b[..n].iter().fold(0u32, |v, &c| v.saturating_mul(10).saturating_add(u32::from(c - b'0'))))
}

/// `mm:ss:ff` (75 frames a second) in milliseconds.
fn msf(b: &[u8]) -> Option<u32> {
    let mut it = b.split(|&c| c == b':');
    let (m, s, f) = (decimal(it.next()?)?, decimal(it.next()?)?, decimal(it.next()?)?);
    if s > 59 || f > 74 {
        return None;
    }
    Some(m.saturating_mul(60_000).saturating_add(s * 1000 + f * 1000 / 75))
}

/// Text of the list: UTF-8 if it is valid UTF-8, the tag code page if not
/// (a `.m3u` states neither).
#[must_use]
pub fn text(b: &[u8], cp: CodePage) -> Text {
    let enc = if core::str::from_utf8(b).is_ok() { Encoding::Utf8 } else { Encoding::Latin1 };
    enc.decode(b, cp)
}

/// What a row shows: the title, or the file's name without its folders and
/// its extension.
#[must_use]
pub fn label(title: &[u8], path: &[u8], cp: CodePage) -> Text {
    let t = text(title, cp);
    if !t.is_empty() {
        return t;
    }
    let slash = |b: &u8| matches!(b, b'/' | b'\\');
    let end = path.iter().rposition(|b| !slash(b)).map_or(0, |i| i + 1);
    let name = path.get(..end).unwrap_or(path).rsplit(slash).next().unwrap_or(path);
    if end < path.len() {
        // A folder or a site: all of its name.
        return text(name, cp);
    }
    let stem = name.iter().rposition(|&b| b == b'.').filter(|&i| i > 0).unwrap_or(name.len());
    text(&name[..stem], cp)
}

/// Offsets kept to find a row again.
pub const MARKS: usize = 48;

/// Where every `stride`-th entry starts. When the table is full every
/// second mark goes and the stride doubles, so any row is at most `stride`
/// entries of parsing away: 1 up to 48 entries, 32 at 1,500.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marks {
    at: [u32; MARKS],
    used: u8,
    shift: u8,
    count: u32,
}

impl Default for Marks {
    fn default() -> Self {
        Self::new()
    }
}

impl Marks {
    #[must_use]
    pub const fn new() -> Self {
        Self { at: [0; MARKS], used: 0, shift: 0, count: 0 }
    }

    /// Entries seen.
    #[must_use]
    pub fn count(&self) -> u32 {
        self.count
    }

    /// The next entry of the list.
    pub fn push(&mut self, e: &Entry) {
        if self.count & ((1 << self.shift) - 1) == 0 {
            if usize::from(self.used) == MARKS {
                for i in 0..MARKS / 2 {
                    self.at[i] = self.at[2 * i];
                }
                self.used = (MARKS / 2) as u8;
                self.shift += 1;
            }
            // Halving keeps the count a multiple of the new stride (the
            // table's size is even).
            self.at[usize::from(self.used)] = e.from;
            self.used += 1;
        }
        self.count = self.count.saturating_add(1);
    }

    /// A scan that comes to entry `row`, and how many entries it passes
    /// first. A CUE starts at the top: its tracks need their FILE line.
    #[must_use]
    pub fn seek(&self, fmt: Format, row: u32) -> (Scan, u32) {
        if fmt == Format::Cue || self.used == 0 {
            return (Scan::new(fmt), row);
        }
        let i = (row >> self.shift).min(u32::from(self.used) - 1);
        (Scan::from(fmt, self.at[i as usize]), row - (i << self.shift))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::{String, ToString};
    use std::vec::Vec;

    /// 2026-12-25: an entry that ends in a slash (`http://radio.example/`)
    /// was an empty row in the list.
    #[test]
    fn regress_label_of_an_address() {
        let l = |p: &str| label(b"", p.as_bytes(), CodePage::Windows1252).as_str().to_string();
        assert_eq!(l("http://radio.example/"), "radio.example");
        assert_eq!(l("Albums\\Live.1999\\"), "Live.1999");
        assert_eq!(l("a/b/02 Song.mp3"), "02 Song");
        assert_eq!(l("///"), "");
    }

    /// All entries, read through windows of `win` bytes.
    pub fn all(fmt: Format, data: &[u8], win: usize) -> Vec<Entry> {
        let mut s = Scan::new(fmt);
        let mut out = Vec::new();
        for _ in 0..4 * data.len() + 8 {
            let a = (s.at() as usize).min(data.len());
            let b = (a + win).min(data.len());
            match s.step(&data[a..b], b == data.len()) {
                Step::Entry(e) => out.push(e),
                Step::Line => {}
                Step::More => panic!("a window of {win} bytes is enough"),
                Step::End => return out,
            }
        }
        panic!("the scan does not end");
    }

    fn rows(fmt: Format, data: &[u8]) -> Vec<(String, String, u32)> {
        all(fmt, data, WINDOW)
            .iter()
            .map(|e| {
                let (p, t) = (e.path.of(data, 0), e.title.of(data, 0));
                (
                    text(p, CodePage::Windows1252).as_str().to_string(),
                    label(t, p, CodePage::Windows1252).as_str().to_string(),
                    e.seconds,
                )
            })
            .collect()
    }

    fn row(p: &str, t: &str, s: u32) -> (String, String, u32) {
        (p.to_string(), t.to_string(), s)
    }

    #[test]
    fn formats_by_name() {
        assert_eq!(Format::of("a.M3U"), Some(Format::M3u));
        assert_eq!(Format::of("a.b.m3u8"), Some(Format::M3u));
        assert_eq!(Format::of("x.pls"), Some(Format::Pls));
        assert_eq!(Format::of("x.Cue"), Some(Format::Cue));
        assert_eq!(Format::of("m3u"), None);
        assert_eq!(Format::of("x.mp3"), None);
    }

    #[test]
    fn m3u_extended_and_plain() {
        let d = b"\xEF\xBB\xBF#EXTM3U\r\n#EXTINF:215,Ann - One\r\n..\\Music\\one.mp3\r\n\r\n\
            #EXTINF:-1 tvg=\"a\",\r\n#EXTGRP:x\r\nMusic/two.b.flac\r\n  three.ogg  \n# note\n/four.mp3";
        assert_eq!(
            rows(Format::M3u, d),
            [
                row("..\\Music\\one.mp3", "Ann - One", 215),
                row("Music/two.b.flac", "two.b", 0),
                row("three.ogg", "three", 0),
                row("/four.mp3", "four", 0),
            ]
        );
    }

    #[test]
    fn a_comment_takes_the_title_with_it() {
        // A removed entry: its title must not go to the next path.
        let d = b"#EXTINF:9,Gone\n#./gone.mp3\nnext.mp3\n";
        assert_eq!(rows(Format::M3u, d), [row("next.mp3", "next", 0)]);
    }

    #[test]
    fn old_code_page() {
        let d = b"Caf\xE9.mp3\nCaf\xC3\xA9.mp3\n";
        assert_eq!(rows(Format::M3u, d), [row("Café.mp3", "Café", 0), row("Café.mp3", "Café", 0)]);
    }

    #[test]
    fn mac_line_ends() {
        assert_eq!(rows(Format::M3u, b"a.mp3\rb.mp3\r"), [row("a.mp3", "a", 0), row("b.mp3", "b", 0)]);
    }

    #[test]
    fn pls_entries() {
        let d = b"[playlist]\nNumberOfEntries=3\nFile1=a\\b.mp3\nTitle1=Bee\nLength1=61\n\
            file2=c.mp3\nLength2=-1\nFile3=/d.mp3\nTitle9=no\nVersion=2\n";
        assert_eq!(
            rows(Format::Pls, d),
            [row("a\\b.mp3", "Bee", 61), row("c.mp3", "c", 0), row("/d.mp3", "d", 0)]
        );
    }

    #[test]
    fn cue_tracks() {
        let d = b"REM GENRE x\nPERFORMER \"P\"\nTITLE \"Disc\"\nFILE \"Big \"live\" set.flac\" WAVE\n  TRACK 01 AUDIO\n\
            TITLE \"First\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Second\"\n    INDEX 00 03:58:00\n\
            INDEX 01 04:00:37\n  TRACK 03 AUDIO\n INDEX 01 99:61:00\nFILE two.wav WAVE\nTRACK 04 AUDIO\nINDEX 01 100:00:74\n";
        let e = all(Format::Cue, d, WINDOW);
        let got: Vec<_> = e.iter().map(|e| (e.path.of(d, 0), e.title.of(d, 0), e.start_ms)).collect();
        assert_eq!(
            got,
            [
                (&b"Big \"live\" set.flac"[..], &b"First"[..], 0),
                (b"Big \"live\" set.flac", b"Second", 240_493),
                (b"two.wav", b"", 6_000_986),
            ]
        );
    }

    #[test]
    fn overlong_lines() {
        let mut d = Vec::new();
        d.extend_from_slice(b"#EXTINF:5,Long\n");
        d.extend_from_slice(&[b'x'; 3 * WINDOW + 7]);
        d.extend_from_slice(b"\nnext.mp3\n#");
        d.extend_from_slice(&[b'y'; 2 * WINDOW]);
        d.extend_from_slice(b"\nlast.mp3");
        let e = all(Format::M3u, &d, WINDOW);
        assert_eq!(e.len(), 3);
        assert!(e[0].clipped && !e[1].clipped && !e[2].clipped);
        assert_eq!(e[0].title.of(&d, 0), b"Long");
        assert!(e[1].title.is_empty());
        assert_eq!(e[2].path.of(&d, 0), b"last.mp3");
    }

    #[test]
    fn a_short_window_asks_for_more() {
        let mut s = Scan::new(Format::M3u);
        assert_eq!(s.step(b"half a li", false), Step::More);
        assert_eq!(s.at(), 0);
        assert!(matches!(s.step(b"half a line.mp3\n", false), Step::Entry(_)));
    }

    #[test]
    fn marks_find_every_row() {
        for n in [0usize, 1, 47, 48, 49, 96, 97, 1000, 5003] {
            for fmt in [Format::M3u, Format::Pls] {
                let mut d = Vec::new();
                for i in 0..n {
                    let s = match fmt {
                        Format::Pls => std::format!("File{i}=f{i}.mp3\nTitle{i}=T{i}\n"),
                        _ if i % 3 == 0 => std::format!("f{i}.mp3\n"),
                        _ => std::format!("#EXTINF:{i},T{i}\nf{i}.mp3\n"),
                    };
                    d.extend_from_slice(s.as_bytes());
                }
                let want = all(fmt, &d, WINDOW);
                assert_eq!(want.len(), n);
                let mut m = Marks::new();
                want.iter().for_each(|e| m.push(e));
                assert_eq!(m.count() as usize, n);
                for row in (0..n).step_by(1 + n / 200) {
                    let (mut s, skip) = m.seek(fmt, row as u32);
                    assert!(skip as usize <= 2 * n / MARKS + 1, "{skip} of {n}");
                    let mut left = skip;
                    let e = loop {
                        match s.step(&d[s.at() as usize..], true) {
                            Step::Entry(e) if left == 0 => break e,
                            Step::Entry(_) => left -= 1,
                            Step::Line => {}
                            x => panic!("{x:?}"),
                        }
                    };
                    assert_eq!(e, want[row], "row {row} of {n} {fmt:?}");
                }
            }
        }
    }
}
