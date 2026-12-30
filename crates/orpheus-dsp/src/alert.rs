//! The alert's sound (05 §7.8, UI-5d): the timer or an alarm rings.
//!
//! * [`Beeps`]: the samples one by one, for a loop that writes the DAC's
//!   ring itself (the idle player, the USB sound card).
//! * [`fill`] and [`Ringer`]: beside a recording or the radio's tape, which
//!   keep the card task. A few whole periods of the tone lie in a short loop
//!   that the DAC's DMA repeats by itself; every [`BEEP_MS`] at most the task
//!   puts the tone or silence into it. No sample of it has a deadline.

/// Pitch.
pub const HZ: u32 = 2000;
/// A beep, and the pause after it.
pub const BEEP_MS: u64 = 100;
/// Beeps in a group, and from one group's start to the next one's.
pub const BEEPS: u64 = 4;
pub const CYCLE_MS: u64 = 1200;
/// The longest that it sounds without a break (the UI ends the ringing after
/// a minute).
pub const MOST_MS: u64 = 61_000;

/// One period of a sine in 32 steps, −12 dBFS.
pub static SINE: [i16; 32] = [
    0, 1561, 3062, 4445, 5657, 6652, 7391, 7846, 8000, 7846, 7391, 6652, 5657, 4445, 3062, 1561, 0, -1561,
    -3062, -4445, -5657, -6652, -7391, -7846, -8000, -7846, -7391, -6652, -5657, -4445, -3062, -1561,
];

/// The sine at `phase` (a period is 2³²).
fn sine(phase: u32) -> i16 {
    SINE.get((phase >> 27) as usize).copied().unwrap_or(0)
}

/// The tone for an interrupt, which cannot read a table in the flash: a
/// triangle as loud as [`SINE`].
#[inline(always)]
#[must_use]
pub const fn triangle(phase: u32) -> i16 {
    // -32,768 to 32,767 and back in a period.
    let p = (phase >> 15) as i32;
    let v = if p < 0x1_0000 { p - 0x8000 } else { 0x1_7FFF - p };
    (v * 8000 / 0x8000) as i16
}

/// The alert's samples at a rate: four 100 ms beeps of 2 kHz, 100 ms apart,
/// every 1.2 s.
pub struct Beeps {
    step: u32,
    beep: u32,
    cycle: u32,
    phase: u32,
    n: u32,
}

impl Beeps {
    #[must_use]
    pub fn new(rate: u32) -> Beeps {
        let step = ((u64::from(HZ) << 32) / u64::from(rate.max(1))) as u32;
        Beeps { step, beep: (rate / 10).max(1), cycle: (rate * 6 / 5).max(1), phase: 0, n: 0 }
    }

    /// The next sample (both channels).
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> i16 {
        let t = self.n % self.cycle;
        let on = t < 2 * BEEPS as u32 * self.beep && (t / self.beep).is_multiple_of(2);
        let v = if on { sine(self.phase) } else { 0 };
        self.phase = self.phase.wrapping_add(self.step);
        self.n = self.n.wrapping_add(1);
        v
    }
}

/// The longest loop in stereo frames.
pub const LOOP_MAX: usize = 96;

/// Frames of the loop at `rate`: whole periods of the tone at each rate of
/// the DAC, and whole bursts (8 words) of the DMA.
#[must_use]
pub const fn loop_frames(rate: u32) -> usize {
    if rate.is_multiple_of(11_025) { 88 } else { LOOP_MAX }
}

/// The tone (`on`) or silence into a loop of [`loop_frames`] stereo frames.
pub fn fill(out: &mut [u32], rate: u32, on: bool) {
    let n = out.len().max(1) as u64;
    let rate = u64::from(rate.max(1));
    // Whole periods in the loop, the nearest to the pitch.
    let periods = ((u64::from(HZ) * n + rate / 2) / rate).max(1);
    for (i, o) in out.iter_mut().enumerate() {
        let phase = (((i as u64 * periods) << 32) / n) as u32;
        let v = if on { sine(phase) } else { 0 };
        let v = u32::from(v as u16);
        *o = v | v << 16;
    }
}

/// When the tone sounds, from "it rings" and the time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ringer {
    since: Option<u64>,
}

impl Ringer {
    #[must_use]
    pub const fn new() -> Ringer {
        Ringer { since: None }
    }

    /// Now: `None`, the DAC is not needed; else the tone or the pause
    /// between two beeps. After [`MOST_MS`] silent until the next alert.
    pub fn step(&mut self, rings: bool, now_ms: u64) -> Option<bool> {
        if !rings {
            self.since = None;
            return None;
        }
        let t = now_ms.saturating_sub(*self.since.get_or_insert(now_ms));
        (t < MOST_MS).then(|| {
            let beep = t % CYCLE_MS / BEEP_MS;
            beep < 2 * BEEPS && beep.is_multiple_of(2)
        })
    }

