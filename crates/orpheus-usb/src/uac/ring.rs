//! The playback ring between the packets and the DAC. The DAC's DMA goes
//! round it for ever; packets are written ahead of it.
//!
//! What the DAC has played is silenced at once, so when the computer stops
//! sending, the DAC runs into silence instead of repeating the ring. Hosts
//! do stop: pauses of 75 ms were measured on a busy one (UAC-0), nine
//! times what the ring holds. So [`Player`] mends both ends without a
//! click:
//!
//! * **running dry**: what is left is faded out before the DAC reaches its
//!   end; with the next packet the ring is filled to its target again
//!   and the sound faded in;
//! * **too full**: the newest sound is faded out and packets are dropped
//!   until the ring is down to its target, then faded in.
//!
//! Both are counted, except a dry spell of over half a second: that is a
//! computer that paused, not a gap in the sound.
//!
//! The player's own sounds (the monitor, an alarm, the screen reader) are
//! added right ahead of the DAC ([`Player::lay`]), over the computer's at a
//! level of its own ([`Player::level`]). The level is applied by
//! [`Player::poll`], thus with every packet: a player busy elsewhere cannot
//! let a stretch of the computer's sound through at another level.

use core::cell::Cell;

use super::convert::Playback;
use super::{MAX_FRAMES, Version, Width};

/// Up to two stretches of the ring, `(first frame, frames)`: the second is
/// what wraps to the start.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Spans(pub [(u32, u32); 2]);

impl Spans {
    #[must_use]
    pub const fn frames(&self) -> u32 {
        self.0[0].1 + self.0[1].1
    }

    /// Every frame's place in the ring, in order.
    #[must_use]
    #[inline(always)]
    pub const fn places(self) -> Places {
        Places(self)
    }
}

/// See [`Spans::places`]. (A type of its own and not `flat_map`, whose
/// `next` was one function for the packet handler and for thread mode: the
/// handler is an overlay in the firmware, [`Player::poll`].)
pub struct Places(Spans);

impl Iterator for Places {
    type Item = usize;

    #[inline(always)]
    fn next(&mut self) -> Option<usize> {
        let [a, b] = &mut self.0.0;
        if a.1 == 0 {
            *a = core::mem::take(b);
        }
        let at = a.0;
        a.1 = a.1.checked_sub(1)?;
        a.0 += 1;
        Some(at as usize)
    }
}

/// `x` round a ring of `len`. No way to panic: the USB interrupt runs all
/// of this, and what it can reach has to be resident, panics too.
pub(super) const fn wrap(x: u32, len: u32) -> u32 {
    match x.checked_rem(len) {
        Some(x) => x,
        None => 0,
    }
}

/// Fill accounting of a ring of `len` frames.
#[derive(Clone, Debug)]
pub struct Ring {
    len: u32,
    target: u32,
    /// Next frame written, next frame the DAC plays.
    w: u32,
    r: u32,
    /// Frames written and not played; below 0 the DAC is ahead.
    fill: i32,
    played: u32,
}

/// Frames kept free between the write position and the DAC: more than one
/// packet, for a reading of the DAC's position is a moment old.
pub const GUARD: u32 = 64;

impl Ring {
    /// A ring of `len` frames, kept at `target` frames of sound. The write
    /// position starts `target` ahead of the DAC: a stream begins with that
    /// much silence.
    #[must_use]
    pub const fn new(len: u32, target: u32) -> Self {
        Self { len, target, w: wrap(target, len), r: 0, fill: target as i32, played: 0 }
    }

    const fn spans(&self, from: u32, n: u32) -> Spans {
        let to_end = self.len - from;
        let a = if n < to_end { n } else { to_end };
        Spans([(from, a), (0, n - a)])
    }

    /// The write position goes back to `target` ahead of the DAC.
    pub const fn refill(&mut self) {
        self.w = wrap(self.r + self.target, self.len);
        self.fill = self.target as i32;
    }

    /// The DAC is at frame `pos` of the ring. Must be called more than once
    /// per round. Returns the part just played.
    #[inline(always)]
    pub fn played_to(&mut self, pos: u32) -> Spans {
        let pos = wrap(pos, self.len);
        let d = wrap(pos + self.len - self.r, self.len);
        let s = self.spans(self.r, d);
        self.r = pos;
        self.played = self.played.wrapping_add(d);
        // Bounded, however long nobody writes.
        self.fill = (self.fill - d as i32).max(-(self.len as i32));
        s
    }

