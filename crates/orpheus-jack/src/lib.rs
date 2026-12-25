//! `orpheus-jack`: what the player puts on the headphone jack when it is
//! used as an instrument or a control output instead of for music
//! (docs/plan/05-ui-apps.md §7.17–7.19; WPs JACK-0, JACK-1, JACK-3).
//!
//! * [`keyed`]: a carrier keyed on and off by a list of (on, samples)
//!   segments, repeated while a key is held: infrared codes through an IR
//!   adapter (WP JACK-2 builds the lists), tone keying.
//! * [`engine`]: one source at a time, ramps at start and stop, silence at
//!   every end; [`guard`] on whatever it makes.
//! * [`control`]: tones, pulses, servo, serial and FSK for adapters;
//!   [`profile`] reads `/Peripherals/*.txt`, [`rig`] runs one, with its
//!   timed sequences.
//! * [`generator`]: the signal generator.
//! * [`guard`]: no constant level leaves the engine unnoticed.
//! * [`level`]: levels in tenths of a dB below full scale.
//! * [`note`]: frequencies as notes; [`preset`]: the generator's presets.
//! * [`limits`]: what the output may do. Everything the player's output
//!   has not been measured for (U-AUD-15, U-AUD-16) is refused.
//!
//! `no_std`, no allocation, no `unsafe`. Nothing here touches the
//! hardware: the firmware's card task and the simulator call the engine
//! for blocks of [`Frame`]s and send them to the DAC with the volume, the
//! DSP chain, ReplayGain and the key click bypassed.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod control;
pub mod engine;
pub mod generator;
pub mod guard;
pub mod keyed;
pub mod level;
pub mod limits;
pub mod note;
pub mod preset;
pub mod profile;
pub mod rig;

pub use engine::{End, Engine, Mode};

/// One sample for each contact: left (tip), right (ring).
pub type Frame = [i16; 2];

/// The silent frame.
pub const SILENCE: Frame = [0, 0];

/// `us` microseconds in samples at `rate`, rounded to the nearest one.
#[must_use]
pub const fn samples(us: u32, rate: u32) -> u32 {
    let n = (us as u64 * rate as u64 + 500_000) / 1_000_000;
    if n > u32::MAX as u64 { u32::MAX } else { n as u32 }
}
