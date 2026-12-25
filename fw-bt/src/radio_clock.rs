//! Clock and reset operations from the AGPTEK ATS2851 reference.

use crate::mmio::{Registers, write_fields};

const RESET: usize = 0xc000_0004;
const SOURCE: usize = 0xc000_0110;
const GATES: usize = 0xc000_100c;
const CONTROL: usize = 0xc000_10a0;

const RESET_MASK: u32 = 0x07;
const SOURCE_MASK: u32 = 0x31;
const GATE_MASK: u32 = 0xbf;
const SETTLING_CONTROL: u32 = 0x00a0_09ca;
const RUNNING_CONTROL: u32 = 0x00a0_09cb;
pub const SETTLE_US: u32 = 100;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub reset: u32,
    pub source: u32,
    pub gates: u32,
    pub control: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    WriteFailed,
    SettleFailed,
    RestoreFailed,
}

pub fn snapshot(registers: &mut impl Registers) -> Snapshot {
    Snapshot {
        reset: registers.read(RESET),
        source: registers.read(SOURCE),
        gates: registers.read(GATES),
        control: registers.read(CONTROL),
    }
}

/// Apply the reference's clock and reset sequence. The board must verify
/// the register map, quiesce the controller, mask its IRQs and serialize
/// access to these words. `settle` returns true after at least the stated
/// microseconds have elapsed and must leave the clock registers alone.
/// Return the previous register settings on success. Controller state
/// must be initialized separately after a reset.
pub fn start(registers: &mut impl Registers, settle: impl FnOnce(u32) -> bool) -> Result<Snapshot, Error> {
    let previous = snapshot(registers);
    if !write_fields(registers, RESET, RESET_MASK, 0) {
        return Err(if write_fields(registers, RESET, RESET_MASK, previous.reset) {
            Error::WriteFailed
        } else {
            Error::RestoreFailed
        });
    }

    let result = if !write_fields(registers, SOURCE, SOURCE_MASK, SOURCE_MASK)
        || !write_fields(registers, GATES, GATE_MASK, GATE_MASK)
        || !write_fields(registers, RESET, RESET_MASK, RESET_MASK)
        || !write_fields(registers, CONTROL, u32::MAX, SETTLING_CONTROL)
    {
        Error::WriteFailed
    } else if !settle(SETTLE_US) {
        Error::SettleFailed
    } else if !write_fields(registers, CONTROL, u32::MAX, RUNNING_CONTROL) {
        Error::WriteFailed
    } else {
        return Ok(previous);
    };

    restore(registers, previous)?;
    Err(result)
}

/// Restore the clock state saved on this board. The controller and IRQs
/// stay quiescent throughout. Keep reset asserted while restoring clock
/// settings and release it only after the prior settings read back.
pub fn restore(registers: &mut impl Registers, previous: Snapshot) -> Result<(), Error> {
    if !write_fields(registers, RESET, RESET_MASK, 0) {
        return Err(Error::RestoreFailed);
    }
    let restored = write_fields(registers, CONTROL, u32::MAX, previous.control)
        & write_fields(registers, GATES, GATE_MASK, previous.gates)
        & write_fields(registers, SOURCE, SOURCE_MASK, previous.source);
    if !restored {
        return Err(Error::RestoreFailed);
    }
    if !write_fields(registers, RESET, RESET_MASK, previous.reset) {
        write_fields(registers, RESET, RESET_MASK, 0);
        return Err(Error::RestoreFailed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::*;
    use core::cell::Cell;

    const INITIAL: [u32; 4] = [0x1234_0004, 0x5678_0002, 0xffff_0040, 0x250];
    const ADDRESSES: [usize; 4] = [RESET, SOURCE, GATES, CONTROL];

    struct Model<'a> {
        words: [u32; 4],
        settled: &'a Cell<bool>,
        rejected_writes: &'a [usize],
        writes: Vec<(usize, u32)>,
    }

    impl<'a> Model<'a> {
        fn new(settled: &'a Cell<bool>, rejected_writes: &'a [usize]) -> Self {
            Self { words: INITIAL, settled, rejected_writes, writes: Vec::new() }
        }

        fn index(address: usize) -> usize {
            ADDRESSES.iter().position(|&candidate| candidate == address).unwrap()
        }
    }

    impl Registers for Model<'_> {
        fn read(&mut self, address: usize) -> u32 {
            self.words[Self::index(address)]
        }

        fn write(&mut self, address: usize, value: u32) {
            match (address, value) {
                (CONTROL, SETTLING_CONTROL) => assert!(!self.settled.get()),
                (CONTROL, RUNNING_CONTROL) => assert!(self.settled.get()),
                _ => {}
            }
            let ignore = self.rejected_writes.contains(&self.writes.len());
            self.writes.push((address, value));
            if !ignore {
                self.words[Self::index(address)] = value;
            }
        }
    }

    #[test]
    fn follows_the_startup_sequence_and_preserves_unrelated_fields_on_restore() {
        let settled = Cell::new(false);
        let mut model = Model::new(&settled, &[]);
        let original = snapshot(&mut model);
        let saved = start(&mut model, |wait| {
            assert_eq!(wait, 100);
            settled.set(true);
            true
        });
        assert_eq!(saved, Ok(original));
        assert_eq!(
            model.writes,
            [
                (RESET, 0x1234_0000),
                (SOURCE, 0x5678_0033),
                (GATES, 0xffff_00ff),
                (RESET, 0x1234_0007),
                (CONTROL, SETTLING_CONTROL),
                (CONTROL, RUNNING_CONTROL),
            ]
        );
        model.words[2] &= !(1 << 6);
        assert_eq!(restore(&mut model, original), Ok(()));
        assert_eq!(model.words, [INITIAL[0], INITIAL[1], INITIAL[2] & !(1 << 6), INITIAL[3]]);
        assert_eq!(
            model.writes[6..],
            [
                (RESET, 0x1234_0000),
                (CONTROL, INITIAL[3]),
                (GATES, INITIAL[2] & !(1 << 6)),
                (SOURCE, INITIAL[1]),
                (RESET, INITIAL[0]),
            ]
        );
    }

    #[test]
    fn rolls_back_each_rejected_startup_write_and_a_failed_wait() {
        for step in 0..6 {
            let settled = Cell::new(false);
            let rejected = [step];
            let mut model = Model::new(&settled, &rejected);
            assert_eq!(
                start(&mut model, |_| {
                    settled.set(true);
                    true
                }),
                Err(Error::WriteFailed)
            );
            assert_eq!(model.words, INITIAL);
            assert_eq!(settled.get(), step == 5);
        }
        let settled = Cell::new(false);
        let mut model = Model::new(&settled, &[]);
        assert_eq!(start(&mut model, |_| false), Err(Error::SettleFailed));
        assert_eq!(model.words, INITIAL);
    }

    #[test]
    fn retains_reset_if_a_clock_word_cannot_be_restored() {
        let settled = Cell::new(false);
        let mut model = Model::new(&settled, &[6]);
        assert_eq!(start(&mut model, |_| false), Err(Error::RestoreFailed));
        assert_eq!(model.words, [INITIAL[0] & !RESET_MASK, INITIAL[1], INITIAL[2], SETTLING_CONTROL]);
    }
}
