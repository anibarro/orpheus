//! The PCM ring's accounting between the writer and the DAC's DMA
//! (`fw/firmware/src/audio.rs` `PcmOut`).
//!
//! The ring is two halves of `half` frames. The DMA runs over both in
//! reload mode; its interrupt counts finished halves (`played`, from 0 at
//! the start). The writer fills the halves in turn: `written` halves are
//! finished, `fill` frames of the next. Half number `n` lives in ring half
//! `n % 2`, so the DMA fetches from half number `played` at frame `at` of
//! it while the writer writes half number `written`.
//!
//! **Headroom** is what the DMA has ahead of it:
//! `(written − played) · half + fill − at`. Below zero the DMA has fetched
//! frames the writer had not written yet: the DAC played the ring's
//! previous lap (64 ms old PCM at 48 kHz) instead. That is an underrun even
//! when the writer catches up before the half ends.
//!
//! Two VER-12 soak findings live here (2026-11-25, `mixed` seed 1, "DAC
//! headroom fell to -13 frames" with no underrun counted):
//!
//! * [`read`]: the count and the position must come from the same half. The
//!   firmware read the DMA's position, then the count; a half interrupt in
//!   between made the reading one half (1536 frames) too low.
//! * [`Book::look`]: underruns were only seen at the writer's half
//!   boundaries, as halves the DMA had *finished* past the writer. A DMA that
//!   overtook the writer inside a half (or finished the writer's half but not
//!   the next one) played stale frames that no counter saw. Every look now
//!   counts the halves the DMA fetched stale data from, once each.

/// The DMA's state at one moment: halves finished and the frame it fetches
/// in the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub played: u32,
    pub at: u32,
}

/// Read the interrupt's half count and the DMA's position so that both
/// belong to the same half: the count before and after the position must
/// agree (retried while a half interrupt lands in between; one does every
/// 32 ms, so the second try agrees).
///
/// The count may still lag the position by the interrupt's latency (a few
/// µs after a crossing): the reading is then one half too *high* for that
/// moment, never too low.
pub fn read(mut played: impl FnMut() -> u32, mut at: impl FnMut() -> u32) -> Reading {
    let mut p = played();
    let mut a = at();
    for _ in 0..3 {
        let q = played();
        if q == p {
            break;
        }
        p = q;
        a = at();
    }
    Reading { played: p, at: a }
}

/// What a [`Book::look`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// Frames the DMA has ahead of it (≤ 0: it is fetching stale frames).
    pub head: i32,
    /// Halves it fetched stale frames from that no earlier look counted.
    pub stale: u32,
}

/// How far the writer stays behind the DMA in the half both are in
/// ([`Book::early`]): the position counts whole bursts (8 words), and the
/// DAC's FIFO holds 16 more; those are fetched already. What is written there
/// is fetched a lap later, so the time the writing takes does not matter.
pub const BEHIND: u32 = 32;

/// Answer of [`Book::early`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Early {
    /// No: wait for the half interrupt.
    Half,
    /// In so many frames, or at the half interrupt.
    In(u32),
    /// Yes. The half's first so many frames are the writer's from now on: the
    /// half interrupt silences only what follows them.
    Now(u32),
}

/// The writer's side of the ring and the underruns already counted.
#[derive(Clone, Copy, Debug)]
pub struct Book {
    half: u32,
    /// Halves finished since the DAC started.
    pub written: u32,
    /// Frames in the half being written.
    pub fill: u32,
    /// The last half number counted as stale.
    stale_to: Option<u32>,
}

impl Book {
    #[must_use]
    pub const fn new(half: u32) -> Self {
        Self { half, written: 0, fill: 0, stale_to: None }
    }

    /// The DAC stopped: a new start counts from 0.
    pub fn reset(&mut self) {
        *self = Self::new(self.half);
    }

    /// One frame written; true when it finished a half.
    pub fn wrote(&mut self) -> bool {
        self.fill += 1;
        if self.fill < self.half {
            return false;
        }
        self.fill = 0;
        self.written = self.written.wrapping_add(1);
        true
    }

    /// Both halves hold frames the DMA has not finished: the writer waits.
    #[must_use]
    pub fn full(&self, played: u32) -> bool {
        // Signed: after an underrun `played` is ahead of `written`, which is
        // room, not a wrapped huge backlog.
        self.written.wrapping_sub(played) as i32 >= 2
    }

    /// Frames the DMA has ahead of it at `r`.
    #[must_use]
    pub fn headroom(&self, r: Reading) -> i32 {
        let halves = self.written.wrapping_sub(r.played) as i32;
        halves.wrapping_mul(self.half as i32).wrapping_add(self.fill as i32).wrapping_sub(r.at as i32)
    }

    /// The headroom at `r`, and the halves newly found stale: from the
    /// writer's half to the DMA's (the one it is in, if it fetched any of it),
    /// less those counted before.
    pub fn look(&mut self, r: Reading) -> Look {
        let head = self.headroom(r);
        if head >= 0 {
            return Look { head, stale: 0 };
        }
        // Negative headroom with `at == 0` means the DMA is past the writer's
        // half and has not fetched from its own yet.
        let last = if r.at == 0 { r.played.wrapping_sub(1) } else { r.played };
        let first = match self.stale_to {
            Some(s) if (s.wrapping_sub(self.written) as i32) >= 0 => s.wrapping_add(1),
            _ => self.written,
        };
        let n = last.wrapping_sub(first).wrapping_add(1) as i32;
        if n <= 0 {
            return Look { head, stale: 0 };
        }
        self.stale_to = Some(last);
        Look { head, stale: n as u32 }
    }

    /// At a song's tail: may the writer go on in the half the DMA is still
    /// in (`full`, so it is the half written next, too), behind the DMA?
    /// `end` is where the block to be written ends ([`Self::abs`]), `fade`
    /// the frames of silence-bound tail after it ([`Edge::tail`]). Only as a
    /// whole: up to there the DMA must have passed, by [`BEHIND`] frames.
    ///
    /// Without this the writer waits for the half interrupt after every half
    /// it finishes, and a song that ends there leaves the next one's opening
    /// one half (32 ms) instead of nearly two.
    #[must_use]
    pub fn early(&self, r: Reading, end: u32, fade: u32) -> Early {
        let rest = end.wrapping_sub(self.abs());
        if self.written.wrapping_sub(r.played) != 2 || rest > self.half {
            return Early::Half;
        }
        let claim = self.fill + rest + fade;
        let need = claim + BEHIND;
        if need > self.half {
            Early::Half
        } else if r.at >= need {
            Early::Now(claim)
        } else {
            Early::In(need - r.at)
        }
    }

