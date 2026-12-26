//! The games' sound effects (GAME-SND, 05 §7.13): a tiny synthesiser whose
//! voices are mixed over the music at the same place as the key click
//! ([`crate::click`]), after the DSP chain, or sound alone.
//!
//! An [`Effect`] is a short list of [`Part`]s played one after the other:
//! a wave (square, triangle or pitched noise) whose pitch slides from one
//! frequency to another under a quick rise and a square-law fall to
//! nothing. The tables below are the whole sound design: no samples, no
//! sound of another game.
//!
//! * [`VOICES`] effects sound at once; an effect already sounding starts
//!   again in its own voice, another one takes the voice that has sounded
//!   longest.
//! * What a voice leaves behind when it is taken or stopped dies away over
//!   a few milliseconds ([`Effects::stop`]): nothing jumps.
//! * The sum never exceeds [`PEAK`] (−12 dBFS) and is added with
//!   saturation, so an effect is never louder than the music path's own
//!   full scale at the player's volume.
//! * Nothing sounding and the music not lowered: the buffer is not touched.
//!
//! Integer arithmetic only; divisions happen when a part starts, not per
//! frame. [`Pending`] carries the requests from the screens to the audio
//! task.

use core::sync::atomic::{AtomicU32, Ordering};

/// Effects sounding at once.
pub const VOICES: usize = 3;
/// The largest level of the sum (`i16` full scale is 32 767): −12 dBFS.
pub const PEAK: i32 = 8230;
/// A voice's level at full volume: −15 dBFS (as the key click's).
pub const VOICE_PEAK: i32 = 5800;
/// The rise of every part.
pub const RISE_US: u32 = 1500;
/// Corner of the smoothing over the sum: takes the edge off the squares.
pub const SMOOTH_HZ: u32 = 7000;
/// The gain of each choice of Sounds › Volume (Q15: −12, −6, 0 dB).
pub const VOLUMES: [i32; 3] = [8231, 16_423, 32_768];
/// The music's level during a game when it is lowered (Q16, −12 dB).
pub const LOWERED: u32 = 16_462;
/// The music goes down and comes back up over about this.
pub const LOWER_MS: u32 = 250;
/// A request not taken by the audio task within this is dropped: a sound
/// that late belongs to nothing on the screen.
pub const STALE_MS: u32 = 200;

/// The effects.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Effect {
    /// Tiles slid without joining.
    Slide = 0,
    /// Tiles joined.
    Join,
    /// A piece came to rest.
    Land,
    /// A piece was dropped.
    Drop,
    /// One to three rows went.
    Rows,
    /// Four rows went at once.
    FourRows,
    /// The next level (Blocks), a level cleared (Bricks).
    Level,
    /// Cards moved.
    Card,
    /// Not allowed there.
    Refused,
    /// The ball met the paddle.
    Bounce,
    /// The ball met a brick that stood.
    Knock,
    /// A brick broke.
    Brick,
    /// A power-up was caught.
    Power,
    /// A ball was lost.
    Lost,
    /// A shot was fired.
    Fire,
    /// An explosion.
    Boom,
    /// The game was won.
    Won,
    /// The game is over.
    Over,
}

impl Effect {
    pub const ALL: [Effect; 18] = [
        Effect::Slide,
        Effect::Join,
        Effect::Land,
        Effect::Drop,
        Effect::Rows,
        Effect::FourRows,
        Effect::Level,
        Effect::Card,
        Effect::Refused,
        Effect::Bounce,
        Effect::Knock,
        Effect::Brick,
        Effect::Power,
        Effect::Lost,
        Effect::Fire,
        Effect::Boom,
        Effect::Won,
        Effect::Over,
    ];

    /// Its bit in a set of effects ([`Pending`], [`Effects::start_all`]).
    #[must_use]
    pub const fn bit(self) -> u32 {
        1 << self as u8
    }

