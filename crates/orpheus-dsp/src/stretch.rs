//! Playback speed with the pitch kept (Now Playing › Speed, 0x0206;
//! 04 §5.1): a WSOLA time stretch (waveform-similarity overlap-add; after
//! W. Verhelst and S. Hermans, "An overlap-add technique based on waveform
//! similarity for high quality time-scale modification of speech", ICASSP
//! 1993; own derivation from the published method).
//!
//! # Method
//!
//! The output is made of pieces of the source, each played as it is, so the
//! pitch does not change; the pieces are taken closer together (slower) or
//! further apart (faster) than they are played. For every [`HOP_MS`] of
//! output the **nominal** place in the source moves by `HOP_MS × speed`,
//! exactly (the remainder is carried), so the tempo has no error however
//! long the track. The piece itself may start up to [`Plan::seek`] frames
//! after the nominal place:
//!
//! * where the piece before it simply goes on, when that place is in reach:
//!   nothing is cut and nothing is computed (at 0.9× and 1.1× most hops);
//! * else where the source looks most like that continuation (twice the
//!   correlation over the overlap less the energy, the most when equal;
//!   first every fourth frame, then refined), joined to it by a [`OVERLAP_MS`] cross-fade.
//!
//! A cut skips or repeats some of the source, and a drum's stroke with it.
//! `push` notes sudden rises of the level ([`ONSET_RISE`]); a cut that would
//! skip or repeat one waits (the piece before goes on), the time owed is made
//! up at the next cut.
//!
//! A hop and its overlap are a 20 ms window. A cross-fade is a weighted
//! mean, so the output never exceeds the source's peak.
//!
//! What it cannot do in 4 KiB: a tone whose period is longer than the
//! search range has no matching place in it. The range is 18 ms, 16.9 ms at
//! 44.1 kHz stereo and 15.0 ms at 48 kHz stereo, so steady tones below 56,
//! 60 and 67 Hz warble (`tests/stretch.rs` prints how much). A short overlap
//! leaves the most room for the range; 4 and 5 ms were measured worse
//! (60 Hz at 1.5×, 44.1 kHz stereo: 3 ms −92 dB, 4 ms −12 dB, 5 ms −7 dB).
//!
//! # Use
//!
//! [`Stretch::push`] takes source samples (as many as fit),
//! [`Stretch::pull`] gives output until it needs more source.
//! [`Stretch::pending`] is the source time taken and not played yet: the
//! player's position is what was pushed less this. [`Stretch::end`] lets
//! the rest play out (a track's end, or speed 1× again): it goes on where
//! the output is, so nothing clicks. A gapless track change just pushes the
//! next track's samples.
//!
//! # Memory
//!
//! [`Stretch`] is [`STATE_BYTES`] (4 KiB) with everything in it, plain
//! integers without padding ([`bytemuck::Pod`]): the owner places it in
//! borrowed memory ([`Stretch::place`]) without building it on the stack.

use orpheus_audio::pcm::Fed;

/// Size of a [`Stretch`] (04 §5.1: "4 KiB of state").
pub const STATE_BYTES: usize = 4096;
/// Bytes of [`Stretch`] that are not samples.
const CTL_BYTES: usize = 60;
/// `i16` samples of source kept.
const SAMPLES: usize = (STATE_BYTES - CTL_BYTES) / 2;

/// Output between two decisions, ms (shorter below 0.82×, [`Plan::new`]).
pub const HOP_MS: u32 = 17;
/// Cross-fade between two pieces, ms.
pub const OVERLAP_MS: u32 = 3;
/// The furthest a piece starts after its nominal place, ms (less where the
/// 4 KiB hold less: 48 kHz stereo).
pub const SEEK_MS: u32 = 18;

/// The level is looked at in blocks of this many ms.
const ONSET_MS: u32 = 1;
/// A block this many times louder than any lately is an onset (the memory
/// fades by 1/16 a block, so a low voice's own pulses, 12 ms apart, are
/// none) …
const ONSET_RISE: u32 = 3;
/// … if it is above this (the peak of |left| + |right|, ≈ −42 dBFS).
const ONSET_FLOOR: u32 = 500;
/// Onsets remembered: more than fit the buffer.
const ONSETS: usize = 4;
/// No onset, or one long gone.
const NO_ONSET: i16 = i16::MIN;

