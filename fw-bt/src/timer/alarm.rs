//! Timer0 one-shot interrupt used alongside the free-running Timer1.

use core::num::NonZeroU32;

use super::divide_ticks;
use crate::irq::Source;
use crate::mmio::Registers;

pub const CONTROL: usize = 0xc012_0100;
pub const RELOAD: usize = 0xc012_0104;
pub const MAX_TICKS: u32 = 0x00ff_ffff;

const PENDING: u32 = 1;
const IRQ_ENABLE: u32 = 1 << 1;
const RELOAD_ENABLE: u32 = 1 << 2;
const ENABLE: u32 = 1 << 5;
const CONTROL_BITS: u32 = ENABLE | RELOAD_ENABLE | IRQ_ENABLE | PENDING;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidTicks,
    ClockDisabled,
    Busy,
    WriteTimeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Idle,
    Armed,
    Due,
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    CancelRequired(NonZeroU32),
    Armed(NonZeroU32),
    Expired(NonZeroU32),
}

/// Own one Timer0 alarm. The adapter holds the clock and exclusive timer
/// ownership, and serializes the timer and mask-bank operations with its
/// IRQ handler. Keep this state until cancellation has succeeded.
#[derive(Default)]
pub struct Alarm {
    phase: Phase,
}

impl Alarm {
    #[must_use]
    pub const fn new() -> Self {
        Self { phase: Phase::Idle }
    }

    /// Clear stale status and start a non-reloading alarm. `attempts`
    /// bounds each register readback separately. A write timeout keeps
    /// ownership so the board can retry cancellation.
    pub fn arm(
        &mut self,
        registers: &mut impl Registers,
        ticks: u32,
        attempts: NonZeroU32,
    ) -> Result<(), Error> {
        if !(1..=MAX_TICKS).contains(&ticks) {
            return Err(Error::InvalidTicks);
        }
        if !matches!(self.phase, Phase::Idle) {
            return Err(Error::Busy);
        }
        check_clock(registers)?;
        if registers.read(CONTROL) & (ENABLE | IRQ_ENABLE) != 0 || Source::TIMER0.is_enabled(registers) {
            return Err(Error::Busy);
        }

        self.phase = Phase::CancelRequired(attempts);
        stop_timer(registers, attempts)?;
        registers.write(RELOAD, ticks);
        wait_for(attempts, || registers.read(RELOAD) == ticks)?;
        Source::TIMER0.set_enabled(registers, true);
        wait_for(attempts, || Source::TIMER0.is_enabled(registers))?;
        registers.write(CONTROL, ENABLE | IRQ_ENABLE);
        // A very short one-shot may already have expired at readback.
        let started = wait_for(attempts, || {
            let control = registers.read(CONTROL);
            control & (RELOAD_ENABLE | IRQ_ENABLE) == IRQ_ENABLE && control & (ENABLE | PENDING) != 0
        });
        if let Err(error) = started {
            Source::TIMER0.set_enabled(registers, false);
            return Err(error);
        }
        self.phase = Phase::Armed(attempts);
        Ok(())
    }

    /// Replace this alarm with the next part of an absolute deadline. The
    /// board rechecks time after each wake. A long wait can need several
    /// one-shots because Timer0 has a 24-bit reload register.
    pub fn arm_deadline(
        &mut self,
        registers: &mut impl Registers,
        now_ms: u64,
        deadline_ms: Option<u64>,
        ticks_per_second: NonZeroU32,
        attempts: NonZeroU32,
    ) -> Result<Wake, Error> {
        self.cancel(registers)?;
        let Some(deadline) = deadline_ms else { return Ok(Wake::Idle) };
        if deadline <= now_ms {
            return Ok(Wake::Due);
        }
        let scaled = (deadline - now_ms).saturating_mul(u64::from(ticks_per_second.get()));
        let (ticks, remainder) = divide_ticks(scaled, NonZeroU32::new(1000).unwrap());
        let ticks = ticks + u64::from(remainder != 0);
        self.arm(registers, ticks.min(u64::from(MAX_TICKS)) as u32, attempts)?;
        Ok(Wake::Armed)
    }