    /// Its parts, in order.
    #[must_use]
    #[rustfmt::skip]
    pub const fn parts(self) -> &'static [Part] {
        use Wave::{Noise, Square, Triangle};
        const fn p(wave: Wave, from: u16, to: u16, ms: u16, level: u8) -> Part {
            Part { wave, from, to, ms, level }
        }
        match self {
            Effect::Slide => const { &[p(Noise, 1500, 900, 30, 60)] },
            Effect::Join => const { &[p(Triangle, 330, 620, 80, 220)] },
            Effect::Land => const { &[p(Square, 150, 90, 45, 90)] },
            Effect::Drop => const { &[p(Noise, 1100, 220, 80, 170)] },
            Effect::Rows => const { &[p(Square, 494, 494, 55, 110), p(Square, 740, 740, 110, 110)] },
            Effect::FourRows => const { &[
                p(Square, 494, 494, 55, 120),
                p(Square, 622, 622, 55, 120),
                p(Square, 740, 740, 55, 120),
                p(Square, 988, 988, 220, 120),
            ] },
            Effect::Level => const { &[p(Triangle, 440, 880, 160, 230), p(Triangle, 880, 880, 140, 230)] },
            Effect::Card => const { &[p(Noise, 2800, 1700, 20, 80)] },
            Effect::Refused => const { &[p(Square, 165, 120, 110, 90)] },
            Effect::Bounce => const { &[p(Square, 415, 415, 28, 90)] },
            Effect::Knock => const { &[p(Square, 1245, 1180, 28, 70)] },
            Effect::Brick => const { &[p(Square, 830, 620, 45, 90)] },
            Effect::Power => const { &[p(Triangle, 520, 1560, 190, 230)] },
            Effect::Lost => const { &[p(Square, 420, 105, 360, 110)] },
            Effect::Fire => const { &[p(Noise, 2600, 500, 170, 190)] },
            Effect::Boom => const { &[p(Noise, 800, 60, 480, 255)] },
            Effect::Won => const { &[
                p(Triangle, 587, 587, 90, 230),
                p(Triangle, 740, 740, 90, 230),
                p(Triangle, 880, 880, 90, 230),
                p(Triangle, 1175, 1175, 330, 230),
            ] },
            Effect::Over => const { &[
                p(Triangle, 440, 440, 130, 230),
                p(Triangle, 349, 349, 130, 230),
                p(Triangle, 262, 247, 380, 230),
            ] },
        }
    }

    /// How long it sounds.
    #[must_use]
    pub fn ms(self) -> u32 {
        self.parts().iter().map(|p| u32::from(p.ms)).sum()
    }
}

/// A part's wave.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wave {
    Square,
    Triangle,
    /// A new random level once per period.
    Noise,
}

/// One stretch of an effect.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Part {
    pub wave: Wave,
    /// The pitch at its start and its end (Hz).
    pub from: u16,
    pub to: u16,
    pub ms: u16,
    /// Its level (255: [`VOICE_PEAK`]).
    pub level: u8,
}

/// Phase step per frame of `hz` at `rate` (a period is 2³²), below the
/// Nyquist frequency.
fn step_of(hz: u16, rate: u32) -> u32 {
    (((u64::from(hz)) << 32) / u64::from(rate.max(1))).min(0x7FFF_FFFF) as u32
}

#[derive(Clone, Copy, Debug)]
struct Voice {
    /// The effect sounding: its number + 1, 0 for none.
    id: u8,
    /// The part after this one.
    next: u8,
    wave: Wave,
    phase: u32,
    step: u32,
    slide: i32,
    /// Frames left of the part; 0: the next part starts, or silence.
    left: u32,
    /// Frames since the effect started.
    age: u32,
    /// The rise and the fall, 0 ..= 2³⁰.
    rise: u32,
    rise_by: u32,
    fall: u32,
    fall_by: u32,
    /// The part's level × the volume, `i16` scale.
    level: i32,
    volume: i32,
    noise: i32,
    /// The last frame's output (what a cut leaves behind).
    last: i32,
}

const ONE: u32 = 1 << 30;

impl Voice {
    const OFF: Voice = Voice {
        id: 0,
        next: 0,
        wave: Wave::Square,
        phase: 0,
        step: 0,
        slide: 0,
        left: 0,
        age: 0,
        rise: 0,
        rise_by: 0,
        fall: 0,
        fall_by: 0,
        level: 0,
        volume: 0,
        noise: 0,
        last: 0,
    };

    fn on(&self) -> bool {
        self.id != 0
    }

