//! One-shot and cyclic 16-bit ADC transfers. Board code owns the DMA buffer, cache
//! maintenance, interrupt installation and transfer lifetime.

use core::num::NonZeroU32;

use crate::irq::Source;
pub use crate::mmio::Registers;

const IRQ_PENDING: usize = 0xc001_0000;
const IRQ_ENABLE: usize = 0xc001_0004;
const CHANNEL0: usize = 0xc001_0100;
const CHANNEL_STRIDE: usize = 0x100;
const CHANNELS: u8 = 8;

const CONTROL: usize = 0x00;
const START: usize = 0x04;
const SOURCE: usize = 0x08;
const DESTINATION: usize = 0x10;
const FRAME_BYTES: usize = 0x18;
const REMAINING: usize = 0x1c;

const HALFWORD: u32 = 1 << 20;
const FIXED_SOURCE: u32 = 1 << 7;
const ADC_REQUEST: u32 = 5;
const ADC_CONTROL: u32 = HALFWORD | FIXED_SOURCE | ADC_REQUEST;
const RELOAD: u32 = 1 << 18;
const STARTED: u32 = 1;
const MAX_FRAME_BYTES: u32 = 0x3_ffff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel(u8);

impl Channel {
    /// The board selects and exclusively owns a channel for ADC capture.
    #[must_use]
    pub const fn new(index: u8) -> Option<Self> {
        if index < CHANNELS { Some(Self(index)) } else { None }
    }

    /// Interrupt-controller source. The DMA engine's local pending bits
    /// still indicate which half or completion event requires service.
    #[must_use]
    pub const fn irq_source(self) -> Source {
        Source::for_dma(self.0)
    }

    const fn register(self, offset: usize) -> usize {
        CHANNEL0 + self.0 as usize * CHANNEL_STRIDE + offset
    }

    const fn completion_mask(self) -> u32 {
        1 << self.0
    }

    const fn half_mask(self) -> u32 {
        self.completion_mask() << 16
    }

    const fn irq_mask(self) -> u32 {
        self.completion_mask() | self.half_mask()
    }

    fn pending(self, registers: &mut impl Registers) -> u32 {
        registers.read(IRQ_PENDING) & self.irq_mask()
    }

    /// Both flags may be pending when this handler runs after a full block.
    /// Acknowledge only this channel's observed flags.
    #[must_use]
    pub fn take_events(self, registers: &mut impl Registers) -> Events {
        let pending = self.pending(registers);
        if pending != 0 {
            registers.write(IRQ_PENDING, pending);
        }
        Events { half: pending & self.half_mask() != 0, complete: pending & self.completion_mask() != 0 }
    }

    #[must_use]
    pub fn is_running(self, registers: &mut impl Registers) -> bool {
        registers.read(self.register(START)) & STARTED != 0
    }

    #[must_use]
    pub fn remaining_bytes(self, registers: &mut impl Registers) -> u32 {
        registers.read(self.register(REMAINING))
    }

    /// Mask this channel's IRQs and request a stop of its one-shot transfer.
    /// Check `is_running` and quiesce device writes before reusing the buffer.
    pub fn request_stop(self, registers: &mut impl Registers) {
        let enabled = registers.read(IRQ_ENABLE);
        registers.write(IRQ_ENABLE, enabled & !self.irq_mask());
        let start = registers.read(self.register(START));
        registers.write(self.register(START), start & !STARTED);
    }