    /// Take back what the writer wrote more than `margin` frames ahead of
    /// the DMA at `r` (TTS-3: speech alone was stopped, the frames queued
    /// for the DAC are not to be heard). Returns the frames taken back (0:
    /// the writer was not that far ahead). The writer goes on from `margin`
    /// frames ahead of the DMA; the caller silences the frames taken back
    /// in the ring (they follow the writer's new place, ring frame
    /// `(written % 2) · half + fill` on).
    pub fn rewind(&mut self, r: Reading, margin: u32) -> u32 {
        let head = self.headroom(r);
        let Ok(margin) = i32::try_from(margin) else { return 0 };
        if head <= margin {
            return 0;
        }
        let back = (head - margin) as u32;
        let mut left = back;
        if left <= self.fill {
            self.fill -= left;
        } else {
            left -= self.fill;
            let halves = left.div_ceil(self.half);
            self.written = self.written.wrapping_sub(halves);
            self.fill = halves * self.half - left;
        }
        back
    }

    /// The writer's place as an absolute frame (`written · half + fill`;
    /// ring frame = this modulo two halves).
    #[must_use]
    pub fn abs(&self) -> u32 {
        self.written.wrapping_mul(self.half).wrapping_add(self.fill)
    }

    /// The ring frames to silence ahead of the writer so that a writer
    /// that falls behind lets the DMA play silence, not the ring's previous
    /// lap (speech alone, TTS-3): absolute frames `from..to`, from the
    /// writer (or `cleared`, the end of what an earlier call silenced) up to
    /// one half ahead of it **but never past the DMA's place one lap on**
    /// (`played · half + at + 2 · half`): beyond that the ring holds frames
    /// written and not yet played. Empty (`from >= to`) when there is
    /// nothing to do.
    ///
    /// Regression (AQ-0b, 2026-11-28): the span was the writer's next half
    /// alone. A writer more than a half ahead of the DMA (the normal case:
    /// the speech renders far faster than it plays) then silenced the rest
    /// of the half the DMA was playing: 64–96 ms of every 96 ms half at
    /// 16 kHz — the owner's "too choppy to discern words".
    #[must_use]
    pub fn stale_span(&self, r: Reading, cleared: u32) -> (u32, u32) {
        let a = self.abs();
        let from = if cleared.wrapping_sub(a) as i32 > 0 { cleared } else { a };
        let ahead = a.wrapping_add(self.half);
        let lap = r.played.wrapping_mul(self.half).wrapping_add(r.at).wrapping_add(2 * self.half);
        let to = if lap.wrapping_sub(ahead) as i32 > 0 { ahead } else { lap };
        (from, to)
    }

    /// At a half boundary, after the wait for room: [`Self::look`], then,
    /// when the DMA is past the half the writer starts next, the writer
    /// skips to the half after the DMA's (the next half then waits for a
    /// DMA interrupt, so a decoder that cannot keep up still yields).
    pub fn boundary(&mut self, r: Reading) -> Look {
        let l = self.look(r);
        if (r.played.wrapping_sub(self.written) as i32) > 0 {
            self.written = r.played.wrapping_add(1);
        }
        l
    }
}

/// The ring's frames (left in the low half word, right in the high one) by
/// absolute frame number ([`Book::abs`]; the ring frame is this modulo two
/// halves).
pub trait Frames {
    fn get(&self, at: u32) -> u32;
    fn set(&mut self, at: u32, frame: u32);
}

/// `frame` at `num / den` of its level (`num` ≤ `den` < 65,536).
#[must_use]
pub fn scaled(frame: u32, num: u32, den: u32) -> u32 {
    let g = ((num << 15) / den.max(1)) as i32;
    let l = (i32::from(frame as u16 as i16) * g) >> 15;
    let r = (i32::from((frame >> 16) as u16 as i16) * g) >> 15;
    (l as u32 & 0xFFFF) | (r as u32) << 16
}

/// What to do about a decoder that does not keep up ([`too_slow`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooSlow {
    /// Not (yet) so many halves lost.
    No,
    /// Play the rest of the track at a lower speed: it asks less of the
    /// decoder.
    Slower,
    /// Give the track up rather than starve the rest of the system.
    GiveUp,
}

/// `lost` halves the DAC finished before the writer, of `most` allowed;
/// `speed` in percent if the track is being stretched, else 100. Only above
/// 1× does a lower speed help: below it the decoder has more time
/// for each second heard than at 1×.
#[must_use]
pub const fn too_slow(lost: u32, most: u32, speed: u16) -> TooSlow {
    if lost < most {
        TooSlow::No
    } else if speed > 100 {
        TooSlow::Slower
    } else {
        TooSlow::GiveUp
    }
}

/// The fades at the ring (04 §5.1, AU-6): out where the output stops for a
/// seek or a skip ([`Edge::hush`]), over the end of what is written in case
/// the writer comes late ([`Edge::tail`]), and in after either
/// ([`Edge::rise`]).
///
/// The DMA's half interrupt silences the half that was just played before
/// it counts it (nobody may write there earlier), so a DMA that runs past
/// the writer finds the tail, then silence, however long the writer is
/// away; it used to play the ring's previous lap.
#[derive(Clone, Copy, Debug, Default)]
pub struct Edge {
    /// Frames of the fade-in left, and its length (0: muted).
    left: u16,
    len: u16,
}

impl Edge {
    #[must_use]
    pub const fn new() -> Self {
        Self { left: 0, len: 0 }
    }

    /// Fade the next `frames` frames written in.
    pub fn rise(&mut self, frames: u32) {
        self.len = frames.min(0xFFFF) as u16;
        self.left = self.len;
    }

