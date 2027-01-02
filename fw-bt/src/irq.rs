//! ATS2851 interrupt-controller pending, enable and routing banks.

use crate::mmio::Registers;

const PENDING: [usize; 2] = [0xc00b_0000, 0xc00b_0004];
const ENABLE: [usize; 2] = [0xc00b_0010, 0xc00b_0014];
const SELECTOR: [[usize; 3]; 2] =
    [[0xc00b_0020, 0xc00b_0024, 0xc00b_0028], [0xc00b_0030, 0xc00b_0034, 0xc00b_0038]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source(u8);

impl Source {
    pub const TIMER0: Self = Self(4);

    #[must_use]
    pub const fn new(number: u8) -> Option<Self> {
        if number < 64 { Some(Self(number)) } else { None }
    }

    // Called only with a valid Channel index.
    pub(crate) const fn for_dma(channel: u8) -> Self {
        Self(channel + if channel < 5 { 18 } else { 34 })
    }

    #[must_use]
    pub const fn number(self) -> u8 {
        self.0
    }

    const fn bank(self) -> usize {
        (self.0 / 32) as usize
    }

    const fn bit(self) -> u32 {
        1 << (self.0 % 32)
    }

    #[must_use]
    pub fn is_enabled(self, registers: &mut impl Registers) -> bool {
        registers.read(ENABLE[self.bank()]) & self.bit() != 0
    }

    /// Change only this route's enable bit. The device clears its own
    /// pending flag. Serialize this update with other enable-bank users.
    pub fn set_enabled(self, registers: &mut impl Registers, enabled: bool) {
        let address = ENABLE[self.bank()];
        let old = registers.read(address);
        let new = if enabled { old | self.bit() } else { old & !self.bit() };
        if new != old {
            registers.write(address, new);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Snapshot {
    pub pending: [u32; 2],
    pub enabled: [u32; 2],
}

impl Snapshot {
    /// Sample both banks without acknowledging any device.
    #[must_use]
    pub fn read(registers: &mut impl Registers) -> Self {
        Self::sample(&mut |address| registers.read(address))
    }

    fn sample(read: &mut impl FnMut(usize) -> u32) -> Self {
        let enabled = ENABLE.map(&mut *read);
        let pending = PENDING.map(read);
        Self { pending, enabled }
    }

    #[must_use]
    pub const fn is_active(self, source: Source) -> bool {
        self.pending[source.bank()] & self.enabled[source.bank()] & source.bit() != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RoutingSnapshot {
    pub banks: Snapshot,
    pub selectors: [[u32; 3]; 2],
}

impl RoutingSnapshot {
    /// Sample enable, pending and selector registers with reads only. Keep
    /// routing configuration stable while sampling the individual words.
    #[must_use]
    pub fn read(mut read: impl FnMut(usize) -> u32) -> Self {
        let banks = Snapshot::sample(&mut read);
        let selectors = SELECTOR.map(|bank| bank.map(&mut read));
        Self { banks, selectors }
    }

    /// Raw three-bit selector. The relationship to the CPU's pending
    /// interrupt bits must be verified on the module.
    #[must_use]
    pub const fn selector(&self, source: Source) -> u8 {
        let [low, middle, high] = self.selectors[source.bank()];
        let shift = source.number() % 32;
        let low = (low >> shift) as u8 & 1;
        let middle = (middle >> shift) as u8 & 1;
        let high = (high >> shift) as u8 & 1;
        (high << 2) | (middle << 1) | low
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_both_selector_banks_including_raw_high_encodings() {
        let snapshot = RoutingSnapshot::read(|address| match address {
            0xc00b_0000 | 0xc00b_0010 => 1 << 4,
            0xc00b_0004 => 1 << 7,
            0xc00b_0014 => 0,
            0xc00b_0020 => 1 << 31,
            0xc00b_0024 => 1 << 4,
            0xc00b_0028 => 1 << 31,
            0xc00b_0030 => 1 | (1 << 31),
            0xc00b_0034 => (1 << 7) | (1 << 31),
            0xc00b_0038 => 1 | (1 << 31),
            _ => panic!("unexpected register address {address:#x}"),
        });
        assert_eq!(snapshot.selector(Source::TIMER0), 2);
        assert!(snapshot.banks.is_active(Source::TIMER0));
        let dma5 = Source::for_dma(5);
        assert_eq!(snapshot.selector(dma5), 2);
        assert!(!snapshot.banks.is_active(dma5));
        for (source, selector) in [(0, 0), (31, 5), (32, 5), (63, 7)] {
            assert_eq!(snapshot.selector(Source::new(source).unwrap()), selector);
        }
        assert_eq!(Source::new(64), None);
    }
}
