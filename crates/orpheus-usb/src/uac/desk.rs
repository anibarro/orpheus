//! Who sounds at what level: the computer at its volume, the player's own
//! voices (the screen reader, an alarm) at the player's.
//!
//! There is one DAC volume. While the player says nothing it is the
//! computer's. While it speaks it is the louder of the two, and the
//! quieter one is lowered in the samples; so usually, with the computer's
//! volume at the top, nothing about the DAC changes. Where it has to move,
//! it does so in silence: what sounds is faded out (2 ms), the volume set
//! once the DAC has played the last of it, and the sound faded in at its
//! new level. About 8 ms of the computer's sound are missing
//! then, softly; no packet is.
//!
//! The card task's loop, every 2 ms while anything sounds: fill
//! [`Desk::wants`] with the voice (outside the critical section, it is
//! resampled there), then [`Player::poll`], [`Desk::step`] and
//! [`Desk::lay`] together.

use super::ring::{FADE, FULL, LEAD, Player};

/// The player's voice now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Voice {
    /// Silent: the DAC is the computer's.
    Quiet,
    /// It sounds, with the computer's sound at this level under it (Q16).
    Over(u32),
}

/// What a DAC volume `steps` of 0.375 dB lower does to a sample (Q16).
#[must_use]
pub const fn below(steps: u8) -> u32 {
    // 10^(-0.375 / 20) in Q32, to the power of `steps`.
    let (mut r, mut b, mut n) = (1u64 << 32, 4_113_484_463u64, steps);
    while n > 0 {
        if n & 1 != 0 {
            r = (r * b) >> 32;
        }
        b = (b * b) >> 32;
        n >>= 1;
    }
    (r >> 16) as u32
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Levels {
    /// The DAC's volume code (0: off).
    dac: u8,
    /// In the samples (Q16).
    computer: u32,
    own: u32,
}

const fn levels(computer: u8, own: u8, voice: Voice) -> Levels {
    match voice {
        Voice::Quiet => Levels { dac: computer, computer: FULL, own: 0 },
        Voice::Over(_) if own == 0 => Levels { dac: computer, computer: FULL, own: 0 },
        Voice::Over(_) if computer >= own => {
            Levels { dac: computer, computer: FULL, own: below(computer - own) }
        }
        Voice::Over(_) => {
            let c = if computer == 0 { 0 } else { below(own - computer) };
            Levels { dac: own, computer: c, own: FULL }
        }
    }
}

/// See the module documentation.
#[derive(Clone, Copy, Debug)]
pub struct Desk {
    /// The DAC's volume code, and the computer's level that goes with it.
    dac: u8,
    computer: u32,
    /// The own voice's level: now, and where it goes.
    own: u32,
    goal: u32,
    /// The voice sounds and the volume is set for it.
    open: bool,
    /// Its next samples.
    next: [i16; LEAD as usize],
    have: usize,
}

impl Desk {
    /// The DAC is at the computer's volume `dac`.
    #[must_use]
    pub const fn new(dac: u8) -> Self {
        Self { dac, computer: FULL, own: 0, goal: 0, open: false, next: [0; LEAD as usize], have: 0 }
    }

    /// The volume code the DAC is to have now. Call every 2 ms while
    /// anything sounds, after [`Player::poll`]; `computer` and `own` are
    /// the two volumes' codes.
    pub fn step(&mut self, computer: u8, own: u8, voice: Voice, p: &mut Player<'_>) -> u8 {
        let to = levels(computer, own, voice);
        if to.dac != self.dac && to.computer != self.computer {
            p.level(0);
            (self.goal, self.open) = (0, false);
            if self.own != 0 || !p.silent() {
                return self.dac;
            }
        }
        (self.dac, self.computer, self.goal) = (to.dac, to.computer, to.own);
        self.open = voice != Voice::Quiet;
        let under = if let Voice::Over(v) = voice { v.min(FULL) } else { FULL };
        p.level(((u64::from(to.computer) * u64::from(under)) >> 16) as u32);
        self.dac
    }

    /// The voice's samples that are missing, zeroed, to be filled at the
    /// ring's rate; `None` while it is silent or the DAC's volume moves:
    /// then it waits. After its end: silence, until this is `None`.
    pub fn wants(&mut self) -> Option<&mut [i16]> {
        if !self.open && self.own == 0 {
            self.have = 0;
            return None;
        }
        let more = self.next.get_mut(self.have..)?;
        more.fill(0);
        self.have = LEAD as usize;
        Some(more)
    }

    /// Lay the voice over the next frames, and `with`, what goes at the
    /// computer's level (the monitor).
    pub fn lay(&mut self, p: &mut Player<'_>, mut with: Option<impl FnMut() -> i16>) {
        let due = p.due() as usize;
        let speaks = (self.open || self.own != 0) && self.have >= due;
        if !speaks && with.is_none() {
            return;
        }
        let mut k = 0;
        p.lay(|level| {
            let w = with.as_mut().map_or(0, |f| (i64::from(f()) * i64::from(level)) >> 16) as i32;
            let x = if speaks { self.next.get(k).copied().unwrap_or(0) } else { 0 };
            k += 1;
            (w + self.at_level(x)).clamp(-0x8000, 0x7FFF) as i16
        });
        if speaks {
            let k = k.min(self.have);
            self.next.copy_within(k..self.have, 0);
            self.have -= k;
        }
    }

    /// A sample of the voice at its level.
    fn at_level(&mut self, x: i16) -> i32 {
        const STEP: u32 = FULL.div_ceil(FADE);
        self.own = if self.goal > self.own {
            self.own.saturating_add(STEP).min(self.goal)
        } else {
            self.own.saturating_sub(STEP).max(self.goal)
        };
        ((i64::from(x) * i64::from(self.own)) >> 16) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::super::ring::GUARD;
    use super::super::{Version, Width};
    use super::*;
    use core::cell::Cell;
    use std::vec::Vec;

    const LEN: usize = 1024;
    const MS: usize = 48;

    #[test]
    fn below_is_the_dacs_step() {
        assert_eq!(below(0), FULL);
        for n in 0..=191u8 {
            let want = 65_536.0 * 10f64.powf(-0.375 * f64::from(n) / 20.0);
            assert!((f64::from(below(n)) - want).abs() <= 1.0, "{n}: {} {want}", below(n));
        }
    }

    /// The card task's loop and the packets over a ring the DAC goes round;
    /// what is heard is the ring's samples at the DAC's volume, in
    /// thousandths of full scale.
    struct Room<'m> {
        p: Player<'m>,
        mem: &'m [Cell<u32>],
        desk: Desk,
        dac: u8,
        at: usize,
        ms: usize,
        heard: Vec<f64>,
        /// The computer's and the player's volume.
        volumes: (u8, u8),
        voice: Voice,
        /// Samples the voice was asked for.
        spoken: usize,
        /// The card task's loop runs this often (ms).
        every: usize,
    }

    const PC: i16 = 16_000;
    const OWN: i16 = 8_000;

    impl Room<'_> {
        fn run(&mut self, ms: usize, packets: bool) {
            let pcm = PC.to_le_bytes().repeat(2 * MS);
            for _ in 0..ms {
                for _ in 0..MS {
                    let x = f64::from(self.mem[self.at].get() as u16 as i16);
                    let v = if self.dac == 0 { 0.0 } else { f64::from(below(191 - self.dac)) / 65.536 };
                    self.heard.push(x * v / 32_768.0);
                    self.at = (self.at + 1) % LEN;
                }
                self.p.poll(self.at as u32);
                if packets {
                    self.p.packet(Version::Uac2, Width::S16, &pcm);
                }
                self.ms += 1;
                if self.ms % self.every != 0 {
                    continue;
                }
                if let Some(more) = self.desk.wants() {
                    self.spoken += more.len();
                    more.fill(OWN);
                }
                self.p.poll(self.at as u32);
                self.dac = self.desk.step(self.volumes.0, self.volumes.1, self.voice, &mut self.p);
                self.desk.lay(&mut self.p, None::<fn() -> i16>);
            }
        }
        fn gaps(&self) -> (u32, u32) {
            (self.p.dry, self.p.overfull)
        }
        /// The level heard now.
        fn now(&self) -> f64 {
            *self.heard.last().unwrap()
        }
    }

    fn room(mem: &[Cell<u32>], computer: u8, own: u8) -> Room<'_> {
        Room {
            p: Player::new(mem, 384),
            mem,
            desk: Desk::new(computer),
            dac: computer,
            at: 0,
            ms: 0,
            heard: Vec::new(),
            volumes: (computer, own),
            voice: Voice::Quiet,
            spoken: 0,
            every: 2,
        }
    }

    fn mem() -> Vec<Cell<u32>> {
        std::vec![Cell::new(0); LEN]
    }

    /// A sample at a volume code, as `heard` counts.
    fn at(x: i16, code: u8) -> f64 {
        if code == 0 { 0.0 } else { f64::from(x) / 32.768 * f64::from(below(191 - code)) / 65_536.0 }
    }

    /// Whichever of the two volumes is higher, or the computer muted: the
    /// voice is heard at the player's, the computer at its own (lowered as
    /// asked), and after the voice alone at its own again. No packet is
    /// lost and no level jumps: 2 ms fades are the steepest there is.
    #[test]
    fn each_at_its_own_volume() {
        for (pc, own) in [(191, 183), (191, 91), (100, 183), (40, 183), (150, 150), (0, 183)] {
            for under in [FULL, FULL / 4, 0] {
                let m = mem();
                let mut r = room(&m, pc, own);
                r.run(100, true);
                let before = r.now();
                assert!((before - at(PC, pc)).abs() < 1.0);
                r.voice = Voice::Over(under);
                r.run(100, true);
                let want = at(PC, pc) * f64::from(under) / 65_536.0 + at(OWN, own);
                assert!((r.now() - want).abs() < 1.0, "{pc}/{own}: {} not {want}", r.now());
                r.voice = Voice::Quiet;
                r.run(100, true);
                assert!((r.now() - before).abs() < 1.0, "{pc}/{own}: {} not {before}", r.now());
                assert_eq!(r.gaps(), (0, 0));
                let steepest = (at(PC, pc) + at(OWN, own)) / f64::from(FADE) * 1.1 + 0.5;
                for (i, w) in r.heard.windows(2).enumerate() {
                    assert!((w[1] - w[0]).abs() <= steepest, "{pc}/{own} {under}: {w:?} at {i}");
                }
            }
        }
    }

    /// With the computer the louder one the DAC's volume never moves, so
    /// its sound has no hole; otherwise the hole is under 12 ms.
    #[test]
    fn a_short_soft_hole_at_the_most() {
        for (pc, own, most) in [(191, 100, 0), (100, 191, 12 * MS)] {
            let m = mem();
            let mut r = room(&m, pc, own);
            r.run(50, true);
            r.heard.clear();
            r.voice = Voice::Over(FULL);
            r.run(50, true);
            let first = r.heard.iter().filter(|&&x| x < at(PC, pc) * 0.9).count();
            r.heard.clear();
            r.voice = Voice::Quiet;
            r.run(50, true);
            let last = r.heard.iter().filter(|&&x| x < at(PC, pc) * 0.9).count();
            assert!(first <= most && last <= most, "{pc}/{own}: {first} {last}");
        }
    }

    /// The card task held up for 40 ms at a time, at any moment: gaps in
    /// the voice, but the computer's stream has none, and none of it is
    /// heard louder than it may be.
    #[test]
    fn a_card_task_held_up_costs_the_computer_nothing() {
        for every in [1, 2, 3, 7, 40] {
            let m = mem();
            let mut r = room(&m, 60, 183);
            r.every = every;
            for k in 0..200 {
                r.voice = if k % 3 == 0 { Voice::Quiet } else { Voice::Over(FULL / 4) };
                r.run(23, true);
            }
            assert_eq!(r.gaps(), (0, 0), "{every}");
            assert!((r.p.ring.fill() - 384).abs() <= GUARD as i32, "{every}");
            let most = at(PC, 60) + at(OWN, 183) + 1.0;
            assert!(r.heard.iter().all(|&x| x <= most), "{every}");
        }
    }

    /// Without a stream the voice sounds as well, whole: nothing of it is
    /// asked for before the volume is set.
    #[test]
    fn without_a_stream() {
        for pc in [0, 60, 191] {
            let m = mem();
            let mut r = room(&m, pc, 183);
            r.run(20, false);
            r.voice = Voice::Over(FULL / 4);
            r.run(100, false);
            assert!((r.now() - at(OWN, 183)).abs() < 1.0, "{pc}");
            let heard = r.heard.iter().filter(|&&x| x > 0.0).count();
            // (All but what lies ready, twice 3 ms, and the fade's start.)
            assert!(r.spoken - heard <= 290, "{pc}: {heard} of {}", r.spoken);
        }
    }

    /// The computer turns its volume across the player's while the player
    /// speaks: both end at the right level.
    #[test]
    fn volumes_changed_meanwhile() {
        let m = mem();
        let mut r = room(&m, 60, 120);
        r.voice = Voice::Over(FULL);
        for pc in [60, 80, 191, 120, 121, 119, 0, 60] {
            r.volumes.0 = pc;
            r.run(60, true);
            assert!((r.now() - at(PC, pc) - at(OWN, 120)).abs() < 1.0, "{pc}: {}", r.now());
        }
        // The player's volume at 0: as elsewhere, nothing is said aloud.
        r.volumes = (60, 0);
        r.run(60, true);
        assert!((r.now() - at(PC, 60)).abs() < 1.0);
        let spoken = r.spoken;
        r.run(60, true);
        assert!(r.spoken > spoken + 50 * MS, "it goes on, unheard");
        assert_eq!(r.gaps(), (0, 0));
    }
}
