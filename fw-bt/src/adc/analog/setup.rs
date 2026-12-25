//! Bring up the analog paths with digital sampling and DMA stopped.

use super::routing::InputControls;
use super::{
    ADC_CLOCK, ANALOG_CLOCK, COMMON_ANALOG_CONTROL, CONTROL, Error, FILTER_CLOCKS, FIRST_CONTROL, GAIN_MASK,
    INPUT_CONTROL, PATH_CLOCKS, SECOND_CONTROL, check_stopped, fifo, write_fields,
};
use crate::mmio::Registers;

const CONVERTER_ENABLE: u32 = 1 << 15;
const CONVERTER_BIT_17: u32 = 1 << 17;
const COMMON_BIT_20: u32 = 1 << 20;
const DIGITAL_RATE_MASK: u32 = 0x70;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Configuration {
    /// Enable converter one, two, or both with a mask of 1, 2, or 3.
    pub channels: u32,
    pub sample_rate_hz: u32,
    pub first_gain: u32,
    pub second_gain: u32,
    /// Complete ADC_INPUT_CTL and ADC_CTL values for this board.
    pub routing: InputControls,
    /// The final common analog control word for this board.
    pub common_analog_control: u32,
}

/// Configure the analog paths while the ADC module is clocked. The board
/// owns the clocks, pin routing, and board-specific control words. It must
/// supply a stable ADC clock source at the requested rate and stop the FIFO,
/// DMA, digital channels and path clocks before calling this function.
/// Start DMA and the digital channels separately after any analog settling
/// the board needs. On restore failure, keep capture stopped and verify the
/// registers before retrying or releasing the clock.
pub fn configure(registers: &mut impl Registers, config: Configuration) -> Result<(), Error> {
    let (common_rate, digital_rate) = match config.sample_rate_hz {
        16_000 => (0, 0x10),
        32_000 | 44_100 | 48_000 => (COMMON_BIT_20, 0),
        _ => return Err(Error::InvalidConfiguration),
    };
    if !(1..=3).contains(&config.channels) {
        return Err(Error::InvalidConfiguration);
    }
    if config.first_gain > GAIN_MASK || config.second_gain > GAIN_MASK {
        return Err(Error::InvalidGain);
    }
    check_stopped(registers)?;
    if fifo::is_enabled(registers) {
        return Err(Error::FifoEnabled);
    }
    if registers.read(ADC_CLOCK) & PATH_CLOCKS != 0 {
        return Err(Error::PathClocksEnabled);
    }

    let (first_mask, first_bits) = converter_fields(config.channels & 1 != 0);
    let (second_mask, second_bits) = converter_fields(config.channels & 2 != 0);
    let updates = [
        (FIRST_CONTROL, 0x6000, 0x4000),
        (SECOND_CONTROL, 0x6000, 0x4000),
        (FIRST_CONTROL, 0x1000, 0x1000),
        (SECOND_CONTROL, 0x1000, 0x1000),
        (FIRST_CONTROL, 0x0ff0, 0x0800),
        (SECOND_CONTROL, 0x0ff0, 0x0800),
        (COMMON_ANALOG_CONTROL, COMMON_BIT_20, common_rate),
        (ADC_CLOCK, FILTER_CLOCKS, FILTER_CLOCKS),
        (ADC_CLOCK, ANALOG_CLOCK, ANALOG_CLOCK),
        (FIRST_CONTROL, first_mask, first_bits),
        (SECOND_CONTROL, second_mask, second_bits),
        (COMMON_ANALOG_CONTROL, u32::MAX, config.common_analog_control),
        (fifo::DIGITAL_CONTROL, DIGITAL_RATE_MASK, digital_rate),
        (INPUT_CONTROL, u32::MAX, config.routing.input_control),
        (CONTROL, u32::MAX, config.routing.control),
        (FIRST_CONTROL, GAIN_MASK, config.first_gain),
        (SECOND_CONTROL, GAIN_MASK, config.second_gain),
    ];
    let mut previous = updates.map(|_| 0);
    for (index, &(address, mask, value)) in updates.iter().enumerate() {
        previous[index] = registers.read(address);
        if !write_fields(registers, address, mask, value) {
            let mut restored = true;
            for (&(address, mask, _), &value) in updates[..=index].iter().zip(&previous[..=index]).rev() {
                restored &= write_fields(registers, address, mask, value);
            }
            return Err(if restored { Error::WriteFailed } else { Error::RestoreFailed });
        }
    }
    Ok(())
}

