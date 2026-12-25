//! Complete HCI packets from a controller callback to the foreground loop.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::hci::{
    DISCONNECTION_COMPLETE, HARDWARE_ERROR, Handle, MAX_ACL_PACKET, NUMBER_OF_COMPLETED_PACKETS, acl_bytes,
    event_bytes,
};
use super::native::{Receive, ReceiveError};
use crate::module::Module;

pub const PACKETS: usize = 4;
const _: () = assert!(PACKETS.is_power_of_two());
const WORDS: usize = MAX_ACL_PACKET.div_ceil(4);
const EVENT: u32 = 4;
const ACL: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Fault {
    Malformed = 1,
    Overflow = 2,
    Concurrent = 3,
    HardwareError = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainError {
    Transport(Fault),
    Receive(ReceiveError),
    ControllerReset,
}

impl Fault {
    fn stop_module(self, module: &mut Module) -> DrainError {
        module.lose_controller_transport();
        match self {
            Self::HardwareError => DrainError::ControllerReset,
            _ => DrainError::Transport(self),
        }
    }
}

pub(crate) enum CommandReply {
    Empty,
    OtherPacket,
    Received(usize),
}

// Keep every field zero-valid for in-place initialization by the o32 loader.
struct Slot {
    descriptor: AtomicU32,
    words: [AtomicU32; WORDS],
}

impl Slot {
    const fn new() -> Self {
        Self { descriptor: AtomicU32::new(0), words: [const { AtomicU32::new(0) }; WORDS] }
    }

    #[inline(never)]
    fn copy_bytes(&self, bytes: &mut [u8]) {
        for (chunk, word) in bytes.chunks_mut(4).zip(&self.words) {
            chunk.copy_from_slice(&word.load(Ordering::Relaxed).to_le_bytes()[..chunk.len()]);
        }
    }
}

struct Access<'a>(&'a AtomicBool);

impl Drop for Access<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A bounded inbox with one producer and one consumer. The callback may
/// preempt the foreground or run during a controller transmit function.
/// Separate access guards detect overlapping calls on the same side.
/// Any lost input requires quiescing the controller and resetting the inbox
/// before starting another session.
pub struct Inbox {
    // Keep every field zero-valid for in-place initialization by the o32 loader.
    slots: [Slot; PACKETS],
    written: AtomicU32,
    read: AtomicU32,
    fault: AtomicU32,
    writing: AtomicBool,
    reading: AtomicBool,
    single_callback_worker: bool,
}

