//! The microphone in the headphones while the recorder listens (AU-13c,
//! 05 §7.5). Headphones near the microphone howl, so the monitor
//!
//! * is quiet on purpose: [`ATTENUATION`] below what the converter hears,
//!   before the volume, and it fades in over half a second;
//! * cuts itself off when it does howl: nothing but feedback (or a hand on
//!   the microphone) holds the input near full scale for
//!   [`HOWL_MS`] without a break. It stays off until it is switched on
//!   again.

/// Right shift of the samples: −18 dB.
pub const ATTENUATION: u32 = 3;
/// The fade from silence.
const FADE_MS: u32 = 500;
/// Peak that counts as howling (−3 dBFS), and for how long.
const HOWL_PEAK: u32 = 23_200;
pub const HOWL_MS: u32 = 400;
/// The input is judged in stretches of this length.
const STRETCH_MS: u32 = 20;

/// What the screen shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Off,
    On,
    /// It howled and switched itself off.
    Cut,
}

/// The monitor's gain and its howl guard. Fixed point, a few operations per
/// sample.
#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    /// Gain, 0 to `FULL`; the step per sample.
    gain: u32,
    step: u32,
    /// Samples per stretch, those so far in this one, its peak.
    stretch: u32,
    n: u32,
    peak: u32,
    /// Loud stretches in a row.
    loud: u32,
    cut: bool,
}

const FULL: u32 = 1 << 24;

impl Monitor {
    /// A monitor at `rate`, starting from silence.
    #[must_use]
    pub const fn new(rate: u32) -> Monitor {
        Monitor {
            gain: 0,
            step: FULL / (rate / 1000 * FADE_MS),
            stretch: rate / 1000 * STRETCH_MS,
            n: 0,
            peak: 0,
            loud: 0,
            cut: false,
        }
    }

    #[must_use]
    pub const fn state(&self) -> State {
        if self.cut { State::Cut } else { State::On }
    }

    /// The headphones' sample for the microphone's.
    #[inline]
    pub fn sample(&mut self, x: i16) -> i16 {
        self.peak = self.peak.max(u32::from(x.unsigned_abs()));
        self.n += 1;
        if self.n >= self.stretch {
            self.loud = if self.peak >= HOWL_PEAK { self.loud + 1 } else { 0 };
            self.cut |= self.loud * STRETCH_MS >= HOWL_MS;
            (self.n, self.peak) = (0, 0);
        }
        self.gain = if self.cut {
            // Off within 4 ms: no click, no more howl.
            self.gain.saturating_sub(self.step * 128)
        } else {
            (self.gain + self.step).min(FULL)
        };
        // 15 bits of gain and 16 of sample.
        ((i32::from(x) * (self.gain >> 9) as i32) >> (15 + ATTENUATION)) as i16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(m: &mut Monitor, ms: usize, f: impl Fn(usize) -> i16) -> std::vec::Vec<i16> {
        (0..ms * 16).map(|i| m.sample(f(i))).collect()
    }

    #[test]
    fn fades_in_and_stays_18_db_down() {
        let mut m = Monitor::new(16_000);
        let y = run(&mut m, 700, |i| if i % 2 == 0 { 8_000 } else { -8_000 });
        assert_eq!(y[0], 0);
        assert!(y[4_000].unsigned_abs() < 600, "half way: {}", y[4_000]);
        assert_eq!((y[11_198], y[11_199]), (1_000, -1_000));
        assert_eq!(m.state(), State::On);
    }

    /// The loop closed: what the headphones play comes back into the
    /// microphone louder than it went out, grows, and is cut.
    #[test]
    fn howling_cuts_it_off() {
        let mut m = Monitor::new(48_000);
        let mut line = [0i32; 48];
        let (mut worst, mut last, mut cut_at) = (0, 0, None);
        for i in 0..48_000 * 3 {
            let back = line[i % 48];
            // Volume up and headphones on the microphone: +20 dB around.
            let x = (back * 80 + if i == 0 { 500 } else { 40 }).clamp(-32_768, 32_767);
            let y = i32::from(m.sample(x as i16));
            line[i % 48] = y;
            worst = worst.max(y.abs());
            last = y;
            if m.state() == State::Cut {
                cut_at.get_or_insert(i);
            }
        }
        assert!(cut_at.is_some_and(|i| i < 48_000), "{cut_at:?}");
        assert_eq!(last, 0);
        assert!(worst <= 4_096, "never louder than −18 dB: {worst}");
    }

    #[test]
    fn loud_talk_does_not_cut_it() {
        let mut m = Monitor::new(16_000);
        // Peaks at full scale, but with the gaps speech has.
        run(&mut m, 5_000, |i| if i / 16 % 400 < 300 && i % 80 < 40 { 32_000 } else { 300 });
        assert_eq!(m.state(), State::On);
        run(&mut m, 500, |i| if i % 80 < 40 { 32_000 } else { -32_000 });
        assert_eq!(m.state(), State::Cut);
        assert_eq!(run(&mut m, 100, |_| 20_000)[1_599], 0);
    }
}
