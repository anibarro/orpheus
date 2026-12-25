//! Controls for the ATS2851 audio ADC from the AGPTEK reference.

pub mod analog;
pub mod capture;
pub mod clock;
pub mod dma;
pub mod fifo;
pub mod rate;
pub mod signal;

use crate::mmio::write_fields;

/// Audio ADC register block.
pub const ADC_BASE: usize = 0xc005_1000;
/// ADC PCM data register.
pub const ADC_DATA: usize = ADC_BASE + 0x14;
pub const ADC_CLOCK: usize = 0xc000_1080;

const PLL_ENABLE: u32 = 1 << 4;
const PLL_FAMILY_44K1: u32 = 1 << 3;
const PLL_APS_MASK: u32 = 0x0f;
const PLL_DEFAULT_TRIM: u32 = 4;
const ADC_SELECT_PLL1: u32 = 1 << 4;
const ADC_DIVIDER_MASK: u32 = 0x3f;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pll {
    Zero,
    One,
}

impl Pll {
    #[must_use]
    pub const fn address(self) -> usize {
        match self {
            Self::Zero => 0xc000_0118,
            Self::One => 0xc000_011c,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    UnsupportedSampleRate,
    NoAvailablePll,
}

/// Register values for an ADC sample clock at 256 times the PCM rate.
/// The board applies these while capture is stopped and owns clock sharing
/// and PLL stabilization before enabling the ADC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockPlan {
    pub pll: Pll,
    /// A write to the selected PLL if it needs to be enabled.
    pub pll_control: Option<u32>,
    /// New `ADC_CLOCK` value with the unrelated fields preserved.
    pub adc_clock: u32,
}

impl ClockPlan {
    /// Reuse a running PLL in the required family, preserving its trim. If
    /// needed, choose a disabled PLL. A running PLL in use by the other
    /// family is left alone. Pass the current controls with the clock held
    /// against concurrent changes until the plan is applied or discarded.
    pub const fn new(sample_rate_hz: u32, pll0: u32, pll1: u32, adc_clock: u32) -> Result<Self, ClockError> {
        let (family, divider) = match sample_rate_hz {
            16_000 => (0, 6),
            32_000 => (0, 4),
            44_100 => (PLL_FAMILY_44K1, 3),
            48_000 => (0, 3),
            _ => return Err(ClockError::UnsupportedSampleRate),
        };
        let matching = PLL_ENABLE | family;
        let mask = PLL_ENABLE | PLL_FAMILY_44K1;
        let (pll, enable) = if pll0 & mask == matching {
            (Pll::Zero, None)
        } else if pll1 & mask == matching {
            (Pll::One, None)
        } else if pll0 & PLL_ENABLE == 0 {
            (Pll::Zero, Some(pll0))
        } else if pll1 & PLL_ENABLE == 0 {
            (Pll::One, Some(pll1))
        } else {
            return Err(ClockError::NoAvailablePll);
        };
        let pll_control = match enable {
            Some(current) => Some((current & !PLL_APS_MASK) | matching | PLL_DEFAULT_TRIM),
            None => None,
        };
        let source = match pll {
            Pll::Zero => 0,
            Pll::One => ADC_SELECT_PLL1,
        };
        let adc_clock = (adc_clock & !ADC_DIVIDER_MASK) | source | divider;
        Ok(Self { pll, pll_control, adc_clock })
    }
}

#[cfg(test)]
mod tests {
    use super::{ClockError, ClockPlan, Pll};

    #[test]
    fn programs_the_reference_divider_for_each_sbc_rate() {
        for (rate, pll_control, divider) in
            [(16_000, 0x14, 6), (32_000, 0x14, 4), (44_100, 0x1c, 3), (48_000, 0x14, 3)]
        {
            assert_eq!(
                ClockPlan::new(rate, 0xa009, 0, 0xf07f),
                Ok(ClockPlan {
                    pll: Pll::Zero,
                    pll_control: Some(0xa000 | pll_control),
                    adc_clock: 0xf040 | divider,
                })
            );
        }
    }

    #[test]
    fn keeps_an_existing_pll_trim_and_uses_the_second_pll_when_needed() {
        assert_eq!(
            ClockPlan::new(44_100, 0, 0xab1f, 0xc001),
            Ok(ClockPlan { pll: Pll::One, pll_control: None, adc_clock: 0xc013 })
        );
        assert_eq!(
            ClockPlan::new(48_000, 0x1019, 0xc00a, 0xe023),
            Ok(ClockPlan { pll: Pll::One, pll_control: Some(0xc014), adc_clock: 0xe013 })
        );
    }

    #[test]
    fn rejects_unsupported_rates_and_two_running_incompatible_plls() {
        assert_eq!(ClockPlan::new(96_000, 0, 0, 0), Err(ClockError::UnsupportedSampleRate));
        assert_eq!(ClockPlan::new(44_100, 0x14, 0x17, 0), Err(ClockError::NoAvailablePll));
    }
}