    /// The writer came late ([`Book::look`] below 0 before a block): what
    /// it writes up to the half's end is dropped, for the DMA is in the
    /// middle of it. The half boundary then goes on with [`Edge::resume`].
    pub fn mute(&mut self) {
        self.len = 0;
        self.left = 1;
    }

    fn muted(&self) -> bool {
        self.left != 0 && self.len == 0
    }

    /// At a half boundary, after [`Book::boundary`] (its look: `l`): when
    /// the writer was late (now, or [`Edge::mute`] before) fade in from its
    /// new place. Still behind the DMA (which is in the half that starts
    /// here): muted for that half too.
    pub fn resume(&mut self, b: &Book, l: Look, r: Reading, fade: u32) {
        if b.headroom(r) < 0 {
            self.mute();
        } else if l.head < 0 || self.muted() {
            self.rise(fade);
        }
    }

    /// A fade-in is under way (or muted): frames go through
    /// [`Edge::risen`].
    #[inline(always)]
    #[must_use]
    pub fn rising(&self) -> bool {
        self.left != 0
    }

    /// The next frame of the fade-in. `None`: muted, the ring's frame stays
    /// as it is.
    pub fn risen(&mut self, frame: u32) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let done = u32::from(self.len - self.left);
        self.left = self.left.saturating_sub(1);
        Some(scaled(frame, done, u32::from(self.len)))
    }

    /// After the writer wrote a block: its last frame decays to silence over
    /// `fade` frames (fewer when the ring is nearly full), which the next
    /// block overwrites if it comes in time.
    pub fn tail(&self, b: &Book, r: Reading, fade: u32, ring: &mut impl Frames) {
        let a = b.abs();
        if a == 0 || self.muted() {
            return;
        }
        let room = (2 * b.half as i32 - b.headroom(r)).max(0) as u32;
        let last = ring.get(a.wrapping_sub(1));
        let n = fade.min(room);
        for k in 0..n {
            ring.set(a.wrapping_add(k), scaled(last, n - k - 1, n));
        }
    }

    /// Stop now, softly: what is written beyond `margin` frames ahead of the
    /// DMA fades out over `fade` frames (with less than that written, the
    /// tail after it does: [`Edge::tail`] after every block), silence
    /// follows. The book ends where the fade
    /// does: the output can stop once the DMA has passed it
    /// ([`Book::headroom`] ≤ 0), but nobody has to be quick.
    pub fn hush(&mut self, b: &mut Book, r: Reading, margin: u32, fade: u32, ring: &mut impl Frames) {
        let lap = r.played.wrapping_mul(b.half).wrapping_add(r.at).wrapping_add(2 * b.half);
        let queued = b.headroom(r) >= margin.saturating_add(fade) as i32;
        if queued {
            b.rewind(r, margin);
        }
        for k in 0..fade {
            let at = b.abs();
            if queued {
                ring.set(at, scaled(ring.get(at), fade - k - 1, fade));
            }
            b.wrote();
        }
        let mut c = b.abs();
        while lap.wrapping_sub(c) as i32 > 0 {
            ring.set(c, 0);
            c = c.wrapping_add(1);
        }
        self.left = 0;
    }
}

/// Where a [`Feeder`] stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fed {
    /// The whole block went to the sink.
    Done,
    /// The sink finished a half and wants the writer to wait for room
    /// before the next frame ([`Sink::frame`] returned true): call
    /// [`Feeder::run`] again after the wait.
    Wait,
}

/// The writer's side of one decoder block (`fw/firmware/src/audio.rs`
/// `Out`): the DSP over a piece in place, then its frames one by one.
pub trait Sink<S> {
    /// Process a piece (interleaved samples) in place; returns the samples
    /// now valid at its start (fewer after decimation).
    fn piece(&mut self, s: &mut [S]) -> usize;
    /// One frame (`channels` samples). True: a half is finished and the
    /// writer must wait for room before the next frame.
    fn frame(&mut self, f: &[S]) -> bool;
}

/// Feeds one decoder block to the PCM ring in pieces of the scratch
/// buffer's size (AU-PERF): each piece is copied to the scratch (the
/// decoder's buffer may be its state), processed there, and its whole
/// frames are written one by one, a trailing partial frame dropped. The
/// feed stops after a frame that finished a half ([`Fed::Wait`]) and goes
/// on from there on the next call, so the playback loop awaits only at
/// half boundaries and the per-frame work is not async code.
///
/// The scratch must keep its contents between the calls for one block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Feeder {
    /// Samples of the block taken into pieces so far.
    next: usize,
    /// Valid samples in the scratch, and how many of them are written.
    have: usize,
    at: usize,
}

impl Feeder {
    /// At the start of a block.
    #[must_use]
    pub const fn new() -> Self {
        Self { next: 0, have: 0, at: 0 }
    }