    /// `n` frames more keep their distance from the DAC.
    #[must_use]
    pub const fn fits(&self, n: u32) -> bool {
        self.fill >= 0 && self.fill as u32 + n <= self.len - GUARD
    }

    /// Where the next `n` frames go ([`Ring::fits`]).
    pub const fn write(&mut self, n: u32) -> Spans {
        let s = self.spans(self.w, n);
        self.w = wrap(self.w + n, self.len);
        self.fill += n as i32;
        s
    }

    /// The newest `n` frames.
    #[must_use]
    pub const fn newest(&self, n: u32) -> Spans {
        self.spans(wrap(self.w + self.len - n, self.len), n)
    }

    /// Frames waiting for the DAC.
    #[must_use]
    pub const fn fill(&self) -> i32 {
        self.fill
    }
    /// The next frame to be written.
    #[must_use]
    pub const fn write_at(&self) -> u32 {
        self.w
    }
    /// Frames the DAC has played (wrapping): the feedback's input.
    #[must_use]
    pub const fn played(&self) -> u32 {
        self.played
    }
}

/// Length of the fades: 2 ms at 48 kHz.
pub const FADE: u32 = 96;
/// Frames next to the DAC left alone: its position is a moment old.
const LATE: u32 = 24;
/// With this little left the ring is running dry: enough to fade even when
/// the last look at it was a millisecond ago.
const LOW: i32 = (FADE + LATE + 48) as i32;
/// Frames of silence after which a stop was a pause, not a gap.
const PAUSE: u32 = 24_000;

/// How far ahead of the DAC [`Player::lay`] adds: 3 ms, less than the
/// sound is ever ahead while the ring runs.
pub const LEAD: u32 = 144;
const _: () = assert!((LEAD as i32) < LOW);

/// The computer's sound as it is ([`Player::level`], Q16).
pub const FULL: u32 = 0x1_0000;

/// Smallest target that leaves room for the fades and a late packet.
pub const MIN_TARGET: u32 = 2 * LOW as u32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// No packet yet, or the stream was closed.
    Idle,
    Running,
    /// Ran dry when [`Ring::played`] was this.
    Dry(u32),
    /// Dropping packets until the ring is down to its target.
    Full,
}

/// The playback side over the DAC's ring: one word a frame, left in the
/// low half.
#[derive(Debug)]
pub struct Player<'m> {
    mem: &'m [Cell<u32>],
    pub ring: Ring,
    convert: Playback,
    state: State,
    /// Frames of the running fade-in done ([`FADE`]: none is running).
    faded: u32,
    /// Times the ring ran dry and went on, times it was too full.
    pub dry: u32,
    pub overfull: u32,
    /// Largest samples since they were last taken, left and right.
    pub peak: [i16; 2],
    /// Frames of the ring, counted as [`Ring::played`], that
    /// [`Player::lay`] has done, and what it added to the last ones.
    laid_to: u32,
    laid: [i16; LEAD as usize],
    /// The computer's level (Q16): now, where it goes and by how much a
    /// frame, and the frames that have it (counted as `laid_to`).
    level: u32,
    goal: u32,
    step: u32,
    levelled_to: u32,
    /// The first frame at level 0, and the one after the last that
    /// anything was laid over.
    silent_from: u32,
    bare_from: u32,
    /// A packet's samples between conversion and ring (here, not on the
    /// interrupt's stack).
    pcm: [i16; 2 * MAX_FRAMES],
}

/// `f` on both sides of a frame.
fn both(x: u32, f: impl Fn(i32) -> i32) -> u32 {
    let one = |s: u32| f(i32::from(s as u16 as i16)).clamp(-0x8000, 0x7FFF) as u16;
    u32::from(one(x)) | u32::from(one(x >> 16)) << 16
}

/// `x` times `n / FADE`.
fn scale(x: u32, n: u32) -> u32 {
    both(x, |s| s * n as i32 / FADE as i32)
}

