//! The constant-level guard: while the output is not measured for it
//! (U-AUD-15), nothing the engine makes may be a constant level or have
//! much of one in it.
//!
//! Two limits, watched on the finished samples whatever made them:
//!
//! * no level other than silence stands still longer than [`HOLD_US`];
//! * the average of each contact, through a low-pass of [`TAU_MS`], stays
//!   under a quarter of full scale ([`MEAN_MAX`]).
//!
//! Every signal is also checked before it starts (`generator`, `control`), with
//! a message the user can act on; the guard is the second line. When it
//! trips the engine goes silent and says so.

use crate::Frame;

/// Longest constant level, µs.
pub const HOLD_US: u32 = 50_000;
/// Time constant of the average, ms.
pub const TAU_MS: u32 = 100;
/// Largest average, of full scale.
pub const MEAN_MAX: f32 = 0.25;

/// The guard's state.
#[derive(Clone, Copy, Debug)]
pub struct Guard {
    on: bool,
    /// Samples a millisecond (the average moves once each).
    ms: u32,
    hold: u32,
    n: u32,
    sum: [i32; 2],
    mean: [f32; 2],
    last: Frame,
    run: [u32; 2],
}

impl Guard {
    /// A guard at `rate`; `on` false (an output measured for constant
    /// levels) lets everything through.
    #[must_use]
    pub fn new(rate: u32, on: bool) -> Guard {
        Guard {
            on,
            ms: (rate / 1000).max(1),
            hold: crate::samples(HOLD_US, rate),
            n: 0,
            sum: [0; 2],
            mean: [0.0; 2],
            last: [0; 2],
            run: [0; 2],
        }
    }

    /// Look at finished samples; false when a limit is passed.
    #[must_use]
    pub fn pass(&mut self, out: &[Frame]) -> bool {
        if !self.on {
            return true;
        }
        let mut ok = true;
        for f in out {
            for c in 0..2 {
                let v = f[c];
                self.sum[c] += i32::from(v);
                if v == self.last[c] && v != 0 {
                    self.run[c] += 1;
                    ok &= self.run[c] <= self.hold;
                } else {
                    self.last[c] = v;
                    self.run[c] = 1;
                }
            }
            self.n += 1;
            if self.n == self.ms {
                self.n = 0;
                for c in 0..2 {
                    let x = self.sum[c] as f32 / (self.ms as f32 * 32767.0);
                    self.sum[c] = 0;
                    self.mean[c] += (x - self.mean[c]) / TAU_MS as f32;
                    ok &= self.mean[c].abs() <= MEAN_MAX;
                }
            }
        }
        ok
    }
}

/// Whether a wave of zero average passes the guard at peak `gain` and
/// period `period_us`: `area` is the largest area it encloses on one side
/// of zero, in peaks × periods (a square: ½), `flat` its longest constant
/// part, in periods. A tenth is kept in hand.
#[must_use]
pub fn wave_ok(gain: f32, period_us: f32, area: f32, flat: f32) -> bool {
    flat * period_us <= HOLD_US as f32 * 0.98
        && gain * area * period_us <= MEAN_MAX * 0.9 * (TAU_MS * 1000) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_levels_trip_and_silence_does_not() {
        let mut g = Guard::new(48_000, true);
        assert!(g.pass(&[[0, 0]; 480_000]));
        // −30 dBFS stands still for 50 ms and one sample.
        assert!(g.pass(&[[0, 1036]; 2400]));
        assert!(!g.pass(&[[0, 1036]; 1]));
        let mut off = Guard::new(48_000, false);
        assert!(off.pass(&[[32767, -32767]; 96_000]));
    }

    #[test]
    fn a_hidden_constant_part_trips() {
        // 1 kHz pulses, half the time on, one side only: the average is
        // half the peak.
        let wave = |peak: i16| {
            std::vec::Vec::from_iter((0..48_000).map(|i| [if i % 48 < 24 { peak } else { 0 }, 0]))
        };
        assert!(!Guard::new(48_000, true).pass(&wave(32_767)));
        assert!(Guard::new(48_000, true).pass(&wave(15_000)));
    }
}
