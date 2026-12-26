//! The walk over the boxes of a file up to the end of `moov`.

use orpheus_audio::mp4::{CONFIG_MAX, Mp4Codec, Mp4Track, Table};
use orpheus_audio::{ByteSource, Gapless, OpenError, SeekSource, Unsupported, View};

/// What the walk needs next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadStep {
    /// Call again with at least this many bytes buffered at the read
    /// position (or at the end).
    NeedData(usize),
    /// Move the read position here and call again.
    Goto(u64),
    /// The audio track.
    Done(Mp4Track),
}

/// Why bytes cannot be looked at (small, unlike a [`HeadStep`]).
enum Wait {
    Need(usize),
    Goto(u64),
    /// The file ends first.
    End,
}

impl Wait {
    /// What the caller has to do; `None` at the end.
    fn step(self) -> Option<HeadStep> {
        match self {
            Self::Need(n) => Some(HeadStep::NeedData(n)),
            Self::Goto(p) => Some(HeadStep::Goto(p)),
            Self::End => None,
        }
    }
}

/// Boxes entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Level {
    #[default]
    File,
    Moov,
    Trak,
    Edts,
    Mdia,
    Minf,
    Stbl,
    /// Inside the audio sample entry (`mp4a`, `alac`), or its `wave`.
    Entry,
    Udta,
    Meta,
    Ilst,
    /// An `ilst` free-form item (`----`).
    Free,
}

/// Deepest nesting followed (`moov/trak/mdia/minf/stbl/stsd entry/wave`).
const DEPTH: usize = 10;
/// `stts` entries summed; a longer table falls back to `mdhd`'s duration.
const STTS_MAX: u32 = 4096;
/// Boxes examined at most (a hostile file of empty boxes ends here).
const BOXES_MAX: u32 = 200_000;
/// Bytes this near are waited for, not gone to: more than a header and the
/// longest payload read, less than any ring.
const NEAR: usize = 512;

/// The walk's state: create it at the start of the file, call
/// [`Head::step`] until it is done.
#[derive(Debug, Clone, Copy)]
pub struct Head {
    /// Offset of the next box header (or table entry).
    pos: u64,
    stack: [(Level, u64); DEPTH],
    depth: usize,
    boxes: u32,
    movie_scale: u32,
    media_end: Option<u64>,
    /// The track being read, and what it has shown.
    cur: Mp4Track,
    sound: bool,
    codec: bool,
    refused: bool,
    /// Ticks of `mdhd`, used when `stts` is not summed.
    duration: u64,
    /// Edit list entries `(media time, length in movie ticks)`: the first
    /// that plays media, and how many there are.
    edit: Option<(u64, u64)>,
    edits: u32,
    /// `stts` entries left to add up.
    stts: u32,
    found: Option<Mp4Track>,
    smpb_item: bool,
    smpb: Option<(Gapless, u64)>,
}

impl Default for Head {
    fn default() -> Self {
        Self {
            pos: 0,
            stack: [(Level::File, u64::MAX); DEPTH],
            depth: 0,
            boxes: 0,
            movie_scale: 0,
            media_end: None,
            cur: Mp4Track::default(),
            sound: false,
            codec: false,
            refused: false,
            duration: 0,
            edit: None,
            edits: 0,
            stts: 0,
            found: None,
            smpb_item: false,
            smpb: None,
        }
    }
}

impl Head {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn level(&self) -> (Level, u64) {
        self.stack.get(self.depth).copied().unwrap_or((Level::File, u64::MAX))
    }

    /// Go on from what `src` holds. Never consumes: the caller moves the
    /// read position ([`HeadStep::Goto`]).
    pub fn step(&mut self, src: &dyn ByteSource) -> Result<HeadStep, OpenError> {
        self.step_some(src, u32::MAX)
    }