    fn wait_idle(self, registers: &mut impl Registers, poll_limit: NonZeroU32) -> bool {
        for _ in 0..poll_limit.get() {
            if !self.is_running(registers) {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Events {
    pub half: bool,
    pub complete: bool,
}

/// Result of a polled capture. Value 1 is reserved for invalid loader input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum ProbeResult {
    Complete = 0,
    ChannelBusy = 2,
    TimedOut = 3,
    Incomplete = 4,
    StopPending = 5,
}

/// One buffer with two equally sized halves, each containing whole signed
/// 16-bit PCM frames. The hardware request selects the ADC as source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transfer {
    channel: Channel,
    destination: u32,
    bytes: u32,
}

impl Transfer {
    /// `destination` is the board's DMA bus address for a writable buffer of
    /// `frames` interleaved PCM frames. The board keeps the buffer live and
    /// manages cache coherence until the channel has stopped.
    #[must_use]
    pub const fn new(channel: Channel, destination: u32, frames: u32, channels: u8) -> Option<Self> {
        if destination == 0
            || destination & 1 != 0
            || frames == 0
            || frames & 1 != 0
            || !matches!(channels, 1 | 2)
        {
            return None;
        }
        let Some(bytes) = frames.checked_mul(channels as u32 * 2) else { return None };
        if bytes > MAX_FRAME_BYTES || destination.checked_add(bytes - 1).is_none() {
            return None;
        }
        Some(Self { channel, destination, bytes })
    }

    /// Arm the DMA channel and enable both half and completion interrupts.
    /// A running channel is left untouched. The board owns ADC start
    /// sequencing and attaches the current capture interval to the buffer.
    /// Resolve the previous transfer's completion before rearming.
    #[must_use]
    pub fn arm(self, registers: &mut impl Registers) -> bool {
        self.start(registers, true, ADC_CONTROL).is_some()
    }

    /// Start hardware reload over the full buffer. The adapter owns both
    /// halves and services the DMA events exclusively until the ring stops.
    /// Serialize changes to the shared DMA interrupt enable register.
    #[must_use]
    pub fn arm_cyclic(self, registers: &mut impl Registers) -> Option<Cyclic> {
        let saved_irq_enable = self.start(registers, true, ADC_CONTROL | RELOAD)?;
        Some(Cyclic { transfer: self, phase: Phase::Running(Half::First), saved_irq_enable })
    }

    /// Capture one block with the selected channel's interrupts masked.
    /// The board supplies a running ADC and an exclusively owned buffer.
    /// The poll limit applies separately to capture and to a stop request.
    /// With `StopPending`, keep the buffer reserved until the DMA is idle
    /// or the loader resets and quiesces it.
    #[must_use]
    pub fn probe(self, registers: &mut impl Registers, poll_limit: NonZeroU32) -> ProbeResult {
        if self.start(registers, false, ADC_CONTROL).is_none() {
            return ProbeResult::ChannelBusy;
        }
        let channel = self.channel;
        if channel.wait_idle(registers, poll_limit) {
            let remaining = channel.remaining_bytes(registers);
            let _ = channel.take_events(registers);
            return if remaining == 0 { ProbeResult::Complete } else { ProbeResult::Incomplete };
        }
        channel.request_stop(registers);
        if channel.wait_idle(registers, poll_limit) {
            let _ = channel.take_events(registers);
            ProbeResult::TimedOut
        } else {
            ProbeResult::StopPending
        }
    }

    fn start(self, registers: &mut impl Registers, interrupts: bool, control: u32) -> Option<u32> {
        let channel = self.channel;
        if channel.is_running(registers) {
            return None;
        }
        let irq = channel.irq_mask();
        let enabled = registers.read(IRQ_ENABLE);
        registers.write(IRQ_PENDING, irq);
        registers.write(channel.register(SOURCE), 0);
        registers.write(channel.register(DESTINATION), self.destination);
        registers.write(channel.register(FRAME_BYTES), self.bytes);
        registers.write(channel.register(START), 0);
        registers.write(channel.register(CONTROL), control);
        registers.write(IRQ_ENABLE, if interrupts { enabled | irq } else { enabled & !irq });
        registers.write(channel.register(START), STARTED);
        Some(enabled & irq)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Half {
    First = 0,
    Second = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamPoll {
    Pending,
    Ready(Half),
    Overrun,
    ChannelStopped,
    CopyFailed,
    StopPending,
    Stopped,
}

enum Phase {
    Running(Half),
    Reloading,
    Stopping,
    Stopped,
}

/// A live reload transfer. Serialize calls and keep the DMA buffer alive
/// until `poll` reports `Stopped` and the board has quiesced device writes.
pub struct Cyclic {
    transfer: Transfer,
    phase: Phase,
    saved_irq_enable: u32,
}

impl Cyclic {
    /// The last poll observed completion before the counter reloaded.
    #[must_use]
    pub const fn reload_pending(&self) -> bool {
        matches!(self.phase, Phase::Reloading)
    }

    /// Bytes written in the half following the last accepted boundary.
    /// Retry after servicing events when the position is ambiguous.
    pub fn progress_in_half(&self, mut read: impl FnMut(usize) -> u32) -> Option<u32> {
        let Phase::Running(half) = self.phase else { return None };
        let channel = self.transfer.channel;
        let start = channel.register(START);
        if read(start) & STARTED == 0 || read(IRQ_PENDING) & channel.irq_mask() != 0 {
            return None;
        }
        let remaining = read(channel.register(REMAINING));
        if read(IRQ_PENDING) & channel.irq_mask() != 0 || read(start) & STARTED == 0 {
            return None;
        }
        let middle = self.transfer.bytes / 2;
        match half {
            Half::First if (middle + 1..=self.transfer.bytes).contains(&remaining) => {
                Some(self.transfer.bytes - remaining)
            }
            Half::Second if (1..=middle).contains(&remaining) => Some(middle - remaining),
            _ => None,
        }
    }

    pub(super) const fn stop_pending(&self) -> bool {
        matches!(self.phase, Phase::Stopping)
    }

    /// Check for a terminal fault while the previous half is still staged.
    /// Leave a valid pending boundary for the next copy.
    pub(super) fn check_backpressure(&self, registers: &mut impl Registers) -> Result<(), StreamPoll> {
        if let Phase::Running(half) = self.phase {
            self.checked_pending(registers, half)?;
        }
        Ok(())
    }

    fn checked_pending(&self, registers: &mut impl Registers, half: Half) -> Result<u32, StreamPoll> {
        let channel = self.transfer.channel;
        if !channel.is_running(registers) {
            return Err(StreamPoll::ChannelStopped);
        }
        let pending = channel.pending(registers);
        let expected = match half {
            Half::First => channel.half_mask(),
            Half::Second => channel.completion_mask(),
        };
        if pending != 0 && pending != expected { Err(StreamPoll::Overrun) } else { Ok(pending) }
    }

    /// Service at most one half event. `copy` receives the completed half
    /// and byte count. It copies promptly into separate staging memory using
    /// the board's DMA-safe reads and cache maintenance. Publish that copy
    /// only on `Ready`. A DMA boundary during copying invalidates it.
    #[must_use]
    pub fn poll(&mut self, registers: &mut impl Registers, copy: impl FnOnce(Half, u32)) -> StreamPoll {
        self.poll_checked(registers, |half, bytes| {
            copy(half, bytes);
            true
        })
    }

    /// Service one half event with a fallible board copy. Return `true`
    /// from the callback only after copying every byte. A failed copy
    /// requests a stop and the staging buffer must be discarded.
    #[must_use]
    pub fn poll_checked(
        &mut self,
        registers: &mut impl Registers,
        copy: impl FnOnce(Half, u32) -> bool,
    ) -> StreamPoll {
        let channel = self.transfer.channel;
        let half = match self.phase {
            Phase::Stopped => return StreamPoll::Stopped,
            Phase::Stopping => {
                if channel.is_running(registers) {
                    return StreamPoll::StopPending;
                }
                let _ = channel.take_events(registers);
                let enabled = registers.read(IRQ_ENABLE);
                let restored = (enabled & !channel.irq_mask()) | self.saved_irq_enable;
                if restored != enabled {
                    registers.write(IRQ_ENABLE, restored);
                }
                self.phase = Phase::Stopped;
                return StreamPoll::Stopped;
            }
            Phase::Running(half) => half,
            Phase::Reloading => {
                self.phase = Phase::Running(Half::Second);
                Half::Second
            }
        };
        let pending = match self.checked_pending(registers, half) {
            Ok(0) => return StreamPoll::Pending,
            Ok(pending) => pending,
            Err(fault) => {
                self.request_stop(registers);
                return fault;
            }
        };
        let before = channel.remaining_bytes(registers);
        if half == Half::Second && before == 0 {
            // Completion can be observed before the counter reloads.
            self.phase = Phase::Reloading;
            return StreamPoll::Pending;
        }
        if !self.stable_half(half, before) {
            return self.overrun(registers);
        }
        registers.write(IRQ_PENDING, pending);
        if channel.pending(registers) != 0 {
            return self.overrun(registers);
        }

        if !copy(half, self.transfer.bytes / 2) {
            self.request_stop(registers);
            return StreamPoll::CopyFailed;
        }
        let after = channel.remaining_bytes(registers);
        if after > before
            || !self.stable_half(half, after)
            || channel.pending(registers) != 0
            || !channel.is_running(registers)
        {
            return self.overrun(registers);
        }
        self.phase = Phase::Running(match half {
            Half::First => Half::Second,
            Half::Second => Half::First,
        });
        StreamPoll::Ready(half)
    }

    /// Disable reload before requesting a stop. Continue polling to observe
    /// idle before removing or rearming the buffer.
    pub fn request_stop(&mut self, registers: &mut impl Registers) {
        if matches!(self.phase, Phase::Running(_) | Phase::Reloading) {
            let channel = self.transfer.channel;
            let address = channel.register(CONTROL);
            let control = registers.read(address);
            registers.write(address, control & !RELOAD);
            channel.request_stop(registers);
            self.phase = Phase::Stopping;
        }
    }

    fn stable_half(&self, half: Half, remaining: u32) -> bool {
        let middle = self.transfer.bytes / 2;
        match half {
            Half::First => (1..=middle).contains(&remaining),
            Half::Second => (middle + 1..=self.transfer.bytes).contains(&remaining),
        }
    }

    fn overrun(&mut self, registers: &mut impl Registers) -> StreamPoll {
        self.request_stop(registers);
        StreamPoll::Overrun
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::{
        collections::{BTreeMap, VecDeque},
        num::NonZeroU32,
        vec::Vec,
    };

    use super::{
        Channel, Events, Half, IRQ_ENABLE, IRQ_PENDING, ProbeResult, Registers, StreamPoll, Transfer,
    };

    #[derive(Default)]
    struct Model {
        registers: BTreeMap<usize, u32>,
        writes: Vec<(usize, u32)>,
        start_reads: VecDeque<u32>,
        remaining_reads: VecDeque<u32>,
        pending_reads: VecDeque<u32>,
    }

    impl Registers for Model {
        fn read(&mut self, address: usize) -> u32 {
            if address == 0xc001_0404
                && let Some(value) = self.start_reads.pop_front()
            {
                return value;
            }
            if address == 0xc001_041c
                && let Some(value) = self.remaining_reads.pop_front()
            {
                return value;
            }
            if address == 0xc001_0000
                && let Some(value) = self.pending_reads.pop_front()
            {
                return value;
            }
            self.registers.get(&address).copied().unwrap_or_default()
        }

        fn write(&mut self, address: usize, value: u32) {
            self.writes.push((address, value));
            let value = if address == 0xc001_0000 {
                self.registers.get(&address).copied().unwrap_or_default() & !value
            } else {
                value
            };
            self.registers.insert(address, value);
        }
    }

    #[test]
    fn arms_stereo_capture_and_preserves_other_channels() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0xbfc4_1000, 256, 2).unwrap();
        let mut registers = Model::default();
        registers.registers.insert(0xc001_0004, 0x0004_0002);
        registers.registers.insert(0xc001_0000, 0x0008_000a);
        assert!(transfer.arm(&mut registers));
        assert_eq!(
            registers.writes,
            [
                (0xc001_0000, 0x0008_0008),
                (0xc001_0408, 0),
                (0xc001_0410, 0xbfc4_1000),
                (0xc001_0418, 1024),
                (0xc001_0404, 0),
                (0xc001_0400, 0x0010_0085),
                (0xc001_0004, 0x000c_000a),
                (0xc001_0404, 1),
            ]
        );
        assert!(channel.is_running(&mut registers));
        assert_eq!(registers.read(0xc001_0000), 2);
        registers.writes.clear();
        assert!(!transfer.arm(&mut registers));
        assert!(registers.writes.is_empty());

        registers.registers.insert(0xc001_041c, 512);
        registers.registers.insert(0xc001_0000, 0x0008_0002);
        assert_eq!(channel.remaining_bytes(&mut registers), 512);
        assert_eq!(channel.take_events(&mut registers), Events { half: true, complete: false });
        registers.registers.insert(0xc001_0000, 0x0008_000a);
        assert_eq!(channel.take_events(&mut registers), Events { half: true, complete: true });
        assert_eq!(channel.take_events(&mut registers), Events { half: false, complete: false });
        assert_eq!(registers.read(0xc001_0000), 2);
        channel.request_stop(&mut registers);
        assert_eq!(registers.writes[2..], [(0xc001_0004, 0x0004_0002), (0xc001_0404, 0)]);
        assert!(!channel.is_running(&mut registers));
    }

    /// 2026-11-29. A pending second half could look idle before the
    /// counter reloaded, leaving the completion event without a follow-up.
    #[test]
    fn regress_cyclic_capture_signals_pending_reload() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0xbfc4_1000, 256, 2).unwrap();
        let mut registers = Model::default();
        registers.registers.insert(0xc001_0004, 2);
        let mut stream = transfer.arm_cyclic(&mut registers).unwrap();
        assert_eq!(registers.read(0xc001_0400), 0x0014_0085);
        assert_eq!(registers.read(0xc001_0410), 0xbfc4_1000);
        assert_eq!(registers.read(0xc001_0004), 0x0008_000a);
        assert!(transfer.arm_cyclic(&mut registers).is_none());
        registers.writes.clear();

        assert_eq!(stream.poll(&mut registers, |_, _| panic!("no event")), StreamPoll::Pending);
        assert!(!stream.reload_pending());
        let mut copies = Vec::new();
        registers.registers.insert(0xc001_0000, 0x0008_0002);
        registers.remaining_reads = VecDeque::from([512, 480]);
        assert_eq!(
            stream.poll(&mut registers, |half, bytes| copies.push((half, bytes))),
            StreamPoll::Ready(Half::First)
        );

        registers.registers.insert(0xc001_0000, 0x0000_000a);
        registers.remaining_reads = VecDeque::from([0, 1024, 1000]);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("still reloading")), StreamPoll::Pending);
        assert!(stream.reload_pending());
        assert_eq!(registers.read(0xc001_0000), 0x0000_000a);
        assert_eq!(
            stream.poll(&mut registers, |half, bytes| copies.push((half, bytes))),
            StreamPoll::Ready(Half::Second)
        );
        assert_eq!(copies, [(Half::First, 512), (Half::Second, 512)]);
        assert!(!stream.reload_pending());
        assert_eq!(registers.writes, [(0xc001_0000, 0x0008_0000), (0xc001_0000, 8)]);
        assert_eq!(registers.read(0xc001_0000), 2);
    }

