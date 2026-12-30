//! A page of lyrics (05 §7.1, Now Playing › Lyrics): some rows around the
//! place that is heard, in at most [`PAGE`] bytes.
//!
//! The card side (`orpheus_library::lyrics`) fills a page with [`Builder`]
//! and hands it over as bytes with a [`Head`]; the screen's side reads it
//! with [`View`], which also says when it needs the next page. No index of
//! the lines is kept anywhere: a page is found again from the position.

use crate::browse::FileRef;

/// Bytes of a page's rows.
pub const PAGE: usize = 1408;
/// Rows a page keeps up to the one that is heard: it and the four the screen
/// shows above it.
pub const BEFORE: u32 = 5;
/// The next page is wanted when fewer rows than this follow the one heard.
const AHEAD: u32 = 5;
/// A row's time and length.
const ROW: usize = 5;
/// Bytes kept of a row's text (cut at a character).
pub const TEXT: usize = 127;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    /// The track has no lyrics.
    #[default]
    None,
    /// Every row has its time.
    Timed,
    /// Text without times.
    Plain,
}

/// What a page is of, beside its rows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Head {
    pub file: FileRef,
    pub kind: Kind,
    /// Plain text: the number of the page's first row, and of all rows.
    pub first: u16,
    pub total: u16,
    /// There are rows before and after the page's.
    pub before: bool,
    pub after: bool,
    /// Bytes of its rows.
    pub len: u16,
}

/// [`Head::words`]: marks a page among the text viewer's windows, whose
/// last word is a length.
const MARK: u32 = 1 << 31;

impl Head {
    /// As the words of the firmware's parcel to the UI task.
    #[must_use]
    pub fn words(&self) -> [u32; 4] {
        let kind = match self.kind {
            Kind::None => 0,
            Kind::Timed => 1,
            Kind::Plain => 2,
        };
        let flags = u32::from(self.before) << 26 | u32::from(self.after) << 27 | kind << 28;
        [
            self.file.dir,
            self.file.index,
            u32::from(self.first) << 16 | u32::from(self.total),
            MARK | flags | u32::from(self.len),
        ]
    }

    /// `None`: the words of something else.
    #[must_use]
    pub fn from_words(w: [u32; 4]) -> Option<Head> {
        if w[3] & MARK == 0 {
            return None;
        }
        Some(Head {
            file: FileRef { dir: w[0], index: w[1] },
            kind: match w[3] >> 28 & 3 {
                1 => Kind::Timed,
                2 => Kind::Plain,
                _ => Kind::None,
            },
            first: (w[2] >> 16) as u16,
            total: (w[2] & 0xFFFF) as u16,
            before: w[3] >> 26 & 1 != 0,
            after: w[3] >> 27 & 1 != 0,
            len: (w[3] & 0xFFFF) as u16,
        })
    }
}

fn time_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).and_then(|t| t.try_into().ok()).map_or(0, u32::from_le_bytes)
}

fn size_at(b: &[u8], at: usize) -> usize {
    ROW + b.get(at + 4).map_or(0, |n| usize::from(*n))
}

/// The row of plain text at a position: the text moves evenly with the
/// track.
#[must_use]
pub fn plain_row(total: u32, ms: u32, duration_ms: u32) -> u32 {
    if duration_ms == 0 {
        return 0;
    }
    let row = u64::from(total) * u64::from(ms) / u64::from(duration_ms);
    u32::try_from(row).unwrap_or(0).min(total.saturating_sub(1))
}

/// Fills a page. Timed rows may come in any order ([`Builder::timed`]): the
/// page ends up with those around the position, in time order.
pub struct Builder<'a> {
    buf: &'a mut [u8],
    len: usize,
    rows: u32,
    ms: u32,
    /// Rows at or before `ms`.
    past: u32,
    /// The latest time dropped at the front, the earliest at the back: no
    /// row beyond them comes in again (the page has no holes).
    front: Option<u32>,
    back: Option<u32>,
}

impl<'a> Builder<'a> {
    /// A page around `ms` in `buf` (its first [`PAGE`] bytes).
    pub fn new(buf: &'a mut [u8], ms: u32) -> Self {
        let n = buf.len().min(PAGE);
        Builder { buf: &mut buf[..n], len: 0, rows: 0, ms, past: 0, front: None, back: None }
    }

    /// Rows were dropped at the end: a file in time order has nothing more
    /// for this page.
    #[must_use]
    pub fn full(&self) -> bool {
        self.back.is_some()
    }

