//! The next file taken apart while the current one plays (04 §2.2): its
//! format, the decoder's plan and, for an MP4, the walk over its boxes to
//! the audio track. The file is read beside the stream ring, a window at a
//! time; at the hand-over only the decoder opens. An Ogg file says its
//! length at its end only: one more window there ([`orpheus_ogg::length`]).

#[cfg(feature = "ogg")]
use orpheus_audio::View;
use orpheus_audio::mp4::{Mp4Start, Mp4Track};
use orpheus_audio::{ByteSource, ContainerInfo, Format, Plan, Probe, WindowSource, probe};
#[cfg(feature = "ogg")]
use orpheus_ogg::length::{Found, Length, WINDOW};

/// Windows read for the format (leading tags are skipped by offset), then
/// for the boxes of an MP4.
const READS: u8 = 4;
const BOX_READS: u8 = 60;
/// Windows start at a multiple of this (bytes).
const SECTOR: u64 = 512;
/// Boxes walked in one window: about 30 to 50 in a song, and one piece of
/// them all took 43 ms on the player (2026-12-26), more than the DAC has
/// ahead: sound was lost, and the pieces after it had to wait for so long
/// that the join came first. A window read again costs 1 to 3 ms.
#[cfg(feature = "mp4")]
const BOXES: u32 = 8;

/// What the hand-over needs of a file taken apart ahead.
#[derive(Debug, Clone, Copy)]
pub struct Prepared {
    /// The format found.
    pub format: Format,
    /// The decoder's plan.
    pub plan: Plan,
    /// Where the codec data (or the container) starts, after leading tags.
    pub start: u64,
}

/// `Boxes` is most of its size (about 600 bytes): one value lives beside
/// the ring, and it is built and used in place.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
enum State {
    /// No file, or given up: the hand-over does it the ordinary way.
    Idle,
    /// Which format?
    Probe,
    /// The walk, and where the container starts.
    #[cfg(feature = "mp4")]
    Boxes(orpheus_mp4::Head, u64),
    /// The track is known, not the decoder's plan.
    #[cfg(feature = "mp4")]
    Track(Mp4Track, u64),
    /// Ready but for an Ogg file's length (`None`: only that is wanted).
    #[cfg(feature = "ogg")]
    Tail(Option<Prepared>, Length),
    /// Only the length of an Ogg file is wanted ([`Ahead::begin_length`]).
    #[cfg(feature = "ogg")]
    Head,
    /// Ready, but for the front of the track's tables.
    #[cfg(feature = "mp4")]
    Tables(Prepared, Mp4Track, Mp4Start),
    /// (No start: the decoder reads the tables itself.)
    Ready(Prepared, Option<(Mp4Track, Option<Mp4Start>)>),
}

/// The state of the file read ahead. One per player: [`Ahead::begin`] when a
/// file is read ahead, [`Ahead::window`] for what is read at
/// [`Ahead::next_read`] until that is `None`, [`Ahead::ready`] at the
/// hand-over.
#[derive(Debug)]
pub struct Ahead {
    at: u64,
    reads: u8,
    state: State,
    frames: Option<u64>,
}

impl Ahead {
    /// No file read ahead.
    #[must_use]
    pub const fn new() -> Self {
        Self { at: 0, reads: 0, state: State::Idle, frames: None }
    }

    /// Forget what is known, but the length: the file may play already.
    pub fn clear(&mut self) {
        self.state = State::Idle;
    }

    /// A new file is read ahead.
    pub fn begin(&mut self) {
        self.at = 0;
        self.reads = 0;
        self.state = State::Probe;
        self.frames = None;
    }

    /// Only the length of an Ogg file is wanted: the file is about to play.
    #[cfg(feature = "ogg")]
    pub fn begin_length(&mut self) {
        self.begin();
        self.state = State::Head;
    }