impl<'m> Player<'m> {
    /// Over the ring `mem`, silenced; `target` at least [`MIN_TARGET`].
    #[must_use]
    pub fn new(mem: &'m [Cell<u32>], target: u32) -> Self {
        mem.iter().for_each(|c| c.set(0));
        Self {
            mem,
            ring: Ring::new(mem.len() as u32, target.max(MIN_TARGET)),
            convert: Playback::new(),
            state: State::Idle,
            faded: 0,
            dry: 0,
            overfull: 0,
            peak: [0; 2],
            laid_to: 0,
            laid: [0; LEAD as usize],
            level: FULL,
            goal: FULL,
            step: 0,
            levelled_to: 0,
            silent_from: 0,
            bare_from: 0,
            pcm: [0; 2 * MAX_FRAMES],
        }
    }

    fn cell(&self, at: u32) -> Option<&Cell<u32>> {
        self.mem.get(wrap(at, self.mem.len() as u32) as usize)
    }

    /// Fade the newest `n` frames to silence; what was laid over them
    /// stays.
    // Part of its callers (as `apply_level` and `poll`): the packet
    // handler is an overlay in the firmware, which thread mode must not
    // call into, so each side has code of its own.
    #[inline(always)]
    fn fade_out(&self, n: u32) {
        let n = n.min(FADE);
        let (played, over) = (self.ring.played(), self.laid_to.wrapping_sub(self.ring.played()) as i32);
        for (i, at) in self.ring.newest(n).places().enumerate() {
            let ahead = self.ring.fill() - n as i32 + i as i32;
            let laid = if ahead >= 0 && ahead < over {
                self.laid
                    .get(wrap(played.wrapping_add(ahead as u32), LEAD) as usize)
                    .map_or(0, |&v| i32::from(v))
            } else {
                0
            };
            if let (Some(c), Some(k)) = (self.mem.get(at), ((n - 1 - i as u32) * FADE).checked_div(n)) {
                c.set(both(c.get(), |s| (s - laid) * k as i32 / FADE as i32 + laid));
            }
        }
    }

    /// The computer's sound goes to `goal` (Q16, at most [`FULL`]) over
    /// 2 ms, from the first frame on that nothing was laid over.
    pub fn level(&mut self, goal: u32) {
        let goal = goal.min(FULL);
        if goal == self.goal {
            return;
        }
        if self.level == FULL && self.goal == FULL {
            // (Left alone so far.)
            let (played, laid) = (self.ring.played(), self.laid_to);
            self.levelled_to = if laid.wrapping_sub(played) <= LEAD { laid } else { played };
        }
        self.goal = goal;
        self.step = goal.abs_diff(self.level).div_ceil(FADE);
        // Before anything is laid over these frames.
        self.apply_level();
    }

    /// Nothing is on its way to the DAC: the computer's level is 0, and the
    /// last frame before, and the last that anything was laid over, were
    /// played.
    #[must_use]
    pub fn silent(&self) -> bool {
        let past = |f: u32| self.ring.played().wrapping_sub(f).wrapping_sub(LATE) as i32 >= 0;
        self.level == 0 && past(self.silent_from) && past(self.bare_from)
    }

    /// Bring the next [`LEAD`] frames to the computer's level.
    #[inline(always)]
    fn apply_level(&mut self) {
        if self.level == FULL && self.goal == FULL {
            return;
        }
        let played = self.ring.played();
        if self.levelled_to.wrapping_sub(played) > LEAD {
            // Late: the DAC has been there.
            self.levelled_to = played;
        }
        while self.levelled_to.wrapping_sub(played) < LEAD {
            if self.level != self.goal {
                self.level = if self.goal > self.level {
                    self.level.saturating_add(self.step).min(self.goal)
                } else {
                    self.level.saturating_sub(self.step).max(self.goal)
                };
                self.silent_from = self.levelled_to;
            }
            let level = i64::from(self.level);
            if let Some(c) = self.cell(self.ring.r + self.levelled_to.wrapping_sub(played)) {
                c.set(both(c.get(), |s| ((i64::from(s) * level) >> 16) as i32));
            }
            self.levelled_to = self.levelled_to.wrapping_add(1);
        }
    }

    /// The DAC is at frame `pos`. Call at least every 2 ms, packets or
    /// not: silences what was played and catches the ring running dry.
    #[inline(always)]
    pub fn poll(&mut self, pos: u32) {
        for at in self.ring.played_to(pos).places() {
            if let Some(c) = self.mem.get(at) {
                c.set(0);
            }
        }
        if self.state == State::Running && self.ring.fill() <= LOW {
            self.fade_out((self.ring.fill() - LATE as i32).max(0) as u32);
            self.state = State::Dry(self.ring.played());
        }
        self.apply_level();
    }

