//! Apply ADC clock settings while the board has stopped sample capture.

use super::{
    ADC_CLOCK, ADC_DIVIDER_MASK, ClockError, ClockPlan, PLL_APS_MASK, PLL_ENABLE, Pll, fifo, write_fields,
};
use crate::mmio::Registers;

const PLL_CONTROL_MASK: u32 = PLL_ENABLE | PLL_APS_MASK;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Plan(ClockError),
    FifoEnabled,
    ChannelsActive,
    PllUnstable,
    WriteFailed,
    RestoreFailed,
}

/// Configure the capture clock from its present settings. The board owns
/// both shared PLL controls and the ADC clock for the full operation. Stop
/// analog capture and DMA first. `wait_stable` must return after a bounded
/// check using board-specific clock evidence and must leave configuration
/// registers untouched. It also checks a reused PLL.
///
/// On restore failure, the board retains control of the clock tree and
/// verifies its state before restarting capture.
pub fn configure(
    registers: &mut impl Registers,
    sample_rate: u32,
    wait_stable: impl FnOnce(Pll) -> bool,
) -> Result<(), Error> {
    let pll0 = registers.read(Pll::Zero.address());
    let pll1 = registers.read(Pll::One.address());
    let original_clock = registers.read(ADC_CLOCK);
    let plan = ClockPlan::new(sample_rate, pll0, pll1, original_clock).map_err(Error::Plan)?;
    if fifo::is_enabled(registers) {
        return Err(Error::FifoEnabled);
    }
    if fifo::channels_active(registers) {
        return Err(Error::ChannelsActive);
    }

    let original_pll = match plan.pll {
        Pll::Zero => pll0,
        Pll::One => pll1,
    };
    let pll_address = plan.pll.address();
    if let Some(control) = plan.pll_control
        && !write_fields(registers, pll_address, PLL_CONTROL_MASK, control)
    {
        return Err(restore_pll(registers, plan, original_pll, Error::WriteFailed));
    }
    if !wait_stable(plan.pll) {
        return Err(restore_pll(registers, plan, original_pll, Error::PllUnstable));
    }
    if !write_fields(registers, ADC_CLOCK, ADC_DIVIDER_MASK, plan.adc_clock) {
        // Restore the previous clock before disabling an unused PLL. If
        // the mux cannot be read back, either PLL could be selected.
        if !write_fields(registers, ADC_CLOCK, ADC_DIVIDER_MASK, original_clock) {
            return Err(Error::RestoreFailed);
        }
        return Err(restore_pll(registers, plan, original_pll, Error::WriteFailed));
    }
    Ok(())
}

fn restore_pll(registers: &mut impl Registers, plan: ClockPlan, original: u32, error: Error) -> Error {
    if plan.pll_control.is_some() && !write_fields(registers, plan.pll.address(), PLL_CONTROL_MASK, original)
    {
        Error::RestoreFailed
    } else {
        error
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use core::cell::Cell;
    use std::vec::Vec;

    struct Board<'a> {
        pll: [u32; 2],
        adc_clock: u32,
        gates: u32,
        fifo_control: u32,
        digital_control: u32,
        corrupt_clock_writes: u8,
        clock_writes: u8,
        stable: &'a Cell<bool>,
        writes: Vec<(usize, u32)>,
    }

    impl<'a> Board<'a> {
        fn new(stable: &'a Cell<bool>) -> Self {
            Self {
                pll: [0x101d, 0x200b],
                adc_clock: 0x4014,
                gates: 0,
                fifo_control: 0,
                digital_control: 0,
                corrupt_clock_writes: 0,
                clock_writes: 0,
                stable,
                writes: Vec::new(),
            }
        }
    }

    impl Registers for Board<'_> {
        fn read(&mut self, address: usize) -> u32 {
            match address {
                0xc000_0118 => self.pll[0],
                0xc000_011c => self.pll[1],
                ADC_CLOCK => self.adc_clock,
                fifo::CLOCK_GATES => self.gates,
                fifo::FIFO_CONTROL if self.gates & fifo::ADC_GATE != 0 => self.fifo_control,
                fifo::DIGITAL_CONTROL if self.gates & fifo::ADC_GATE != 0 => self.digital_control,
                _ => panic!("unexpected clock register read"),
            }
        }

        fn write(&mut self, address: usize, value: u32) {
            self.writes.push((address, value));
            match address {
                0xc000_0118 => panic!("the first PLL already belongs to the other family"),
                0xc000_011c => self.pll[1] = value,
                ADC_CLOCK => {
                    assert!(self.stable.get(), "ADC clock selected before checking the PLL");
                    self.clock_writes += 1;
                    self.adc_clock =
                        if self.clock_writes <= self.corrupt_clock_writes { value ^ 4 } else { value };
                }
                _ => panic!("unexpected clock register write"),
            }
        }
    }

    #[test]
    fn applies_a_stable_clock_and_preserves_an_existing_trim() {
        let stable = Cell::new(false);
        let mut board = Board::new(&stable);
        let check = |pll| {
            assert_eq!(pll, Pll::One);
            stable.set(true);
            true
        };
        assert_eq!(configure(&mut board, 48_000, check), Ok(()));
        assert_eq!(board.writes, [(0xc000_011c, 0x2014), (ADC_CLOCK, 0x4013)]);
        board.pll[1] = 0x2016;
        stable.set(false);
        assert_eq!(configure(&mut board, 32_000, check), Ok(()));
        assert!(stable.get());
        assert_eq!(board.writes[2..], [(ADC_CLOCK, 0x4014)]);
        assert_eq!(board.pll, [0x101d, 0x2016]);
    }

    #[test]
    fn rejects_an_active_fifo_and_restores_after_a_stability_timeout() {
        let stable = Cell::new(false);
        let mut board = Board::new(&stable);
        board.gates = fifo::ADC_GATE;
        board.fifo_control = 1;
        assert_eq!(configure(&mut board, 48_000, |_| panic!("active FIFO")), Err(Error::FifoEnabled));
        assert!(board.writes.is_empty());
        board.fifo_control = 0;
        board.digital_control = 1;
        assert_eq!(configure(&mut board, 48_000, |_| panic!("active channel")), Err(Error::ChannelsActive));
        assert!(board.writes.is_empty());
        board.digital_control = 0;
        assert_eq!(configure(&mut board, 48_000, |_| false), Err(Error::PllUnstable));
        assert_eq!(board.writes, [(0xc000_011c, 0x2014), (0xc000_011c, 0x200b)]);
        assert_eq!(board.adc_clock, 0x4014);
    }

    #[test]
    fn keeps_the_pll_running_if_the_previous_adc_clock_cannot_be_restored() {
        let stable = Cell::new(true);
        for (faults, expected) in [(1, Error::WriteFailed), (2, Error::RestoreFailed)] {
            let mut board = Board::new(&stable);
            board.corrupt_clock_writes = faults;
            assert_eq!(configure(&mut board, 48_000, |_| true), Err(expected));
            assert_eq!(
                &board.writes[..3],
                &[(0xc000_011c, 0x2014), (ADC_CLOCK, 0x4013), (ADC_CLOCK, 0x4014)]
            );
            assert_eq!(board.pll[1], if faults == 1 { 0x200b } else { 0x2014 });
        }
    }
}
