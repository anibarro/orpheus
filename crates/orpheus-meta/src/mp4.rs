//! Tags of an MP4 file: the `ilst` items under `moov/udta/meta` (WP AU-10),
//! and its playing time from `mvhd`.
//!
//! Boxes are walked from header to header; nothing but the items' first
//! [`SCRATCH`] bytes is read, and only containers on the way to `ilst` are
//! entered, so a file costs a handful of small reads wherever `moov` is.

use orpheus_audio::{SeekSource, View};

use crate::io::{goto, peek};
use crate::text::{self, Encoding, Text};
use crate::{
    BUF, Located, Lyrics, LyricsKind, MetaError, Mime, Picture, Progress, SCRATCH, Tags, apply_key, tryp,
};

/// Bytes of an item looked at: `mean`, `name` and `data` headers of a
/// free-form item included.
const ITEM: usize = SCRATCH;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Mp4 {
    /// Where the containers entered end, the outermost first: `moov`,
    /// `udta`, `meta`, `ilst`.
    ends: [u64; 4],
    depth: u8,
    first: bool,
    /// Not an MP4 file.
    other: bool,
    /// Playing time, once `mvhd` was seen.
    pub(crate) ms: Option<u32>,
}

/// Payload length in `len` bytes as a location.
fn located(offset: u64, len: u64) -> Located {
    Located { offset, skip: 0, len: len.min(u64::from(u32::MAX)) as u32, unsync: false }
}

/// Milliseconds from an `mvhd` payload.
fn movie_ms(v: &View<'_>) -> Option<u32> {
    let (scale, ticks) = if v.byte(0) == 1 {
        (v.u32_be(20)?, v.u64_be(24)?)
    } else {
        (v.u32_be(12)?, u64::from(v.u32_be(16)?))
    };
    // All ones: not known.
    if scale == 0 || ticks == 0 || ticks == u64::from(u32::MAX) || ticks == u64::MAX {
        return None;
    }
    u32::try_from(u128::from(ticks) * 1000 / u128::from(scale)).ok()
}

impl Mp4 {
    pub(crate) fn new() -> Self {
        Self { ends: [u64::MAX; 4], depth: 0, first: true, other: false, ms: None }
    }

    pub(crate) fn step(
        &mut self,
        src: &mut dyn SeekSource,
        tags: &mut Tags,
        scratch: &mut [u8; BUF],
    ) -> Result<Progress, MetaError> {
        loop {
            // Leave the containers that end here.
            let pos = src.position();
            while self.depth > 0 && pos + 8 > self.end() {
                let end = self.end();
                self.depth -= 1;
                // Nothing after `moov` matters.
                if self.depth == 0 || goto(src, end).is_err() {
                    return Ok(Progress::Done);
                }
            }
            let pos = src.position();
            let v = tryp!(peek(src, 8));
            let mut size = u64::from(v.u32_be(0).unwrap_or(0));
            let kind: [u8; 4] = v.array(4).unwrap_or_default();
            if core::mem::take(&mut self.first) && &kind != b"ftyp" {
                self.other = true;
                return Ok(Progress::Done);
            }
            let mut head = 8;
            if size == 1 {
                let v = tryp!(peek(src, 16));
                size = v.u64_be(8).unwrap_or(0);
                head = 16;
            }
            // 0: to the end of the file; only the media may do that.
            let Some(end) = pos.checked_add(size).filter(|&e| size >= head && e <= self.end()) else {
                return Ok(Progress::Done);
            };
            let body = size - head;
            match (self.depth, &kind) {
                (0, b"moov") | (1, b"udta") | (3, b"ilst") => self.enter(src, head as usize, end),
                (2, b"meta") => {
                    // Version and flags, which QuickTime leaves out.
                    let v = tryp!(peek(src, head as usize + 8));
                    let plain = v.starts_with_at(head as usize + 4, b"hdlr");
                    self.enter(src, head as usize + if plain { 0 } else { 4 }, end);
                }
                (1, b"mvhd") => {
                    let v = tryp!(peek(src, (head + body.min(32)) as usize));
                    self.ms = movie_ms(&v.skip(head as usize));
                    if goto(src, end).is_err() {
                        return Ok(Progress::Done);
                    }
                }
                (4, _) => {
                    let n = (head + body.min(ITEM as u64)) as usize;
                    let v = tryp!(peek(src, n));
                    let b = scratch.get_mut(..n - head as usize).unwrap_or_default();
                    v.copy_to(head as usize, b);
                    item(&kind, b, pos + head, body, tags);
                    if goto(src, end).is_err() {
                        return Ok(Progress::Done);
                    }
                }
                _ => {
                    if goto(src, end).is_err() {
                        return Ok(Progress::Done);
                    }
                }
            }
        }
    }

