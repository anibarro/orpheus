//! Digital ADC FIFO control from the AGPTEK ATS2851 reference.

use super::dma::Registers;
use super::{ADC_BASE, write_fields};

pub const CLOCK_GATES: usize = 0xc000_1008;
pub const ADC_GATE: u32 = 1 << 24;
pub const DIGITAL_CONTROL: usize = ADC_BASE;
pub const FIFO_CONTROL: usize = ADC_BASE + 0x0c;
pub const STATUS: usize = ADC_BASE + 0x10;

const FIFO_ENABLE: u32 = 1;
const FIFO_MODE_MASK: u32 = 0x0f;
const DMA_FIFO_MODE: u32 = 0x0b;
const DMA_REQUESTS: u32 = 1 << 7;
const CHANNEL_MASK: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Channels {
    Off = 0,
    First = 1,
    Second = 2,
    Both = 3,
}

impl Channels {
    #[must_use]
    pub const fn from_mask(mask: u32) -> Option<Self> {
        Some(match mask {
            0 => Self::Off,
            1 => Self::First,
            2 => Self::Second,
            3 => Self::Both,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    ClockDisabled,
    Unprepared,
    ChannelsActive,
    ChannelWriteFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub digital_control: u32,
    pub fifo_control: u32,
    pub status: u32,
}

fn check_clock(registers: &mut impl Registers) -> Result<(), Error> {
    if !clock_enabled(registers) {
        return Err(Error::ClockDisabled);
    }
    Ok(())
}

pub(super) fn clock_enabled(registers: &mut impl Registers) -> bool {
    registers.read(CLOCK_GATES) & ADC_GATE != 0
}

pub(super) fn is_enabled(registers: &mut impl Registers) -> bool {
    check_clock(registers).is_ok() && registers.read(FIFO_CONTROL) & FIFO_ENABLE != 0
}

pub(super) fn channels_active(registers: &mut impl Registers) -> bool {
    check_clock(registers).is_ok() && registers.read(DIGITAL_CONTROL) & CHANNEL_MASK != 0
}

/// Start or stop the digital capture channels. The board establishes pin
/// routing, bias, gain and a stable clock before enabling them. Start after
/// arming DMA and enabling FIFO requests. Keep the gate on during shutdown.
/// A failed readback leaves the board responsible for verifying shutdown
/// before releasing the DMA channel or its buffer.
pub fn set_channels(registers: &mut impl Registers, channels: Channels) -> Result<(), Error> {
    check_clock(registers)?;
    let current = registers.read(DIGITAL_CONTROL);
    let active = current & CHANNEL_MASK;
    let requested = channels as u32;
    if channels != Channels::Off {
        if active != 0 && active != requested {
            return Err(Error::ChannelsActive);
        }
        let fifo = registers.read(FIFO_CONTROL);
        if fifo & (DMA_REQUESTS | FIFO_MODE_MASK) != DMA_REQUESTS | DMA_FIFO_MODE {
            return Err(Error::Unprepared);
        }
    }
    if active != requested {
        registers.write(DIGITAL_CONTROL, (current & !CHANNEL_MASK) | requested);
        if registers.read(DIGITAL_CONTROL) & CHANNEL_MASK != requested {
            return Err(Error::ChannelWriteFailed);
        }
    }
    Ok(())
}

/// The board holds the ADC clock and serializes accesses to this block.
/// These reads leave the sample data in the FIFO.
pub fn snapshot(registers: &mut impl Registers) -> Result<Snapshot, Error> {
    check_clock(registers)?;
    Ok(Snapshot {
        digital_control: registers.read(DIGITAL_CONTROL),
        fifo_control: registers.read(FIFO_CONTROL),
        status: registers.read(STATUS),
    })
}

/// Cycle the FIFO enable and select the reference DMA mode with requests masked.
/// The board owns clock, routing and capture state. Quiesce DMA first and
/// keep sample production stopped until the DMA ring is ready.
pub fn prepare_dma(registers: &mut impl Registers) -> Result<(), Error> {
    stop(registers)?;
    registers.write(FIFO_CONTROL, DMA_FIFO_MODE);
    Ok(())
}

/// Enable FIFO DMA requests after arming the DMA channel.
pub fn enable_dma_requests(registers: &mut impl Registers) -> Result<(), Error> {
    check_clock(registers)?;
    let control = registers.read(FIFO_CONTROL);
    if control & FIFO_MODE_MASK != DMA_FIFO_MODE {
        return Err(Error::Unprepared);
    }
    if control & DMA_REQUESTS == 0 {
        registers.write(FIFO_CONTROL, control | DMA_REQUESTS);
    }
    Ok(())
}

/// Disable the FIFO using the reference's bit-zero clear. The board stops
/// the DMA channel separately and owns clock and analog-channel shutdown.
pub fn stop(registers: &mut impl Registers) -> Result<(), Error> {
    check_clock(registers)?;
    let control = registers.read(FIFO_CONTROL);
    registers.write(FIFO_CONTROL, control & !FIFO_ENABLE);
    Ok(())
}

/// Mask requests and stop sample production before releasing the DMA ring.
pub(super) fn quiesce(registers: &mut impl Registers) -> bool {
    if !clock_enabled(registers) {
        return false;
    }
    let fifo_stopped = write_fields(registers, FIFO_CONTROL, FIFO_ENABLE | DMA_REQUESTS, 0);
    let channels_stopped = set_channels(registers, Channels::Off).is_ok();
    fifo_stopped && channels_stopped
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::*;

    #[derive(Default)]
    struct Model {
        gates: u32,
        fifo: u32,
        digital: u32,
        writes: Vec<u32>,
        digital_writes: Vec<u32>,
        reject_channel_change: bool,
    }

    impl Registers for Model {
        fn read(&mut self, address: usize) -> u32 {
            if address == CLOCK_GATES {
                return self.gates;
            }
            assert_ne!(self.gates & ADC_GATE, 0, "clock-gated ADC access");
            match address {
                DIGITAL_CONTROL => self.digital,
                FIFO_CONTROL => self.fifo,
                STATUS => 0x1a,
                _ => panic!("unexpected ADC register read"),
            }
        }

        fn write(&mut self, address: usize, value: u32) {
            assert_ne!(self.gates & ADC_GATE, 0, "clock-gated ADC access");
            match address {
                FIFO_CONTROL => {
                    self.fifo = value;
                    self.writes.push(value);
                }
                DIGITAL_CONTROL => {
                    self.digital_writes.push(value);
                    if !self.reject_channel_change {
                        self.digital = value;
                    }
                }
                _ => panic!("unexpected ADC register write"),
            }
        }
    }

    #[test]
    fn resets_configures_arms_and_stops_the_fifo_without_consuming_samples() {
        let mut registers = Model { gates: ADC_GATE, fifo: 0x408b, digital: 0x11, ..Model::default() };
        assert_eq!(prepare_dma(&mut registers), Ok(()));
        assert_eq!(registers.writes, [0x408a, 0x0b]);
        assert_eq!(enable_dma_requests(&mut registers), Ok(()));
        assert_eq!(enable_dma_requests(&mut registers), Ok(()));
        assert_eq!(registers.writes, [0x408a, 0x0b, 0x8b]);
        assert_eq!(
            snapshot(&mut registers),
            Ok(Snapshot { digital_control: 0x11, fifo_control: 0x8b, status: 0x1a })
        );
        assert_eq!(stop(&mut registers), Ok(()));
        assert_eq!(registers.writes, [0x408a, 0x0b, 0x8b, 0x8a]);
        assert_eq!(enable_dma_requests(&mut registers), Err(Error::Unprepared));
    }

    #[test]
    fn clock_gate_and_fifo_mode_are_checked_before_acting() {
        let mut registers = Model::default();
        assert_eq!(snapshot(&mut registers), Err(Error::ClockDisabled));
        assert_eq!(prepare_dma(&mut registers), Err(Error::ClockDisabled));
        assert_eq!(enable_dma_requests(&mut registers), Err(Error::ClockDisabled));
        assert_eq!(stop(&mut registers), Err(Error::ClockDisabled));
        registers.gates = ADC_GATE;
        assert_eq!(enable_dma_requests(&mut registers), Err(Error::Unprepared));
        assert!(registers.writes.is_empty());
    }

    #[test]
    fn enables_each_channel_only_after_dma_requests_are_ready() {
        assert_eq!(Channels::from_mask(4), None);
        let mut registers = Model { fifo: 0x0b, digital: 0x754, ..Model::default() };
        assert_eq!(set_channels(&mut registers, Channels::Both), Err(Error::ClockDisabled));
        registers.gates = ADC_GATE;
        assert_eq!(set_channels(&mut registers, Channels::Both), Err(Error::Unprepared));
        assert!(registers.digital_writes.is_empty());
        enable_dma_requests(&mut registers).unwrap();
        for (channels, bits) in [(Channels::First, 1), (Channels::Second, 2), (Channels::Both, 3)] {
            assert_eq!(set_channels(&mut registers, channels), Ok(()));
            assert_eq!(registers.digital, 0x754 | bits);
            assert_eq!(set_channels(&mut registers, channels), Ok(()));
            let other = if channels == Channels::First { Channels::Second } else { Channels::First };
            assert_eq!(set_channels(&mut registers, other), Err(Error::ChannelsActive));
            registers.reject_channel_change = true;
            assert_eq!(set_channels(&mut registers, Channels::Off), Err(Error::ChannelWriteFailed));
            assert_eq!(registers.digital, 0x754 | bits);
            registers.reject_channel_change = false;
            assert_eq!(set_channels(&mut registers, Channels::Off), Ok(()));
            assert_eq!(registers.digital, 0x754);
        }
        assert_eq!(registers.digital_writes, [0x755, 0x754, 0x754, 0x756, 0x754, 0x754, 0x757, 0x754, 0x754]);
    }
}