/// Speeds, in percent of the source's.
pub const SPEED_MIN: u16 = 50;
pub const SPEED_MAX: u16 = 200;
/// The source's own speed: no stretch is needed.
pub const SPEED_ONE: u16 = 100;

/// The highest rate the state is laid out for (above it the chain has
/// decimated).
pub const RATE_MAX: u32 = 48_000;

/// Frames of each part of a hop, for one format and speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// Frames the buffer holds.
    pub cap: usize,
    /// Output frames of a hop.
    pub hop: usize,
    /// Frames of the cross-fade.
    pub overlap: usize,
    /// Offsets searched: 0 ..= seek.
    pub seek: usize,
}

impl Plan {
    /// The plan for `rate` (≤ [`RATE_MAX`]), `channels` (1 or 2) and
    /// `speed` percent.
    #[must_use]
    pub const fn new(rate: u32, channels: usize, speed: u16) -> Self {
        let cap = if channels == 2 { SAMPLES / 2 } else { SAMPLES };
        let overlap = (rate * OVERLAP_MS / 1000) as usize;
        // Slower than ¾, a shorter hop: what is played again (`back`) stays
        // within an overlap.
        let mut hop = (rate * HOP_MS / 1000) as usize;
        if speed < SPEED_ONE {
            let most = overlap * 100 / (SPEED_ONE - speed) as usize;
            if most < hop {
                hop = most;
            }
        }
        // Behind the search range stay: the continuation (`overlap`) when
        // the source is skipped, the source to be played again when it is
        // repeated.
        let advance = hop * speed as usize / 100;
        let back = hop.saturating_sub(advance);
        let behind = if back > overlap { back } else { overlap };
        // One frame for the carried remainder of the advance.
        let room = cap.saturating_sub(overlap + behind + 1);
        let most = (rate * SEEK_MS / 1000) as usize;
        Self { cap, hop, overlap, seek: if room < most { room } else { most } }
    }
}

/// Every how many frames the first search looks (offsets and samples).
#[must_use]
pub(crate) const fn coarse(rate: u32) -> usize {
    if rate >= 32_000 {
        4
    } else if rate >= 16_000 {
        2
    } else {
        1
    }
}

/// What the output is doing.
const IDLE: u8 = 0;
/// Choosing the next piece (waits for the search range).
const CHOOSE: u8 = 1;
/// Playing the hop.
const PLAY: u8 = 2;
/// Playing what is left ([`Stretch::end`]).
const DRAIN: u8 = 3;

/// The time stretch. See the module documentation.
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Stretch {
    rate: u32,
    /// Percent of a source frame the nominal place is past `at`.
    frac: u32,
    /// Source frames to drop before the next one is kept (the gap jumped
    /// over at more than twice an overlap's speed-up).
    skip: u32,
    /// Hops that needed a cut (diagnostics and tests).
    cuts: u32,
    /// Nominal start of this hop (below 0 once it is played and dropped).
    at: i32,
    /// The piece played: `buf[piece + i]` is output frame `i`.
    piece: i32,
    /// What `piece` is faded from: `buf[from + i]` for `i < fade`.
    from: i32,
    /// Valid frames in `buf`.
    len: u16,
    /// Output frame of the hop.
    i: u16,
    /// Length of the cross-fade of this hop (0: none).
    fade: u16,
    speed: u16,
    /// The speed asked for: taken up at the next hop.
    want: u16,
    ch: u8,
    state: u8,
    /// [`Stretch::end`] was called.
    ending: u8,
    /// The next place in `onsets`.
    slot: u8,
    /// Places in `buf` where the level rose suddenly.
    onsets: [i16; ONSETS],
    _pad: [u8; 2],
    /// The level lately, and the peak and the frames of the block so far.
    env: u32,
    block: u16,
    blk_n: u16,
    buf: [i16; SAMPLES],
}

