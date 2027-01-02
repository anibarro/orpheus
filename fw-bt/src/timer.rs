//! Monotonic time from a free-running 32-bit reload down-counter.

use core::num::NonZeroU32;

pub mod alarm;
pub mod rate;

/// Timer1 register layout used by the ATS2851 reference firmware.
pub const TIMER1_CONTROL: usize = 0xc012_0120;
pub const TIMER1_RELOAD: usize = 0xc012_0124;
pub const TIMER1_COUNT: usize = 0xc012_0128;

const ENABLE_RELOAD: u32 = (1 << 5) | (1 << 2);
const CLOCK_GATES: usize = 0xc000_1008;
const TIMER_GATE: u32 = 1 << 14;

fn clock_enabled(mut read: impl FnMut(usize) -> u32) -> bool {
    read(CLOCK_GATES) & TIMER_GATE != 0
}

/// Select the earliest populated deadline. Keep one selector in the flat image.
#[inline(never)]
pub fn earliest_deadline(deadlines: &[Option<u64>]) -> Option<u64> {
    let mut earliest = None;
    for &deadline in deadlines {
        if let Some(deadline) = deadline {
            earliest = Some(earliest.map_or(deadline, |current: u64| current.min(deadline)));
        }
    }
    earliest
}

/// Form a millisecond deadline. Share the 64-bit saturation code on MIPS32.
#[inline(never)]
pub(crate) const fn deadline_after(now: u64, delay: u32) -> u64 {
    now.saturating_add(delay as u64)
}

/// Timer scaling divides a wide numerator by a verified 32-bit clock rate.
/// Keep the common short interval in the CPU's native divider.
#[inline(never)]
fn divide_ticks(ticks: u64, divisor: NonZeroU32) -> (u64, u32) {
    let divisor = divisor.get();
    let upper = (ticks >> 32) as u32;
    let mut lower = ticks as u32;
    if upper == 0 {
        return (u64::from(lower / divisor), lower % divisor);
    }
    let high_quotient = upper / divisor;
    let mut remainder = upper % divisor;
    for _ in 0..32 {
        // Feed the next numerator bit into the remainder. Its carry is
        // enough to establish that the widened remainder exceeds divisor.
        let doubled = (remainder << 1) | (lower >> 31);
        let subtract = remainder >> 31 != 0 || doubled >= divisor;
        remainder = if subtract { doubled.wrapping_sub(divisor) } else { doubled };
        lower = (lower << 1) | u32::from(subtract);
    }
    ((u64::from(high_quotient) << 32) | u64::from(lower), remainder)
}

/// Check that Timer1 is enabled and reloads over the full 32-bit range.
#[must_use]
pub const fn timer1_runs_full_range(control: u32, reload: u32) -> bool {
    control & ENABLE_RELOAD == ENABLE_RELOAD && reload == u32::MAX
}

/// Read a live full-range Timer1 counter. Check the clock gate before
/// touching the timer and require its configuration for each sample.
pub fn timer1_count(mut read: impl FnMut(usize) -> u32) -> Option<u32> {
    if !clock_enabled(&mut read) || !timer1_runs_full_range(read(TIMER1_CONTROL), read(TIMER1_RELOAD)) {
        return None;
    }
    Some(read(TIMER1_COUNT))
}

/// Samples must be separated by less than one full counter period. Keep
/// the same counter source, clock rate and reload value while using it.
pub struct Monotonic {
    now_ms: u64,
    counter: u32,
    ticks_per_second: NonZeroU32,
    fraction: u32,
}

impl Monotonic {
    #[must_use]
    pub const fn new(counter: u32, ticks_per_second: NonZeroU32, now_ms: u64) -> Self {
        Self { now_ms, counter, ticks_per_second, fraction: 0 }
    }

    /// Return the last sampled time and a conservative deadline for the
    /// next sample. Sampling within half a wrap leaves time to service the
    /// interrupt even when there are no other runtime deadlines.
    #[must_use]
    pub fn sample_window(&self) -> (u64, u64) {
        let (limit_ms, _) = divide_ticks((1u64 << 31) * 1000, self.ticks_per_second);
        (self.now_ms, self.now_ms.saturating_add(limit_ms))
    }