    pub(crate) fn other(&self) -> bool {
        self.other
    }

    fn end(&self) -> u64 {
        match self.depth {
            0 => u64::MAX,
            d => self.ends.get(usize::from(d) - 1).copied().unwrap_or(0),
        }
    }

    fn enter(&mut self, src: &mut dyn SeekSource, head: usize, end: u64) {
        src.consume(head);
        if let Some(e) = self.ends.get_mut(usize::from(self.depth)) {
            *e = end;
            self.depth += 1;
        }
    }
}

/// A box at the front of `b`: its type, its payload as far as it is in
/// `b`, and the payload's whole length.
fn sub(b: &[u8]) -> Option<([u8; 4], &[u8], u64)> {
    let size = u32::from_be_bytes(*b.first_chunk::<4>()?);
    let kind = *b.get(4..)?.first_chunk::<4>()?;
    let body = b.get(8..)?;
    let len = size.checked_sub(8)?;
    Some((kind, body.get(..len as usize).unwrap_or(body), u64::from(len)))
}

/// One `ilst` item: `b` is the start of its payload of `len` bytes, which
/// is at `at` in the file.
fn item(kind: &[u8; 4], b: &[u8], at: u64, len: u64, tags: &mut Tags) {
    if kind == b"----" {
        free_form(b, tags);
        return;
    }
    let Some((k, d, n)) = sub(b) else { return };
    // Type of data, locale, the value.
    let (Some(&code), Some(value)) = (d.first_chunk::<4>(), d.get(8..)) else { return };
    if &k != b"data" || n > len {
        return;
    }
    let code = u32::from_be_bytes(code) & 0xFF_FFFF;
    let offset = at + 16;
    let len = n - 8;
    let number =
        |i: usize| value.get(i..).and_then(|v| v.first_chunk::<2>()).map_or(0, |&b| u16::from_be_bytes(b));
    let key: &[u8] = match kind {
        b"\xA9nam" => b"TITLE",
        b"\xA9ART" => b"ARTIST",
        b"\xA9alb" => b"ALBUM",
        b"aART" => b"ALBUMARTIST",
        b"\xA9gen" => b"GENRE",
        b"\xA9day" => b"DATE",
        b"trkn" => {
            (tags.track, tags.tracks) = (number(2), number(4));
            return;
        }
        b"disk" => {
            (tags.disc, tags.discs) = (number(2), number(4));
            return;
        }
        // An ID3v1 genre, counted from 1.
        b"gnre" => {
            if tags.genre.is_empty()
                && let Some(g) = usize::from(number(0)).checked_sub(1).and_then(|g| text::ID3V1_GENRES.get(g))
            {
                tags.genre = Text::from_chars(g.chars());
            }
            return;
        }
        b"covr" => {
            let mime = match code {
                13 => Mime::Jpeg,
                14 => Mime::Png,
                // Often left 0 or wrong: ask the picture.
                _ if value.starts_with(&[0xFF, 0xD8]) => Mime::Jpeg,
                _ if value.starts_with(b"\x89PNG") => Mime::Png,
                _ => Mime::Other,
            };
            if tags.picture.is_none() && len > 0 {
                tags.picture = Some(Picture { at: located(offset, len), mime, kind: 3 });
            }
            return;
        }
        b"\xA9lyr" => {
            if tags.lyrics.is_none() && len > 0 {
                tags.lyrics = Some(Lyrics { at: located(offset, len), kind: LyricsKind::Utf8 });
            }
            return;
        }
        _ => return,
    };
    apply_key(tags, key, decode(code, value).as_str(), false);
}

/// Text of data type `code`: 2 is UTF-16, everything else is UTF-8.
fn decode(code: u32, value: &[u8]) -> Text {
    let e = if code == 2 { Encoding::Utf16Be } else { Encoding::Utf8 };
    e.decode(value, Default::default())
}

/// `----`: `mean` (a domain), `name` (the key), `data`.
fn free_form(mut b: &[u8], tags: &mut Tags) {
    let mut key: &[u8] = &[];
    while let Some((kind, d, len)) = sub(b) {
        match &kind {
            b"name" => key = d.get(4..).unwrap_or_default(),
            b"data" => {
                if let Some(value) = d.get(8..) {
                    apply_key(tags, key, decode(1, value).as_str(), false);
                }
                return;
            }
            _ => {}
        }
        b = b.get(8 + len as usize..).unwrap_or_default();
    }
}