impl Inbox {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [const { Slot::new() }; PACKETS],
            written: AtomicU32::new(0),
            read: AtomicU32::new(0),
            fault: AtomicU32::new(0),
            writing: AtomicBool::new(false),
            reading: AtomicBool::new(false),
            single_callback_worker: false,
        }
    }

    fn access<'a>(&self, busy: &'a AtomicBool) -> Result<Access<'a>, Fault> {
        busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| self.latch(Fault::Concurrent))?;
        let access = Access(busy);
        match self.fault() {
            Some(fault) => Err(fault),
            None => Ok(access),
        }
    }

    fn latch(&self, fault: Fault) -> Fault {
        let _ = self.fault.compare_exchange(0, fault as u32, Ordering::Release, Ordering::Relaxed);
        self.fault().unwrap_or(fault)
    }

    #[must_use]
    pub fn fault(&self) -> Option<Fault> {
        match self.fault.load(Ordering::Acquire) {
            1 => Some(Fault::Malformed),
            2 => Some(Fault::Overflow),
            3 => Some(Fault::Concurrent),
            4 => Some(Fault::HardwareError),
            _ => None,
        }
    }

    /// Sample whether the inbox holds any packet or fault.
    /// The controller can publish additional input after this read.
    #[must_use]
    pub fn needs_service(&self) -> bool {
        self.fault().is_some() || self.read.load(Ordering::Relaxed) != self.written.load(Ordering::Acquire)
    }

    /// Check for a fault or a packet the foreground can deliver now.
    /// Only the foreground consumer may call this while the producer runs.
    #[must_use]
    #[inline(never)]
    pub fn runnable(&self, module: &Module) -> bool {
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        let radio = module.radio();
        self.fault().is_some()
            || (read != written
                && self.ready_packet(read, written, radio.can_receive_acl(), radio.link_handle()).is_some())
    }

    /// A blocked worker can run with one free inbox slot when a step is
    /// the sole source of callbacks and publishes at most one packet.
    pub fn set_single_callback_worker(&mut self, enabled: bool) {
        self.single_callback_worker = enabled;
    }

    pub(crate) fn can_step_blocked_worker(&self) -> bool {
        self.single_callback_worker
            && self.written.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Relaxed))
                < PACKETS as u32
    }

    /// Copy the borrowed packet and publish it after the copy completes.
    /// Validate the declared HCI length before touching a destination slot.
    pub fn enqueue(&self, packet: Receive<'_>) -> Result<(), Fault> {
        let _access = self.access(&self.writing)?;
        let (kind, bytes, declared) = match packet {
            Receive::Event([HARDWARE_ERROR, 1, _]) => {
                // A failed controller invalidates queued traffic. Publish the
                // fault even if ACL backpressure has occupied every slot.
                return match self.latch(Fault::HardwareError) {
                    Fault::HardwareError => Ok(()),
                    prior => Err(prior),
                };
            }
            Receive::Event(bytes) => (EVENT, bytes, event_bytes(bytes)),
            Receive::Acl(bytes) => (ACL, bytes, acl_bytes(bytes)),
        };
        if declared != Some(bytes.len()) || bytes.len() > MAX_ACL_PACKET {
            return Err(self.latch(Fault::Malformed));
        }
        let written = self.written.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        if written.wrapping_sub(read) >= PACKETS as u32 {
            return Err(self.latch(Fault::Overflow));
        }
        let slot = &self.slots[written as usize % PACKETS];
        for (chunk, word) in bytes.chunks(4).zip(&slot.words) {
            let mut padded = [0; 4];
            padded[..chunk.len()].copy_from_slice(chunk);
            word.store(u32::from_le_bytes(padded), Ordering::Relaxed);
        }
        slot.descriptor.store((bytes.len() as u32) << 8 | kind, Ordering::Relaxed);
        self.written.store(written.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn take<'a>(&self, bytes: &'a mut [u8; MAX_ACL_PACKET]) -> Result<Option<Receive<'a>>, Fault> {
        self.take_ready(bytes, true, None)
    }

    fn take_ready<'a>(
        &self,
        bytes: &'a mut [u8; MAX_ACL_PACKET],
        allow_acl: bool,
        link: Option<Handle>,
    ) -> Result<Option<Receive<'a>>, Fault> {
        let _access = self.access(&self.reading)?;
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        let Some((index, descriptor)) = self.ready_packet(read, written, allow_acl, link) else {
            return Ok(None);
        };
        let slot = &self.slots[index as usize % PACKETS];
        let event = descriptor as u8 == EVENT as u8;
        let bytes = &mut bytes[..(descriptor >> 8) as usize];
        slot.copy_bytes(bytes);
        if index == read {
            self.release_head(read, written);
        } else {
            // Only the consumer can touch this published slot until read passes it.
            slot.descriptor.store(0, Ordering::Relaxed);
        }
        if let Some(fault) = self.fault() {
            return Err(fault);
        }
        Ok(Some(if event { Receive::Event(bytes) } else { Receive::Acl(bytes) }))
    }

    #[inline(never)]
    fn release_head(&self, read: u32, written: u32) {
        let mut next = read.wrapping_add(1);
        // Release any already-consumed event slots immediately after the head.
        while next != written && self.slots[next as usize % PACKETS].descriptor.load(Ordering::Relaxed) == 0 {
            next = next.wrapping_add(1);
        }
        self.read.store(next, Ordering::Release);
    }

    /// Take a terminal reply only if it is already at the head. Leave
    /// every other packet in place for the regular foreground consumer.
    pub(crate) fn take_command_reply(&self, opcode: [u8; 2], out: &mut [u8]) -> Result<CommandReply, Fault> {
        let _access = self.access(&self.reading)?;
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        if read == written {
            return Ok(CommandReply::Empty);
        }
        let slot = &self.slots[read as usize % PACKETS];
        let descriptor = slot.descriptor.load(Ordering::Relaxed);
        let count = (descriptor >> 8) as usize;
        if descriptor as u8 != EVENT as u8 || count < 6 || count > out.len() {
            return Ok(CommandReply::OtherPacket);
        }
        let head = slot.words[0].load(Ordering::Relaxed).to_le_bytes();
        let tail = slot.words[1].load(Ordering::Relaxed).to_le_bytes();
        let matching = match head[0] {
            0x0e => [head[3], tail[0]] == opcode,
            0x0f if count == 6 && head[2] != 0 => [tail[0], tail[1]] == opcode,
            _ => false,
        };
        if !matching {
            return Ok(CommandReply::OtherPacket);
        }
        slot.copy_bytes(&mut out[..count]);
        self.release_head(read, written);
        match self.fault() {
            Some(fault) => Err(fault),
            None => Ok(CommandReply::Received(count)),
        }
    }

    fn ready_packet(
        &self,
        read: u32,
        written: u32,
        allow_acl: bool,
        link: Option<Handle>,
    ) -> Option<(u32, u32)> {
        if read == written {
            return None;
        }
        let head = self.slots[read as usize % PACKETS].descriptor.load(Ordering::Relaxed);
        if allow_acl || head as u8 == EVENT as u8 {
            Some((read, head))
        } else {
            self.event_after_deferred_acl(read.wrapping_add(1), written, link)
        }
    }

    #[inline(never)]
    fn event_after_deferred_acl(
        &self,
        mut index: u32,
        written: u32,
        link: Option<Handle>,
    ) -> Option<(u32, u32)> {
        let mut first = None;
        while index != written {
            let slot = &self.slots[index as usize % PACKETS];
            let descriptor = slot.descriptor.load(Ordering::Relaxed);
            if descriptor as u8 == EVENT as u8 {
                let [code, length, status, lo] = slot.words[0].load(Ordering::Relaxed).to_le_bytes();
                if first.is_none() {
                    first = Some((index, descriptor));
                    // An earlier event can change which connection owns the credits.
                    if code == NUMBER_OF_COMPLETED_PACKETS {
                        return first;
                    }
                }
                if code == DISCONNECTION_COMPLETE && length == 4 && status == 0 {
                    let hi = slot.words[1].load(Ordering::Relaxed) as u8;
                    let handle = u16::from_le_bytes([lo, hi]) & 0x0fff;
                    if link.is_some_and(|link| link.value() == handle) {
                        // The controller has closed this link. Keep HCI events
                        // ordered, then the foreground can discard its old ACL.
                        return first;
                    }
                }
            }
            index = index.wrapping_add(1);
        }
        None
    }

    /// Service at most one inbound packet in the foreground. A hardware
    /// error or lost or rejected packet retires the module's capture interval.
    /// A full L2CAP input or profile queue leaves an ACL packet at the head
    /// of the inbox. A transmit credit event can pass deferred ACL. When
    /// a successful disconnection for the active link is queued, events
    /// through the disconnection can pass ACL in their original order.
    pub fn drain_one(&self, module: &mut Module, now: u64) -> Result<bool, DrainError> {
        if let Some(fault) = self.fault() {
            return Err(fault.stop_module(module));
        }
        if module.radio().requires_reset() {
            return Err(DrainError::ControllerReset);
        }
        if self.read.load(Ordering::Relaxed) == self.written.load(Ordering::Acquire) {
            return Ok(false);
        }
        let mut bytes = [0; MAX_ACL_PACKET];
        let radio = module.radio();
        let packet = match self.take_ready(&mut bytes, radio.can_receive_acl(), radio.link_handle()) {
            Ok(packet) => packet,
            Err(fault) => return Err(fault.stop_module(module)),
        };
        let Some(packet) = packet else { return Ok(false) };
        let result = module.receive_hci(now, packet);
        if module.radio_mut().requires_reset() {
            return Err(DrainError::ControllerReset);
        }
        result.map(|()| true).map_err(|error| {
            module.lose_controller_transport();
            DrainError::Receive(error)
        })
    }

    /// Discard both queued packets and a latched fault after controller
    /// callbacks have quiesced.
    pub fn reset(&mut self) {
        *self.written.get_mut() = 0;
        *self.read.get_mut() = 0;
        *self.fault.get_mut() = 0;
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::classic::hci::ACL_HEADER;
    extern crate std;

    use self::std::{sync::mpsc, thread};
    use super::*;
    use crate::avdtp::{Endpoint, Seid};
    use crate::classic::transport::RtpSeed;

    #[test]
    fn overflow_faults_the_module_and_old_packets_are_discarded_after_reset() {
        let endpoint = Endpoint {
            seid: Seid::new(1).unwrap(),
            sample_rate: 48_000,
            channels: 2,
            preferred_bitpool: 53,
            media_mtu: 672,
            timeout_ms: 3_000,
        };
        let seed = RtpSeed { sequence: 7, timestamp: 100, ssrc: 0x0102_0304 };
        let mut module = Module::new(endpoint, 672, seed).unwrap();
        let mut inbox = Inbox::new();
        let event = Receive::Event(&[0x0e, 4, 1, 3, 0x0c, 0]);
        for _ in 0..PACKETS {
            assert_eq!(inbox.enqueue(event), Ok(()));
        }
        assert_eq!(inbox.enqueue(event), Err(Fault::Overflow));
        assert_eq!(inbox.drain_one(&mut module, 42), Err(DrainError::Transport(Fault::Overflow)));
        assert!(module.radio_mut().requires_reset());
        assert_eq!(inbox.enqueue(event), Err(Fault::Overflow));
        assert_eq!(inbox.fault(), Some(Fault::Overflow));
        inbox.reset();
        assert_eq!(inbox.drain_one(&mut module, 43), Err(DrainError::ControllerReset));
        module.restart_after_controller_reset(44, seed);
        assert_eq!(inbox.drain_one(&mut module, 44), Ok(false));
    }

    /// 2026-11-30. A controller Hardware Error waited behind deferred
    /// ACL traffic, or was reported as overflow if all slots were occupied.
    #[test]
    fn regress_hardware_error_bypasses_deferred_acl_and_full_inbox() {
        let endpoint = Endpoint {
            seid: Seid::new(1).unwrap(),
            sample_rate: 48_000,
            channels: 2,
            preferred_bitpool: 53,
            media_mtu: 672,
            timeout_ms: 3_000,
        };
        let seed = RtpSeed { sequence: 7, timestamp: 100, ssrc: 0x0102_0304 };
        let acl = Receive::Acl(&[1, 0x20, 1, 0, 1]);
        let fault = Receive::Event(&[0x10, 1, 0x02]);
        for depth in [1, PACKETS] {
            let mut inbox = Inbox::new();
            let mut module = Module::new(endpoint, 672, seed).unwrap();
            for _ in 0..depth {
                inbox.enqueue(acl).unwrap();
            }
            inbox.enqueue(fault).unwrap();
            assert!(inbox.runnable(&module));
            assert_eq!(inbox.drain_one(&mut module, 1), Err(DrainError::ControllerReset));
            assert!(module.radio_mut().requires_reset());
            assert_eq!(inbox.enqueue(acl), Err(Fault::HardwareError));
            inbox.reset();
            module.restart_after_controller_reset(2, seed);
            assert_eq!(inbox.drain_one(&mut module, 2), Ok(false));
        }
    }

    #[test]
    fn copies_only_complete_packets_and_preserves_order_across_counter_wrap() {
        let mut inbox = Inbox::new();
        let mut bytes = [0; MAX_ACL_PACKET];
        let mut event = [0xff, 1, 0x12];
        *inbox.written.get_mut() = u32::MAX - 1;
        *inbox.read.get_mut() = u32::MAX - 1;
        assert_eq!(inbox.enqueue(Receive::Event(&event)), Ok(()));
        event[2] = 0x34;
        assert_eq!(inbox.enqueue(Receive::Event(&event)), Ok(()));
        assert_eq!(inbox.enqueue(Receive::Acl(&[0x01, 0x20, 0x01, 0, 0x7e])), Ok(()));
        assert_eq!(inbox.take(&mut bytes), Ok(Some(Receive::Event(&[0xff, 1, 0x12]))));
        assert_eq!(inbox.take(&mut bytes), Ok(Some(Receive::Event(&event))));
        assert_eq!(inbox.take(&mut bytes), Ok(Some(Receive::Acl(&[0x01, 0x20, 0x01, 0, 0x7e]))));
        assert_eq!(inbox.take(&mut bytes), Ok(None));
        assert_eq!(inbox.enqueue(Receive::Acl(&[1, 0, 0, 1])), Err(Fault::Malformed));
        assert_eq!(inbox.take(&mut bytes), Err(Fault::Malformed));
        inbox.reset();
        inbox.writing.store(true, Ordering::Relaxed);
        assert_eq!(inbox.enqueue(Receive::Event(&event)), Err(Fault::Concurrent));
        assert_eq!(inbox.take(&mut bytes), Err(Fault::Concurrent));
    }

    /// 2026-11-30. Credit lookahead must respect other HCI events and
    /// release the slot exactly once when the deferred ACL drains.
    #[test]
    fn regress_credit_lookahead_preserves_event_order_across_wrap() {
        let mut inbox = Inbox::new();
        *inbox.written.get_mut() = u32::MAX - 1;
        *inbox.read.get_mut() = u32::MAX - 1;
        let first = Receive::Acl(&[1, 0x20, 1, 0, 1]);
        let disconnected = Receive::Event(&[5, 4, 0, 1, 0, 0x13]);
        let second = Receive::Acl(&[1, 0x20, 1, 0, 2]);
        let credit = Receive::Event(&[NUMBER_OF_COMPLETED_PACKETS, 5, 1, 1, 0, 1, 0]);
        for packet in [first, disconnected, second, credit] {
            inbox.enqueue(packet).unwrap();
        }

        let mut bytes = [0; MAX_ACL_PACKET];
        assert_eq!(inbox.take_ready(&mut bytes, false, None), Ok(None));
        assert_eq!(inbox.take(&mut bytes), Ok(Some(first)));
        assert_eq!(inbox.take_ready(&mut bytes, false, None), Ok(Some(disconnected)));
        assert_eq!(inbox.take_ready(&mut bytes, false, None), Ok(Some(credit)));
        assert_eq!(inbox.take_ready(&mut bytes, false, None), Ok(None));
        assert_eq!(inbox.take(&mut bytes), Ok(Some(second)));
        assert!(!inbox.needs_service());

        for _ in 0..PACKETS {
            inbox.enqueue(first).unwrap();
        }
        for _ in 0..PACKETS {
            assert_eq!(inbox.take(&mut bytes), Ok(Some(first)));
        }
        assert!(inbox.take(&mut bytes).unwrap().is_none());
    }

    /// 2026-11-30. A peer disconnect could wait behind ACL backpressure
    /// and an earlier event, keeping the closed link and its capture live.
    #[test]
    fn regress_disconnection_unblocks_earlier_hci_events() {
        let mut inbox = Inbox::new();
        *inbox.written.get_mut() = u32::MAX;
        *inbox.read.get_mut() = u32::MAX;
        let acl = Receive::Acl(&[1, 0x20, 1, 0, 1]);
        let earlier = Receive::Event(&[0xff, 0]);
        let failed = Receive::Event(&[5, 4, 1, 1, 0, 0]);
        let disconnect = Receive::Event(&[5, 4, 0, 1, 0, 0x13]);
        let link = Handle::new(1);
        for packet in [acl, earlier, failed] {
            inbox.enqueue(packet).unwrap();
        }
        let mut bytes = [0; MAX_ACL_PACKET];
        assert_eq!(inbox.take_ready(&mut bytes, false, link), Ok(None));
        inbox.enqueue(disconnect).unwrap();
        assert_eq!(inbox.take_ready(&mut bytes, false, Handle::new(2)), Ok(None));
        assert_eq!(inbox.take_ready(&mut bytes, false, link), Ok(Some(earlier)));
        assert_eq!(inbox.take_ready(&mut bytes, false, link), Ok(Some(failed)));
        assert_eq!(inbox.take_ready(&mut bytes, false, link), Ok(Some(disconnect)));
        assert_eq!(inbox.take(&mut bytes), Ok(Some(acl)));
        assert!(!inbox.needs_service());
    }

    #[test]
    fn single_callback_worker_needs_an_unoccupied_slot() {
        let mut inbox = Inbox::new();
        let event = Receive::Event(&[0xff, 0]);
        inbox.enqueue(event).unwrap();
        assert!(!inbox.can_step_blocked_worker());
        inbox.set_single_callback_worker(true);
        assert!(inbox.can_step_blocked_worker());
        for _ in 1..PACKETS {
            inbox.enqueue(event).unwrap();
        }
        assert!(!inbox.can_step_blocked_worker());
        assert_eq!(inbox.take(&mut [0; MAX_ACL_PACKET]), Ok(Some(event)));
        assert!(inbox.can_step_blocked_worker());
    }

    #[test]
    fn producer_and_foreground_can_copy_in_parallel() {
        let inbox = Inbox::new();
        thread::scope(|scope| {
            let (send, receive) = mpsc::sync_channel(0);
            let producer = &inbox;
            scope.spawn(move || {
                let mut data = [0x5a; MAX_ACL_PACKET];
                data[2..4].copy_from_slice(&((MAX_ACL_PACKET - ACL_HEADER) as u16).to_le_bytes());
                for sequence in 0..2_000u32 {
                    data[4..8].copy_from_slice(&sequence.to_le_bytes());
                    data[MAX_ACL_PACKET - 4..].copy_from_slice(&(!sequence).to_le_bytes());
                    producer.enqueue(Receive::Acl(&data)).unwrap();
                    send.send(sequence).unwrap();
                }
            });
            let mut data = [0; MAX_ACL_PACKET];
            for expected in 0..2_000u32 {
                assert_eq!(receive.recv().unwrap(), expected);
                let Some(Receive::Acl(packet)) = inbox.take(&mut data).unwrap() else {
                    panic!("missing queued ACL packet");
                };
                assert_eq!(&packet[4..8], &expected.to_le_bytes());
                assert_eq!(&packet[MAX_ACL_PACKET - 4..], &(!expected).to_le_bytes());
                assert!(packet[8..MAX_ACL_PACKET - 4].iter().all(|&byte| byte == 0x5a));
            }
            assert_eq!(inbox.take(&mut data), Ok(None));
        });
    }
}