    /// Update the counter sample and return elapsed whole milliseconds from
    /// the caller's epoch. Sub-millisecond time carries into the next sample.
    pub fn observe(&mut self, counter: u32) -> u64 {
        let ticks = self.counter.wrapping_sub(counter);
        self.counter = counter;
        let scaled = u64::from(ticks) * 1000 + u64::from(self.fraction);
        let (whole, fraction) = divide_ticks(scaled, self.ticks_per_second);
        self.fraction = fraction;
        self.now_ms = self.now_ms.saturating_add(whole);
        self.now_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_clock_division_matches_native_quotients_and_remainders() {
        for rate in [1, 2, 1_000, 32_768, 23_400_000, 1 << 31, (1 << 31) + 1, u32::MAX - 1, u32::MAX] {
            let divisor = NonZeroU32::new(rate).unwrap();
            let wide = u64::from(rate);
            for ticks in
                [0, wide - 1, wide, wide + 1, u64::from(u32::MAX), 1 << 32, 1 << 40, 1 << 63, u64::MAX]
            {
                assert_eq!(divide_ticks(ticks, divisor), (ticks / wide, (ticks % wide) as u32));
            }
        }
    }

    #[test]
    fn full_range_requires_running_and_reload_but_accepts_pending_irq() {
        assert!(timer1_runs_full_range(0x24, u32::MAX));
        assert!(timer1_runs_full_range(0x25, u32::MAX));
        assert!(!timer1_runs_full_range(0x20, u32::MAX));
        assert!(!timer1_runs_full_range(0x04, u32::MAX));
        assert!(!timer1_runs_full_range(0x24, u32::MAX - 1));
    }

    #[test]
    fn timer1_samples_only_a_clocked_full_range_counter() {
        assert_eq!(
            timer1_count(|address| {
                assert_eq!(address, CLOCK_GATES);
                0
            }),
            None
        );
        assert_eq!(
            timer1_count(|address| match address {
                CLOCK_GATES => TIMER_GATE,
                TIMER1_CONTROL => 0x24,
                TIMER1_RELOAD => 99,
                _ => panic!("read a counter with the wrong reload"),
            }),
            None
        );
        assert_eq!(
            timer1_count(|address| match address {
                CLOCK_GATES => TIMER_GATE,
                TIMER1_CONTROL => 0x25,
                TIMER1_RELOAD => u32::MAX,
                TIMER1_COUNT => 42,
                _ => panic!("unexpected Timer1 register"),
            }),
            Some(42)
        );
    }

    #[test]
    fn accumulates_exact_time_across_wrap_and_small_samples() {
        let hz = NonZeroU32::new(24_000_000).unwrap();
        let mut counter = 8;
        let mut clock = Monotonic::new(counter, hz, 90);
        assert_eq!(clock.observe(counter), 90);
        for step in 1..=48 {
            counter = counter.wrapping_sub(1_000);
            assert_eq!(clock.observe(counter), 90 + step / 24);
        }
        assert_eq!(clock.observe(counter), 92);
        let mut clock = Monotonic::new(u32::MAX, hz, 0);
        assert_eq!(clock.observe(0), 178_956);
    }

    #[test]
    fn supports_non_integral_ticks_per_millisecond_and_saturates_epoch() {
        let hz = NonZeroU32::new(32_768).unwrap();
        let mut clock = Monotonic::new(0, hz, 0);
        for ticks in 1u32..=32_768 {
            assert_eq!(clock.observe(0u32.wrapping_sub(ticks)), u64::from(ticks) * 1000 / 32_768);
        }
        let mut clock = Monotonic::new(u32::MAX, NonZeroU32::MIN, u64::MAX - 500);
        assert_eq!(clock.observe(0), u64::MAX);
        assert_eq!(clock.observe(u32::MAX), u64::MAX);
    }

    #[test]
    fn sample_window_tracks_the_latest_sample_and_half_wrap() {
        let mut clock = Monotonic::new(0, NonZeroU32::new(24_000_000).unwrap(), 100);
        assert_eq!(clock.sample_window(), (100, 89_578));
        assert_eq!(clock.observe(0u32.wrapping_sub(24_000)), 101);
        assert_eq!(clock.sample_window(), (101, 89_579));
        let slow = Monotonic::new(0, NonZeroU32::new(32_768).unwrap(), 0);
        assert_eq!(slow.sample_window(), (0, 65_536_000));
        let saturated = Monotonic::new(0, NonZeroU32::new(u32::MAX).unwrap(), u64::MAX - 1);
        assert_eq!(saturated.sample_window(), (u64::MAX - 1, u64::MAX));
    }
}
