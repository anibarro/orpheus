//! A [`Signal`] for the jack output engine.
//!
//! The adapter has two IR LEDs in anti-parallel between the left and the
//! right contact. `orpheus_jack::keyed` plays a sine at *half* the carrier
//! frequency on the left and its negative on the right: each LED lights in
//! its half wave, so light comes at the full carrier frequency from a
//! 48 kHz DAC. What that gives for infrared (measured in
//! `tests/carrier.rs`):
//!
//! * **Frequency error**: the oscillator's step is a 32-bit fraction of the
//!   sample rate, so below 0.0001 Hz for every carrier; the DAC's clock
//!   decides (−15 ppm measured on the player, 01 §9: 0.6 Hz at 38 kHz).
//! * **Highest carrier**: 0.9 × the sample rate, 43,200 Hz at 48 kHz and
//!   39,690 Hz at 44.1 kHz. So the output runs at 48 kHz: Sony's 40 kHz is
//!   out of reach at 44.1. Higher carriers (56 kHz, 455 kHz) are refused.
//! * **Edges**: at the nearest sample, at most 10.4 µs off at 48 kHz, and
//!   never adding up within a part.
//! * **Duty**: an LED conducts while the voltage across the pair is above
//!   its forward voltage: with the peak at `r` times that, for a fraction
//!   `1 − (2/π)·asin(1/r)` of the time. About a third (what remotes use)
//!   needs a peak 1.15 times the forward voltage; twice gives two thirds.

use orpheus_jack::keyed::{Carrier, Clock, Code};
use orpheus_jack::limits::{Limits, Refused};

use crate::signal::{MAX_DURS, Signal};

/// The usual carrier, Hz.
pub const DEFAULT_HZ: u32 = 38_000;
/// Carriers outside this range are mistakes in a file.
pub const MIN_HZ: u32 = 10_000;
pub const MAX_HZ: u32 = 500_000;

/// The output's sample rate for infrared.
pub const RATE: u32 = 48_000;

/// A code for the engine.
pub type JackCode = Code<MAX_DURS>;

/// Whether the output can make `hz`.
#[must_use]
pub fn reachable(hz: u32, limits: &Limits) -> bool {
    Carrier::antiphase(hz, RATE, limits.ceiling_db10, limits).is_ok()
}

/// Make `c` the code of `sig` for the engine, at `level_db10`.
///
/// # Errors
/// [`Refused`]: the carrier or the level is not possible.
pub fn fill(c: &mut JackCode, sig: &Signal, level_db10: i16, limits: &Limits) -> Result<(), Refused> {
    c.reset(Carrier::antiphase(sig.carrier, RATE, level_db10, limits)?);
    let mut clock = Clock::new(RATE);
    let on = |i: usize| i % 2 == 0;
    c.extend_first(sig.once().iter().enumerate().map(|(i, &us)| clock.segment(on(i), u32::from(us))))?;
    let mut clock = Clock::new(RATE);
    c.extend_repeat(sig.repeat().iter().enumerate().map(|(i, &us)| clock.segment(on(i), u32::from(us))))?;
    c.min_repeats = u16::from(sig.min_repeats);
    Ok(())
}