    /// Claim the observed expiry once. A successful expiry also masks
    /// the route, stops the timer and clears the device's pending bit.
    pub fn take_expiry(&mut self, registers: &mut impl Registers) -> Result<bool, Error> {
        let attempts = match self.phase {
            Phase::Idle => return Ok(false),
            Phase::CancelRequired(_) => return Err(Error::Busy),
            Phase::Armed(attempts) => {
                check_clock(registers)?;
                if registers.read(CONTROL) & PENDING == 0 {
                    return Ok(false);
                }
                self.phase = Phase::Expired(attempts);
                attempts
            }
            Phase::Expired(attempts) => attempts,
        };
        self.finish(registers, attempts)?;
        Ok(true)
    }

    /// Mask only Timer0 at the controller, then stop and clear the device.
    /// On timeout or a lost clock, keep ownership and retry after recovery.
    pub fn cancel(&mut self, registers: &mut impl Registers) -> Result<(), Error> {
        let attempts = match self.phase {
            Phase::Idle => return Ok(()),
            Phase::Armed(attempts) | Phase::Expired(attempts) | Phase::CancelRequired(attempts) => attempts,
        };
        self.phase = Phase::CancelRequired(attempts);
        self.finish(registers, attempts)
    }

    fn finish(&mut self, registers: &mut impl Registers, attempts: NonZeroU32) -> Result<(), Error> {
        Source::TIMER0.set_enabled(registers, false);
        check_clock(registers)?;
        stop_timer(registers, attempts)?;
        self.phase = Phase::Idle;
        Ok(())
    }
}

fn check_clock(registers: &mut impl Registers) -> Result<(), Error> {
    super::clock_enabled(|address| registers.read(address)).then_some(()).ok_or(Error::ClockDisabled)
}

fn stop_timer(registers: &mut impl Registers, attempts: NonZeroU32) -> Result<(), Error> {
    registers.write(CONTROL, 0);
    registers.write(CONTROL, PENDING);
    wait_for(attempts, || {
        registers.read(CONTROL) & CONTROL_BITS == 0 && !Source::TIMER0.is_enabled(registers)
    })
}

