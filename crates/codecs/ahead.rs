//! The next file taken apart while the current one plays (04 §2.2): its
//! format, the decoder's plan and, for an MP4, the walk over its boxes to
//! the audio track. The file is read beside the stream ring, a window at a
//! time; at the hand-over only the decoder opens.

use orpheus_audio::mp4::Mp4Track;
use orpheus_audio::{ByteSource, ContainerInfo, Format, Plan, Probe, WindowSource, probe};

/// Windows read for the format (leading tags are skipped by offset), then
/// for the boxes of an MP4.
const READS: u8 = 4;
const BOX_READS: u8 = 60;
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
    Ready(Prepared, Option<Mp4Track>),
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
}

impl Ahead {
    /// No file read ahead.
    #[must_use]
    pub const fn new() -> Self {
        Self { at: 0, reads: 0, state: State::Idle }
    }

    /// Forget what is known.
    pub fn clear(&mut self) {
        self.state = State::Idle;
    }

    /// A new file is read ahead.
    pub fn begin(&mut self) {
        self.at = 0;
        self.reads = 0;
        self.state = State::Probe;
    }

    /// Offset of the next window to read; `None`: ready, or given up.
    #[must_use]
    pub fn next_read(&self) -> Option<u64> {
        match self.state {
            State::Idle | State::Ready(..) => None,
            _ => Some(self.at),
        }
    }

    /// The file is ready for the hand-over.
    #[must_use]
    pub fn ready(&self) -> Option<Prepared> {
        match self.state {
            State::Ready(p, _) => Some(p),
            _ => None,
        }
    }

    /// The audio track of an MP4 that is ready.
    #[must_use]
    pub fn track(&self) -> Option<&Mp4Track> {
        match &self.state {
            State::Ready(_, t) => t.as_ref(),
            _ => None,
        }
    }

    /// `buf` was read at [`Ahead::next_read`] of the file of `len` bytes
    /// (empty: the read failed).
    #[inline]
    pub fn window(&mut self, buf: &[u8], len: u64, ext: Option<&[u8]>) {
        self.reads += 1;
        let mut src = WindowSource::new(buf, self.at, Some(len));
        // One stage a window: each is a piece of its own for the caller.
        match self.state {
            State::Probe => self.format(&mut src, ext),
            #[cfg(feature = "mp4")]
            State::Boxes(..) => self.boxes(&src),
            #[cfg(feature = "mp4")]
            State::Track(t, start) => self.plan(&src, t, start),
            _ => {}
        }
        // Too many reads, or a jump past the end: left to the hand-over.
        let max = if matches!(self.state, State::Probe) { READS } else { READS + BOX_READS };
        if self.next_read().is_some_and(|at| self.reads >= max || at >= len) {
            self.clear();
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

    /// The decoder's plan for the track found.
    #[cfg(feature = "mp4")]
    #[inline]
    fn plan(&mut self, src: &WindowSource<'_>, t: Mp4Track, start: u64) {
        let hint = ContainerInfo { format: Format::Mp4, mp4: Some(&t), ..ContainerInfo::default() };
        self.state = match crate::inspect(Format::Mp4, src, &hint) {
            Ok(plan) => State::Ready(Prepared { format: Format::Mp4, plan, start }, Some(t)),
            Err(_) => State::Idle,
        };
    }
}

impl Default for Ahead {
    fn default() -> Self {
        Self::new()
    }
}
