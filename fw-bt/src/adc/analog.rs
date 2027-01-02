//! Analog ADC control from the AGPTEK reference.

use super::{ADC_BASE, ADC_CLOCK, fifo, write_fields};
use crate::mmio::Registers;

pub mod routing;
mod setup;

pub use setup::{Configuration, configure};

const FIRST_CONTROL: usize = ADC_BASE + 0x04;
const SECOND_CONTROL: usize = ADC_BASE + 0x08;
const INPUT_CONTROL: usize = ADC_BASE + 0x1c;
const CONTROL: usize = ADC_BASE + 0x20;
const COMMON_ANALOG_CONTROL: usize = ADC_BASE + 0x24;

const GAIN_MASK: u32 = 0x0f;
const ANALOG_CLOCK: u32 = 1 << 13;
const FILTER_CLOCKS: u32 = (1 << 15) | (1 << 14);
pub(super) const PATH_CLOCKS: u32 = ANALOG_CLOCK | FILTER_CLOCKS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfiguration,
    InvalidGain,
    ClockDisabled,
    ChannelsActive,
    FifoEnabled,
    PathClocksEnabled,
    WriteFailed,
    RestoreFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    First,
    Second,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Snapshot {
    pub adc_clock: u32,
    pub first_control: u32,
    pub second_control: u32,
    pub input_control: u32,
    pub control: u32,
    pub common_analog_control: u32,
}

/// Read the configuration without accessing the PCM FIFO. The board holds
/// the ADC module gate on and serializes access to the clock and ADC block.
pub fn snapshot(registers: &mut impl Registers) -> Result<Snapshot, Error> {
    check_clock(registers)?;
    Ok(Snapshot {
        adc_clock: registers.read(ADC_CLOCK),
        first_control: registers.read(FIRST_CONTROL),
        second_control: registers.read(SECOND_CONTROL),
        input_control: registers.read(INPUT_CONTROL),
        control: registers.read(CONTROL),
        common_analog_control: registers.read(COMMON_ANALOG_CONTROL),
    })
}

/// Enable the FIR and CIC filter clocks followed by the analog ADC clock,
/// or clear all three gates. Both digital channels must be stopped. The
/// board supplies a stable ADC source and owns these gates for the operation.
pub fn set_clocks(registers: &mut impl Registers, enabled: bool) -> Result<(), Error> {
    check_stopped(registers)?;
    let original = registers.read(ADC_CLOCK);
    if enabled {
        if write_fields(registers, ADC_CLOCK, FILTER_CLOCKS, FILTER_CLOCKS)
            && write_fields(registers, ADC_CLOCK, ANALOG_CLOCK, ANALOG_CLOCK)
        {
            return Ok(());
        }
    } else if write_fields(registers, ADC_CLOCK, PATH_CLOCKS, 0) {
        return Ok(());
    }
    Err(restore_fields(registers, ADC_CLOCK, PATH_CLOCKS, original))
}

/// Set one converter's raw four-bit gain field. The gain of an input also
/// depends on its board routing and upstream gain stages. Both digital
/// channels must be stopped, and the board serializes access to this block.
pub fn set_gain(registers: &mut impl Registers, channel: Channel, code: u32) -> Result<(), Error> {
    if code > GAIN_MASK {
        return Err(Error::InvalidGain);
    }
    check_stopped(registers)?;
    let address = match channel {
        Channel::First => FIRST_CONTROL,
        Channel::Second => SECOND_CONTROL,
    };
    let original = registers.read(address);
    if write_fields(registers, address, GAIN_MASK, code) {
        Ok(())
    } else {
        Err(restore_fields(registers, address, GAIN_MASK, original))
    }
}

fn check_clock(registers: &mut impl Registers) -> Result<(), Error> {
    if fifo::clock_enabled(registers) { Ok(()) } else { Err(Error::ClockDisabled) }
}

fn check_stopped(registers: &mut impl Registers) -> Result<(), Error> {
    check_clock(registers)?;
    if fifo::channels_active(registers) { Err(Error::ChannelsActive) } else { Ok(()) }
}

fn restore_fields(registers: &mut impl Registers, address: usize, mask: u32, previous: u32) -> Error {
    if write_fields(registers, address, mask, previous) { Error::WriteFailed } else { Error::RestoreFailed }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::*;

    struct ClockRegisters {
        clock: u32,
        ignored_values: &'static [u32],
        writes: Vec<u32>,
    }

    impl Registers for ClockRegisters {
        fn read(&mut self, address: usize) -> u32 {
            match address {
                fifo::CLOCK_GATES => fifo::ADC_GATE,
                fifo::DIGITAL_CONTROL => 0,
                ADC_CLOCK => self.clock,
                _ => panic!("unexpected analog clock read"),
            }
        }

        fn write(&mut self, address: usize, value: u32) {
            assert_eq!(address, ADC_CLOCK);
            self.writes.push(value);
            if !self.ignored_values.contains(&value) {
                self.clock = value;
            }
        }
    }

    #[test]
    fn applies_filters_before_the_analog_clock_and_preserves_dmic_and_divider() {
        let original = 0x0100_1213;
        let mut registers = ClockRegisters { clock: original, ignored_values: &[], writes: Vec::new() };
        assert_eq!(set_clocks(&mut registers, true), Ok(()));
        assert_eq!(set_clocks(&mut registers, true), Ok(()));
        assert_eq!(set_clocks(&mut registers, false), Ok(()));
        assert_eq!(registers.writes, [0x0100_d213, 0x0100_f213, original]);
        assert_eq!(registers.clock, original);
    }

    #[test]
    fn restores_the_filters_if_the_analog_clock_write_fails() {
        for (ignored, expected, end) in [
            (&[0xf013][..], Error::WriteFailed, 0x1013),
            (&[0xf013, 0x1013][..], Error::RestoreFailed, 0xd013),
        ] {
            let mut registers = ClockRegisters { clock: 0x1013, ignored_values: ignored, writes: Vec::new() };
            assert_eq!(set_clocks(&mut registers, true), Err(expected));
            assert_eq!(registers.writes, [0xd013, 0xf013, 0x1013]);
            assert_eq!(registers.clock, end);
        }
    }
}