    /// Milliseconds until [`Self::step`] says something else, if the ringing
    /// goes on; [`BEEP_MS`] while nothing rings. Never under 10.
    #[must_use]
    pub fn wait_ms(&self, now_ms: u64) -> u64 {
        let t = self.since.map_or(0, |s| now_ms.saturating_sub(s));
        (BEEP_MS - t % BEEP_MS).max(10)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const RATES: [u32; 13] = [
        8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400,
        192_000,
    ];

    #[test]
    fn the_loop_repeats_without_a_step_at_two_kilohertz() {
        for rate in RATES {
            let n = loop_frames(rate);
            assert!(n <= LOOP_MAX && n % 8 == 0);
            let mut l = [0u32; LOOP_MAX];
            let l = &mut l[..n];
            fill(l, rate, true);
            let s: Vec<i32> = l.iter().map(|w| i32::from(*w as u16 as i16)).collect();
            assert!(l.iter().all(|w| w >> 16 == w & 0xFFFF), "both channels");
            // Over the seam too: as many rises through zero as periods.
            let rises = (0..n).filter(|&i| s[i] <= 0 && s[(i + 1) % n] > 0).count() as u32;
            let hz = f64::from(rises) * f64::from(rate) / n as f64;
            assert!((hz - 2000.0).abs() < 10.0, "{rate}: {hz} Hz");
            // No step over the seam larger than within a period.
            let step = |i: usize| (s[(i + 1) % n] - s[i]).abs();
            let inside = (0..n - 1).map(step).max().unwrap();
            assert!(step(n - 1) <= inside, "{rate}: a click each lap");
            // (Six samples a period at 12 kHz miss the very top.)
            let peak = |v: &mut dyn Iterator<Item = i32>| v.max().unwrap();
            let mut b = Beeps::new(rate);
            let same = peak(&mut (0..n).map(|_| i32::from(b.next())));
            let here = peak(&mut s.iter().copied());
            assert!((here - same).abs() <= 700, "{rate}: as loud as `Beeps`, {here} for {same}");
            fill(l, rate, false);
            assert!(l.iter().all(|w| *w == 0));
        }
    }

    #[test]
    fn the_triangle_is_as_loud_and_steady() {
        let t: Vec<i16> = (0..64u32).map(|i| triangle(i << 26)).collect();
        assert_eq!(t.iter().min(), Some(&-8000));
        assert!(t.iter().max().is_some_and(|m| (7_990..=8_000).contains(m)));
        assert!((0..64).all(|i| (i32::from(t[i]) - i32::from(t[(i + 1) % 64])).abs() <= 500));
    }

    /// The rhythm of [`Beeps`], sampled each millisecond, is [`Ringer`]'s.
    #[test]
    fn the_same_rhythm_as_in_the_idle_player() {
        let mut b = Beeps::new(16_000);
        let mut r = Ringer::new();
        for ms in 0..5_000 {
            let loud = (0..16).filter(|_| b.next() != 0).count() > 0;
            assert_eq!(r.step(true, 77 + ms), Some(loud), "{ms} ms");
        }
    }

    /// Regression (2026-12-26, found reading the code, REC-FIX): an alarm or
    /// the timer rang with screen and backlight only while a recording or the
    /// radio's tape ran. The beeps were made by the card task's idle loop
    /// alone, and that stands still until the recording is over. They come
    /// now from [`Ringer`], which both run beside themselves.
    #[test]
    fn regress_alarm_silent_while_recording() {
        // A recording of three minutes; the alarm rings after 20.05 s and is
        // stopped after 30 s; a second one nobody stops.
        let rings = |t: u64| (20_050..50_050).contains(&t) || (80_000..140_000).contains(&t);
        let (mut r, mut t) = (Ringer::new(), 0);
        let (mut tone, mut dac) = (0, 0);
        let mut first = None;
        while t < 180_000 {
            let now = r.step(rings(t), t);
            let w = r.wait_ms(t);
            assert!((10..=BEEP_MS).contains(&w));
            if now == Some(true) {
                first.get_or_insert(t);
                tone += w;
            }
            dac += if now.is_some() { w } else { 0 };
            assert!(rings(t) || now.is_none(), "{t}: the DAC is given back");
            t += w;
        }
        assert!(first.is_some_and(|f| f <= 20_050 + BEEP_MS), "{first:?}");
        assert!((89_000..=91_000).contains(&dac), "{dac} ms with the DAC");
        assert!((29_000..=31_000).contains(&tone), "{tone} ms of tone: a third");
    }

    #[test]
    fn an_alert_that_nobody_ends_falls_silent() {
        let mut r = Ringer::new();
        assert_eq!(r.step(true, 5), Some(true));
        assert_eq!(r.step(true, 5 + MOST_MS), None);
        assert_eq!(r.step(true, 5 + 2 * MOST_MS), None);
        assert_eq!(r.step(false, 200_000), None);
        assert_eq!(r.step(true, 200_100), Some(true), "the next one sounds");
    }
}
