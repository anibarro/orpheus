//! What the jack output may do.
//!
//! The output of the YM03 has not been measured: how long it holds a
//! constant level, its swing, its impedance (U-AUD-15) and whether the
//! DAC runs at 96 kHz (U-AUD-16) are open. Until a measurement says
//! otherwise ([`Limits::UNMEASURED`]) the engine refuses constant levels,
//! 96 kHz and levels above the headphone limit, whoever asks. A
//! measurement changes the constants here, in one commit with its numbers
//! (docs/plan/01-hardware.md §9).

use crate::level::MAX_DB10;

/// Why a signal was not started.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// A constant level: the output is not measured for it (U-AUD-15).
    Dc,
    /// Too loud, or a level standing too long, at a very low frequency
    /// (U-AUD-15 again).
    Low,
    /// The sample rate is not one the DAC driver has run (U-AUD-16).
    Rate,
    /// Louder than the headphone limit.
    Level,
    /// A frequency outside what the sample rate can make.
    Frequency,
    /// A duration, count or width out of range.
    Timing,
    /// A list, text or name that does not fit.
    TooLong,
}

/// The output's limits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    /// Highest sample rate.
    pub max_rate: u32,
    /// Constant levels allowed.
    pub dc: bool,
    /// Highest peak level, tenths of a dBFS: the headphone limit.
    pub ceiling_db10: i16,
}

impl Limits {
    /// Before U-AUD-15 and U-AUD-16 are measured: at most 48 kHz, no
    /// constant levels, never louder than music at the highest volume step
    /// (the DAC code the volume control already uses for it).
    pub const UNMEASURED: Limits = Limits { max_rate: 48_000, dc: false, ceiling_db10: MAX_DB10 };

    /// The limits with Settings › Sound › Volume limit at `step` (0–30):
    /// the engine runs at the DAC code of step 30 and each volume step is
    /// 1.5 dB, so the limit's distance to 30 lowers the ceiling.
    #[must_use]
    pub fn with_volume_limit(self, step: u8) -> Limits {
        let below = 30 - i16::from(step.min(30));
        Limits { ceiling_db10: self.ceiling_db10.min(-15 * below), ..self }
    }

    /// Whether the DAC may run at `rate`.
    ///
    /// # Errors
    /// [`Refused::Rate`] for a rate the driver has not run.
    pub fn check_rate(&self, rate: u32) -> Result<(), Refused> {
        if matches!(rate, 44_100 | 48_000 | 96_000) && rate <= self.max_rate {
            Ok(())
        } else {
            Err(Refused::Rate)
        }
    }

    /// Whether a peak level is allowed.
    ///
    /// # Errors
    /// [`Refused::Level`] above the ceiling.
    pub fn check_level(&self, db10: i16) -> Result<(), Refused> {
        if db10 <= self.ceiling_db10 { Ok(()) } else { Err(Refused::Level) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmeasured_output_refuses_what_was_not_measured() {
        let l = Limits::UNMEASURED;
        assert!(!l.dc);
        assert_eq!(l.check_rate(48_000), Ok(()));
        assert_eq!(l.check_rate(44_100), Ok(()));
        for r in [0, 8_000, 47_999, 96_000, 192_000] {
            assert_eq!(l.check_rate(r), Err(Refused::Rate), "{r}");
        }
        assert_eq!(l.check_level(0), Ok(()));
        assert_eq!(l.check_level(1), Err(Refused::Level));
    }

    #[test]
    fn the_volume_limit_lowers_the_ceiling() {
        let l = Limits::UNMEASURED.with_volume_limit(20);
        assert_eq!(l.ceiling_db10, -150);
        assert_eq!(l.check_level(-150), Ok(()));
        assert_eq!(l.check_level(-149), Err(Refused::Level));
        assert_eq!(Limits::UNMEASURED.with_volume_limit(30), Limits::UNMEASURED);
        assert_eq!(Limits::UNMEASURED.with_volume_limit(255), Limits::UNMEASURED);
    }
}