    /// The next part, if there is one.
    fn part(&mut self, rate: u32) -> bool {
        let e = Effect::ALL.get(usize::from(self.id).wrapping_sub(1));
        let Some(p) = e.and_then(|e| e.parts().get(usize::from(self.next))) else { return false };
        self.next += 1;
        let n = (rate * u32::from(p.ms) / 1000).max(2);
        let (a, b) = (step_of(p.from, rate), step_of(p.to, rate));
        self.wave = p.wave;
        self.phase = 0;
        self.step = a;
        self.slide = (b as i32 - a as i32) / n as i32;
        self.left = n;
        self.rise = 0;
        self.rise_by = ONE / (rate * (RISE_US / 100) / 10_000).max(1);
        self.fall = ONE;
        self.fall_by = ONE / n;
        self.level = ((VOICE_PEAK * i32::from(p.level) / 255) * self.volume) >> 15;
        true
    }

    fn next(&mut self, rate: u32, rng: &mut u32) -> i32 {
        if self.left == 0 && !self.part(rate) {
            *self = Voice::OFF;
            return 0;
        }
        self.left -= 1;
        self.age = self.age.saturating_add(1);
        let (ph, wrapped) = self.phase.overflowing_add(self.step);
        self.phase = ph;
        self.step = self.step.wrapping_add_signed(self.slide);
        let w = match self.wave {
            Wave::Square => {
                if ph < 1 << 31 {
                    32_767
                } else {
                    -32_767
                }
            }
            Wave::Triangle => {
                // From 0 up, so that a part starts without a step.
                let p = (ph.wrapping_add(1 << 30) >> 16) as i32;
                if p < 0x8000 { 2 * p - 0x8000 } else { 0x17FFF - 2 * p }
            }
            Wave::Noise => {
                if wrapped || self.noise == 0 {
                    // xorshift32.
                    let mut x = if *rng == 0 { 0x2F6E_2B1D } else { *rng };
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    *rng = x;
                    self.noise = i32::from((x >> 16) as i16) | 1;
                }
                self.noise
            }
        };
        self.rise = (self.rise + self.rise_by).min(ONE);
        self.fall = self.fall.saturating_sub(self.fall_by);
        let f = (self.fall >> 15) as i32;
        let env = (((f * f) >> 15) * (self.rise >> 15) as i32) >> 15;
        self.last = (((w * env) >> 15) * self.level) >> 15;
        self.last
    }
}

/// The synthesiser's state between blocks, and the music's level during a
/// game. At rest it is all zeros (the firmware's lies in `.bss`).
#[derive(Clone, Copy, Debug)]
pub struct Effects {
    voices: [Voice; VOICES],
    rate: u32,
    rng: u32,
    /// What cut voices left behind, dying away (× 256).
    rest: i32,
    /// The smoothing's state (× 256) and its factor (Q15).
    smooth: i32,
    k: i32,
    /// How far the music is lowered now (Q16 below unity).
    down: u32,
}

impl Default for Effects {
    fn default() -> Self {
        Effects::new()
    }
}

impl Effects {
    #[must_use]
    pub const fn new() -> Effects {
        Effects { voices: [Voice::OFF; VOICES], rate: 0, rng: 0, rest: 0, smooth: 0, k: 0, down: 0 }
    }

    /// The output's rate from now on. What sounds at another rate ends.
    pub fn set_rate(&mut self, rate: u32) {
        let rate = rate.max(1000);
        if rate == self.rate {
            return;
        }
        self.stop();
        self.rate = rate;
        // One pole: 2πf / (rate + 2πf).
        let w = SMOOTH_HZ * 44 / 7;
        self.k = ((w << 14) / (rate + w) * 2) as i32;
    }

    /// Start `e` at Sounds › Volume choice `volume` ([`VOLUMES`]).
    pub fn start(&mut self, e: Effect, volume: u8) {
        let id = e as u8 + 1;
        let i = self.voices.iter().position(|v| v.id == id);
        let i = i.or_else(|| self.voices.iter().position(|v| !v.on()));
        let i = i.or_else(|| (0..VOICES).max_by_key(|&i| self.voices[i].age)).unwrap_or(0);
        let volume = VOLUMES[usize::from(volume).min(VOLUMES.len() - 1)];
        self.rest += self.voices[i].last * 256;
        self.voices[i] = Voice { id, volume, ..Voice::OFF };
    }

    /// Everything that [`Pending::take`] gave (a bit per effect).
    pub fn start_all(&mut self, bits: u32, volume: u8) {
        for e in Effect::ALL {
            if bits & e.bit() != 0 {
                self.start(e, volume);
            }
        }
    }