const _: () = assert!(core::mem::size_of::<Stretch>() == STATE_BYTES);
// The offsets above fit `u16`, and every plan leaves a search range of at
// least 8 ms.
const _: () = {
    assert!(SAMPLES < u16::MAX as usize);
    let rates = [8_000u32, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000];
    let mut r = 0;
    while r < rates.len() {
        let mut ch = 1;
        while ch <= 2 {
            let mut s = SPEED_MIN;
            while s <= SPEED_MAX {
                assert!(Plan::new(rates[r], ch, s).seek >= (rates[r] * 8 / 1000) as usize);
                s += 1;
            }
            ch += 1;
        }
        r += 1;
    }
};

impl Default for Stretch {
    fn default() -> Self {
        Self::new()
    }
}

impl Stretch {
    /// Idle ([`Stretch::set_format`] before use). All bytes zero will do as
    /// well.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            rate: 0,
            frac: 0,
            skip: 0,
            cuts: 0,
            at: 0,
            piece: 0,
            from: 0,
            len: 0,
            i: 0,
            fade: 0,
            speed: 0,
            want: 0,
            ch: 0,
            state: IDLE,
            ending: 0,
            slot: 0,
            onsets: [NO_ONSET; ONSETS],
            _pad: [0; 2],
            env: 0,
            block: 0,
            blk_n: 0,
            buf: [0; SAMPLES],
        }
    }

    /// Whether this can stretch `rate` and `channels`.
    #[must_use]
    pub const fn takes(rate: u32, channels: usize) -> bool {
        rate >= 8_000 && rate <= RATE_MAX && (channels == 1 || channels == 2)
    }

    /// Set up for a stream; the same format as before keeps everything (a
    /// gapless track change). False (and idle) for a format it does not
    /// take.
    pub fn set_format(&mut self, rate: u32, channels: usize) -> bool {
        if !Self::takes(rate, channels) {
            self.ch = 0;
            self.reset();
            return false;
        }
        if self.rate != rate || usize::from(self.ch) != channels {
            self.rate = rate;
            self.ch = channels as u8;
            self.reset();
        }
        true
    }

    /// The state in `mem` (its last [`STATE_BYTES`] at a multiple of 4), as
    /// it is there: a new one needs [`Stretch::clear`] first. `None`: `mem`
    /// is too short.
    #[must_use]
    pub fn place(mem: &mut [u8]) -> Option<&mut Stretch> {
        let at = mem.len().checked_sub(STATE_BYTES)?;
        let off = (mem.as_ptr() as usize + at) % 4;
        bytemuck::try_from_bytes_mut(mem.get_mut(at.checked_sub(off)?..)?.get_mut(..STATE_BYTES)?).ok()
    }

    /// As [`Stretch::new`], in place.
    pub fn clear(&mut self) {
        self.rate = 0;
        self.ch = 0;
        self.want = SPEED_ONE;
        self.speed = SPEED_ONE;
        self.reset();
    }

    /// The speed in percent of the source's ([`SPEED_MIN`] …
    /// [`SPEED_MAX`]), from the next hop on.
    pub fn set_speed(&mut self, percent: u16) {
        self.want = percent.clamp(SPEED_MIN, SPEED_MAX);
    }

    /// The speed asked for.
    #[must_use]
    #[allow(clippy::misnamed_getters)] // `speed` is the one of the piece now playing.
    pub fn speed(&self) -> u16 {
        self.want
    }

    /// Forget the source held (a seek, a new track that is not gapless).
    pub fn reset(&mut self) {
        self.frac = 0;
        self.skip = 0;
        self.len = 0;
        self.at = 0;
        self.piece = 0;
        self.from = 0;
        self.i = 0;
        self.fade = 0;
        self.state = IDLE;
        self.ending = 0;
        self.onsets = [NO_ONSET; ONSETS];
        self.env = 0;
        self.block = 0;
        self.blk_n = 0;
    }

    /// The channels set last (0: none).
    #[must_use]
    pub fn channels(&self) -> u8 {
        self.ch
    }

    /// At 1× and past the last cut: what is held is the source as it is, so
    /// [`Stretch::end`] now plays it out and the source goes on unstretched
    /// without a seam.
    #[must_use]
    pub fn is_plain(&self) -> bool {
        self.state == PLAY && self.want == SPEED_ONE && self.speed == SPEED_ONE && self.i >= self.fade
    }

    /// No source is held: nothing would come out.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state == IDLE && self.len == 0
    }

    /// Hops joined with a cross-fade since the last call.
    pub fn take_cuts(&mut self) -> u32 {
        core::mem::take(&mut self.cuts)
    }

    fn plan(&self) -> Plan {
        Plan::new(self.rate, usize::from(self.ch.max(1)), self.speed)
    }

    /// Source frames taken and not played yet, on the exact time line (the
    /// nominal place, not the piece's). Negative while a gap is jumped over
    /// that has not been pushed.
    #[must_use]
    pub fn pending(&self) -> i32 {
        let (len, skip) = (i32::from(self.len), self.skip as i32);
        match self.state {
            PLAY => {
                let played = (u32::from(self.i) * u32::from(self.speed) + self.frac) / 100;
                len - skip - self.at - played as i32
            }
            DRAIN => len - self.piece,
            _ => len - skip - self.at,
        }
    }

    /// No more source follows: [`Stretch::pull`] plays what is held to its
    /// end. A later [`Stretch::push`] starts afresh once it is empty.
    pub fn end(&mut self) {
        self.ending = 1;
    }

    /// Take source samples (interleaved); returns how many were taken (whole
    /// frames). Fewer than given: pull first.
    pub fn push(&mut self, s: &[i16]) -> usize {
        let ch = usize::from(self.ch);
        if ch == 0 || self.ending != 0 {
            return 0;
        }
        let frames = s.len() / ch;
        let cap = SAMPLES / ch;
        // Room first: it may open a gap to drop.
        if frames > cap - usize::from(self.len) {
            self.compact();
        }
        let drop = frames.min(self.skip as usize);
        self.skip -= drop as u32;
        let n = (frames - drop).min(cap - usize::from(self.len));
        let (a, b) = (usize::from(self.len) * ch, drop * ch);
        if let (Some(d), Some(s)) = (self.buf.get_mut(a..a + n * ch), s.get(b..b + n * ch)) {
            d.copy_from_slice(s);
        }
        if let Some(s) = s.get(..(drop + n) * ch) {
            self.listen(s, ch, i32::from(self.len) - drop as i32);
        }
        self.len += n as u16;
        (drop + n) * ch
    }

    /// Note the onsets in source frames that go to `buf[at..]` (below
    /// `buf[len]`: to be dropped).
    fn listen(&mut self, s: &[i16], ch: usize, at: i32) {
        let block = (self.rate * ONSET_MS / 1000).max(1) as u16;
        let frames = s.len() / ch;
        let mut i = 0;
        while i < frames {
            let n = frames.min(i + usize::from(block - self.blk_n)) - i;
            // Every other sample is enough for a peak over 1 ms.
            let part = s.get(i * ch..(i + n) * ch).unwrap_or(&[]);
            let mut peak = u32::from(self.block);
            if ch == 2 {
                for f in part.as_chunks::<2>().0.iter().step_by(2) {
                    peak = peak.max((u32::from(f[0].unsigned_abs()) + u32::from(f[1].unsigned_abs())) / 2);
                }
            } else {
                for v in part.iter().step_by(2) {
                    peak = peak.max(u32::from(v.unsigned_abs()));
                }
            }
            i += n;
            self.blk_n += n as u16;
            if self.blk_n < block {
                self.block = peak as u16;
                break;
            }
            let start = at + i as i32 - i32::from(block);
            if peak > ONSET_FLOOR && peak > self.env * ONSET_RISE && start >= i32::from(self.len) {
                if let Some(o) = self.onsets.get_mut(usize::from(self.slot) % ONSETS) {
                    *o = start as i16;
                }
                self.slot = (self.slot + 1) % ONSETS as u8;
            }
            self.env = peak.max(self.env - self.env.div_ceil(16));
            self.block = 0;
            self.blk_n = 0;
        }
    }

    /// An onset in `buf[from..to]`: the first.
    fn onset(&self, from: i32, to: i32) -> Option<i32> {
        self.onsets.iter().map(|&o| i32::from(o)).filter(|o| (from..to).contains(o)).min()
    }

    /// Whether the cut due now waits for an onset it would skip (`from`
    /// before `at`) or repeat (`from` after the search range), and the
    /// time owed is not too much yet.
    fn guards(&self, p: &Plan) -> bool {
        let (hop, seek, o) = (p.hop as i32, p.seek as i32, p.overlap as i32);
        if self.ending != 0 {
            false
        } else if self.from < self.at {
            let to = (self.at + seek).min(self.from + hop + o - o / 2);
            self.at - self.from <= 2 * hop && self.onset(self.from - o, to).is_some()
        } else {
            self.from - self.at <= 2 * seek && self.onset(self.from - seek - o, self.from).is_some()
        }
    }

    /// Make output (interleaved); returns the samples written. Fewer than
    /// `out` holds: it needs more source ([`Stretch::push`]), or it is at
    /// its end ([`Stretch::end`]).
    pub fn pull(&mut self, out: &mut [i16]) -> usize {
        let ch = usize::from(self.ch);
        if ch == 0 {
            return 0;
        }
        let want = out.len() / ch;
        let mut done = 0;
        while done < want {
            match self.state {
                IDLE | CHOOSE => {
                    if !self.choose() {
                        break;
                    }
                }
                _ => {
                    let n = self.play(&mut out[done * ch..want * ch]);
                    if n == 0 {
                        break;
                    }
                    done += n;
                }
            }
        }
        done * ch
    }

    /// The next piece. False: more source is needed.
    fn choose(&mut self) -> bool {
        self.speed = self.want.clamp(SPEED_MIN, SPEED_MAX);
        let p = self.plan();
        let len = usize::from(self.len);
        if self.state == IDLE {
            // The first piece: from the start, nothing to join it to.
            if len == 0 {
                self.ending = 0;
                return false;
            }
            self.piece = self.at;
            self.fade = 0;
            self.i = 0;
            self.state = PLAY;
            return true;
        }
        // The continuation of the piece before, which ended at `from`.
        self.i = 0;
        let seek = p.seek as i32;
        if self.from >= self.at && self.from <= self.at + seek {
            self.go_on();
            return true;
        }
        let from = self.from.max(0) as usize;
        let skipping = self.from < self.at;
        // What a cut would skip or repeat must have come to be judged.
        let judged = len >= from + if skipping { p.hop } else { 0 } + p.overlap;
        if self.skip == 0 && judged && self.guards(&p) {
            self.go_on();
            return true;
        }
        // A cut jumps at least an overlap (right next to the continuation
        // everything is alike, and nothing gained), back no further than
        // the buffer holds (what was owed for an onset may lie further).
        let o = p.overlap as i32;
        let (at, lo, hi) = if skipping {
            (self.at.max(0) as usize, self.at.max(self.from + o), self.at + seek)
        } else {
            (0, self.at.max(self.from - seek - o), (self.at + seek).max(self.from - seek).min(self.from - o))
        };
        if self.skip == 0 && len as i32 >= hi.max(self.from) + o {
            self.piece = self.search(from, lo.max(0) as usize, hi.max(0) as usize, &p) as i32;
        } else if self.ending == 0 {
            return false;
        } else if !skipping {
            // The end is near: the rest goes on from where the output is.
            self.piece = self.from;
            self.state = DRAIN;
            return true;
        } else {
            // The end is near and the gap may be gone already: over to the
            // nominal place, or to silence where the source has ended.
            self.skip = 0;
            let ch = usize::from(self.ch);
            let to = (at + p.overlap).min(p.cap).max(len);
            self.buf[len * ch..to * ch].fill(0);
            self.len = to as u16;
            self.piece = at as i32;
        }
        self.fade = p.overlap as u16;
        self.cuts = self.cuts.wrapping_add(1);
        self.state = PLAY;
        true
    }

    /// The piece before goes on for another hop.
    fn go_on(&mut self) {
        self.piece = self.from;
        self.fade = 0;
        self.state = PLAY;
    }

    /// The place in `lo ..= hi` whose overlap looks most like the one at
    /// `from`.
    #[inline(never)]
    fn search(&self, from: usize, lo: usize, mut hi: usize, p: &Plan) -> usize {
        // Skipping, the offset shrinks hop by hop until the next cut, and
        // grows when repeating: among equals the one furthest from the next
        // cut (a period of a steady tone looks like every other).
        let down = from < lo;
        // Skipping stops before an onset in the range.
        if down && let Some(t) = self.onset((lo + p.overlap) as i32, hi as i32) {
            hi = t as usize - p.overlap;
        }
        let step = coarse(self.rate);
        let c = self.scan(from, (lo, hi), p.overlap, step, step, down);
        if step == 1 {
            return c;
        }
        // Around it frame by frame, every second frame compared.
        let near = (c.saturating_sub(step - 1).max(lo), (c + step - 1).min(hi));
        self.scan(from, near, p.overlap, 1, step / 2, down)
    }

    /// The best of every `by`-th place in `lo ..= hi` (from `hi` down when
    /// `down`), every `stride`-th frame of the overlap `o` compared.
    ///
    /// How alike two pieces `a` and `b` are is twice their correlation less
    /// the energy of `b`: the energy of `a` less that of their difference,
    /// so the most is `a`'s own energy, when they are equal. Against the
    /// normalised correlation it needs no division and tells pieces of the
    /// same shape but another level apart.
    fn scan(
        &self,
        from: usize,
        (lo, hi): (usize, usize),
        o: usize,
        by: usize,
        stride: usize,
        down: bool,
    ) -> usize {
        let ch = usize::from(self.ch);
        // Whole strides only.
        let n = o / stride;
        let piece = |at: usize| self.buf.get(at * ch..(at + n * stride) * ch).unwrap_or(&[]);
        let old = piece(from);
        // Not a function pointer: `xtask stack` follows direct calls only.
        let dot = |a: &[i16], b: &[i16]| match (ch, stride) {
            (1, 1) => dot::<1, 1>(a, b),
            (1, 2) => dot::<1, 2>(a, b),
            (1, _) => dot::<1, 4>(a, b),
            (_, 1) => dot::<2, 2>(a, b),
            (_, 2) => dot::<2, 4>(a, b),
            _ => dot::<2, 8>(a, b),
        };
        // A later hill must be this much more alike than an earlier one.
        let margin = dot(old, old) / MARGIN;
        let mut best = (if down { hi } else { lo }, i64::MIN);
        // The place before was the best: the same hill still rises (to its
        // top, without the margin: stopping short of it made every cut a
        // little early and a 100 Hz tone 11 cents sharp at 2×).
        let mut rising = true;
        // The energy of `b` moves along with the place when the frames
        // compared are the same ones.
        let mut e = 0i64;
        for k in 0..=(hi.saturating_sub(lo)) / by {
            let at = if down { hi - k * by } else { lo + k * by };
            let b = piece(at);
            if k == 0 || by != stride {
                e = dot(b, b);
            } else {
                // Frames compared: at, at + stride, … (n of them).
                let end = at + n * stride;
                let (new, gone) = if down { (at, end) } else { (end - stride, at - stride) };
                e += self.energy(new) - self.energy(gone);
            }
            let v = 2 * dot(old, b) - e;
            if v > if rising { best.1 } else { best.1 + margin } {
                best = (at, v);
                rising = true;
            } else {
                if k == 1 {
                    // Falling from the edge of the range: the edge is no
                    // hill's top, so it gets no preference.
                    best.1 -= margin;
                }
                rising = false;
            }
        }
        best.0
    }

    /// The energy of frame `i`.
    fn energy(&self, i: usize) -> i64 {
        let ch = usize::from(self.ch);
        let f = self.buf.get(i * ch..(i + 1) * ch).unwrap_or(&[]);
        f.iter().map(|&v| i64::from(i32::from(v) * i32::from(v))).sum()
    }

    /// Play on; returns the frames written (0: more source is needed, or
    /// the hop or the rest is over and nothing was left of it).
    fn play(&mut self, out: &mut [i16]) -> usize {
        let ch = usize::from(self.ch);
        let room = out.len() / ch;
        let len = usize::from(self.len);
        if self.state == DRAIN {
            let at = self.piece.max(0) as usize;
            let n = room.min(len.saturating_sub(at));
            out[..n * ch].copy_from_slice(&self.buf[at * ch..(at + n) * ch]);
            self.piece += n as i32;
            if at + n >= len {
                self.reset();
            }
            return n;
        }
        let hop = self.plan().hop;
        let i = usize::from(self.i);
        let fade = usize::from(self.fade);
        let src = (self.piece + i as i32).max(0) as usize;
        let mut n = room.min(hop - i).min(len.saturating_sub(src));
        if n == 0 {
            if self.ending == 0 {
                return 0;
            }
            // The end is inside this hop.
            self.reset();
            return 0;
        }
        let new = &self.buf[src * ch..(src + n) * ch];
        if i < fade {
            n = n.min(fade - i);
            let a = (self.from + i as i32).max(0) as usize;
            let old = &self.buf[a * ch..(a + n) * ch];
            let step = 32768 / fade as i32;
            let mut w = i as i32 * step + step / 2;
            for ((o, a), b) in out.chunks_exact_mut(ch).zip(old.chunks_exact(ch)).zip(new.chunks_exact(ch)) {
                for ((o, &a), &b) in o.iter_mut().zip(a).zip(b) {
                    let (a, b) = (i32::from(a), i32::from(b));
                    *o = ((a * (32768 - w) + b * w + 16384) >> 15) as i16;
                }
                w += step;
            }
        } else {
            out[..n * ch].copy_from_slice(new);
        }
        self.i += n as u16;
        if usize::from(self.i) == hop {
            self.next_hop(hop);
        }
        n
    }

    /// The hop is played: the nominal place moves on.
    fn next_hop(&mut self, hop: usize) {
        self.from = self.piece + hop as i32;
        let adv = hop as u32 * u32::from(self.speed) + self.frac;
        self.frac = adv % 100;
        self.at += (adv / 100) as i32;
        self.i = 0;
        self.state = CHOOSE;
    }

    /// Drop the source nothing needs any more, moving the rest down.
    fn compact(&mut self) {
        let ch = usize::from(self.ch);
        let len = usize::from(self.len);
        match self.state {
            CHOOSE => {
                let p = self.plan();
                let o = p.overlap;
                let (from, at) = (self.from.max(0) as usize, self.at.max(0) as usize);
                if self.from >= self.at {
                    // As far back as `choose` looks.
                    self.shift(from.saturating_sub(p.seek + o).max(at).min(from).min(len));
                } else if from + o < at && len >= from + p.hop + o && !self.guards(&p) {
                    // The continuation to the front, the search range right
                    // after it, the gap between them dropped (what of it
                    // has not come yet, as it comes).
                    self.buf.copy_within(from * ch..(from + o) * ch, 0);
                    if len > at {
                        self.buf.copy_within(at * ch..len * ch, o * ch);
                        self.len = (o + len - at) as u16;
                    } else {
                        self.skip += (at - len) as u32;
                        self.len = o as u16;
                    }
                    for x in &mut self.onsets {
                        *x = if i32::from(*x) >= self.at { *x - (at - o) as i16 } else { NO_ONSET };
                    }
                    self.from = 0;
                    self.at = o as i32;
                } else {
                    self.shift(from.min(at).min(len));
                }
            }
            PLAY => {
                let i = i32::from(self.i);
                let mut keep = self.piece + i;
                if self.i < self.fade {
                    keep = keep.min(self.from + i);
                }
                // Where the next hop's search starts, if behind.
                let p = self.plan();
                let next = self.at + (p.hop as u32 * u32::from(self.speed) / 100) as i32;
                let next = next.max(self.piece + p.hop as i32 - (p.seek + p.overlap) as i32);
                self.shift((keep.min(next).max(0) as usize).min(len));
            }
            DRAIN => self.shift((self.piece.max(0) as usize).min(len)),
            _ => {}
        }
    }

    /// Move the buffer down by `n` frames.
    fn shift(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        let ch = usize::from(self.ch);
        self.buf.copy_within(n * ch..usize::from(self.len) * ch, 0);
        self.len -= n as u16;
        self.at -= n as i32;
        self.piece -= n as i32;
        self.from -= n as i32;
        for x in &mut self.onsets {
            *x = x.saturating_sub(n as i16);
        }
    }
}