    /// The length found at an Ogg file's end, in samples per channel, until
    /// the next file is begun (the decoder's `StreamInfo` does not have it).
    #[must_use]
    pub fn frames(&self) -> Option<u64> {
        self.frames
    }

    /// The format is still looked for: what the next window costs has little
    /// to do with what those after it cost (code used once a song, a whole
    /// header taken apart).
    #[must_use]
    pub fn finding(&self) -> bool {
        matches!(self.state, State::Probe)
    }

    /// Offset of the next window to read, at the start of a sector; `None`:
    /// ready, or given up. 8 KiB from the middle of a sector were 17 card
    /// commands on the player, most often: its DMA wants whole words. From
    /// here on it is one.
    #[must_use]
    pub fn next_read(&self) -> Option<u64> {
        match self.state {
            State::Idle | State::Ready(..) => None,
            _ => Some(self.at - self.at % SECTOR),
        }
    }

    /// The file is ready for the hand-over.
    #[must_use]
    pub fn ready(&self) -> Option<Prepared> {
        match self.state {
            State::Ready(p, _) => Some(p),
            // The length has come too late.
            #[cfg(feature = "ogg")]
            State::Tail(p, _) => p,
            _ => None,
        }
    }

    /// The audio track of an MP4 that is ready.
    #[must_use]
    pub fn track(&self) -> Option<&Mp4Track> {
        match &self.state {
            State::Ready(_, t) => t.as_ref().map(|t| &t.0),
            _ => None,
        }
    }

    /// The front of that track's tables ([`ContainerInfo::mp4_start`]).
    #[must_use]
    pub fn start(&self) -> Option<&Mp4Start> {
        match &self.state {
            State::Ready(_, t) => t.as_ref().and_then(|t| t.1.as_ref()),
            _ => None,
        }
    }

    /// `buf` was read at [`Ahead::next_read`] of the file of `len` bytes
    /// (empty: the read failed).
    #[inline]
    pub fn window(&mut self, buf: &[u8], len: u64, ext: Option<&[u8]>) {
        self.reads += 1;
        // From the byte that was asked for (nothing when the read failed).
        let buf = buf.get((self.at % SECTOR) as usize..).unwrap_or_default();
        let mut src = WindowSource::new(buf, self.at, Some(len));
        // One stage a window: each is a piece of its own for the caller.
        match self.state {
            State::Probe => self.format(&mut src, ext),
            #[cfg(feature = "mp4")]
            State::Boxes(..) => self.boxes(&src),
            #[cfg(feature = "mp4")]
            State::Track(t, start) => self.plan(&src, t, start),
            #[cfg(feature = "ogg")]
            State::Head | State::Tail(..) => return self.length(buf, len),
            #[cfg(feature = "mp4")]
            State::Tables(..) => self.tables(&mut src),
            _ => {}
        }
        // Too many reads, or a jump past the end: left to the hand-over.
        let max = if matches!(self.state, State::Probe) { READS } else { READS + BOX_READS };
        if self.next_read().is_some() && (self.reads >= max || self.at >= len) {
            match self.state {
                #[cfg(feature = "mp4")]
                State::Tables(p, t, _) => self.state = State::Ready(p, Some((t, None))),
                _ => self.clear(),
            }
        }
    }

    /// Probe (skipping leading tags) and inspect.
    #[inline]
    fn format(&mut self, src: &mut WindowSource<'_>, ext: Option<&[u8]>) {
        for _ in 0..16 {
            match probe(&*src, ext) {
                #[cfg(feature = "mp4")]
                Probe::Found(Format::Mp4) => {
                    self.at = src.position();
                    self.state = State::Boxes(orpheus_mp4::Head::new(), self.at);
                    return;
                }
                Probe::Found(format) => {
                    let start = src.position();
                    let hint = ContainerInfo { format, ..ContainerInfo::default() };
                    self.state = match crate::inspect(format, &*src, &hint) {
                        #[cfg(feature = "ogg")]
                        Ok(plan) if matches!(format, Format::Ogg(_)) => {
                            let p = Prepared { format, plan, start };
                            return self.tail(Some(p), View::of(src), src.len().unwrap_or(0));
                        }
                        Ok(plan) => State::Ready(Prepared { format, plan, start }, None),
                        Err(_) => State::Idle,
                    };
                    return;
                }
                Probe::Skip(k) if (k as usize) <= src.available() => src.consume(k as usize),
                Probe::Skip(k) => {
                    self.at = src.position() + k;
                    return;
                }
                Probe::NeedData(_) | Probe::Unknown => break,
            }
        }
        self.state = State::Idle;
    }

