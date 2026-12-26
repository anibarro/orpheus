//! Can the player keep up with this track? Measured from its first blocks
//! at the full clock, before the sound breaks (DSP-96).
//!
//! The playback loop says what each block cost (decoding; then the DSP, the
//! time stretch and the ring, without the waits) and how much sound it
//! holds. [`Trial`] adds up by how much the work is behind the sound: the
//! PCM ring covers two halves of 32 ms, so a track that falls [`SLACK_US`]
//! behind is about to lose sound and one that costs three times what it may
//! is known before the DAC starts. The first [`WARM_US`] of sound do not
//! count: their code pages are still being read.
//!
//! Work that is not the track's (card reads, chores) is the caller's to
//! leave out: a slow card must not get a track refused.

use crate::clock::Level;

/// The work may be this far behind the sound (µs).
pub const SLACK_US: u32 = 16_000;
/// Sound whose blocks do not count (µs; at least one block).
pub const WARM_US: u32 = 20_000;
/// The trial is over after this much sound (µs).
pub const WINDOW_US: u32 = 1_000_000;
/// The load (‰) a speed or a clock level may reach.
pub const LOAD_MAX: u32 = 900;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to do.
    Open,
    /// The trial is over and the track keeps up: the clock floor it needs
    /// (0 Base … 4 Max, [`Level::from_floor`]).
    Fits(u8),
    /// It cannot be played like this.
    Short,
}

/// Work and sound added up, µs (halved together before they overflow).
#[derive(Clone, Copy, Debug, Default)]
struct Sum {
    work: u32,
    sound: u32,
}

impl Sum {
    fn add(&mut self, work: u32, sound: u32) {
        self.work = self.work.saturating_add(work);
        self.sound = self.sound.saturating_add(sound);
        while self.work.max(self.sound) >= 1 << 22 {
            self.work /= 2;
            self.sound /= 2;
        }
    }

    /// ‰ of the sound's time.
    fn load(&self) -> u32 {
        self.work * 1000 / self.sound.max(1)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Trial {
    /// Sound since the start, while the trial runs.
    seen: u32,
    behind: u32,
    /// Decoding, by the sound at 1×.
    decode: Sum,
    /// The rest, by the sound as heard.
    rest: Sum,
    over: bool,
}

impl Trial {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            seen: 0,
            behind: 0,
            decode: Sum { work: 0, sound: 0 },
            rest: Sum { work: 0, sound: 0 },
            over: false,
        }
    }

    /// The sound goes on elsewhere (a seek, a pause over, damaged data): the
    /// next blocks are cold again, and a seek may decode a whole block for a
    /// few frames of it.
    pub fn jumped(&mut self) {
        if self.over {
            (self.seen, self.behind) = (0, 0);
        } else {
            *self = Self::new();
        }
    }

    /// A block is decoded and not written yet: `sound` µs at 1×, decoded in
    /// `decode` µs, played at `speed` percent; `rest`: what the block before
    /// cost after its decoding.
    ///
    /// After the window only a track above 1× can still come out
    /// [`Verdict::Short`]: it has a lower speed to go to.
    pub fn block(&mut self, sound: u32, decode: u32, rest: u32, speed: u16) -> Verdict {
        // No block is a second long: the sums below stay in 32 bits.
        let (sound, decode, rest) = (sound.min(1 << 20), decode.min(1 << 21), rest.min(1 << 21));
        let heard = sound * 100 / u32::from(speed.max(1));
        let warm = self.seen >= WARM_US;
        self.seen = self.seen.saturating_add(heard);
        if !warm {
            return Verdict::Open;
        }
        // The block before the first warm one was cold after its decoding too.
        let rest = if self.decode.sound == 0 { 0 } else { rest };
        self.decode.add(decode, sound);
        if rest != 0 {
            self.rest.add(rest, heard);
        }
        self.behind = self.behind.saturating_add(decode + rest).saturating_sub(heard);
        if self.behind > SLACK_US && self.load(speed) >= 1000 && (!self.over || speed > 100) {
            return Verdict::Short;
        }
        self.behind = self.behind.min(SLACK_US);
        if !self.over && self.seen >= WINDOW_US {
            self.over = true;
            return Verdict::Fits(floor_for(self.load(speed)));
        }
        Verdict::Open
    }