    #[test]
    fn cyclic_progress_requires_a_stable_half_without_pending_events() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0xbfc4_1000, 256, 2).unwrap();
        let mut registers = Model::default();
        let mut stream = transfer.arm_cyclic(&mut registers).unwrap();

        registers.registers.insert(channel.register(super::REMAINING), 768);
        registers.registers.insert(IRQ_PENDING, 2);
        assert_eq!(stream.progress_in_half(|address| registers.read(address)), Some(256));

        // The next event can arrive between the two pending reads.
        registers.pending_reads = VecDeque::from([2, 2 | channel.half_mask()]);
        assert_eq!(stream.progress_in_half(|address| registers.read(address)), None);

        let remaining = channel.register(super::REMAINING);
        registers.registers.insert(remaining, 512);
        assert_eq!(stream.progress_in_half(|address| registers.read(address)), None);
        registers.registers.insert(IRQ_PENDING, 2 | channel.half_mask());
        assert_eq!(stream.poll(&mut registers, |_, _| {}), StreamPoll::Ready(Half::First));
        registers.registers.insert(remaining, 500);
        assert_eq!(stream.progress_in_half(|address| registers.read(address)), Some(12));

        registers.registers.insert(remaining, 0);
        registers.registers.insert(IRQ_PENDING, 2 | channel.completion_mask());
        assert_eq!(stream.poll(&mut registers, |_, _| unreachable!()), StreamPoll::Pending);
        registers.registers.insert(remaining, 1008);
        assert_eq!(stream.progress_in_half(|address| registers.read(address)), None);
        assert_eq!(stream.poll(&mut registers, |_, _| {}), StreamPoll::Ready(Half::Second));
        assert_eq!(stream.progress_in_half(|address| registers.read(address)), Some(16));

        stream.request_stop(&mut registers);
        assert_eq!(stream.progress_in_half(|address| registers.read(address)), None);
    }

    #[test]
    /// 2026-11-29: stopping cyclic capture left the channel's previous IRQs masked.
    fn regress_cyclic_stop_restores_channel_irq_enable() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0x2000, 256, 2).unwrap();
        for saved in [0, channel.half_mask()] {
            let mut registers = Model::default();
            registers.registers.insert(IRQ_ENABLE, saved | 2);
            let mut stream = transfer.arm_cyclic(&mut registers).unwrap();
            assert_eq!(registers.read(IRQ_ENABLE), channel.irq_mask() | 2);

            registers.registers.insert(IRQ_ENABLE, channel.irq_mask() | 4);
            registers.registers.insert(IRQ_PENDING, channel.irq_mask() | 2);
            stream.request_stop(&mut registers);
            registers.start_reads = VecDeque::from([1, 0]);
            assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopping")), StreamPoll::StopPending);
            assert_eq!(registers.read(IRQ_ENABLE), 4);
            assert_eq!(registers.read(IRQ_PENDING), channel.irq_mask() | 2);

            registers.registers.insert(IRQ_ENABLE, 5);
            assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopped")), StreamPoll::Stopped);
            assert_eq!(registers.read(IRQ_ENABLE), saved | 5);
            assert_eq!(registers.read(IRQ_PENDING), 2);
            registers.writes.clear();
            assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopped")), StreamPoll::Stopped);
            assert!(registers.writes.is_empty());
        }
    }

    #[test]
    fn cyclic_capture_rejects_a_copy_if_dma_reached_its_half() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0x2000, 256, 2).unwrap();
        let mut registers = Model::default();
        let mut stream = transfer.arm_cyclic(&mut registers).unwrap();
        registers.registers.insert(0xc001_0000, 0x0008_0000);
        registers.remaining_reads = VecDeque::from([512, 1020]);
        let mut copied = false;
        assert_eq!(stream.poll(&mut registers, |_, _| copied = true), StreamPoll::Overrun);
        assert!(copied, "the poll result invalidates the staging copy");
        assert_eq!(registers.read(0xc001_0400), 0x0010_0085);
        registers.start_reads = VecDeque::from([1, 0]);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopping")), StreamPoll::StopPending);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopped")), StreamPoll::Stopped);
    }

    #[test]
    fn pending_events_detect_a_full_lap_even_if_the_counter_lands_in_the_same_half() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0x2000, 256, 2).unwrap();
        let mut registers = Model::default();
        let mut stream = transfer.arm_cyclic(&mut registers).unwrap();
        registers.pending_reads = VecDeque::from([0x0008_0000, 0, 0x0008_0008]);
        registers.remaining_reads = VecDeque::from([512, 500]);
        let mut copied = false;
        assert_eq!(stream.poll(&mut registers, |_, _| copied = true), StreamPoll::Overrun);
        assert!(copied);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopped")), StreamPoll::Stopped);
    }

    #[test]
    fn cyclic_capture_stops_on_coalesced_events_or_unexpected_idle() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0x2000, 256, 2).unwrap();
        let mut registers = Model::default();
        let mut stream = transfer.arm_cyclic(&mut registers).unwrap();
        registers.registers.insert(0xc001_0000, 0x0008_000a);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("coalesced")), StreamPoll::Overrun);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopped")), StreamPoll::Stopped);
        assert_eq!(registers.read(0xc001_0000), 2);

        let mut stream = transfer.arm_cyclic(&mut registers).unwrap();
        registers.registers.insert(0xc001_0404, 0);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("idle DMA")), StreamPoll::ChannelStopped);
        assert_eq!(stream.poll(&mut registers, |_, _| panic!("stopped")), StreamPoll::Stopped);
    }

    /// 2026-11-30. A staged PCM suffix hid a stopped or overrun DMA ring
    /// until the encoder accepted more samples.
    #[test]
    fn regress_capture_backpressure_reports_dma_faults_without_acknowledging_a_half() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0x2000, 256, 2).unwrap();
        let mut registers = Model::default();
        let stream = transfer.arm_cyclic(&mut registers).unwrap();
        registers.writes.clear();

        let first = channel.half_mask();
        registers.registers.insert(IRQ_PENDING, first);
        assert_eq!(stream.check_backpressure(&mut registers), Ok(()));
        assert_eq!(registers.read(IRQ_PENDING), first);

        registers.registers.insert(IRQ_PENDING, first | channel.completion_mask());
        assert_eq!(stream.check_backpressure(&mut registers), Err(StreamPoll::Overrun));
        registers.registers.insert(channel.register(super::START), 0);
        assert_eq!(stream.check_backpressure(&mut registers), Err(StreamPoll::ChannelStopped));
        assert!(registers.writes.is_empty());
    }

    #[test]
    fn rejects_misaligned_or_unrepresentable_buffers() {
        let channel = Channel::new(7).unwrap();
        assert_eq!(Channel::new(8), None);
        assert_eq!(Transfer::new(channel, 0, 2, 1), None);
        assert_eq!(Transfer::new(channel, 0x1001, 2, 1), None);
        assert_eq!(Transfer::new(channel, 0x1000, 3, 2), None);
        assert_eq!(Transfer::new(channel, 0xffff_fffe, 2, 2), None);
        assert_eq!(Transfer::new(channel, 0x1000, 0x1_0000, 2), None);
        assert!(Transfer::new(channel, 0x1000, 0xfffe, 2).is_some());
    }

    #[test]
    fn polled_probe_requires_a_drained_block_and_masks_only_its_interrupts() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0xbfc4_1000, 256, 2).unwrap();
        let budget = NonZeroU32::new(2).unwrap();
        let mut registers = Model { start_reads: VecDeque::from([0, 1, 0]), ..Model::default() };
        registers.registers.insert(0xc001_0004, 0x000c_000a);
        assert_eq!(transfer.probe(&mut registers, budget), ProbeResult::Complete);
        assert_eq!(registers.read(0xc001_0004), 0x0004_0002);

        registers.start_reads = VecDeque::from([0, 1, 0]);
        registers.registers.insert(0xc001_041c, 512);
        assert_eq!(transfer.probe(&mut registers, budget), ProbeResult::Incomplete);
    }

    #[test]
    fn polled_probe_times_out_and_reports_an_unfinished_stop() {
        let channel = Channel::new(3).unwrap();
        let transfer = Transfer::new(channel, 0xbfc4_1000, 256, 2).unwrap();
        let budget = NonZeroU32::new(2).unwrap();
        let mut registers = Model { start_reads: VecDeque::from([1]), ..Model::default() };
        assert_eq!(transfer.probe(&mut registers, budget), ProbeResult::ChannelBusy);
        assert!(registers.writes.is_empty());

        registers.start_reads = VecDeque::from([0, 1, 1]);
        assert_eq!(transfer.probe(&mut registers, budget), ProbeResult::TimedOut);
        assert_eq!(registers.read(0xc001_0404), 0);

        registers.start_reads = VecDeque::from([0, 1, 1, 1, 1, 1]);
        assert_eq!(transfer.probe(&mut registers, budget), ProbeResult::StopPending);
    }
}