    /// Go on feeding `block` (interleaved, `channels` per frame) through
    /// `scratch` into `sink`.
    pub fn run<S: Copy>(
        &mut self,
        block: &[S],
        scratch: &mut [S],
        channels: usize,
        sink: &mut impl Sink<S>,
    ) -> Fed {
        let ch = channels.max(1);
        loop {
            while self.at + ch <= self.have {
                let Some(f) = scratch.get(self.at..self.at + ch) else { break };
                self.at += ch;
                if sink.frame(f) {
                    return Fed::Wait;
                }
            }
            let end = block.len().min(self.next.saturating_add(scratch.len()));
            let Some(part) = block.get(self.next..end).filter(|p| !p.is_empty()) else { return Fed::Done };
            let Some(sc) = scratch.get_mut(..part.len()) else { return Fed::Done };
            sc.copy_from_slice(part);
            self.next = end;
            let n = sink.piece(sc);
            self.have = n.min(sc.len());
            self.at = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::vec;
    use std::vec::Vec;

    use super::*;

    const HALF: u32 = 1536;

    /// A sink that records the frames and the pieces, wants a wait every
    /// `every` frames and decimates by two when `halve`.
    struct Rec {
        frames: Vec<Vec<i16>>,
        pieces: Vec<usize>,
        every: usize,
        n: usize,
        halve: bool,
    }

    impl Sink<i16> for Rec {
        fn piece(&mut self, s: &mut [i16]) -> usize {
            self.pieces.push(s.len());
            for x in s.iter_mut() {
                *x = x.wrapping_add(1);
            }
            if self.halve { s.len() / 2 } else { s.len() }
        }
        fn frame(&mut self, f: &[i16]) -> bool {
            self.frames.push(f.to_vec());
            self.n += 1;
            self.every != 0 && self.n.is_multiple_of(self.every)
        }
    }

    /// The straight loop the feeder replaces (the playback loop before
    /// AU-PERF): pieces through a copy, then their whole frames.
    fn straight(block: &[i16], piece: usize, ch: usize, halve: bool) -> (Vec<Vec<i16>>, Vec<usize>) {
        let mut r = Rec { frames: Vec::new(), pieces: Vec::new(), every: 0, n: 0, halve };
        for part in block.chunks(piece) {
            let mut sc = part.to_vec();
            let n = r.piece(&mut sc);
            for f in sc[..n.min(sc.len())].chunks_exact(ch) {
                r.frame(f);
            }
        }
        (r.frames, r.pieces)
    }

    #[test]
    fn feeder_writes_what_the_straight_loop_wrote_whatever_the_waits() {
        for (len, piece, ch, every, halve) in [
            (2304, 512, 2, 1536, false),
            (2304, 512, 2, 7, false),
            (2304, 512, 2, 1, false),
            (1152, 256, 1, 100, false),
            (1001, 256, 1, 3, false),
            // A trailing partial frame is dropped (odd sample count).
            (1001, 256, 2, 5, false),
            (4096, 512, 2, 333, true),
            (4096, 512, 2, 0, true),
            (0, 512, 2, 4, false),
            (10, 512, 2, 4, false),
        ] {
            let block: Vec<i16> = (0..len).map(|i| (i * 7 % 1000) as i16).collect();
            let (want, want_pieces) = straight(&block, piece, ch, halve);
            let mut scratch = vec![0i16; piece];
            let mut f = Feeder::new();
            let mut r = Rec { frames: Vec::new(), pieces: Vec::new(), every, n: 0, halve };
            let mut waits = 0;
            while f.run(&block, &mut scratch, ch, &mut r) == Fed::Wait {
                waits += 1;
                assert!(waits <= len + 1, "no progress");
            }
            assert_eq!(r.frames, want, "{len} {piece} {ch} {every}");
            assert_eq!(r.pieces, want_pieces);
            assert_eq!(
                waits,
                want.len().checked_div(every).unwrap_or(0),
                "a wait after every `every` frames"
            );
            // Done stays done.
            assert_eq!(f.run(&block, &mut scratch, ch, &mut r), Fed::Done);
            assert_eq!(r.frames.len(), want.len());
        }
    }

    /// A ring with a DMA that plays it, frame by frame.
    struct Dac {
        ring: Vec<u32>,
        frame: u32,
        heard: Vec<i16>,
    }

    impl Frames for Dac {
        fn get(&self, at: u32) -> u32 {
            self.ring[at as usize % self.ring.len()]
        }
        fn set(&mut self, at: u32, frame: u32) {
            let n = self.ring.len();
            self.ring[at as usize % n] = frame;
        }
    }

    impl Dac {
        fn new() -> Dac {
            Dac { ring: vec![0; 2 * HALF as usize], frame: 0, heard: Vec::new() }
        }
        fn play(&mut self, n: u32) {
            for _ in 0..n {
                let f = self.get(self.frame);
                assert_eq!(f as u16, (f >> 16) as u16, "both channels alike");
                self.heard.push(f as u16 as i16);
                self.frame += 1;
                if self.frame.is_multiple_of(HALF) {
                    // The half interrupt (`on_dac_dma`).
                    for k in self.frame - HALF..self.frame {
                        self.set(k, 0);
                    }
                }
            }
        }
        fn at(&self) -> Reading {
            Reading { played: self.frame / HALF, at: self.frame % HALF }
        }
        fn write(&mut self, b: &mut Book, e: &mut Edge, n: u32, sound: impl Fn(u32) -> i16) {
            for _ in 0..n {
                let a = b.abs();
                let v = sound(a) as u16;
                let f = u32::from(v) | u32::from(v) << 16;
                if let Some(f) = if e.rising() { e.risen(f) } else { Some(f) } {
                    self.set(a, f);
                }
                b.wrote();
            }
        }
        /// The largest step between two frames heard.
        fn step(&self) -> i32 {
            self.heard.windows(2).map(|w| (i32::from(w[1]) - i32::from(w[0])).abs()).max().unwrap_or(0)
        }
    }

    /// A 200 Hz tone near full scale at 48 kHz: steps ≤ 786.
    fn tone(k: u32) -> i16 {
        ((f64::from(k) * 200.0 * std::f64::consts::TAU / 48_000.0).cos() * 30_000.0) as i16
    }

    #[test]
    fn a_seek_fades_out_and_in() {
        // Whatever is queued and wherever the DMA is.
        for ahead in [1u32, 100, 300, 1200, 1700, 2900, 3072] {
            for start in [0u32, 1, 1535, 1536, 4000, 10_000] {
                let (mut d, mut b, mut e) = (Dac::new(), Book::new(HALF), Edge::new());
                // Play up to `start`, the writer `ahead` where it may be.
                while d.frame < start || b.headroom(d.at()) < ahead as i32 && !b.full(d.at().played) {
                    if b.headroom(d.at()) < ahead.max(1) as i32 && !b.full(d.at().played) {
                        d.write(&mut b, &mut e, 1, tone);
                    } else {
                        d.play(1);
                    }
                }
                let lead = b.headroom(d.at()) as u32;
                e.tail(&b, d.at(), 480, &mut d);
                let from = d.heard.len();
                e.hush(&mut b, d.at(), 256, 480, &mut d);
                let left = b.headroom(d.at());
                assert_eq!(left as u32, if lead < 736 { lead + 480 } else { 736 });
                d.play(left as u32);
                assert_eq!(d.heard.last(), Some(&0), "silent at its end");
                d.play(2 * HALF - left as u32);
                assert!(d.heard[from + left as usize..].iter().all(|&v| v == 0));
                // The fade adds no step to the tone's own.
                assert!(d.step() <= 1100, "{lead} {start}: {}", d.step());
                // After the seek: a new start, faded in from silence.
                let (mut d, mut b) = (Dac::new(), Book::new(HALF));
                e.rise(480);
                d.write(&mut b, &mut e, 1000, tone);
                d.play(1000);
                assert_eq!(d.heard[0], 0);
                assert!(d.step() <= 900 && !e.rising(), "{}", d.step());
                assert_eq!(d.heard[480..], (480..1000).map(tone).collect::<Vec<_>>());
            }
        }
    }

    /// AU-6 (2026-12-25): when a block came late the DAC went straight into
    /// the ring's previous lap: a click, 64 ms old sound, and another click
    /// when the writer was back. Now the sound decays over 5 ms, stays
    /// silent and fades in again.
    #[test]
    fn regress_underrun_replayed_the_last_lap() {
        let fade = 240;
        for late in [0u32, 1, 100, 500, 1000, 1500, 4000, 20_000] {
            for blocks in [1152u32, 960, 2000, 64] {
                let (mut d, mut b, mut e) = (Dac::new(), Book::new(HALF), Edge::new());
                let mut stale = 0;
                let mut sound_at = 0;
                for k in 0..200 {
                    // The firmware's order (`Out::piece`, `PcmOut::put`,
                    // `after_half`).
                    let l = b.look(d.at());
                    stale += l.stale;
                    if l.head < 0 {
                        e.mute();
                    }
                    for _ in 0..blocks {
                        let written = b.written;
                        d.write(&mut b, &mut e, 1, tone);
                        if b.written != written {
                            while b.full(d.at().played) {
                                d.play(1);
                            }
                            let l = b.boundary(d.at());
                            stale += l.stale;
                            e.resume(&b, l, d.at(), fade);
                        }
                    }
                    e.tail(&b, d.at(), fade, &mut d);
                    // Two blocks ahead (less if the ring is full), and one
                    // late block after a while.
                    let ahead = (2 * blocks).min(2 * HALF - blocks);
                    let mut n = (b.headroom(d.at()) - ahead as i32).max(0) as u32;
                    if k == 150 {
                        sound_at = d.heard.len();
                        n = b.headroom(d.at()) as u32 + late;
                    }
                    d.play(n);
                }
                assert_eq!(stale > 0, late > 0, "{late} {blocks}");
                assert!(d.step() <= 1000, "{late} late, blocks of {blocks}: a step of {}", d.step());
                if late > fade {
                    let quiet = d.heard[sound_at..].iter().filter(|&&v| v == 0).count();
                    assert!(quiet as u32 >= late - fade, "{late} {blocks}: {quiet}");
                }
            }
        }
    }

    /// The firmware's order at a song's tail (`PcmOut::tail_wait`, `Room`,
    /// `early_room`, `on_dac_dma`), the DMA frame by frame. The interrupt
    /// comes `late` frames after the half's end. Frames are numbers from 1,
    /// 0 is silence, so an old one heard again shows.
    struct Tail {
        ring: Vec<u32>,
        /// What the DMA has fetched already, as far as the writer knows:
        /// nothing may be written within [`BEHIND`] frames behind it or
        /// where it has not been.
        frame: u32,
        played: u32,
        claim: u32,
        late: u32,
        heard: Vec<u32>,
        b: Book,
        stale: u32,
    }

    /// The tail's end after a song (frames of [`Edge::tail`]).
    const FADE: u32 = 240;
    const FAR: u32 = 2 * HALF;

    impl Tail {
        fn new(late: u32) -> Tail {
            Tail {
                ring: vec![0; 2 * HALF as usize],
                frame: 0,
                played: 0,
                claim: 0,
                late,
                heard: Vec::new(),
                b: Book::new(HALF),
                stale: 0,
            }
        }
        fn at(&self) -> Reading {
            Reading { played: self.played, at: self.frame % HALF }
        }
        fn play(&mut self, n: u32) {
            for _ in 0..n {
                self.heard.push(self.ring[(self.frame % (2 * HALF)) as usize]);
                self.frame += 1;
                if self.frame >= HALF && (self.frame - self.late.min(self.frame)) / HALF > self.played {
                    let half = (self.played % 2 * HALF) as usize;
                    self.ring[half + core::mem::take(&mut self.claim) as usize..half + HALF as usize].fill(0);
                    self.played += 1;
                }
            }
        }
        /// One frame, the DMA going on by one every `slow` of them.
        fn put(&mut self, v: u32, slow: u32) {
            let a = self.b.abs();
            // The place's last lap has been fetched: with room to spare in
            // the half the DMA is still in.
            if let Some(was) = a.checked_sub(2 * HALF) {
                let spare = if was / HALF == self.frame / HALF { BEHIND } else { 1 };
                assert!(was + spare <= self.frame, "{was} {}", self.frame);
            }
            // And nobody silences it afterwards.
            assert!(
                self.b.written - self.played < 2 || a % HALF < self.claim || a < 2 * HALF,
                "{a}: not the writer's"
            );
            self.ring[(a % (2 * HALF)) as usize] = v;
            self.b.wrote();
            if slow != 0 && a.is_multiple_of(slow) {
                self.play(1);
            }
        }
        /// `Room`.
        fn room(&mut self, end: u32, tail: bool) {
            while self.b.full(self.played) {
                let r = self.at();
                if (tail || self.claim != 0)
                    && let Early::Now(n) = self.b.early(r, end, FADE)
                {
                    self.claim = n;
                    return;
                }
                self.play(1);
            }
        }
        /// `play_block` with a block of the frames `v`, `tail_wait` before it.
        fn block(&mut self, v: core::ops::Range<u32>, plain: bool, tail: bool, slow: u32) {
            let mut end = self.b.abs();
            self.stale += self.b.look(self.at()).stale;
            if tail || self.claim != 0 {
                end += if plain { v.len() as u32 } else { FAR };
                self.room(end, tail);
            }
            for k in v {
                let w = self.b.written;
                self.put(k, slow);
                if self.b.written != w {
                    self.room(end, tail);
                    self.stale += self.b.boundary(self.at()).stale;
                }
            }
            // `Edge::tail`: only where the DMA has been.
            let room = (2 * HALF as i32 - self.b.headroom(self.at())).max(0) as u32;
            for k in 0..FADE.min(room) {
                let a = self.b.abs() + k;
                self.ring[(a % (2 * HALF)) as usize] = 0;
            }
        }
        /// A song of `n` frames numbered from `first`, in blocks; the last
        /// 20,000 are its tail when there is a next song. Returns the
        /// headroom at its end.
        fn song(&mut self, first: u32, n: u32, block: u32, plain: bool, next: bool, slow: u32) -> i32 {
            let mut k = 0;
            while k < n {
                let m = block.min(n - k);
                // The decoder's time.
                if k > 2 * HALF {
                    self.play(m / 4);
                }
                self.block(first + k..first + k + m, plain, next && n - k < 20_000, slow);
                k += m;
            }
            self.b.headroom(self.at())
        }
        /// `PcmOut::finish`.
        fn finish(&mut self) {
            let pad = (HALF - self.b.fill) % HALF + 2 * HALF;
            for _ in 0..pad {
                if self.claim != 0 {
                    self.room(self.b.abs() + FAR, false);
                }
                let w = self.b.written;
                self.put(0, 0);
                if self.b.written != w {
                    self.room(self.b.abs() + FAR, false);
                }
            }
        }
        /// Everything heard is `n` frames in their order, then silence.
        fn heard_all(&self, n: u32, what: &str) {
            for (i, &v) in self.heard.iter().enumerate() {
                let want = if (i as u32) < n { i as u32 + 1 } else { 0 };
                assert_eq!(v, want, "{what}: frame {i} of {n}");
            }
            assert!(self.heard.len() as u32 >= n, "{what}");
        }
    }

    const BLOCKS: [u32; 7] = [576, 882, 960, 1024, 1152, 2048, 4096];
    /// DMA frames per written frame, inverted: none (a fast clock), and one
    /// per 20 and per 3 (144 and 48 MHz with the heaviest sound).
    const SLOW: [u32; 3] = [0, 20, 3];
    /// The half interrupt at once, 1 ms and 5 ms late (a NOR erase).
    const LATE: [u32; 3] = [0, 48, 240];

    /// 2026-12-31: every gapless join began with one half of the ring (about
    /// 1,400 frames, 29 ms) when the song before ended at a half's end, as
    /// songs of 12 s at 48 kHz do: the writer waited for the half interrupt
    /// before it looked whether there was more to write. AAC and ALAC, which
    /// open in 16 to 58 ms, lost sound in 3 of 5 joins. For every length:
    /// nearly the whole ring, all frames once and in order through the join.
    #[test]
    fn regress_a_join_began_with_half_the_ring() {
        let mut old_least = i32::MAX;
        // Every length with some block size, clock and delay of the
        // interrupt; every 64th with all of them.
        let all = BLOCKS.len() * SLOW.len() * LATE.len();
        for rest in 0..HALF {
            let some = [0usize, 1, 2].map(|i| rest as usize * 5 + i * 23);
            for k in (0..all).filter(|k| rest % 64 == 0 || some.iter().any(|s| s % all == *k)) {
                let (block, slow) = (BLOCKS[k % 7], SLOW[k / 7 % 3]);
                let late = LATE[k / 21];
                let n = 16 * HALF + rest;
                let what = std::format!("{n} in {block}, slow {slow}, late {late}");
                let mut t = Tail::new(late);
                let head = t.song(1, n, block, true, true, slow);
                assert!(head >= if slow == 3 { 2_370 } else { 2_700 } - late as i32, "{what}: {head}");
                // The next one opens for 50 ms (at 48 MHz for a little less
                // than there is), its blocks follow.
                t.play(2_400.min(head as u32 - 100));
                t.song(n + 1, 5 * HALF, BLOCKS[(k + 3) % BLOCKS.len()], true, false, slow);
                t.finish();
                assert_eq!(t.stale, 0, "{what}");
                t.heard_all(n + 5 * HALF, &what);
                if late == 0 {
                    old_least = old_least.min(Tail::new(late).song(1, n, block, true, false, slow));
                }
            }
        }
        assert!(old_least <= HALF as i32, "the old way: {old_least}");
    }

    /// The list ends after all, the next song has another rate, or a faded
    /// pause plays out: silence up to the end, nothing old.
    #[test]
    fn a_tail_that_ends_there_is_followed_by_silence() {
        for rest in 0..HALF {
            for late in LATE {
                let block = BLOCKS[rest as usize % BLOCKS.len()];
                let n = 16 * HALF + rest;
                let mut t = Tail::new(late);
                t.song(1, n, block, true, true, 0);
                t.finish();
                t.heard_all(n, &std::format!("{n} in {block}, late {late}"));
            }
        }
    }

    /// The time stretch and the decimation write other numbers of frames
    /// than the block has: the old way, whatever the tail; also when that
    /// begins in the middle of the tail, behind a claim.
    #[test]
    fn a_tail_at_another_speed_waits_for_the_interrupt() {
        for rest in (0..HALF).step_by(7) {
            for late in LATE {
                let block = BLOCKS[rest as usize % BLOCKS.len()];
                let n = 16 * HALF + rest;
                let what = std::format!("{n} in {block}, late {late}");
                let mut t = Tail::new(late);
                t.song(1, n, block, false, true, 0);
                assert_eq!(t.claim, 0);
                let from = n + 1;
                t.song(from, n, block, true, true, 0);
                t.song(from + n, n, block, false, true, 0);
                t.finish();
                t.heard_all(3 * n, &what);
            }
        }
    }

    /// A skip, a stop or a seek back in the tail ([`Edge::hush`]): the sound
    /// fades and silence follows for a whole lap, whatever was claimed. The
    /// claim is given back after the fade (`PcmOut::hush_ring`): with the
    /// interrupt late, what lies there would sound again.
    #[test]
    fn a_tail_cut_short_leaves_nothing_old() {
        for rest in (0..HALF).step_by(5) {
            for late in LATE {
                let block = BLOCKS[rest as usize % BLOCKS.len()];
                let mut t = Tail::new(late);
                t.song(1, 16 * HALF + rest, block, true, true, 0);
                t.play(rest % 200);
                let mut d = Dac { ring: t.ring.clone(), frame: 0, heard: Vec::new() };
                let r = t.at();
                Edge::new().hush(&mut t.b, r, 256, FADE, &mut d);
                t.ring = d.ring;
                t.claim = 0;
                let left = t.b.headroom(t.at()) as u32;
                let from = t.heard.len() + left as usize;
                t.play(left + 2 * HALF);
                assert!(t.heard[from..].iter().all(|&v| v == 0), "{rest} {late}");
            }
        }
    }

    /// The next song's opening takes longer than the whole ring: the tail's
    /// end, then silence, the loss counted, and the song from its start on.
    #[test]
    fn a_tail_whose_next_song_comes_too_late() {
        for rest in (0..HALF).step_by(11) {
            for late in LATE {
                let n = 16 * HALF + rest;
                let mut t = Tail::new(late);
                let head = t.song(1, n, 1024, true, true, 0) as u32;
                // (While the interrupt is late a look sees one half too much.)
                let mut stale = 0;
                for _ in 0..head + 700 {
                    t.play(1);
                    let r = t.at();
                    stale += t.b.look(r).stale;
                }
                assert!(t.heard[n as usize..].iter().all(|&v| v == 0), "{rest} {late}");
                assert!(stale > 0, "{rest} {late}");
            }
        }
    }

    #[test]
    fn the_tail_never_touches_what_is_still_to_be_played() {
        let (mut d, mut b, mut e) = (Dac::new(), Book::new(HALF), Edge::new());
        d.write(&mut b, &mut e, 2 * HALF, |k| k as i16);
        let before = d.ring.clone();
        e.tail(&b, d.at(), 240, &mut d);
        assert_eq!(d.ring, before, "a full ring");
        d.play(10);
        e.tail(&b, d.at(), 240, &mut d);
        assert_eq!(d.ring[10..], before[10..]);
        // Shorter, but down to silence.
        assert_eq!(d.ring[9], 0);
        assert!(d.ring[..10].windows(2).all(|w| w[0] as u16 > w[1] as u16));
    }

    #[test]
    fn scaled_keeps_the_channels_apart() {
        let f = u32::from(-32_768i16 as u16) | u32::from(32_767i16 as u16) << 16;
        assert_eq!(scaled(f, 1, 1), f);
        assert_eq!(scaled(f, 0, 7), 0);
        let h = scaled(f, 1, 2);
        assert_eq!((h as u16 as i16, (h >> 16) as u16 as i16), (-16_384, 16_383));
    }

    fn at(played: u32, at: u32) -> Reading {
        Reading { played, at }
    }

    #[test]
    fn headroom_counts_the_written_halves_the_fill_and_the_position() {
        let mut b = Book::new(HALF);
        b.written = 7;
        b.fill = 100;
        assert_eq!(b.headroom(at(6, 0)), 1636);
        assert_eq!(b.headroom(at(6, 1000)), 636);
        assert_eq!(b.headroom(at(7, 50)), 50);
        assert_eq!(b.headroom(at(7, 150)), -50);
    }

    #[test]
    fn wrap_around_of_the_counters_is_harmless() {
        let mut b = Book::new(HALF);
        b.written = 1;
        b.fill = 10;
        assert_eq!(b.headroom(at(u32::MAX, 5)), 2 * HALF as i32 + 5);
        assert!(b.full(u32::MAX));
        b.written = u32::MAX;
        assert!(!b.full(u32::MAX));
        let l = b.look(at(0, 40));
        assert_eq!((l.head, l.stale), (-(HALF as i32) - 30, 2));
    }

    #[test]
    fn a_stale_half_is_counted_once_however_often_it_is_seen() {
        let mut b = Book::new(HALF);
        b.written = 10;
        b.fill = 100;
        assert_eq!(b.look(at(10, 150)).stale, 1);
        assert_eq!(b.look(at(10, 300)).stale, 0);
        b.fill = 400;
        // Caught up inside the half: no more.
        assert_eq!(b.look(at(10, 350)), Look { head: 50, stale: 0 });
        // The DMA overtakes again in the same half: already counted.
        b.fill = 500;
        assert_eq!(b.look(at(10, 600)).stale, 0);
        // It moves on into the next half while still ahead: one more.
        assert_eq!(b.look(at(11, 20)).stale, 1);
    }

    #[test]
    fn the_dma_past_the_writers_half_counts_every_half_in_between() {
        let mut b = Book::new(HALF);
        b.written = 4;
        b.fill = 1000;
        // In half 6 at frame 0: halves 4 and 5 stale, nothing of 6 yet.
        assert_eq!(b.look(at(6, 0)).stale, 2);
        assert_eq!(b.look(at(6, 1)).stale, 1);
    }

    #[test]
    fn boundary_skips_past_the_dma_like_the_old_resync() {
        let mut b = Book::new(HALF);
        b.written = 5;
        let l = b.boundary(at(7, 300));
        // Halves 5, 6 and 7 (the one it is in, played stale to the end).
        assert_eq!(l.stale, 3);
        assert_eq!(b.written, 8);
        // The next look starts afresh from half 8.
        assert_eq!(b.look(at(8, 10)).stale, 1);
        // Room: no resync.
        let mut b = Book::new(HALF);
        b.written = 9;
        assert_eq!(b.boundary(at(8, 300)), Look { head: HALF as i32 - 300, stale: 0 });
        assert_eq!(b.written, 9);
    }

    #[test]
    fn read_retries_until_the_count_and_the_position_agree() {
        let mut counts = [4u32, 5, 5].into_iter();
        let mut pos = [1530u32, 3].into_iter();
        let r = read(|| counts.next().unwrap_or(5), || pos.next().unwrap_or(9));
        assert_eq!(r, at(5, 3));
    }

    #[test]
    fn reset_forgets_the_counted_halves() {
        let mut b = Book::new(HALF);
        b.written = 3;
        assert_eq!(b.look(at(3, 10)).stale, 1);
        b.reset();
        assert_eq!((b.written, b.fill), (0, 0));
        b.written = 3;
        assert_eq!(b.look(at(3, 10)).stale, 1);
    }

    #[test]
    fn wrote_finishes_a_half_every_half_frames() {
        let mut b = Book::new(4);
        let ends: std::vec::Vec<bool> = (0..9).map(|_| b.wrote()).collect();
        assert_eq!(ends, [false, false, false, true, false, false, false, true, false]);
        assert_eq!((b.written, b.fill), (2, 1));
    }

    #[test]
    fn rewind_takes_back_what_is_ahead_of_the_dma_and_margin() {
        // Two halves and 100 frames written, the DMA at frame 200 of half 1:
        // 1,436 frames ahead; with a 32-frame margin 1,404 are taken back.
        let mut b = Book::new(HALF);
        b.written = 2;
        b.fill = 100;
        let r = at(1, 200);
        assert_eq!(b.headroom(r), 1436);
        assert_eq!(b.rewind(r, 32), 1404);
        assert_eq!(b.headroom(r), 32);
        assert_eq!((b.written, b.fill), (1, 232));
        // Within the margin: nothing.
        assert_eq!(b.rewind(r, 32), 0);
        assert_eq!(b.rewind(r, 100), 0);
        // Inside the half being written.
        let mut b = Book::new(HALF);
        b.written = 1;
        b.fill = 900;
        assert_eq!(b.rewind(at(1, 100), 48), 752);
        assert_eq!((b.written, b.fill), (1, 148));
        // Across a whole half to its start.
        let mut b = Book::new(HALF);
        b.written = 3;
        b.fill = 0;
        assert_eq!(b.rewind(at(1, HALF - 10), 10), HALF);
        assert_eq!((b.written, b.fill, b.headroom(at(1, HALF - 10))), (2, 0, 10));
        // Behind the DMA (an underrun): nothing to take back.
        let mut b = Book::new(HALF);
        b.written = 1;
        assert_eq!(b.rewind(at(2, 5), 0), 0);
    }

    /// The span the firmware cleared before AQ-0b: the writer's next half
    /// (from what was cleared before), whatever the DMA's place.
    fn old_span(b: &Book, cleared: u32) -> (u32, u32) {
        let a = b.abs();
        let from = if cleared.wrapping_sub(a) as i32 > 0 { cleared } else { a };
        (from, a.wrapping_add(HALF))
    }

    /// Frames of `from..to` that the DMA has still to play from what the
    /// writer wrote (ring frames between the DMA and the writer).
    fn clobbered(b: &Book, r: Reading, (from, to): (u32, u32)) -> u32 {
        let dma = r.played * HALF + r.at;
        let mut n = 0;
        let mut p = from;
        while to.wrapping_sub(p) as i32 > 0 {
            // Ring frame p holds written, unplayed speech when it equals a
            // frame of dma..writer modulo the ring.
            let ring = 2 * HALF;
            let q = dma + (p.wrapping_sub(dma) % ring);
            if q < b.abs() {
                n += 1;
            }
            p += 1;
        }
        n
    }

    /// Regression (AQ-0b, 2026-11-28; speech alone "too choppy to discern
    /// words" on the player, `late=0`): with the writer two halves ahead of
    /// the DMA (the speech task renders far faster than the 16 kHz DAC
    /// plays), the firmware silenced "one half ahead of the writer" — the
    /// ring half the DMA was playing. Its rest (here 1,336 of 1,536 frames,
    /// 84 ms) went out as silence; every half the same.
    #[test]
    fn regress_speech_alone_cleared_the_half_being_played() {
        let mut b = Book::new(HALF);
        // The writer full: halves 0 and 1 played, 2 and 3 written; the DMA
        // 200 frames into half 2.
        b.written = 4;
        b.fill = 0;
        let r = at(2, 200);
        let cleared = 4 * HALF;
        assert_eq!(clobbered(&b, r, old_span(&b, cleared)), HALF - 200, "the bug: the half being played");
        let s = b.stale_span(r, cleared);
        assert_eq!(clobbered(&b, r, s), 0);
        // Stale is only what the DMA already played of its half (200
        // frames, ring 0..200): the writer's next frames.
        assert_eq!(s, (4 * HALF, 4 * HALF + 200));
    }

    /// Regression (2026-12-25, merge of AU-6 and AU-11): a decoder that
    /// keeps up at 1× but not at 2× (Monkey's Audio, a 96 kHz file) had its
    /// track given up as "decoder too slow for this player". The track goes
    /// on at 1×, and is given up only if that is too much as well.
    #[test]
    fn regress_fast_speed_gave_the_track_up() {
        for speed in [50, 80, 100, 110, 200] {
            assert_eq!(too_slow(0, 8, speed), TooSlow::No);
            assert_eq!(too_slow(7, 8, speed), TooSlow::No);
        }
        assert_eq!(too_slow(8, 8, 200), TooSlow::Slower);
        assert_eq!(too_slow(20, 8, 110), TooSlow::Slower);
        assert_eq!(too_slow(8, 8, 100), TooSlow::GiveUp);
        assert_eq!(too_slow(8, 8, 50), TooSlow::GiveUp, "1x would ask more of it");
    }

    #[test]
    fn stale_span_never_clears_written_frames_and_covers_what_a_late_writer_leaves() {
        // Every writer place and DMA place with headroom 0..=2 halves.
        for written in 2..6u32 {
            for fill in [0, 1, 700, HALF - 1] {
                let mut b = Book::new(HALF);
                b.written = written;
                b.fill = fill;
                let a = b.abs();
                for dma in (a.saturating_sub(2 * HALF - 1)..=a).step_by(97) {
                    let r = at(dma / HALF, dma % HALF);
                    for cleared in [0, a, a + 300, a + HALF] {
                        let s = b.stale_span(r, cleared);
                        assert_eq!(clobbered(&b, r, s), 0, "w={written} f={fill} dma={dma} c={cleared}");
                        // What the DMA reaches before the writer (up to one
                        // half on) is silenced, now or before (`cleared`).
                        let need = (dma + 2 * HALF).min(a + HALF);
                        assert_eq!(s.1, need, "w={written} f={fill} dma={dma} c={cleared}");
                        assert_eq!(s.0, cleared.max(a));
                    }
                }
            }
        }
    }
}