    /// Rows after the position are in it.
    #[must_use]
    pub fn reached(&self) -> bool {
        self.rows > self.past
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    fn last(&self) -> usize {
        let mut at = 0;
        while at + size_at(self.buf, at) < self.len {
            at += size_at(self.buf, at);
        }
        at
    }

    fn drop_first(&mut self) {
        let n = size_at(self.buf, 0);
        self.front = Some(time_at(self.buf, 0));
        self.buf.copy_within(n..self.len, 0);
        self.len -= n;
        self.rows -= 1;
        self.past = self.past.saturating_sub(1);
    }

    fn drop_last(&mut self) {
        let at = self.last();
        let t = time_at(self.buf, at);
        self.back = Some(t);
        self.len = at;
        self.rows -= 1;
        if t <= self.ms {
            self.past -= 1;
        }
    }

    /// A row with its time.
    pub fn timed(&mut self, ms: u32, text: &str) {
        let text = cut(text);
        let need = ROW + text.len();
        if need > self.buf.len() || self.front.is_some_and(|t| ms <= t) || self.back.is_some_and(|t| ms >= t)
        {
            return;
        }
        let now = u32::from(ms <= self.ms);
        while self.len + need > self.buf.len() {
            if self.past + now > BEFORE {
                if self.rows == 0 || ms < time_at(self.buf, 0) {
                    self.front = Some(ms);
                    return;
                }
                self.drop_first();
            } else {
                if self.rows == 0 || ms >= time_at(self.buf, self.last()) {
                    self.back = Some(ms);
                    return;
                }
                self.drop_last();
            }
        }
        let mut at = 0;
        while at < self.len && time_at(self.buf, at) <= ms {
            at += size_at(self.buf, at);
        }
        self.buf.copy_within(at..self.len, at + need);
        self.write(at, ms, text);
        self.past += now;
    }

    /// The next row of plain text; false once the page is full.
    pub fn plain(&mut self, text: &str) -> bool {
        let text = cut(text);
        if self.back.is_some() || self.len + ROW + text.len() > self.buf.len() {
            self.back = Some(0);
            return false;
        }
        self.write(self.len, 0, text);
        true
    }

    fn write(&mut self, at: usize, ms: u32, text: &str) {
        self.buf[at..at + 4].copy_from_slice(&ms.to_le_bytes());
        self.buf[at + 4] = text.len() as u8;
        self.buf[at + ROW..at + ROW + text.len()].copy_from_slice(text.as_bytes());
        self.len += ROW + text.len();
        self.rows += 1;
    }

    /// The page of timed rows, for `file`.
    #[must_use]
    pub fn head(&self, file: FileRef) -> Head {
        Head {
            file,
            kind: if self.rows == 0 { Kind::None } else { Kind::Timed },
            first: 0,
            total: 0,
            before: self.front.is_some(),
            after: self.back.is_some(),
            len: self.len as u16,
        }
    }

    /// The page of plain rows from row `first` of `total`.
    #[must_use]
    pub fn head_plain(&self, file: FileRef, first: u32, total: u32) -> Head {
        let n = |v: u32| u16::try_from(v).unwrap_or(u16::MAX);
        Head {
            kind: if self.rows == 0 { Kind::None } else { Kind::Plain },
            first: n(first),
            total: n(total),
            before: first > 0,
            after: first + self.rows < total,
            ..self.head(file)
        }
    }
}

fn cut(s: &str) -> &str {
    let mut n = s.len().min(TEXT);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// A page as the screen reads it.
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub head: Head,
    rows: &'a [u8],
}

impl<'a> View<'a> {
    /// `buf` holds the rows (`head.len` bytes of it).
    #[must_use]
    pub fn new(head: Head, buf: &'a [u8]) -> Self {
        View { head, rows: buf.get(..usize::from(head.len)).unwrap_or(&[]) }
    }

    /// The page's rows: time (0 in plain text) and text.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &'a str)> + use<'a> {
        let (b, mut at) = (self.rows, 0);
        core::iter::from_fn(move || {
            let n = size_at(b, at);
            let text = b.get(at + ROW..at + n)?;
            let t = time_at(b, at);
            at += n;
            Some((t, core::str::from_utf8(text).unwrap_or("")))
        })
    }

    #[must_use]
    pub fn count(&self) -> u32 {
        self.iter().count() as u32
    }

    /// The row heard at `ms` (0 before the first).
    #[must_use]
    pub fn current(&self, ms: u32, duration_ms: u32) -> u32 {
        match self.head.kind {
            Kind::None => 0,
            Kind::Timed => (self.iter().take_while(|r| r.0 <= ms).count() as u32).saturating_sub(1),
            Kind::Plain => plain_row(u32::from(self.head.total), ms, duration_ms)
                .saturating_sub(u32::from(self.head.first))
                .min(self.count().saturating_sub(1)),
        }
    }