    /// [`Head::step`] over at most `max` boxes (one or more), then
    /// [`HeadStep::Goto`] the next one, wherever that is: a walk in pieces,
    /// for a caller with little time at once.
    pub fn step_some(&mut self, src: &dyn ByteSource, max: u32) -> Result<HeadStep, OpenError> {
        let bad = || OpenError::Unsupported(Unsupported::BadHeader);
        let stop = self.boxes.saturating_add(max.max(1));
        loop {
            // Leave the boxes that end here.
            while self.depth > 0 && self.pos >= self.level().1 {
                if self.leave() {
                    return self.finish();
                }
            }
            if self.boxes >= stop {
                return Ok(HeadStep::Goto(self.pos));
            }
            let len = src.len().unwrap_or(u64::MAX);
            let v = match self.look(src, 8) {
                Ok(v) => v,
                Err(w) => return w.step().map_or_else(|| self.finish(), Ok),
            };
            if self.stts > 0 {
                let ticks = u64::from(v.u32_be(0).unwrap_or(0)) * u64::from(v.u32_be(4).unwrap_or(0));
                self.cur.ticks = self.cur.ticks.saturating_add(ticks);
                self.stts -= 1;
                self.pos += 8;
                continue;
            }
            self.boxes += 1;
            if self.boxes > BOXES_MAX {
                return Err(bad());
            }
            let (level, end) = self.level();
            let kind: [u8; 4] = v.array(4).unwrap_or_default();
            let (hdr, size) = match v.u32_be(0).unwrap_or(0) {
                // To the end of the enclosing box.
                0 => (8u64, end.min(len).saturating_sub(self.pos)),
                1 => {
                    let v = match self.look(src, 16) {
                        Ok(v) => v,
                        Err(w) => return w.step().map_or_else(|| self.finish(), Ok),
                    };
                    (16, v.u64_be(8).unwrap_or(0))
                }
                n => (8, u64::from(n)),
            };
            if size < hdr {
                // Zero padding ends `udta` in QuickTime files; anything
                // else is damage: leave the enclosing box.
                if self.depth == 0 {
                    return self.finish();
                }
                self.pos = end;
                continue;
            }
            let next = self.pos.saturating_add(size).min(end);
            let body = self.pos + hdr;
            if let Some(s) = self.enter(src, level, kind, body, next)? {
                return Ok(s);
            }
        }
    }

