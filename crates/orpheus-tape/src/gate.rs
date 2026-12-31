//! When a song may be extracted while the radio goes on (05 §7.3.1).
//!
//! The ring's stage bridges a pause of the card of [`crate::live`]'s size
//! (240 ms on the player). A card that pauses for longer does it more often
//! the more is written, and most when two files are written in turn: an old
//! card lost 37 s of 148 while a song was extracted (2026-12-30). So:
//!
//! * Every step on the card is timed, in frames captured meanwhile. One
//!   longer than the stage bridges is a **strike**: songs wait for 10 s after
//!   the first, twice as long after each further one.
//! * [`CLEAN_S`] of extraction without a strike take one back: a good card
//!   with a rare slow write goes on almost at once.
//! * Nothing waits once the tape has stopped or while it is paused.

/// The wait after the first strike (s).
const WAIT_S: u64 = 10;
/// Strikes counted at most: a wait of 21 minutes.
const MOST: u8 = 8;
/// Extraction without a strike that takes one back (s).
const CLEAN_S: u64 = 15;

/// What the card does until the next look.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Doing {
    #[default]
    Nothing,
    Ring,
    Song,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Gate {
    strikes: u8,
    /// Until this frame songs wait.
    until: u64,
    /// The frame at the last look, and what was begun then.
    at: u64,
    doing: Doing,
    /// Frames of extraction since the last strike.
    clean: u64,
    /// The longest step (frames).
    pub worst: u64,
}

impl Gate {
    /// Between two steps: `now` is the frame captured last, `bridged` the
    /// frames the stage takes at its emptiest. Whether songs may go on.
    pub fn look(&mut self, now: u64, bridged: u64, rate: u32) -> bool {
        let rate = u64::from(rate);
        let took = now.saturating_sub(self.at);
        self.at = now;
        let did = core::mem::take(&mut self.doing);
        if did != Doing::Nothing {
            self.worst = self.worst.max(took);
            if took > bridged {
                self.strikes = (self.strikes + 1).min(MOST);
                self.until = now + ((WAIT_S * rate) << (self.strikes - 1));
                self.clean = 0;
            } else if did == Doing::Song {
                self.clean += took;
                if self.clean >= CLEAN_S * rate {
                    self.clean = 0;
                    self.strikes = self.strikes.saturating_sub(1);
                }
            }
        }
        now >= self.until
    }

    /// What comes next.
    pub fn begin(&mut self, doing: Doing) {
        self.doing = doing;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000;

    /// Steps of `took` ms for `n` times; when the gate opens after.
    fn run(g: &mut Gate, now: &mut u64, doing: Doing, took: u64, n: u32) -> bool {
        let mut open = true;
        for _ in 0..n {
            g.begin(doing);
            *now += took;
            open = g.look(*now, 200, RATE);
        }
        open
    }

    #[test]
    fn songs_wait_longer_after_each_strike_and_not_for_an_idle_card() {
        let (mut g, mut now) = (Gate::default(), 0);
        assert!(run(&mut g, &mut now, Doing::Nothing, 5_000, 1));
        assert!(run(&mut g, &mut now, Doing::Ring, 200, 10));
        for wait in [10_000, 20_000, 40_000] {
            assert!(!run(&mut g, &mut now, Doing::Ring, 1_100, 1));
            assert!(!run(&mut g, &mut now, Doing::Nothing, wait - 1, 1));
            assert!(run(&mut g, &mut now, Doing::Nothing, 1, 1));
        }
        assert_eq!(g.worst, 1_100);
        // At most 21 minutes.
        run(&mut g, &mut now, Doing::Ring, 1_100, 300);
        assert!(run(&mut g, &mut now, Doing::Nothing, 1_280_000, 1));
    }

    #[test]
    fn clean_extraction_takes_strikes_back() {
        let (mut g, mut now) = (Gate::default(), 0);
        run(&mut g, &mut now, Doing::Song, 250, 3);
        assert!(run(&mut g, &mut now, Doing::Nothing, 40_000, 1));
        assert!(run(&mut g, &mut now, Doing::Song, 40, 3 * 375));
        // As the first one again.
        assert!(!run(&mut g, &mut now, Doing::Song, 250, 1));
        assert!(run(&mut g, &mut now, Doing::Nothing, 10_000, 1));
    }
}
