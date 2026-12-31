//! The length of an Ogg file: the granule position of its last page, less
//! where the stream starts. Neither Vorbis, Opus nor Speex says it at the
//! start of the file.
//!
//! [`Length`] looks at the file's first bytes, then at a window at its end
//! (one read; a last page longer than that, up to 64 KiB, takes more, going
//! back). No length rather than a wrong one: the file must end with a whole
//! page (its checksum is checked when it lies in the window) of the stream
//! it starts with, on which a packet ends. A chained file has another
//! stream at its end. A recording cut out of a broadcast starts at a late
//! position, by which seeking would go wrong as well.

use orpheus_audio::View;

use crate::{FLAG_BOS, HEADER_MIN, MAX_PAGE, PageHeader, Parse, page_crc};

/// The window that finds nearly every last page in one read.
pub const WINDOW: usize = 8 * 1024;
/// The least window.
const LEAST: usize = 1024;
/// How far the windows overlap: a page header cut by the end of one lies
/// whole in the next (in sectors).
const OVERLAP: usize = 512;
/// The least data a second of sound takes (bytes): silence takes more.
const FLOOR: u64 = 8;
/// The same when the first audio page was not seen (behind a cover): 6 kbit/s.
const FLOOR_UNSEEN: u64 = 750;

/// The search. [`Length::at`] says what to read next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Length {
    serial: u32,
    rate: u32,
    /// The granule position of the first sample played.
    start: i64,
    floor: u64,
    at: u64,
    window: usize,
    left: u8,
}

/// Answer of [`Length::window`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// Read at [`Length::at`] again.
    More,
    /// The samples played (per channel, at [`Length::rate`]); `None`: the
    /// file does not say.
    Frames(Option<u64>),
}

impl Length {
    /// `head`: the start of the stream in a file of `len` bytes, which is
    /// read `window` bytes at a time from here on. `None`: nothing to look
    /// for.
    #[must_use]
    pub fn new(head: View<'_>, len: u64, window: usize) -> Option<Self> {
        let Parse::Page(h) = PageHeader::parse(&head) else { return None };
        if !h.bos() || window < LEAST {
            return None;
        }
        let p = head.skip(h.header_len);
        // The rate; the header packets; the most samples of a packet; the
        // position of the first sample; whether positions count from the
        // first packet's end (Speex: less the encoder's look-ahead).
        let (rate, headers, most, start, counted) = if p.starts_with_at(0, b"\x01vorbis") {
            (p.u32_le(12)?, 3, (1u64 << (p.byte(28) >> 4)) / 2, 0, false)
        } else if p.starts_with_at(0, b"OpusHead") {
            (48_000, 2, 5760, i64::from(u16::from_le_bytes([p.byte(10), p.byte(11)])), false)
        } else if p.starts_with_at(0, b"Speex   ") {
            let (mode, packed, extra) = (p.u32_le(40)?, p.u32_le(64)?.max(1), p.u32_le(68)?);
            if mode > 2 || packed > 64 || extra > 255 {
                return None;
            }
            (p.u32_le(36)?, 2 + extra, u64::from(packed) * (160 << mode), 0, true)
        } else {
            return None;
        };
        let back = |n: usize| len.saturating_sub(n as u64).next_multiple_of(512).min(len);
        let mut s = Self {
            serial: h.serial,
            rate,
            start,
            floor: FLOOR_UNSEEN,
            at: if len <= window as u64 { 0 } else { back(window) },
            window,
            left: (MAX_PAGE / (window - OVERLAP) + 2).min(usize::from(u8::MAX)) as u8,
        };
        // The first page with sound.
        let (mut at, mut packets) = (0, 0u32);
        while let Parse::Page(h) = PageHeader::parse(&head.skip(at)) {
            let lacing = head.skip(at + HEADER_MIN);
            let ends = (0..usize::from(h.segments)).filter(|&i| lacing.byte(i) < 255).count() as u32;
            let sound = (packets + ends).saturating_sub(packets.max(headers));
            if h.serial == s.serial && sound > 0 {
                let (g, samples) = (i64::try_from(h.granule_pos()?).ok()?, u64::from(sound) * most);
                if counted {
                    s.start = g - samples as i64;
                } else if g as u64 > samples {
                    return None;
                }
                s.floor = FLOOR;
                break;
            }
            if h.serial == s.serial {
                packets += ends;
            }
            at += h.total();
        }
        Some(s)
    }

    /// Samples a second.
    #[must_use]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Where to read the next window (as long as said to [`Length::new`],
    /// or up to the end of the file).
    #[must_use]
    pub fn at(&self) -> u64 {
        self.at
    }

    /// `buf` was read at [`Length::at`] of the file of `len` bytes.
    #[must_use]
    pub fn window(&mut self, buf: &[u8], len: u64) -> Found {
        for i in (0..(buf.len() + 1).saturating_sub(HEADER_MIN)).rev() {
            if buf.get(i..i + 4) != Some(b"OggS") {
                continue;
            }
            let v = View::new(buf.get(i..).unwrap_or_default(), &[]);
            let Parse::Page(h) = PageHeader::parse(&v) else { continue };
            if (self.at + i as u64).checked_add(h.total() as u64) == Some(len)
                && (v.len() < h.total() || page_crc(&v, h.total()) == h.crc)
            {
                return Found::Frames(self.frames(&h, len));
            }
        }
        self.left = self.left.saturating_sub(1);
        if self.left == 0 || self.at == 0 || buf.is_empty() {
            return Found::Frames(None);
        }
        self.at = self.at.saturating_sub((self.window - OVERLAP) as u64 / 512 * 512);
        Found::More
    }

    /// From the last page's header.
    fn frames(&self, last: &PageHeader, len: u64) -> Option<u64> {
        if last.serial != self.serial || last.flags & FLAG_BOS != 0 {
            return None;
        }
        let end = i64::try_from(last.granule_pos()?).ok()?;
        let n = u64::try_from(end.checked_sub(self.start)?).ok()?;
        let most = len.saturating_mul(u64::from(self.rate)) / self.floor;
        (n > 0 && n <= most).then_some(n)
    }
}