    /// `n` bytes at `self.pos`; or why not.
    fn look<'s>(&self, src: &'s dyn ByteSource, n: usize) -> Result<View<'s>, Wait> {
        self.look_at(src, self.pos, n)
    }

    fn look_at<'s>(&self, src: &'s dyn ByteSource, at: u64, n: usize) -> Result<View<'s>, Wait> {
        let have = src.available();
        if let Some(off) = at.checked_sub(src.position()).and_then(|o| usize::try_from(o).ok())
            && off <= have
        {
            if let Some(v) = View::of(src).range(off, n) {
                return Ok(v);
            }
            if src.at_end() {
                return Err(Wait::End);
            }
            // Going to a payload would lose the header before it, which the
            // next step looks at first.
            if off + n <= NEAR {
                return Err(Wait::Need(off + n));
            }
        } else if src.len().is_some_and(|l| at >= l) {
            return Err(Wait::End);
        }
        Err(Wait::Goto(at))
    }

    fn push(&mut self, level: Level, body: u64, end: u64) {
        if self.depth + 1 < DEPTH {
            self.depth += 1;
            self.stack[self.depth] = (level, end);
            self.pos = body;
        } else {
            self.pos = end;
        }
    }

    /// One box: enter it, read what it says, or step over it.
    fn enter(
        &mut self,
        src: &dyn ByteSource,
        level: Level,
        kind: [u8; 4],
        body: u64,
        end: u64,
    ) -> Result<Option<HeadStep>, OpenError> {
        // A payload of `n` bytes, or the reason to come back.
        macro_rules! payload {
            ($n:expr) => {
                match self.look_at(src, body, $n) {
                    Ok(v) => v,
                    Err(w) => return w.step().map(Some).ok_or(Unsupported::BadHeader.into()),
                }
            };
        }
        let room = end.saturating_sub(body);
        let fits = |n: u64| room >= n;
        match (level, &kind) {
            (Level::File, b"moov") => {
                self.push(Level::Moov, body, end);
                return Ok(None);
            }
            (Level::File, b"moof") => return Err(Unsupported::Encoding.into()),
            (Level::File, b"mdat") => {
                // The last one before `moov` (there is only one in files
                // for playback).
                self.media_end = Some(end);
            }
            (Level::Moov, b"mvhd") if fits(24) => {
                let v = payload!(24);
                self.movie_scale = if v.byte(0) == 1 { v.u32_be(20) } else { v.u32_be(12) }.unwrap_or(0);
            }
            (Level::Moov, b"trak") => {
                self.cur = Mp4Track::default();
                self.sound = false;
                self.codec = false;
                self.duration = 0;
                self.edit = None;
                self.edits = 0;
                self.push(Level::Trak, body, end);
                return Ok(None);
            }
            // A fragmented file: its samples are not in these tables.
            (Level::Moov, b"mvex") => self.refused = true,
            (Level::Moov, b"udta") => {
                self.push(Level::Udta, body, end);
                return Ok(None);
            }
            (Level::Moov | Level::Udta, b"meta") if fits(8) => {
                // QuickTime's has no version and flags.
                let v = payload!(8);
                let skip = if v.starts_with_at(4, b"hdlr") { 0 } else { 4 };
                self.push(Level::Meta, body + skip, end);
                return Ok(None);
            }
            (Level::Meta, b"ilst") => {
                self.push(Level::Ilst, body, end);
                return Ok(None);
            }
            (Level::Ilst, b"----") => {
                self.smpb_item = false;
                self.push(Level::Free, body, end);
                return Ok(None);
            }
            (Level::Free, b"name") if fits(12) => {
                let v = payload!(12);
                self.smpb_item = room == 12 && v.starts_with_at(4, b"iTunSMPB");
            }
            (Level::Free, b"data") if self.smpb_item && fits(8) => {
                let n = room.min(8 + 160) as usize;
                let v = payload!(n);
                self.smpb = smpb(&v.skip(8));
            }
            (Level::Trak, b"edts") => {
                self.push(Level::Edts, body, end);
                return Ok(None);
            }
            (Level::Edts, b"elst") if fits(8) => {
                // The leading empty edits and the first that plays.
                let n = room.min(8 + 4 * 20) as usize;
                let v = payload!(n);
                self.elst(&v);
            }
            (Level::Trak, b"mdia") => {
                self.push(Level::Mdia, body, end);
                return Ok(None);
            }
            (Level::Mdia, b"mdhd") if fits(20) => {
                let wide = payload!(1).byte(0) == 1;
                if !wide {
                    let v = payload!(20);
                    self.cur.timescale = v.u32_be(12).unwrap_or(0);
                    self.duration = u64::from(v.u32_be(16).unwrap_or(0));
                } else if fits(32) {
                    let v = payload!(32);
                    self.cur.timescale = v.u32_be(20).unwrap_or(0);
                    self.duration = v.u64_be(24).unwrap_or(0);
                }
            }
            (Level::Mdia, b"hdlr") if fits(12) => {
                self.sound = payload!(12).starts_with_at(8, b"soun");
            }
            (Level::Mdia, b"minf") => {
                self.push(Level::Minf, body, end);
                return Ok(None);
            }
            (Level::Minf, b"stbl") => {
                self.push(Level::Stbl, body, end);
                return Ok(None);
            }
            (Level::Stbl, b"stsd") if fits(16) => {
                // The first sample entry.
                let v = payload!(16);
                if v.u32_be(4).unwrap_or(0) > 0 && self.sound {
                    let entry: [u8; 4] = v.array(12).unwrap_or_default();
                    match &entry {
                        b"mp4a" | b"alac" => {
                            self.cur.codec = if &entry == b"alac" { Mp4Codec::Alac } else { Mp4Codec::Aac };
                            // QuickTime versions 1 and 2 have more fields.
                            let ver = if fits(16 + 28) { payload!(16 + 10).u16_be(16 + 8) } else { None };
                            let more = match ver {
                                Some(1) => 16,
                                Some(2) => 36,
                                _ => 0,
                            };
                            self.push(Level::Entry, body + 16 + 28 + more, end);
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
            }
            (Level::Entry, b"wave") => {
                self.push(Level::Entry, body, end);
                return Ok(None);
            }
            (Level::Entry, b"esds") if self.cur.codec == Mp4Codec::Aac && fits(6) => {
                let v = payload!(room.min(200) as usize);
                self.codec |= esds(&v.skip(4), &mut self.cur);
            }
            (Level::Entry, b"alac") if self.cur.codec == Mp4Codec::Alac && fits(28) => {
                let v = payload!(28);
                let mut c = [0u8; 24];
                v.copy_to(4, &mut c);
                self.cur.config[..24].copy_from_slice(&c);
                self.cur.config_len = 24;
                self.cur.bitrate = v.u32_be(4 + 16).unwrap_or(0);
                self.codec = true;
            }
            (Level::Stbl, b"stts") if fits(8) && self.sound => {
                let n = payload!(8).u32_be(4).unwrap_or(0).min(((room - 8) / 8) as u32);
                self.cur.ticks = 0;
                if n > STTS_MAX {
                    self.cur.ticks = self.duration;
                } else if n > 0 {
                    self.stts = n;
                    self.pos = body + 8;
                    return Ok(None);
                }
            }
            (Level::Stbl, b"stsc") if fits(8) => {
                self.cur.stsc = table(&payload!(8), 4, body + 8, room - 8, 12);
            }
            (Level::Stbl, b"stsz") if fits(12) => {
                let v = payload!(12);
                self.cur.fixed_size = v.u32_be(4).unwrap_or(0);
                self.cur.samples = v.u32_be(8).unwrap_or(0);
                if self.cur.fixed_size == 0 {
                    self.cur.stsz = table(&v, 8, body + 12, room - 12, 4);
                    self.cur.samples = self.cur.stsz.count;
                }
            }
            (Level::Stbl, b"stco") if fits(8) => {
                self.cur.stco = table(&payload!(8), 4, body + 8, room - 8, 4);
                self.cur.co64 = false;
            }
            (Level::Stbl, b"co64") if fits(8) => {
                self.cur.stco = table(&payload!(8), 4, body + 8, room - 8, 8);
                self.cur.co64 = true;
            }
            _ => {}
        }
        self.pos = end;
        Ok(None)
    }

    fn elst(&mut self, v: &View<'_>) {
        let wide = v.byte(0) == 1;
        let n = v.u32_be(4).unwrap_or(0);
        let size = if wide { 20 } else { 12 };
        for i in 0..n.min(8) as usize {
            let o = 8 + i * size;
            let (len, at) = if wide {
                (v.u64_be(o), v.u64_be(o + 8).map(|t| t as i64))
            } else {
                (v.u32_be(o).map(u64::from), v.u32_be(o + 4).map(|t| i64::from(t as i32)))
            };
            let (Some(len), Some(at)) = (len, at) else { break };
            // An empty edit (media time -1) delays the start: not played.
            if let Ok(at) = u64::try_from(at) {
                self.edits += 1;
                if self.edit.is_none() {
                    self.edit = Some((at, len));
                }
            }
        }
        self.edits = self.edits.max(n.saturating_sub(8));
    }

    /// Leave the innermost box; true when the walk is complete.
    fn leave(&mut self) -> bool {
        let (level, end) = self.level();
        self.depth = self.depth.saturating_sub(1);
        self.pos = self.pos.max(end);
        self.stts = 0;
        if level == Level::Trak && self.sound && self.found.is_none() {
            let c = &mut self.cur;
            let whole = c.samples > 0 && c.stsc.count > 0 && c.stco.count > 0 && c.timescale > 0;
            if self.codec && whole {
                c.edit = self.edit.map(|(at, len)| {
                    // Several edits: from the first to the end.
                    let one = self.edits == 1 && self.movie_scale > 0;
                    let t = u128::from(len) * u128::from(c.timescale) / u128::from(self.movie_scale.max(1));
                    (at, if one { u64::try_from(t).unwrap_or(0) } else { 0 })
                });
                self.found = Some(*c);
            }
        }
        level == Level::Moov
    }

    fn finish(&mut self) -> Result<HeadStep, OpenError> {
        if self.refused {
            return Err(Unsupported::Encoding.into());
        }
        // A file cut off inside `moov` has no complete track.
        let Some(mut t) = self.found else { return Err(Unsupported::Encoding.into()) };
        t.smpb = self.smpb;
        t.media_end = self.media_end;
        Ok(HeadStep::Done(t))
    }
}

/// The whole walk over a file held completely in `src` (the browser build).
///
/// # Errors
/// As [`Head::step`]; `BadHeader` if `src` has not all of the file.
pub fn read_all(src: &mut dyn SeekSource) -> Result<Mp4Track, OpenError> {
    let mut h = Head::new();
    loop {
        match h.step(src)? {
            HeadStep::Done(t) => return Ok(t),
            HeadStep::Goto(p) => src.seek(p).map_err(|_| Unsupported::BadHeader)?,
            HeadStep::NeedData(_) => return Err(Unsupported::BadHeader.into()),
        }
    }
}

/// The table whose entry count is at `count_at` of its box's payload.
fn table(v: &View<'_>, count_at: usize, pos: u64, room: u64, entry: u64) -> Table {
    let count = v.u32_be(count_at).unwrap_or(0);
    Table { pos, count: u64::from(count).min(room / entry) as u32 }
}

/// An MPEG-4 descriptor's tag and length (ISO 14496-1 §8.3.3), and where
/// its content starts.
fn descriptor(v: &View<'_>, at: usize) -> Option<(u8, usize, usize)> {
    let tag = v.get(at)?;
    let mut len = 0usize;
    for i in 1..=4 {
        let b = v.get(at + i)?;
        len = (len << 7) | usize::from(b & 0x7F);
        if b & 0x80 == 0 {
            return Some((tag, len, at + i + 1));
        }
    }
    None
}

/// `esds`: the elementary stream descriptor of an AAC track. True when it
/// is AAC and its configuration was taken.
fn esds(v: &View<'_>, t: &mut Mp4Track) -> bool {
    let inner = || -> Option<(usize, usize, u32)> {
        let (tag, _, at) = descriptor(v, 0)?;
        if tag != 3 {
            return None;
        }
        // ES_ID, then optional fields by the flags.
        let flags = v.get(at + 2)?;
        let mut p = at + 3;
        if flags & 0x80 != 0 {
            p += 2;
        }
        if flags & 0x40 != 0 {
            p += 1 + usize::from(v.get(p)?);
        }
        if flags & 0x20 != 0 {
            p += 2;
        }
        let (tag, _, at) = descriptor(v, p)?;
        // MPEG-4 audio, or MPEG-2 AAC (Main, LC, SSR).
        if tag != 4 || !matches!(v.get(at)?, 0x40 | 0x66 | 0x67 | 0x68) {
            return None;
        }
        let rate = v.u32_be(at + 9)?;
        let (tag, len, at) = descriptor(v, at + 13)?;
        (tag == 5).then_some((at, len, rate))
    };
    let Some((at, len, rate)) = inner() else { return false };
    let n = len.min(CONFIG_MAX);
    let mut c = [0u8; CONFIG_MAX];
    if n < 2 || !v.copy_to(at, &mut c[..n]) {
        return false;
    }
    t.config = c;
    t.config_len = n as u8;
    t.bitrate = rate;
    true
}

/// `iTunSMPB`: hexadecimal fields `0 delay padding frames …`.
fn smpb(v: &View<'_>) -> Option<(Gapless, u64)> {
    let mut f = [0u64; 4];
    let mut i = 0;
    for field in &mut f {
        while v.byte(i) == b' ' {
            i += 1;
        }
        let start = i;
        while let Some(d) = v.get(i).and_then(|b| char::from(b).to_digit(16)) {
            *field = (*field << 4) | u64::from(d);
            i += 1;
        }
        if i == start || i - start > 16 {
            return None;
        }
    }
    let g = Gapless { delay: u32::try_from(f[1]).ok()?, padding: u32::try_from(f[2]).ok()? };
    Some((g, f[3]))
}