    /// End everything that sounds; what is left dies away in a few ms.
    pub fn stop(&mut self) {
        for v in &mut self.voices {
            self.rest += v.last * 256;
            *v = Voice::OFF;
        }
    }

    /// Something still sounds.
    #[must_use]
    pub fn sounding(&self) -> bool {
        self.rest != 0 || self.smooth != 0 || self.voices.iter().any(Voice::on)
    }

    /// The music is not at its own level.
    #[must_use]
    pub fn lowered(&self) -> bool {
        self.down != 0
    }

    /// The next frame, all voices.
    #[must_use = "a frame is lost"]
    pub fn sample(&mut self) -> i16 {
        let mut x = self.rest;
        // Dies away with a time constant of 128 frames, to 0 exactly.
        self.rest -= self.rest / 128 + self.rest.signum();
        for v in &mut self.voices {
            if v.on() {
                x += v.next(self.rate, &mut self.rng) * 256;
            }
        }
        let x = x.clamp(-PEAK * 256, PEAK * 256);
        let d = x - self.smooth;
        let by = ((i64::from(d) * i64::from(self.k)) >> 15) as i32;
        self.smooth += by;
        if x == 0 && self.smooth.abs() < 128 {
            self.smooth = 0;
        }
        ((self.smooth + 128) >> 8) as i16
    }

    /// The music's gain (Q16) for the next frame, on its way to `down`
    /// below unity by `by` a frame.
    fn lower(&mut self, down: u32, by: u32) -> u32 {
        self.down = if self.down < down {
            (self.down + by).min(down)
        } else {
            self.down.saturating_sub(by).max(down)
        };
        (1 << 16) - self.down
    }

    fn target(&self, lower: bool) -> (u32, u32) {
        const FULL: u32 = (1 << 16) - LOWERED;
        (if lower { FULL } else { 0 }, (FULL / (self.rate * LOWER_MS / 1000).max(1)).max(1))
    }

    /// Mix into interleaved `i16` samples of `ch` channels at `rate`, the
    /// music lowered (or coming back) as `lower` says.
    pub fn mix_i16(&mut self, buf: &mut [i16], ch: usize, rate: u32, lower: bool) {
        self.set_rate(rate);
        let (down, by) = self.target(lower);
        for f in buf.chunks_exact_mut(ch.max(1)) {
            if self.down != 0 || lower {
                let g = self.lower(down, by) as i32;
                for x in f.iter_mut() {
                    // 17 × 16 bits: 32 767 × 65 536 does not fit in `i32`.
                    *x = ((i64::from(*x) * i64::from(g)) >> 16) as i16;
                }
            }
            if self.sounding() {
                let v = i32::from(self.sample());
                for x in f {
                    *x = (i32::from(*x) + v).clamp(-32768, 32767) as i16;
                }
            } else if self.down == 0 && !lower {
                return;
            }
        }
    }

    /// [`Effects::mix_i16`] for left-justified `i32` samples.
    pub fn mix_i32(&mut self, buf: &mut [i32], ch: usize, rate: u32, lower: bool) {
        self.set_rate(rate);
        let (down, by) = self.target(lower);
        for f in buf.chunks_exact_mut(ch.max(1)) {
            if self.down != 0 || lower {
                let g = i64::from(self.lower(down, by));
                for x in f.iter_mut() {
                    *x = ((i64::from(*x) * g) >> 16) as i32;
                }
            }
            if self.sounding() {
                let v = i32::from(self.sample()) << 16;
                for x in f {
                    *x = x.saturating_add(v);
                }
            } else if self.down == 0 && !lower {
                return;
            }
        }
    }

    /// Mixing changes the output: something sounds, or the music is not
    /// at its own level.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.sounding() || self.lowered()
    }

    /// Nothing else plays: the music's level is moot.
    pub fn alone(&mut self) {
        self.down = 0;
    }
}

/// The requests from the screens to the audio task: a bit per effect (the
/// same effect twice before it is taken sounds once) and when the last
/// came.
#[derive(Debug, Default)]
pub struct Pending {
    bits: AtomicU32,
    at: AtomicU32,
}

impl Pending {
    #[must_use]
    pub const fn new() -> Pending {
        Pending { bits: AtomicU32::new(0), at: AtomicU32::new(0) }
    }