    /// The load at `speed` percent, ‰, by what was measured: decoding goes
    /// with the speed, the rest with what is heard.
    #[must_use]
    pub fn load(&self, speed: u16) -> u32 {
        self.decode.load() * u32::from(speed) / 100 + self.rest.load()
    }

    /// The speed for a track that is short at `now` percent: the fastest of
    /// `choices` below it that the load allows, else 1×.
    #[must_use]
    pub fn slower(&self, now: u16, choices: &[u16]) -> u16 {
        let fits = |&s: &u16| s > 100 && s < now && self.load(s) <= LOAD_MAX;
        choices.iter().copied().filter(fits).max().unwrap_or(100)
    }
}

/// The least clock floor that carries `load` ‰ of the top level. What the
/// pages and the memory cost does not grow with a lower clock, so this errs
/// upwards.
#[must_use]
pub fn floor_for(load: u32) -> u8 {
    let need = load.saturating_mul(u32::from(Level::Max.mhz()));
    let fits = |f: &u8| u32::from(Level::from_floor(*f).mhz()) * LOAD_MAX >= need;
    (0..4u8).find(fits).unwrap_or(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEEDS: [u16; 8] = [50, 75, 90, 100, 110, 125, 150, 200];
    /// The PCM ring at 48 kHz.
    const RING_US: u32 = 64_000;

    /// Play blocks of `sound` µs that cost `decode` and `rest` (the first,
    /// cold, three times as much) into a ring whose DAC starts when it is
    /// full: the verdict, whether sound was lost before it and whether the
    /// DAC ran.
    fn play(sound: u32, decode: u32, rest: u32, speed: u16) -> (Verdict, bool, bool) {
        let mut t = Trial::new();
        let heard = sound * 100 / u32::from(speed);
        let (mut ahead, mut runs, mut lost, mut prev) = (0u32, false, false, 0);
        for n in 0..100_000u32 {
            let cold = if n == 0 { 3 } else { 1 };
            let v = t.block(sound, decode * cold, prev, speed);
            prev = rest * cold;
            if runs {
                lost |= ahead < decode;
                ahead = ahead.saturating_sub(decode);
            }
            if v != Verdict::Open {
                return (v, lost, runs);
            }
            ahead += heard;
            if runs {
                ahead = ahead.saturating_sub(prev);
            }
            runs |= ahead >= RING_US;
            ahead = if runs { ahead.min(RING_US) } else { ahead };
        }
        (Verdict::Open, lost, runs)
    }

    /// 2026-12-26: at 96 kHz `WavPack` -hh and APE High played broken sound
    /// until eight halves were lost, then stopped as "decoder too slow".
    /// Now the first blocks decide, before the ring has run dry.
    #[test]
    fn regress_too_heavy_is_refused_before_the_sound_breaks() {
        for sound in [2_667u32, 10_667, 42_667] {
            for load in [1150u32, 1300, 2000, 2800, 4000] {
                let work = sound * load / 1000;
                let (v, lost, runs) = play(sound, work * 3 / 4, work / 4, 100);
                assert_eq!((v, lost), (Verdict::Short, false), "{sound} {load}");
                assert!(!runs || load < 2000, "{sound} {load}: before the DAC starts");
            }
        }
    }

    /// A track that keeps up is never refused, whatever its blocks' length;
    /// a cold start and one stall within the slack are nothing.
    #[test]
    fn what_keeps_up_plays() {
        for sound in [1_333u32, 5_333, 13_061, 26_122, 42_667, 92_880] {
            for load in [100u32, 500, 900, 990] {
                let work = sound * load / 1000;
                let (v, ..) = play(sound, work / 2, work / 2, 100);
                assert!(matches!(v, Verdict::Fits(_)), "{sound} {load}: {v:?}");
            }
        }
        let mut t = Trial::new();
        for n in 0..20 {
            let stall = if n == 7 { 15_000 } else { 0 };
            assert_eq!(t.block(42_667, 25_000 + stall, 10_000, 100), Verdict::Open);
        }
    }

    /// A seek's first block is decoded whole for the few frames after the
    /// place: seeks one after the other never refuse or slow down a track
    /// that keeps up.
    #[test]
    fn seeks_are_not_the_tracks_work() {
        for over in [false, true] {
            let mut t = Trial::new();
            while over && !matches!(t.block(42_667, 15_000, 5_000, 150), Verdict::Fits(_)) {}
            for _ in 0..50 {
                t.jumped();
                assert_eq!(t.block(500, 25_000, 5_000, 150), Verdict::Open);
                for _ in 0..4 {
                    assert_eq!(t.block(42_667, 20_000, 5_000, 150), Verdict::Open);
                }
            }
        }
    }

    /// Later than the window a track at 1× is not refused any more (the
    /// lost halves decide), one above 1× still goes slower.
    #[test]
    fn after_the_window() {
        for (speed, want) in [(100, Verdict::Open), (150, Verdict::Short)] {
            let mut t = Trial::new();
            while !matches!(t.block(42_667, 10_000, 5_000, speed), Verdict::Fits(_)) {}
            let mut last = Verdict::Open;
            for _ in 0..200 {
                last = t.block(42_667, 60_000, 5_000, speed);
                if last != Verdict::Open {
                    break;
                }
            }
            assert_eq!(last, want, "{speed}");
        }
    }

    /// 2026-12-26: at 2× with the equaliser MP3, FLAC and Vorbis lost 22 to
    /// 80 halves (1 to 2 s of broken sound) and then fell back to 1×. The
    /// nearest speed that works is taken, and it keeps up.
    #[test]
    fn regress_the_nearest_speed_that_works() {
        let sound = 26_122;
        // (decoding ‰ at 1×, the rest ‰) -> from 2×.
        for (dec, rest, want) in
            [(600u32, 250u32, 100u16), (450, 200, 150), (500, 250, 125), (850, 40, 100), (700, 120, 110)]
        {
            let cost = |speed: u32| (sound * dec / 1000, sound * 100 / speed * rest / 1000);
            let mut t = Trial::new();
            let mut n = 0;
            let (d, r) = cost(200);
            while t.block(sound, d, r, 200) == Verdict::Open {
                n += 1;
                assert!(n < 40, "{dec} {rest}: never");
            }
            let to = t.slower(200, &SPEEDS);
            assert_eq!(to, want, "{dec} {rest}");
            let (d, r) = cost(u32::from(to));
            assert!(matches!(play(sound, d, r, to).0, Verdict::Fits(_)), "{dec} {rest}");
        }
        // Always a step down, and 1× at last.
        let mut t = Trial::new();
        t.block(50_000, 1, 1, 100);
        t.block(50_000, 1, 1, 100);
        assert_eq!(t.slower(200, &SPEEDS), 150);
        assert_eq!(t.slower(110, &SPEEDS), 100);
        assert_eq!(t.slower(150, &[]), 100);
    }

    #[test]
    fn the_floor_a_load_needs() {
        for (load, floor) in
            [(0, 0), (150, 0), (151, 1), (300, 1), (450, 2), (600, 3), (601, 4), (u32::MAX, 4)]
        {
            assert_eq!(floor_for(load), floor, "{load}");
        }
    }

    /// Any numbers: no overflow, no panic.
    #[test]
    fn any_numbers() {
        let vals = [0, 1, 999, 1 << 20, 1 << 22, u32::MAX];
        for speed in [0, 50, 100, 200, u16::MAX] {
            let mut t = Trial::new();
            for a in vals {
                for b in vals {
                    for c in vals {
                        t.block(a, b, c, speed);
                        assert!(t.slower(speed, &SPEEDS) >= 100);
                    }
                }
            }
        }
    }
}