/// The preference of the search, as a fraction of the overlap's energy.
const MARGIN: i64 = 64;

/// The sum of the products of `a` and `b`, over the first `CH` samples of
/// every `N`. Two samples are loaded as one word (`ldr`, `ldr`, `smlalbb`,
/// `smlaltt` on the Cortex-M4).
#[inline(never)]
fn dot<const CH: usize, const N: usize>(a: &[i16], b: &[i16]) -> i64 {
    let word = |x: &[i16; N]| -> i32 {
        let hi = if CH == 2 { x[CH - 1] } else { 0 };
        i32::from(x[0]) & 0xFFFF | i32::from(hi) << 16
    };
    let mut s = 0i64;
    for (x, y) in a.as_chunks::<N>().0.iter().zip(b.as_chunks::<N>().0) {
        let (x, y) = (word(x), word(y));
        s += i64::from(i32::from(x as i16) * i32::from(y as i16));
        if CH == 2 {
            s += i64::from((x >> 16) * (y >> 16));
        }
    }
    s
}

/// What [`Tempo`] feeds from and to (the firmware's block writer, the
/// simulator's engine).
pub trait TempoSink {
    /// The block's samples from `from` on through the DSP chain as 16-bit
    /// samples at the output rate into `dst`
    /// ([`crate::Chain::process_to16`]): the samples used (0: the block is
    /// over) and those written.
    fn source(&mut self, from: usize, dst: &mut [i16]) -> (usize, usize);
    /// A piece of output before its frames are written (what is not to be
    /// stretched is mixed here: speech, the key click).
    fn piece(&mut self, s: &mut [i16]);
    /// One frame. True: wait for room before the next one.
    fn frame(&mut self, f: &[i16]) -> bool;
}