    /// Look for the length of the Ogg file that starts with `head`.
    #[cfg(feature = "ogg")]
    #[inline(never)]
    fn tail(&mut self, p: Option<Prepared>, head: View<'_>, len: u64) {
        // The window at the end is no longer than this one was: the player
        // lends what the decoder leaves of its memory, 2 KiB beside Opus.
        self.state = match (Length::new(head, len, head.len().clamp(1024, WINDOW)), p) {
            (Some(l), p) => {
                self.at = l.at();
                State::Tail(p, l)
            }
            (None, Some(p)) => State::Ready(p, None),
            (None, None) => State::Idle,
        };
    }

    /// The first window of [`Ahead::begin_length`], or one at the end.
    #[cfg(feature = "ogg")]
    #[inline(never)]
    fn length(&mut self, buf: &[u8], len: u64) {
        let State::Tail(p, l) = &mut self.state else {
            return self.tail(None, View::new(buf, &[]), len);
        };
        if let Found::Frames(n) = l.window(buf, len) {
            self.frames = n;
            self.state = p.map_or(State::Idle, |p| State::Ready(p, None));
        } else {
            self.at = l.at();
        }
    }

    /// Walk on over the boxes in this window.
    #[cfg(feature = "mp4")]
    #[inline]
    fn boxes(&mut self, src: &WindowSource<'_>) {
        use orpheus_mp4::HeadStep;
        let State::Boxes(head, start) = &mut self.state else { return };
        let start = *start;
        self.state = match head.step_some(src, BOXES) {
            Ok(HeadStep::Goto(at)) => {
                self.at = at;
                return;
            }
            Ok(HeadStep::Done(t)) => State::Track(t, start),
            // A window is longer than anything waited for.
            Ok(HeadStep::NeedData(_)) | Err(_) => State::Idle,
        };
    }

    /// The decoder's plan for the track found. The next window is at its
    /// first table.
    #[cfg(feature = "mp4")]
    #[inline]
    fn plan(&mut self, src: &WindowSource<'_>, t: Mp4Track, start: u64) {
        let hint = ContainerInfo { format: Format::Mp4, mp4: Some(&t), ..ContainerInfo::default() };
        self.state = match crate::inspect(Format::Mp4, src, &hint) {
            Ok(plan) => {
                self.at = t.stsc.pos;
                State::Tables(Prepared { format: Format::Mp4, plan, start }, t, Mp4Start::default())
            }
            Err(_) => State::Idle,
        };
    }

    /// The front of the track's tables. Then the codec data starts at the
    /// first sample.
    #[cfg(feature = "mp4")]
    #[inline]
    fn tables(&mut self, src: &mut WindowSource<'_>) {
        use orpheus_mp4::Go;
        let State::Tables(p, t, start) = &mut self.state else { return };
        let known = match orpheus_mp4::read_start(start, t, src) {
            Go::Goto(at) => {
                self.at = at;
                return;
            }
            Go::Ready(_) => true,
            Go::NeedData(_) | Go::End => false,
        };
        let (mut p, t) = (*p, *t);
        let start = known.then_some(*start);
        if let Some(s) = &start {
            p.start = s.cur.at;
        }
        self.state = State::Ready(p, Some((t, start)));
    }
}

impl Default for Ahead {
    fn default() -> Self {
        Self::new()
    }
}