    /// The computer closed the stream: what is left ends without a click.
    #[inline(never)]
    pub fn close(&mut self) {
        if self.state == State::Running {
            self.fade_out((self.ring.fill() - LATE as i32).max(0) as u32);
        }
        self.state = State::Idle;
    }

    /// A packet of the computer's ([`Player::poll`] first). Returns the
    /// frames it held.
    pub fn packet(&mut self, v: Version, w: Width, bytes: &[u8]) -> u32 {
        let n = (self.convert.convert(v, w, bytes, &mut self.pcm) / 2) as u32;
        if n == 0 {
            return 0;
        }
        match self.state {
            State::Running => {}
            State::Full if self.ring.fill() > self.ring.target as i32 => return n,
            State::Full => self.start(),
            State::Idle => {
                self.ring.refill();
                self.start();
            }
            State::Dry(since) => {
                if self.ring.played().wrapping_sub(since) < PAUSE {
                    self.dry = self.dry.wrapping_add(1);
                }
                self.ring.refill();
                self.start();
            }
        }
        if !self.ring.fits(n) {
            self.fade_out(FADE);
            self.overfull = self.overfull.wrapping_add(1);
            self.state = State::Full;
            return n;
        }
        for (at, f) in self.ring.write(n).places().zip(self.pcm.chunks_exact(2)) {
            for (p, &v) in self.peak.iter_mut().zip(f) {
                *p = (*p).max(v.saturating_abs());
            }
            let mut x = u32::from(f[0] as u16) | u32::from(f[1] as u16) << 16;
            if self.faded < FADE {
                x = scale(x, self.faded);
                self.faded += 1;
            }
            if let Some(c) = self.mem.get(at) {
                c.set(x);
            }
        }
        n
    }

    /// Frames the next [`Player::lay`] takes.
    #[must_use]
    pub fn due(&self) -> u32 {
        let done = self.laid_to.wrapping_sub(self.ring.played());
        if done > LEAD { LEAD } else { LEAD - done }
    }

    /// Add sounds of the player's own to the next [`LEAD`] frames, on both
    /// sides: `next` gives the samples one by one, at the ring's rate, and
    /// gets the computer's level (Q16) for what is to go with it. Call
    /// after [`Player::poll`], as often; works without packets too.
    pub fn lay(&mut self, mut next: impl FnMut(u32) -> i16) {
        let played = self.ring.played();
        // Late (or the first call): what the DAC has played is gone.
        if self.laid_to.wrapping_sub(played) > LEAD {
            self.laid_to = played;
        }
        while self.laid_to.wrapping_sub(played) < LEAD {
            let ahead = self.laid_to.wrapping_sub(played);
            let Some(c) = self.cell(self.ring.r + ahead) else { return };
            let m = next(self.level);
            c.set(both(c.get(), |s| s + i32::from(m)));
            if let Some(l) = self.laid.get_mut(wrap(self.laid_to, LEAD) as usize) {
                *l = m;
            }
            self.laid_to = self.laid_to.wrapping_add(1);
            if m != 0 {
                self.bare_from = self.laid_to;
            }
        }
    }

    fn start(&mut self) {
        self.state = State::Running;
        self.faded = 0;
    }

    /// Frame `at` of the ring, left and right mixed, left-justified (the
    /// loopback source). Played frames are silence.
    #[must_use]
    pub fn mono(&self, at: u32) -> i32 {
        let x = self.cell(at).map_or(0, Cell::get);
        (i32::from(x as u16 as i16) + i32::from((x >> 16) as i16)) << 15
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const LEN: usize = 1024;
    const TARGET: u32 = 384;

    fn mem() -> Vec<Cell<u32>> {
        std::vec![Cell::new(0x5A5A_5A5A); LEN]
    }

    /// `n` frames of a level.
    fn pcm(level: i16, n: usize) -> Vec<u8> {
        level.to_le_bytes().repeat(2 * n)
    }

    /// Plays a millisecond a step and records what the DAC plays.
    struct Bench<'m> {
        p: Player<'m>,
        mem: &'m [Cell<u32>],
        at: usize,
        heard: Vec<i16>,
    }

