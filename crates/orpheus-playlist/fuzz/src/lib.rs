//! Fuzz-target body of `orpheus-playlist` (VER-4), shared by the cargo-fuzz
//! target in `fuzz_targets/` (nightly) and the stable replay of the
//! committed corpus (`tests/fuzz_corpus.rs`, every `cargo test`).
//!
//! [`playlist_scan`] — a playlist as found on the card. Byte 0 chooses the
//! format and the code page, the rest is the file. Oracles: no panic; the
//! scan ends, and moves on with every step; an entry's stretches lie inside
//! the file; a scan through short reads finds what a scan of the whole
//! finds; every row is found again through its mark; a path that resolves
//! is absolute, clean (no empty, `.` or `..` part, no NUL) and, written
//! relative to the list's folder, resolves to itself.

#![forbid(unsafe_code)]

use orpheus_meta::text::CodePage;
use orpheus_playlist::{Entry, Format, Marks, Path, Scan, Span, Step, WINDOW, label, relative, resolve};

/// Every entry, through windows of `win` bytes that grow when a line does
/// not fit, as a reader's would.
fn all(mut s: Scan, d: &[u8], win: usize, limit: usize) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut n = win;
    while out.len() < limit {
        let a = s.at() as usize;
        assert!(a <= d.len(), "the scan left the file");
        let b = (a + n).min(d.len());
        match s.step(&d[a..b], b == d.len()) {
            Step::Entry(e) => out.push(e),
            Step::Line => assert!(s.at() as usize > a, "a line without bytes"),
            Step::More => {
                assert!(n < WINDOW, "a full window is always enough");
                n = (n * 2).min(WINDOW);
                continue;
            }
            Step::End => break,
        }
        n = win;
    }
    out
}

pub fn playlist_scan(data: &[u8]) {
    let Some((&sel, d)) = data.split_first() else { return };
    let fmt = [Format::M3u, Format::Pls, Format::Cue][usize::from(sel) % 3];
    let cp = [CodePage::Latin1, CodePage::Windows1252, CodePage::Windows1251][usize::from(sel >> 2) % 3];
    let rows = all(Scan::new(fmt), d, WINDOW, usize::MAX);
    assert!(rows.len() <= d.len());
    // Lines longer than a window are cut where the window happens to end.
    if !rows.iter().any(|e| e.clipped) {
        assert_eq!(rows, all(Scan::new(fmt), d, 7, usize::MAX), "short reads");
    }
    let mut marks = Marks::new();
    for e in &rows {
        for s in [e.path, e.title, e.info] {
            let end = s.off as usize + usize::from(s.len);
            assert!(end <= d.len(), "a stretch outside the file");
        }
        assert!(e.from as usize <= d.len());
        marks.push(e);
    }
    assert_eq!(marks.count() as usize, rows.len());
    let step = 1 + rows.len() / 16;
    for (i, e) in rows.iter().enumerate().step_by(step) {
        let (s, skip) = marks.seek(fmt, i as u32);
        let again = all(s, d, WINDOW, skip as usize + 1);
        assert_eq!(again.last(), Some(e), "row {i} through its mark");
        let (path, title) = (e.path.of(d, 0), e.title.of(d, 0));
        assert!(label(title, path, cp).as_str().len() <= 127);
        for folder in ["", "/Lists", "/a/b c/d"] {
            let mut p = Path::new();
            if resolve(folder, path, cp, &mut p).is_err() {
                continue;
            }
            let s = p.as_str();
            assert!(s.starts_with('/') && s.len() > 1, "{s:?}");
            assert!(s[1..].split('/').all(|c| !matches!(c, "" | "." | "..")), "{s:?}");
            assert!(!s.contains(['\0', '\\']));
            let (mut r, mut back) = (Path::new(), Path::new());
            // What a list line or an address would read differently (spaces
            // at the end, a colon in a name) no card file name has.
            let odd = s.contains(':') || s.split('/').any(|c| c.trim() != c) || s.contains(['\n', '\r']);
            if !odd && relative(folder, s, &mut r) {
                assert_eq!(resolve(folder, r.as_str().as_bytes(), cp, &mut back), Ok(()));
                assert_eq!(back.as_str(), s, "written as {:?}", r.as_str());
            }
        }
    }
    let _ = Span::default().of(d, 1);
}
