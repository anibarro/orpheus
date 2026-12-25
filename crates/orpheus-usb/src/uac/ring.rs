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
    pub fn places(self) -> impl Iterator<Item = usize> {
        self.0.into_iter().flat_map(|(at, n)| (at..at + n).map(|i| i as usize))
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

/// How far ahead of the DAC [`Player::monitor`] adds: 3 ms, less than the
/// sound is ever ahead while the ring runs.
pub const LEAD: u32 = 144;
const _: () = assert!((LEAD as i32) < LOW);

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
    /// Frames of the ring, counted as [`Ring::played`], that the monitor
    /// has done.
    monitored: u32,
    /// A packet's samples between conversion and ring (here, not on the
    /// interrupt's stack).
    pcm: [i16; 2 * MAX_FRAMES],
}

/// `x` times `n / FADE`.
fn scale(x: u32, n: u32) -> u32 {
    let one = |s: u32| (i32::from(s as u16 as i16) * n as i32 / FADE as i32) as u16;
    u32::from(one(x)) | u32::from(one(x >> 16)) << 16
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
            monitored: 0,
            pcm: [0; 2 * MAX_FRAMES],
        }
    }

    fn cell(&self, at: u32) -> Option<&Cell<u32>> {
        self.mem.get(wrap(at, self.mem.len() as u32) as usize)
    }

    /// Fade the newest `n` frames to silence.
    fn fade_out(&self, n: u32) {
        let n = n.min(FADE);
        for (i, at) in self.ring.newest(n).places().enumerate() {
            if let (Some(c), Some(k)) = (self.mem.get(at), ((n - 1 - i as u32) * FADE).checked_div(n)) {
                c.set(scale(c.get(), k));
            }
        }
    }

    /// The DAC is at frame `pos`. Call at least every 2 ms, packets or
    /// not: silences what was played and catches the ring running dry.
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
    }

    /// The computer closed the stream: what is left ends without a click.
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

    /// Mix what the microphone heard into the next [`LEAD`] frames, on
    /// both sides: `next` gives its samples one by one, at the ring's rate.
    /// Call after [`Player::poll`], as often; works without packets too.
    pub fn monitor(&mut self, next: impl FnMut() -> i16) {
        self.ahead(true, next);
    }

    /// As [`Player::monitor`], but instead of what the computer plays (an
    /// alarm sounds).
    pub fn over(&mut self, next: impl FnMut() -> i16) {
        self.ahead(false, next);
    }

    fn ahead(&mut self, mix: bool, mut next: impl FnMut() -> i16) {
        let played = self.ring.played();
        // Late (or the first call): what the DAC has played is gone.
        if played.wrapping_sub(self.monitored) as i32 > 0 {
            self.monitored = played;
        }
        while self.monitored.wrapping_sub(played) < LEAD {
            let ahead = self.monitored.wrapping_sub(played);
            let Some(c) = self.cell(self.ring.r + ahead) else { return };
            let (x, m) = (if mix { c.get() } else { 0 }, next());
            let one = |s: u32| u32::from((s as u16 as i16).saturating_add(m) as u16);
            c.set(one(x) | one(x >> 16) << 16);
            self.monitored = self.monitored.wrapping_add(1);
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
            b.p.monitor(|| 1000);
            b.step((100..200).contains(&ms).then_some(&pcm(LEVEL, 48)));
        }
        let at = |ms: usize| b.heard[ms * 48];
        assert_eq!((at(50), at(150), at(290)), (1000, LEVEL + 1000, 1000));
        assert!(b.heard[..100 * 48].iter().all(|&x| x == 1000), "no frame twice, none left out");
        let mut b = bench(&m);
        for _ in 0..50 {
            b.p.monitor(|| 20_000);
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
            if (100..200).contains(&ms) {
                b.p.over(|| 1000);
            }
            b.step((50..250).contains(&ms).then_some(&pcm(LEVEL, 48)));
        }
        let at = |ms: usize| b.heard[ms * 48];
        assert_eq!((at(90), at(150), at(220)), (LEVEL, 1000, LEVEL));
        assert!(b.heard[104 * 48..200 * 48].iter().all(|&x| x == 1000));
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