    /// The page holds what the screen shows at `ms`.
    #[must_use]
    pub fn covers(&self, ms: u32, duration_ms: u32) -> bool {
        let h = &self.head;
        let cur = self.current(ms, duration_ms);
        let early = match h.kind {
            Kind::None => return true,
            Kind::Timed => self.iter().next().is_none_or(|r| ms < r.0),
            Kind::Plain => plain_row(u32::from(h.total), ms, duration_ms) < u32::from(h.first),
        };
        !(h.before && early) && !(h.after && cur + AHEAD >= self.count())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::format;
    use std::string::{String, ToString};
    use std::vec::Vec;

    const F: FileRef = FileRef { dir: 7, index: 9 };

    fn rows(v: &View<'_>) -> Vec<(u32, String)> {
        v.iter().map(|(t, s)| (t, s.to_string())).collect()
    }

    /// 400 lines, 2 s apart, shuffled by `step`.
    fn song(step: usize) -> Vec<(u32, String)> {
        (0..400)
            .map(|i| (i * step) % 400)
            .map(|i| (i as u32 * 2000, format!("line {i} of the song")))
            .collect()
    }

    #[test]
    fn head_words() {
        let h = Head {
            file: F,
            kind: Kind::Plain,
            first: 300,
            total: 900,
            before: true,
            after: false,
            len: 1408,
        };
        assert_eq!(Head::from_words(h.words()), Some(h));
        assert_eq!(Head::from_words([7, 9, 512, 1536]), None, "a text window");
    }

    /// Wherever the song is and in whatever order its lines come, the page
    /// is the same run of lines around the position.
    #[test]
    fn a_page_is_the_lines_around_the_position() {
        for ms in [0, 1, 9_999, 10_000, 300_500, 780_000, 798_000, 5_000_000] {
            let mut want = None;
            for step in [1, 399, 7, 133] {
                let mut buf = [0u8; PAGE];
                let mut b = Builder::new(&mut buf, ms);
                for (t, s) in song(step) {
                    b.timed(t, &s);
                }
                let h = b.head(F);
                let v = View::new(h, &buf);
                let got = rows(&v);
                assert!(got.windows(2).all(|w| w[1].0 == w[0].0 + 2000), "{ms} {step}: no holes");
                let cur = v.current(ms, 800_000);
                assert_eq!(got[cur as usize].0, (ms / 2000 * 2000).min(798_000));
                assert!(v.covers(ms, 800_000), "{ms} {step}");
                assert_eq!(h.before, got[0].0 > 0);
                assert_eq!(h.after, got.last().unwrap().0 < 798_000);
                assert!(cur >= (BEFORE - 1).min(ms / 2000), "{ms} {step}: {cur} rows above");
                // The page is as full as it gets, but how the rows are shared
                // out before the position may differ with the order.
                let after: Vec<_> = got[cur as usize..].iter().take(10).cloned().collect();
                assert_eq!(want.get_or_insert(after.clone()), &after, "{ms} {step}");
            }
        }
    }

    /// Following the song asks for a page now and then, not for every line.
    #[test]
    fn pages_follow_the_song() {
        let (mut buf, mut h, mut pages) = ([0u8; PAGE], None::<Head>, 0);
        for ms in (0..800_000).step_by(500) {
            if h.is_none_or(|h| !View::new(h, &buf).covers(ms, 800_000)) {
                let mut b = Builder::new(&mut buf, ms);
                for (t, s) in song(1) {
                    b.timed(t, &s);
                }
                h = Some(b.head(F));
                pages += 1;
            }
            let v = View::new(h.unwrap(), &buf);
            let cur = v.iter().nth(v.current(ms, 800_000) as usize).unwrap();
            assert_eq!(cur.0, ms / 2000 * 2000);
        }
        assert!((8..=14).contains(&pages), "{pages} pages");
    }

    #[test]
    fn plain_text_moves_with_the_track() {
        let page = |first: u32, buf: &mut [u8]| {
            let mut b = Builder::new(buf, 0);
            for i in first..100 {
                if !b.plain(&format!("a line of text, number {i}")) {
                    break;
                }
            }
            b.head_plain(F, first, 100)
        };
        let mut buf = [0u8; PAGE];
        let h = page(0, &mut buf);
        let v = View::new(h, &buf);
        assert!(h.after && !h.before && v.covers(0, 100_000) && !v.covers(60_000, 100_000));
        let h = page(55, &mut buf);
        let v = View::new(h, &buf);
        assert_eq!(v.current(60_000, 100_000), 5);
        assert!(v.covers(60_000, 100_000) && !v.covers(10_000, 100_000));
        // No duration: the first rows.
        assert_eq!(plain_row(100, 5000, 0), 0);
        assert_eq!(plain_row(100, 200_000, 100_000), 99);
    }
}