/// Feeds one decoder block through a [`Stretch`] to the output, in the
/// manner of `orpheus_audio::pcm::Feeder` (which it stands in for while the
/// speed is not 1×): the scratch's first third holds processed source, the
/// rest a piece of output. Slower than 1× a block makes more output than it
/// has samples, so the scratch bounds the piece, not the block.
///
/// The scratch must keep its contents between the calls for one block.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tempo {
    /// Samples of the block taken so far.
    next: usize,
    /// Processed source in the scratch, and how much of it is taken.
    got: usize,
    used: usize,
    /// Output in the scratch, and how much of it is written.
    have: usize,
    at: usize,
}

impl Tempo {
    /// At the start of a block.
    #[must_use]
    pub const fn new() -> Self {
        Self { next: 0, got: 0, used: 0, have: 0, at: 0 }
    }

    /// Go on until the block is over ([`Fed::Done`]) or the sink wants to
    /// wait ([`Fed::Wait`]: call again after it).
    pub fn run(&mut self, s: &mut Stretch, scratch: &mut [i16], sink: &mut impl TempoSink) -> Fed {
        let ch = usize::from(s.ch.max(1));
        let (src, out) = scratch.split_at_mut(scratch.len() / 3 / 2 * 2);
        loop {
            while let Some(f) = out.get(self.at..self.at + ch).filter(|_| self.at + ch <= self.have) {
                self.at += ch;
                if sink.frame(f) {
                    return Fed::Wait;
                }
            }
            self.have = s.pull(out);
            self.at = 0;
            if let Some(o) = out.get_mut(..self.have).filter(|o| !o.is_empty()) {
                sink.piece(o);
                continue;
            }
            if self.used >= self.got {
                let (used, made) = sink.source(self.next, src);
                if used == 0 {
                    return Fed::Done;
                }
                self.next += used;
                self.got = made.min(src.len());
                self.used = 0;
            }
            let part = src.get(self.used..self.got).unwrap_or(&[]);
            let took = s.push(part);
            self.used += took;
            if took == 0 && !part.is_empty() {
                // Cannot be (an empty `pull` means there is room): rather
                // lose a piece than never return.
                self.used = self.got;
            }
        }
    }
}