    impl Bench<'_> {
        fn step(&mut self, packet: Option<&[u8]>) {
            for _ in 0..48 {
                let x = self.mem[self.at].get();
                assert_eq!(x as u16, (x >> 16) as u16, "left and right");
                self.heard.push(x as u16 as i16);
                self.at = (self.at + 1) % LEN;
            }
            self.p.poll(self.at as u32);
            if let Some(b) = packet {
                self.p.packet(Version::Uac2, Width::S16, b);
            }
        }
    }

    fn bench(mem: &[Cell<u32>]) -> Bench<'_> {
        Bench { p: Player::new(mem, TARGET), mem, at: 0, heard: Vec::new() }
    }

    /// Largest jump between neighbouring frames.
    fn jump(x: &[i16]) -> i32 {
        x.windows(2).map(|w| (i32::from(w[1]) - i32::from(w[0])).abs()).max().unwrap_or(0)
    }

    const LEVEL: i16 = 24_000;
    /// A fade's step, and the last frame's.
    const SMOOTH: i32 = LEVEL as i32 / FADE as i32 + 2;

    #[test]
    fn a_steady_stream_is_played_whole() {
        let m = mem();
        let mut b = bench(&m);
        for _ in 0..200 {
            b.step(Some(&pcm(LEVEL, 48)));
        }
        assert_eq!((b.p.dry, b.p.overfull), (0, 0));
        assert_eq!(b.heard[..TARGET as usize], [0; TARGET as usize]);
        assert!(b.heard[600..].iter().all(|&x| x == LEVEL));
        assert!(jump(&b.heard) <= SMOOTH);
    }

    /// The host pauses 75 ms (measured, UAC-0): one gap, no click at
    /// either end, and the stream goes on at its target.
    #[test]
    fn a_dry_ring_fades_refills_and_is_counted() {
        let m = mem();
        let mut b = bench(&m);
        for ms in 0..400 {
            b.step((!(200..275).contains(&ms)).then_some(&pcm(LEVEL, 48)));
        }
        assert_eq!((b.p.dry, b.p.overfull), (1, 0));
        assert!(jump(&b.heard) <= SMOOTH, "{}", jump(&b.heard));
        assert!(b.heard.iter().filter(|&&x| x == 0).count() > 60 * 48, "silence in the gap");
        assert_eq!(*b.heard.last().unwrap(), LEVEL);
        assert!((b.p.ring.fill() - TARGET as i32).abs() <= 48);
    }

    /// Two seconds without a packet are a pause, not a gap.
    #[test]
    fn a_pause_is_not_counted() {
        let m = mem();
        let mut b = bench(&m);
        for ms in 0..2600 {
            b.step((!(200..2200).contains(&ms)).then_some(&pcm(LEVEL, 48)));
        }
        assert_eq!((b.p.dry, b.p.overfull), (0, 0));
        assert!(jump(&b.heard) <= SMOOTH);
    }

    /// Everything the host held back arrives at once: too full once, a
    /// fade, and back to the target.
    #[test]
    fn a_full_ring_fades_drains_and_is_counted() {
        let m = mem();
        let mut b = bench(&m);
        for ms in 0..300 {
            b.step(Some(&pcm(LEVEL, 48)));
            if (100..116).contains(&ms) {
                b.p.packet(Version::Uac2, Width::S16, &pcm(LEVEL, 48));
            }
        }
        assert_eq!((b.p.dry, b.p.overfull), (0, 1));
        assert!(jump(&b.heard) <= SMOOTH, "{}", jump(&b.heard));
        assert_eq!(*b.heard.last().unwrap(), LEVEL);
        assert!((b.p.ring.fill() - TARGET as i32).abs() <= 48, "{}", b.p.ring.fill());
    }

    #[test]
    fn closing_ends_softly_and_opening_starts_over() {
        let m = mem();
        let mut b = bench(&m);
        for ms in 0..200 {
            if ms == 100 {
                b.p.close();
            }
            b.step((!(100..150).contains(&ms)).then_some(&pcm(LEVEL, 48)));
        }
        assert_eq!((b.p.dry, b.p.overfull), (0, 0));
        assert!(jump(&b.heard) <= SMOOTH);
        assert_eq!(*b.heard.last().unwrap(), LEVEL);
    }

    /// The monitor is heard once per sample, with and without packets, and
    /// adds to the computer's sound without clipping over.
    #[test]
    fn the_monitor_mixes_in_once() {
        let m = mem();
        let mut b = bench(&m);
        for ms in 0..300 {
            b.p.lay(|_| 1000);
            b.step((100..200).contains(&ms).then_some(&pcm(LEVEL, 48)));
        }
        let at = |ms: usize| b.heard[ms * 48];
        assert_eq!((at(50), at(150), at(290)), (1000, LEVEL + 1000, 1000));
        assert!(b.heard[..100 * 48].iter().all(|&x| x == 1000), "no frame twice, none left out");
        let mut b = bench(&m);
        for _ in 0..50 {
            b.p.lay(|_| 20_000);
            b.step(Some(&pcm(LEVEL, 48)));
        }
        assert_eq!(*b.heard.last().unwrap(), i16::MAX);
    }

    /// An alarm: its tone alone, whole, with and without packets, then the
    /// computer's sound again.
    #[test]
    fn an_alarm_takes_the_place_of_the_sound() {
        let m = mem();
        let mut b = bench(&m);
        for ms in 0..300 {
            b.p.level(if (100..200).contains(&ms) { 0 } else { FULL });
            if (100..200).contains(&ms) {
                b.p.lay(|_| 1000);
            }
            b.step((50..250).contains(&ms).then_some(&pcm(LEVEL, 48)));
        }
        let at = |ms: usize| b.heard[ms * 48];
        assert_eq!((at(90), at(150), at(220)), (LEVEL, 1000, LEVEL));
        assert!(b.heard[106 * 48..200 * 48].iter().all(|&x| x == 1000));
        assert!(jump(&b.heard) <= 1000 + SMOOTH, "{}", jump(&b.heard));
    }

    /// Regression (2026-12-25, found while the screen reader was added): a
    /// stream that ended or ran dry faded out what was laid over its last
    /// 3 ms as well: a click in the alarm or the monitor.
    #[test]
    fn regress_a_streams_end_cut_into_the_alarm() {
        for close in [false, true] {
            for end in 60..70 {
                let m = mem();
                let mut b = bench(&m);
                for ms in 0..200 {
                    b.p.level(FULL / 2);
                    b.p.lay(|_| 9000);
                    if close && ms == end {
                        b.p.close();
                    }
                    b.step((ms < end).then_some(&pcm(1000, 48)));
                }
                assert!(b.heard[200..].iter().all(|x| (9000..=9501).contains(x)), "{close} {end}");
            }
        }
    }

    /// The loopback source records the computer's sound as it came: without
    /// the player's voice over it, and not lowered under it.
    #[test]
    fn the_loopback_is_what_the_computer_sent() {
        let m = mem();
        let mut b = bench(&m);
        let mut rec = super::super::recorder::Recorder::new(48_000, LEN as u32);
        let mut out = [0i32; 64];
        for ms in 0..400 {
            b.p.level(if ms > 200 { FULL / 8 } else { FULL });
            b.p.lay(|_| if ms > 200 { 5000 } else { 0 });
            b.step(Some(&pcm(LEVEL, 48)));
            let n = rec.packet(b.p.ring.write_at(), |i| b.p.mono(i), &mut out);
            if ms > 20 {
                assert!(out[..n].iter().all(|&x| x == i32::from(LEVEL) << 16), "{ms}: {out:?}");
            }
        }
        assert_eq!(*b.heard.last().unwrap(), LEVEL / 8 + 5000);
    }

    /// Whatever arrives, whenever: inside the ring, nothing repeats.
    #[test]
    fn anything_may_arrive() {
        let m = mem();
        let mut b = bench(&m);
        let mut x = 1u32;
        for _ in 0..50_000 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let bytes = std::vec![x as u8; (x >> 8) as usize % 700];
            let w = if x & 1 << 20 == 0 { Width::S16 } else { Width::S24 };
            match (x >> 24) % 5 {
                0 => {}
                1 => b.p.close(),
                2 => b.p.level(x >> 12),
                3 if x & 1 << 21 == 0 => b.p.lay(|_| x as i16),
                _ => {
                    b.p.packet(Version::Uac2, w, &bytes);
                }
            }
            b.at = (b.at + (x >> 16) as usize % 900) % LEN;
            b.p.poll(b.at as u32);
            assert!(b.p.ring.fill() <= (LEN as u32 - GUARD) as i32);
        }
        for _ in 0..100 {
            b.step(None);
        }
        assert!(b.heard[b.heard.len() - 48..].iter().all(|&s| s == 0));
    }
}