const fn converter_fields(enabled: bool) -> (u32, u32) {
    if enabled { (CONVERTER_ENABLE | CONVERTER_BIT_17, CONVERTER_ENABLE) } else { (CONVERTER_ENABLE | 1, 0) }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::*;

    const ADDRESSES: [usize; 9] = [
        fifo::CLOCK_GATES,
        fifo::FIFO_CONTROL,
        fifo::DIGITAL_CONTROL,
        ADC_CLOCK,
        FIRST_CONTROL,
        SECOND_CONTROL,
        COMMON_ANALOG_CONTROL,
        INPUT_CONTROL,
        CONTROL,
    ];
    const INITIAL: [u32; 9] =
        [fifo::ADC_GATE, 0, 0x470, 0x1203, 0x0002_2070, 0x0102_e071, 0x82, 0x2222, 0x3333];
    const CONFIG: Configuration = Configuration {
        channels: 1,
        sample_rate_hz: 48_000,
        first_gain: 3,
        second_gain: 4,
        routing: InputControls { input_control: 0xc800, control: 0x0100_00aa },
        common_analog_control: 0x0238_5252,
    };

    struct Model {
        words: [u32; 9],
        writes: Vec<(usize, u32)>,
        reject: [usize; 2],
    }

    impl Model {
        fn new() -> Self {
            Self { words: INITIAL, writes: Vec::new(), reject: [usize::MAX; 2] }
        }

        fn slot(address: usize) -> usize {
            ADDRESSES.iter().position(|&candidate| candidate == address).unwrap()
        }
    }

    impl Registers for Model {
        fn read(&mut self, address: usize) -> u32 {
            let index = Self::slot(address);
            if index != 0 {
                assert_ne!(self.words[0] & fifo::ADC_GATE, 0);
            }
            self.words[index]
        }

        fn write(&mut self, address: usize, value: u32) {
            if address == fifo::DIGITAL_CONTROL {
                assert_eq!(value & 3, 0, "setup enabled digital capture");
            }
            let reject = self.reject.contains(&self.writes.len());
            self.writes.push((address, value));
            if !reject {
                self.words[Self::slot(address)] = value;
            }
        }
    }

    #[test]
    fn configures_the_converters_in_order_and_leaves_sampling_stopped() {
        let mut model = Model::new();
        assert_eq!(configure(&mut model, CONFIG), Ok(()));
        assert_eq!(
            model.words,
            [fifo::ADC_GATE, 0, 0x400, 0xf203, 0xd803, 0x0102_5804, 0x0238_5252, 0xc800, 0x0100_00aa]
        );
        assert_eq!(
            model.writes,
            [
                (FIRST_CONTROL, 0x0002_4070),
                (SECOND_CONTROL, 0x0102_c071),
                (FIRST_CONTROL, 0x0002_5070),
                (SECOND_CONTROL, 0x0102_d071),
                (FIRST_CONTROL, 0x0002_5800),
                (SECOND_CONTROL, 0x0102_d801),
                (COMMON_ANALOG_CONTROL, 0x0010_0082),
                (ADC_CLOCK, 0xd203),
                (ADC_CLOCK, 0xf203),
                (FIRST_CONTROL, 0xd800),
                (SECOND_CONTROL, 0x0102_5800),
                (COMMON_ANALOG_CONTROL, 0x0238_5252),
                (fifo::DIGITAL_CONTROL, 0x400),
                (INPUT_CONTROL, 0xc800),
                (CONTROL, 0x0100_00aa),
                (FIRST_CONTROL, 0xd803),
                (SECOND_CONTROL, 0x0102_5804),
            ]
        );
    }

    #[test]
    fn checks_stopped_state_before_writing() {
        for (slot, word, expected) in [
            (0, 0, Error::ClockDisabled),
            (1, 1, Error::FifoEnabled),
            (2, 1, Error::ChannelsActive),
            (3, 1 << 13, Error::PathClocksEnabled),
        ] {
            let mut model = Model::new();
            model.words[slot] = word;
            assert_eq!(configure(&mut model, CONFIG), Err(expected));
            assert!(model.writes.is_empty());
        }
    }

    #[test]
    fn rolls_back_failures_and_attempts_earlier_restores_after_a_restore_fails() {
        for step in 0..17 {
            let mut model = Model::new();
            model.reject[0] = step;
            assert_eq!(configure(&mut model, CONFIG), Err(Error::WriteFailed), "write {step}");
            assert_eq!(model.words, INITIAL, "write {step}");
        }

        let mut model = Model::new();
        model.reject = [16, 17];
        assert_eq!(configure(&mut model, CONFIG), Err(Error::RestoreFailed));
        let mut restored = INITIAL;
        // Later restores of the converter's other fields preserve the bad gain.
        restored[4] |= 3;
        assert_eq!(model.words, restored);
    }
}