    /// Ask for the effects of `bits` ([`Effect::bit`]) at `now_ms`.
    pub fn ask(&self, bits: u32, now_ms: u32) {
        self.at.store(now_ms, Ordering::Relaxed);
        self.bits.fetch_or(bits, Ordering::Release);
    }

    /// Something was asked for and not taken.
    #[must_use]
    pub fn any(&self) -> bool {
        self.bits.load(Ordering::Acquire) != 0
    }

    /// What was asked for (a bit per effect), nothing if it is stale.
    pub fn take(&self, now_ms: u32) -> u32 {
        if !self.any() {
            return 0;
        }
        let bits = self.bits.swap(0, Ordering::Acquire);
        if now_ms.wrapping_sub(self.at.load(Ordering::Relaxed)) > STALE_MS { 0 } else { bits }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    const RATES: [u32; 6] = [8000, 16_000, 22_050, 44_100, 48_000, 96_000];

    fn sound(e: Effect, volume: u8, rate: u32) -> Vec<i16> {
        let mut s = Effects::new();
        s.set_rate(rate);
        s.start(e, volume);
        let mut out = Vec::new();
        while s.sounding() {
            out.push(s.sample());
            assert!(out.len() < 2 * rate as usize, "{e:?} ends");
        }
        out
    }

    fn peak(x: &[i16]) -> i32 {
        x.iter().map(|&v| i32::from(v).abs()).max().unwrap_or(0)
    }

    #[test]
    fn every_effect_sounds_and_ends_at_every_rate() {
        for (i, e) in Effect::ALL.into_iter().enumerate() {
            assert_eq!(e as usize, i, "a bit each");
            assert!(e.ms() <= 700, "{e:?}: {} ms", e.ms());
            for rate in RATES {
                let x = sound(e, 2, rate);
                let ms = x.len() as u32 * 1000 / rate;
                // The effect, then the smoothing's end.
                assert!((e.ms() - 1..=e.ms() + 25).contains(&ms), "{e:?} at {rate}: {ms} ms");
                let p = peak(&x);
                assert!((400..=VOICE_PEAK + 60).contains(&p), "{e:?} at {rate}: peak {p}");
                assert_eq!(x.last(), Some(&0), "{e:?}: ends at nothing");
                // No thump: it swings both ways about nothing.
                let mean = x.iter().map(|&v| i64::from(v)).sum::<i64>() / x.len() as i64;
                assert!(mean.abs() < 600, "{e:?} at {rate}: mean {mean}");
            }
        }
    }

    #[test]
    fn effects_differ() {
        let all: Vec<Vec<i16>> = Effect::ALL.iter().map(|&e| sound(e, 2, 44_100)).collect();
        for i in 0..all.len() {
            for j in 0..i {
                assert_ne!(all[i], all[j], "{:?} and {:?}", Effect::ALL[i], Effect::ALL[j]);
            }
        }
    }

    #[test]
    fn the_volume_choices_are_six_db_apart() {
        for e in Effect::ALL {
            let p: Vec<i32> = (0..3).map(|v| peak(&sound(e, v, 44_100))).collect();
            for k in 0..2 {
                let r = f64::from(p[k + 1]) / f64::from(p[k]);
                assert!((1.85..2.15).contains(&r), "{e:?}: {p:?}");
            }
        }
    }

    #[test]
    fn many_at_once_stay_under_the_peak() {
        let mut s = Effects::new();
        s.set_rate(44_100);
        let mut p = 0;
        for i in 0..200_000usize {
            if i % 700 == 0 {
                s.start(Effect::ALL[(i / 700) % Effect::ALL.len()], 2);
            }
            p = p.max(i32::from(s.sample()).abs());
        }
        assert!(p > VOICE_PEAK && p <= PEAK + 1, "{p}");
    }

    /// The largest jump between frames of a low, smooth effect that is cut
    /// (by a stop, a restart, a rate change) is not larger than its own.
    #[test]
    fn a_cut_does_not_jump() {
        let own =
            |x: &[i16]| x.windows(2).map(|w| (i32::from(w[1]) - i32::from(w[0])).abs()).max().unwrap_or(0);
        let free = own(&sound(Effect::Over, 2, 44_100));
        for at in [500, 2000, 2777, 4000] {
            for what in 0..3 {
                let mut s = Effects::new();
                s.set_rate(44_100);
                s.start(Effect::Over, 2);
                let mut x = vec![];
                for i in 0..20_000 {
                    if i == at {
                        match what {
                            0 => s.stop(),
                            1 => s.start(Effect::Over, 2),
                            _ => s.set_rate(48_000),
                        }
                    }
                    x.push(s.sample());
                }
                assert!(own(&x) <= free + 60, "cut {what} at {at}: {} against {free}", own(&x));
                if what != 1 {
                    let end = at + 128 * 12;
                    assert!(x[end..].iter().all(|&v| v == 0), "cut {what} at {at}: silent after 35 ms");
                }
            }
        }
    }

    #[test]
    fn mixing_adds_and_leaves_the_rest_alone() {
        let alone = sound(Effect::Rows, 2, 44_100);
        let n = alone.len() + 100;
        let music: Vec<i16> = (0..2 * n).map(|i| ((i * 37) % 4001) as i16 - 2000).collect();
        // In pieces of any size: the music plus the effect.
        let mut buf = music.clone();
        let mut s = Effects::new();
        s.mix_i16(&mut buf[..0], 2, 44_100, false);
        s.start(Effect::Rows, 2);
        for piece in buf.chunks_mut(2 * 333) {
            s.mix_i16(piece, 2, 44_100, false);
        }
        for i in 0..n {
            let e = alone.get(i).copied().unwrap_or(0);
            assert_eq!([buf[2 * i], buf[2 * i + 1]], [music[2 * i] + e, music[2 * i + 1] + e], "frame {i}");
        }
        assert!(!s.busy());
        // Nothing sounding: not touched.
        let mut quiet = music.clone();
        s.mix_i16(&mut quiet, 2, 44_100, false);
        assert_eq!(quiet, music);
        // The same in 24 bits.
        let mut wide = vec![0i32; n];
        s.start(Effect::Rows, 2);
        s.mix_i32(&mut wide, 1, 44_100, false);
        for (i, &x) in wide.iter().enumerate() {
            assert_eq!(x >> 16, i32::from(alone.get(i).copied().unwrap_or(0)), "frame {i}");
        }
        // Full scale stays full scale.
        for full in [i16::MAX, i16::MIN] {
            let mut loud = vec![full; 2 * n];
            s.start(Effect::Rows, 2);
            s.mix_i16(&mut loud, 2, 44_100, false);
            assert!(loud.iter().all(|&x| i32::from(x) * i32::from(full.signum()) >= 32_767 - PEAK));
        }
    }

    #[test]
    fn the_music_goes_down_and_comes_back() {
        let rate = 48_000;
        let mut s = Effects::new();
        let n = (rate * LOWER_MS / 1000) as usize + 400;
        let mut a = vec![16_000i16; n];
        s.mix_i16(&mut a, 1, rate, true);
        assert!(a[0] > 15_990 && a.windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] <= 2), "down in a ramp");
        assert_eq!(a[n - 1], 4019, "by 12 dB");
        assert!(s.busy() && s.lowered());
        let mut b = vec![16_000i32 << 16; n];
        s.mix_i32(&mut b, 1, rate, false);
        assert!(b.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(b[n - 1], 16_000 << 16, "back to the same samples");
        assert!(!s.busy());
    }

    #[test]
    fn requests_collapse_and_go_stale() {
        let p = Pending::new();
        assert_eq!(p.take(5), 0);
        p.ask(Effect::Brick.bit(), 1000);
        p.ask(Effect::Brick.bit(), 1001);
        p.ask(Effect::Over.bit(), 1002);
        assert!(p.any());
        assert_eq!(p.take(1010), Effect::Brick.bit() | Effect::Over.bit());
        assert_eq!(p.take(1010), 0);
        p.ask(Effect::Boom.bit(), u32::MAX - 5);
        assert_ne!(p.take(100), 0, "over the clock's wrap");
        p.ask(Effect::Boom.bit(), 2000);
        assert_eq!(p.take(2001 + STALE_MS), 0);
        assert!(!p.any());
        let mut s = Effects::new();
        s.set_rate(44_100);
        s.start_all(Effect::Brick.bit() | Effect::Over.bit(), 1);
        assert_eq!(s.voices.iter().filter(|v| v.on()).count(), 2);
    }
}