fn wait_for(attempts: NonZeroU32, mut settled: impl FnMut() -> bool) -> Result<(), Error> {
    for _ in 0..attempts.get() {
        if settled() {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(Error::WriteTimeout)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::super::{CLOCK_GATES, TIMER_GATE};
    use super::*;
    use crate::adc::dma::Channel;
    use crate::irq::Snapshot;
    use std::vec::Vec;

    const ATTEMPTS: NonZeroU32 = NonZeroU32::new(3).unwrap();
    const TIMER0_IRQ: u32 = 1 << 4;

    struct RegistersModel {
        gates: u32,
        control: u32,
        reload: u32,
        enabled: [u32; 2],
        stall_control: u32,
        stall_reload: bool,
        stall_route: bool,
        expire_on_arm: bool,
        writes: Vec<(usize, u32)>,
    }

    impl Default for RegistersModel {
        fn default() -> Self {
            Self {
                gates: TIMER_GATE,
                control: 0,
                reload: 0,
                enabled: [1 << 9, 1 << 8],
                stall_control: 0,
                stall_reload: false,
                stall_route: false,
                expire_on_arm: false,
                writes: Vec::new(),
            }
        }
    }

    impl Registers for RegistersModel {
        fn read(&mut self, address: usize) -> u32 {
            match address {
                CLOCK_GATES => self.gates,
                CONTROL | RELOAD => {
                    assert_ne!(self.gates & TIMER_GATE, 0, "clock-gated timer read");
                    if address == CONTROL { self.control } else { self.reload }
                }
                0xc00b_0000 => {
                    if self.control & (PENDING | IRQ_ENABLE) == PENDING | IRQ_ENABLE {
                        TIMER0_IRQ
                    } else {
                        0
                    }
                }
                0xc00b_0004 => 1 << 7,
                0xc00b_0010 => self.enabled[0],
                0xc00b_0014 => self.enabled[1],
                _ => panic!("unexpected IRQ register read"),
            }
        }

        fn write(&mut self, address: usize, value: u32) {
            match address {
                CONTROL | RELOAD => {
                    assert_ne!(self.gates & TIMER_GATE, 0, "clock-gated timer write");
                    if address == CONTROL {
                        let pending = self.control & PENDING & !value;
                        let bits = (value & !PENDING) | pending;
                        self.control = (bits & !self.stall_control) | (self.control & self.stall_control);
                        if self.expire_on_arm && value == ENABLE | IRQ_ENABLE {
                            self.control = IRQ_ENABLE | PENDING;
                        }
                    } else if !self.stall_reload {
                        self.reload = value;
                    }
                }
                0xc00b_0010 if !self.stall_route => self.enabled[0] = value,
                0xc00b_0010 => {}
                0xc00b_0014 => self.enabled[1] = value,
                _ => panic!("unexpected IRQ register write"),
            }
            self.writes.push((address, value));
        }
    }

    #[test]
    fn deadline_rounds_up_caps_long_delays_and_returns_due_without_an_alarm() {
        let mut alarm = Alarm::new();
        let mut bus = RegistersModel::default();
        let hz = NonZeroU32::new(32_768).unwrap();
        assert_eq!(alarm.arm_deadline(&mut bus, 100, Some(101), hz, ATTEMPTS), Ok(Wake::Armed));
        assert_eq!(bus.reload, 33);
        assert_eq!(alarm.arm_deadline(&mut bus, 100, Some(u64::MAX), hz, ATTEMPTS), Ok(Wake::Armed));
        assert_eq!(bus.reload, MAX_TICKS);
        assert_eq!(alarm.arm_deadline(&mut bus, 102, Some(101), hz, ATTEMPTS), Ok(Wake::Due));
        assert!(!Source::TIMER0.is_enabled(&mut bus));
        assert_eq!(bus.control, 0);
        let writes = bus.writes.len();
        assert_eq!(alarm.arm_deadline(&mut bus, 102, None, hz, ATTEMPTS), Ok(Wake::Idle));
        assert_eq!(bus.writes.len(), writes);
    }

    #[test]
    fn timer0_detects_ignored_route_and_start_writes_and_accepts_immediate_expiry() {
        let mut alarm = Alarm::new();
        let mut bus = RegistersModel { stall_route: true, ..RegistersModel::default() };
        assert_eq!(alarm.arm(&mut bus, 128, ATTEMPTS), Err(Error::WriteTimeout));
        assert_eq!(bus.control, 0);
        bus.stall_route = false;
        assert_eq!(alarm.cancel(&mut bus), Ok(()));

        bus.stall_control = ENABLE | IRQ_ENABLE;
        assert_eq!(alarm.arm(&mut bus, 128, ATTEMPTS), Err(Error::WriteTimeout));
        assert!(!Source::TIMER0.is_enabled(&mut bus));
        bus.stall_control = 0;
        assert_eq!(alarm.cancel(&mut bus), Ok(()));

        bus.expire_on_arm = true;
        assert_eq!(alarm.arm(&mut bus, 1, ATTEMPTS), Ok(()));
        assert_eq!(alarm.take_expiry(&mut bus), Ok(true));
        assert_eq!(alarm.take_expiry(&mut bus), Ok(false));
    }

    #[test]
    fn timer0_retains_ownership_when_masking_the_route_fails() {
        let mut alarm = Alarm::new();
        let mut bus = RegistersModel::default();
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Ok(()));
        bus.control |= PENDING;
        bus.stall_route = true;
        assert_eq!(alarm.take_expiry(&mut bus), Err(Error::WriteTimeout));
        assert_eq!(bus.control, 0);
        assert!(Source::TIMER0.is_enabled(&mut bus));
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Err(Error::Busy));

        bus.stall_route = false;
        assert_eq!(alarm.take_expiry(&mut bus), Ok(true));
        assert_eq!(alarm.take_expiry(&mut bus), Ok(false));
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Ok(()));
        bus.stall_route = true;
        assert_eq!(alarm.cancel(&mut bus), Err(Error::WriteTimeout));
        assert_eq!(alarm.take_expiry(&mut bus), Err(Error::Busy));
        bus.stall_route = false;
        assert_eq!(alarm.cancel(&mut bus), Ok(()));
        assert_eq!(bus.enabled, [1 << 9, 1 << 8]);
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Ok(()));
    }

    #[test]
    fn routes_dma_channels_across_banks_and_preserves_other_sources() {
        let mut bus = RegistersModel::default();
        let numbers = [18, 19, 20, 21, 22, 39, 40, 41];
        for (channel, number) in numbers.into_iter().enumerate() {
            assert_eq!(Channel::new(channel as u8).unwrap().irq_source().number(), number);
        }
        let dma5 = Channel::new(5).unwrap().irq_source();
        assert!(!Snapshot::read(&mut bus).is_active(dma5));
        dma5.set_enabled(&mut bus, true);
        assert!(Snapshot::read(&mut bus).is_active(dma5));
        dma5.set_enabled(&mut bus, false);
        assert_eq!(bus.writes, [(0xc00b_0014, 0x180), (0xc00b_0014, 0x100)]);
        assert_eq!(Snapshot::read(&mut bus).pending, [0, 1 << 7]);
    }

    #[test]
    fn timer0_expiry_masks_and_acknowledges_only_its_own_source() {
        let mut alarm = Alarm::new();
        let mut bus = RegistersModel { control: PENDING, ..RegistersModel::default() };
        assert_eq!(alarm.arm(&mut bus, 0, ATTEMPTS), Err(Error::InvalidTicks));
        assert_eq!(alarm.arm(&mut bus, MAX_TICKS + 1, ATTEMPTS), Err(Error::InvalidTicks));
        assert!(bus.writes.is_empty());
        assert_eq!(alarm.arm(&mut bus, 1234, ATTEMPTS), Ok(()));
        assert_eq!(
            bus.writes,
            [(CONTROL, 0), (CONTROL, PENDING), (RELOAD, 1234), (0xc00b_0010, 0x210), (CONTROL, 0x22)]
        );
        assert_eq!(alarm.take_expiry(&mut bus), Ok(false));
        assert_eq!(alarm.arm(&mut bus, 32, ATTEMPTS), Err(Error::Busy));
        bus.control |= PENDING;
        assert!(Snapshot::read(&mut bus).is_active(Source::TIMER0));
        assert_eq!(alarm.take_expiry(&mut bus), Ok(true));
        assert_eq!(alarm.take_expiry(&mut bus), Ok(false));
        assert_eq!(&bus.writes[5..], [(0xc00b_0010, 0x200), (CONTROL, 0), (CONTROL, PENDING)]);
        assert_eq!(bus.enabled, [0x200, 0x100]);
    }

    #[test]
    fn timer0_retries_failed_setup_and_stop_without_reporting_a_stale_expiry() {
        let mut alarm = Alarm::new();
        let mut bus = RegistersModel { stall_reload: true, ..RegistersModel::default() };
        assert_eq!(alarm.arm(&mut bus, 128, ATTEMPTS), Err(Error::WriteTimeout));
        assert!(!Source::TIMER0.is_enabled(&mut bus));
        bus.control |= PENDING;
        assert_eq!(alarm.take_expiry(&mut bus), Err(Error::Busy));
        assert_eq!(alarm.cancel(&mut bus), Ok(()));
        bus.stall_reload = false;
        assert_eq!(alarm.arm(&mut bus, 128, ATTEMPTS), Ok(()));

        bus.stall_control = ENABLE;
        bus.control |= PENDING;
        assert_eq!(alarm.take_expiry(&mut bus), Err(Error::WriteTimeout));
        assert_eq!(bus.control & PENDING, 0);
        assert!(!Source::TIMER0.is_enabled(&mut bus));
        bus.stall_control = 0;
        assert_eq!(alarm.take_expiry(&mut bus), Ok(true));
        assert_eq!(alarm.take_expiry(&mut bus), Ok(false));
    }

    #[test]
    fn timer0_refuses_a_foreign_alarm_and_can_mask_its_route_after_clock_loss() {
        let mut alarm = Alarm::new();
        let mut bus = RegistersModel { gates: 0, ..RegistersModel::default() };
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Err(Error::ClockDisabled));
        bus.gates = TIMER_GATE;
        bus.enabled[0] |= TIMER0_IRQ;
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Err(Error::Busy));
        assert!(bus.writes.is_empty());
        bus.enabled[0] &= !TIMER0_IRQ;
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Ok(()));
        bus.gates = 0;
        assert_eq!(alarm.cancel(&mut bus), Err(Error::ClockDisabled));
        assert!(!Source::TIMER0.is_enabled(&mut bus));
        bus.gates = TIMER_GATE;
        assert_eq!(alarm.cancel(&mut bus), Ok(()));
        assert_eq!(alarm.arm(&mut bus, 100, ATTEMPTS), Ok(()));
    }
}
