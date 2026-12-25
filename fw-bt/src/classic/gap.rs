//! BR/EDR discovery and outgoing ACL lifecycle over complete HCI packets.

use orpheus_bt::Addr;

use crate::timer::deadline_after;

use super::hci::{Buffers, Handle};

mod startup;
use startup::{Reply, Startup};

const INQUIRY: u16 = 0x0401;
const INQUIRY_CANCEL: u16 = 0x0402;
const CREATE_CONNECTION: u16 = 0x0405;
const DISCONNECT: u16 = 0x0406;
const CREATE_CONNECTION_CANCEL: u16 = 0x0408;
const REMOTE_NAME: u16 = 0x0419;
const REMOTE_NAME_CANCEL: u16 = 0x041a;

const COMMAND_MS: u32 = 1_000;
const INQUIRY_MS: u32 = 12_000;
const PAGING_MS: u32 = 10_000;
const NAME_MS: u32 = 4_000;
const STOP_MS: u32 = 2_000;
const PAGE_HINT_MS: u32 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    NoOperation,
    MalformedEvent,
    ControllerFault,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandStall {
    NoCredit,
    TransportBusy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InquiryName<'a> {
    Unknown,
    Shortened(&'a [u8]),
    Complete(&'a [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a, T> {
    InquiryResult {
        token: T,
        addr: Addr,
        cod: [u8; 3],
        name: InquiryName<'a>,
    },
    InquiryComplete(T),
    RemoteName {
        token: T,
        addr: Addr,
        name: &'a [u8],
    },
    Connected {
        token: T,
        addr: Addr,
        handle: Handle,
    },
    LinkClosed(T),
    /// The controller acknowledged its final reset and can be powered down.
    ControllerStopped,
    /// Reset or reinitialize the controller before using this instance again.
    ControllerFault,
    /// A startup or shutdown command could not be sent before its deadline.
    CommandStalled(CommandStall),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Starting,
    Active,
    StopQueued,
    Stopping,
}

struct Operation<T> {
    token: T,
    phase: Phase,
    deadline: u64,
}

impl<T: Copy> Operation<T> {
    fn new(token: T, now: u64, timeout: u32) -> Self {
        Self { token, phase: Phase::Queued, deadline: deadline_after(now, timeout) }
    }

    fn stop(&mut self, now: u64) {
        if !matches!(self.phase, Phase::StopQueued | Phase::Stopping) {
            self.phase = Phase::StopQueued;
            self.deadline = deadline_after(now, STOP_MS);
        }
    }

    fn started(&mut self) {
        if self.phase == Phase::Starting {
            self.phase = Phase::Active;
        }
    }
}

struct Target<T> {
    op: Operation<T>,
    addr: Addr,
}

struct Connection<T> {
    target: Target<T>,
    handle: Option<Handle>,
}

#[derive(Clone, Copy)]
struct PageHint {
    addr: Addr,
    repetition: u8,
    clock: u16,
    expires: u64,
}

/// One outgoing link, one inquiry and one remote-name request. The caller
/// owns authentication and the physical transport.
pub struct Gap<T> {
    startup: Startup,
    credits: u8,
    initial_credit_open: bool,
    inflight: Option<(u16, u64)>,
    startup_wait: Option<(u64, CommandStall)>,
    fault: bool,
    inquiry: Option<Operation<T>>,
    name: Option<Target<T>>,
    connection: Option<Connection<T>>,
    hints: [Option<PageHint>; 8],
    next_hint: usize,
}

impl<T: Copy + Eq> Gap<T> {
    /// Attach to an already configured controller with its ACL packet-type
    /// mask and current command credits.
    #[must_use]
    pub const fn new(packet_types: u16, credits: u8) -> Self {
        Self::with_startup(Startup::warm(packet_types), credits)
    }

    /// Initialize a dedicated controller on an active HCI transport.
    #[must_use]
    pub const fn cold() -> Self {
        Self { initial_credit_open: true, ..Self::with_startup(Startup::cold(), 1) }
    }

    const fn with_startup(startup: Startup, credits: u8) -> Self {
        Self {
            startup,
            credits,
            initial_credit_open: false,
            inflight: None,
            startup_wait: None,
            fault: false,
            inquiry: None,
            name: None,
            connection: None,
            hints: [None; 8],
            next_hint: 0,
        }
    }

    #[must_use]
    pub const fn buffers(&self) -> Option<Buffers> {
        if self.fault { None } else { self.startup.buffers }
    }

    #[must_use]
    pub const fn local_addr(&self) -> Option<Addr> {
        if !self.fault && self.startup.is_online() { self.startup.addr } else { None }
    }

    #[must_use]
    pub fn link_token(&self) -> Option<T> {
        self.link_target().map(|(token, _)| token)
    }

    pub(super) fn link_target(&self) -> Option<(T, Addr)> {
        self.connection.as_ref().map(|link| (link.target.op.token, link.target.addr))
    }

    pub(super) fn link_handle(&self) -> Option<Handle> {
        self.connection.as_ref()?.handle
    }

    /// Reuse this state after the transport has reset the controller.
    pub fn reset(&mut self, credits: u8) {
        *self = Self::with_startup(self.startup.restart(), credits);
    }

    pub(crate) fn adopt_startup_command_credits(&mut self, credits: u8) -> bool {
        if !self.initial_credit_open || self.fault {
            return false;
        }
        self.initial_credit_open = false;
        self.credits = credits;
        true
    }

    /// Reset the controller after the last link has closed. The transport
    /// stays live until ControllerStopped is received.
    pub fn shutdown(&mut self) -> Result<(), Error> {
        if self.fault {
            return Err(Error::ControllerFault);
        }
        if self.connection.is_some() {
            return Err(Error::Busy);
        }
        self.inquiry = None;
        self.name = None;
        self.startup.shutdown();
        Ok(())
    }

    pub fn inquiry(&mut self, token: T, now: u64) -> Result<(), Error> {
        self.check()?;
        if self.inquiry.is_some() || self.connection.is_some() {
            return Err(Error::Busy);
        }
        self.inquiry = Some(Operation::new(token, now, INQUIRY_MS));
        Ok(())
    }

    pub fn remote_name(&mut self, token: T, addr: Addr, now: u64) -> Result<(), Error> {
        self.check()?;
        if self.name.is_some() {
            return Err(Error::Busy);
        }
        self.name = Some(Target { op: Operation::new(token, now, NAME_MS), addr });
        Ok(())
    }

    pub fn connect(&mut self, token: T, addr: Addr, now: u64) -> Result<(), Error> {
        self.check()?;
        if self.connection.is_some() || self.inquiry.is_some() {
            return Err(Error::Busy);
        }
        if let Some(target) = &mut self.name
            && matches!(target.op.phase, Phase::Starting | Phase::Active)
        {
            // Paging can start once the controller releases the name procedure.
            target.op.stop(now);
        }
        self.connection = Some(Connection {
            target: Target { op: Operation::new(token, now, PAGING_MS), addr },
            handle: None,
        });
        Ok(())
    }

    pub fn cancel_inquiry(
        &mut self,
        token: T,
        now: u64,
        mut emit: impl FnMut(Event<'_, T>),
    ) -> Result<(), Error> {
        self.check()?;
        let inquiry = self.inquiry.as_mut().filter(|op| op.token == token).ok_or(Error::NoOperation)?;
        if inquiry.phase == Phase::Queued {
            self.inquiry = None;
            emit(Event::InquiryComplete(token));
        } else {
            inquiry.stop(now);
        }
        Ok(())
    }

    pub fn disconnect(
        &mut self,
        token: T,
        now: u64,
        mut emit: impl FnMut(Event<'_, T>),
    ) -> Result<(), Error> {
        self.check()?;
        let connection = self
            .connection
            .as_mut()
            .filter(|link| link.target.op.token == token)
            .ok_or(Error::NoOperation)?;
        if connection.target.op.phase == Phase::Queued {
            self.connection = None;
            emit(Event::LinkClosed(token));
        } else {
            connection.target.op.stop(now);
        }
        Ok(())
    }

    fn check(&self) -> Result<(), Error> {
        if self.fault {
            Err(Error::ControllerFault)
        } else if self.startup.is_stopping() {
            Err(Error::NoOperation)
        } else {
            Ok(())
        }
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        if self.fault {
            return None;
        }
        let link = self.connection.as_ref().filter(|link| Self::connection_timed(link));
        crate::timer::earliest_deadline(&[
            self.inflight.map(|(_, deadline)| deadline),
            self.startup_wait.map(|(deadline, _)| deadline),
            self.inquiry.as_ref().map(|op| op.deadline),
            self.name.as_ref().map(|target| target.op.deadline),
            link.map(|link| link.target.op.deadline),
        ])
    }

    fn connection_timed(link: &Connection<T>) -> bool {
        link.handle.is_none() || link.target.op.phase != Phase::Active
    }

    /// Poll timeouts before the next send. A stalled startup or shutdown
    /// command, lost acknowledgment or unconfirmed stop requires reset.
    pub fn expire(&mut self, now: u64, mut emit: impl FnMut(Event<'_, T>)) {
        if self.fault {
            return;
        }
        if self.inflight.is_some_and(|(_, deadline)| now >= deadline) {
            self.fail(&mut emit);
            return;
        }
        if let Some((deadline, stall)) = self.startup_wait
            && now >= deadline
        {
            self.fault = true;
            emit(Event::CommandStalled(stall));
            return;
        }
        if let Some(op) = &mut self.inquiry
            && now >= op.deadline
        {
            match op.phase {
                Phase::Queued => {
                    let token = op.token;
                    self.inquiry = None;
                    emit(Event::InquiryComplete(token));
                }
                Phase::Starting | Phase::Active => op.stop(now),
                Phase::StopQueued | Phase::Stopping => return self.fail(&mut emit),
            }
        }
        if let Some(target) = &mut self.name
            && now >= target.op.deadline
        {
            match target.op.phase {
                Phase::Queued => {
                    self.finish_name(&[], &mut emit);
                }
                Phase::Starting | Phase::Active => target.op.stop(now),
                Phase::StopQueued | Phase::Stopping => return self.fail(&mut emit),
            }
        }
        if let Some(link) = &mut self.connection
            && Self::connection_timed(link)
            && now >= link.target.op.deadline
        {
            let op = &mut link.target.op;
            match op.phase {
                Phase::Queued => {
                    let token = op.token;
                    self.connection = None;
                    emit(Event::LinkClosed(token));
                }
                Phase::Starting | Phase::Active => op.stop(now),
                Phase::StopQueued | Phase::Stopping => self.fail(&mut emit),
            }
        }
    }

    /// Offer one HCI command without an H4 packet indicator.
    pub fn send(&mut self, now: u64, send: impl FnOnce(&[u8]) -> bool) -> bool {
        self.initial_credit_open = false;
        if self.fault || self.inflight.is_some() {
            return false;
        }
        let mut wire = [0; 16];
        let Some((opcode, size)) = self.command(now, &mut wire[3..]) else { return false };
        let [lo, hi] = opcode.to_le_bytes();
        wire[..3].copy_from_slice(&[lo, hi, size as u8]);
        if !self.offer(now, &wire[..3 + size], send) {
            if !self.startup.is_online() {
                let stall =
                    if self.credits == 0 { CommandStall::NoCredit } else { CommandStall::TransportBusy };
                // Credit and transport backpressure share one dispatch budget.
                let deadline = self.startup_wait.map_or(deadline_after(now, COMMAND_MS), |wait| wait.0);
                self.startup_wait = Some((deadline, stall));
            }
            return false;
        }
        self.startup_wait = None;
        let operation = match opcode {
            INQUIRY | INQUIRY_CANCEL => self.inquiry.as_mut(),
            REMOTE_NAME | REMOTE_NAME_CANCEL => self.name.as_mut().map(|target| &mut target.op),
            CREATE_CONNECTION | CREATE_CONNECTION_CANCEL | DISCONNECT => {
                self.connection.as_mut().map(|link| &mut link.target.op)
            }
            _ => None,
        };
        if let Some(operation) = operation {
            if operation.phase == Phase::Queued {
                operation.phase = Phase::Starting;
            } else {
                // Keep the wait for dispatch and the wait for the controller's
                // terminal event bounded independently.
                operation.phase = Phase::Stopping;
                operation.deadline = deadline_after(now, STOP_MS);
            }
        }
        true
    }

    /// Share the command window with a controller procedure such as pairing.
    /// Feed every acknowledgment to this instance and to the procedure owner.
    pub fn send_command(&mut self, now: u64, packet: &[u8], send: impl FnOnce(&[u8]) -> bool) -> bool {
        self.startup.is_online() && self.offer(now, packet, send)
    }

    fn offer(&mut self, now: u64, packet: &[u8], send: impl FnOnce(&[u8]) -> bool) -> bool {
        let [lo, hi, len, parameters @ ..] = packet else { return false };
        let opcode = u16::from_le_bytes([*lo, *hi]);
        if self.fault
            || self.credits == 0
            || self.inflight.is_some()
            || usize::from(*len) != parameters.len()
            || opcode == 0
            || !send(packet)
        {
            return false;
        }
        self.credits -= 1;
        self.inflight = Some((opcode, deadline_after(now, COMMAND_MS)));
        true
    }

    fn command(&self, now: u64, payload: &mut [u8]) -> Option<(u16, usize)> {
        if !self.startup.is_online() {
            return self.startup.command(payload);
        }
        if let Some(link) = &self.connection
            && link.target.op.phase == Phase::StopQueued
        {
            if let Some(handle) = link.handle {
                let [lo, hi] = handle.value().to_le_bytes();
                payload[..3].copy_from_slice(&[lo, hi, 0x13]);
                return Some((DISCONNECT, 3));
            }
            payload[..6].copy_from_slice(&link.target.addr.0);
            return Some((CREATE_CONNECTION_CANCEL, 6));
        }
        if self.inquiry.as_ref().is_some_and(|scan| scan.phase == Phase::StopQueued) {
            return Some((INQUIRY_CANCEL, 0));
        }
        if let Some(target) = &self.name
            && target.op.phase == Phase::StopQueued
        {
            payload[..6].copy_from_slice(&target.addr.0);
            return Some((REMOTE_NAME_CANCEL, 6));
        }
        if self.inquiry.as_ref().is_some_and(|scan| scan.phase == Phase::Queued)
            && self.name.as_ref().is_none_or(|name| name.op.phase == Phase::Queued)
        {
            // GIAC, 8 * 1.28 s, unlimited responses.
            payload[..5].copy_from_slice(&[0x33, 0x8b, 0x9e, 8, 0]);
            return Some((INQUIRY, 5));
        }
        if self.inquiry.is_some() {
            return None;
        }
        if let Some(link) = &self.connection
            && link.target.op.phase == Phase::Queued
            && self.name.as_ref().is_none_or(|target| target.op.phase == Phase::Queued)
        {
            let (repetition, clock) = self.page_hint(link.target.addr, now);
            let [clock_lo, clock_hi] = clock.to_le_bytes();
            let [types_lo, types_hi] = self.startup.packet_types.to_le_bytes();
            payload[..6].copy_from_slice(&link.target.addr.0);
            payload[6..13].copy_from_slice(&[types_lo, types_hi, repetition, 0, clock_lo, clock_hi, 1]);
            return Some((CREATE_CONNECTION, 13));
        }
        if let Some(target) = &self.name
            && target.op.phase == Phase::Queued
            && self
                .connection
                .as_ref()
                .is_none_or(|link| link.handle.is_some() && link.target.op.phase == Phase::Active)
        {
            let (repetition, clock) = self.page_hint(target.addr, now);
            let [lo, hi] = clock.to_le_bytes();
            payload[..6].copy_from_slice(&target.addr.0);
            payload[6..10].copy_from_slice(&[repetition, 0, lo, hi]);
            return Some((REMOTE_NAME, 10));
        }
        None
    }

    fn page_hint(&self, addr: Addr, now: u64) -> (u8, u16) {
        self.hints
            .iter()
            .flatten()
            .find(|hint| hint.addr == addr && now < hint.expires)
            .map_or((2, 0), |hint| (hint.repetition, hint.clock))
    }

    fn fail(&mut self, emit: &mut impl FnMut(Event<'_, T>)) {
        self.fault = true;
        emit(Event::ControllerFault);
    }

    /// Ingest one standard HCI event without an H4 packet indicator.
    pub fn receive(
        &mut self,
        packet: &[u8],
        now: u64,
        mut emit: impl FnMut(Event<'_, T>),
    ) -> Result<(), Error> {
        let [code, len, fields @ ..] = packet else { return Err(Error::MalformedEvent) };
        if usize::from(*len) != fields.len() {
            return Err(Error::MalformedEvent);
        }
        if self.fault {
            return Ok(());
        }
        match (*code, fields) {
            (0x0e, [credits, lo, hi, returns @ ..]) => {
                self.ack(
                    *credits,
                    u16::from_le_bytes([*lo, *hi]),
                    returns.first().copied(),
                    packet,
                    &mut emit,
                )?;
            }
            (0x0f, [status, credits, lo, hi]) => {
                self.ack(*credits, u16::from_le_bytes([*lo, *hi]), Some(*status), packet, &mut emit)?;
            }
            (0x01, [_status]) => {
                if self.inquiry.as_ref().is_some_and(|scan| is_waiting(scan.phase)) {
                    self.finish_inquiry(&mut emit);
                }
            }
            (super::hci::HARDWARE_ERROR, [_hardware_code]) => self.fail(&mut emit),
            (0x02 | 0x22, [count, results @ ..]) => {
                let (results, trailing) = results.as_chunks::<14>();
                if results.len() != usize::from(*count) || !trailing.is_empty() {
                    return Err(Error::MalformedEvent);
                }
                for result in results {
                    self.inquiry_result(*code, result, InquiryName::Unknown, now, &mut emit);
                }
            }
            (0x2f, [1, rest @ ..]) if rest.len() == 254 => {
                let (result, eir) = rest.split_first_chunk::<14>().ok_or(Error::MalformedEvent)?;
                self.inquiry_result(*code, result, local_name(eir), now, &mut emit);
            }
            (0x03, [status, lo, hi, a, b, c, d, e, f, link_type, _encryption]) => {
                let addr = Addr([*a, *b, *c, *d, *e, *f]);
                let Some(link) = &mut self.connection else { return Ok(()) };
                if link.target.addr != addr || !is_waiting(link.target.op.phase) || link.handle.is_some() {
                    return Ok(());
                }
                if *status != 0 {
                    self.finish_link(&mut emit);
                } else if *link_type == 1 {
                    let handle =
                        Handle::new(u16::from_le_bytes([*lo, *hi]) & 0x0fff).ok_or(Error::MalformedEvent)?;
                    link.handle = Some(handle);
                    if link.target.op.phase == Phase::Active {
                        emit(Event::Connected { token: link.target.op.token, addr, handle });
                    } else {
                        // The page succeeded while cancellation was in flight.
                        // Tear down the late ACL connection without publishing it.
                        link.target.op.phase = Phase::Active;
                        link.target.op.stop(now);
                    }
                }
            }
            (super::hci::DISCONNECTION_COMPLETE, [status, lo, hi, _reason]) => {
                let handle = Handle::new(u16::from_le_bytes([*lo, *hi]) & 0x0fff);
                if let Some(link) = &self.connection
                    && handle.is_some()
                    && link.handle == handle
                {
                    if *status == 0 {
                        self.finish_link(&mut emit);
                    } else if link.target.op.phase == Phase::Stopping {
                        self.fail(&mut emit);
                    }
                }
            }
            (0x07, [status, a, b, c, d, e, f, name @ ..]) if name.len() == 248 => {
                let addr = Addr([*a, *b, *c, *d, *e, *f]);
                if let Some(target) = &self.name
                    && target.addr == addr
                    && is_waiting(target.op.phase)
                {
                    let name = if *status == 0 && target.op.phase == Phase::Active {
                        name.split(|byte| *byte == 0).next().unwrap_or_default()
                    } else {
                        &[]
                    };
                    self.finish_name(name, &mut emit);
                }
            }
            (0x01 | 0x02 | 0x03 | 0x05 | 0x07 | 0x0e | 0x0f | 0x10 | 0x22 | 0x2f, _) => {
                return Err(Error::MalformedEvent);
            }
            _ => {}
        }
        Ok(())
    }

    fn ack(
        &mut self,
        credits: u8,
        opcode: u16,
        status: Option<u8>,
        packet: &[u8],
        emit: &mut impl FnMut(Event<'_, T>),
    ) -> Result<(), Error> {
        self.initial_credit_open = false;
        self.credits = credits;
        if !self.inflight.is_some_and(|(pending, _)| pending == opcode) {
            return Ok(());
        }
        let status = status.ok_or(Error::MalformedEvent)?;
        self.inflight = None;
        match self.startup.reply(opcode, status, packet) {
            Reply::Other => {}
            Reply::Stopped => {
                emit(Event::ControllerStopped);
                return Ok(());
            }
            Reply::Advanced => return Ok(()),
            Reply::Failed => {
                self.fail(emit);
                return Ok(());
            }
        }
        match opcode {
            INQUIRY => {
                if status == 0 {
                    if let Some(op) = &mut self.inquiry {
                        op.started();
                    }
                } else {
                    self.finish_inquiry(emit);
                }
            }
            INQUIRY_CANCEL => {
                if status == 0 && self.inquiry.as_ref().is_some_and(|op| op.phase == Phase::Stopping) {
                    // A successful Inquiry Cancel has no Inquiry Complete event.
                    self.finish_inquiry(emit);
                }
            }
            REMOTE_NAME => {
                if status == 0 {
                    if let Some(target) = &mut self.name {
                        target.op.started();
                    }
                } else {
                    self.finish_name(&[], emit);
                }
            }
            CREATE_CONNECTION => {
                if status == 0 {
                    if let Some(link) = &mut self.connection {
                        link.target.op.started();
                    }
                } else {
                    self.finish_link(emit);
                }
            }
            DISCONNECT
                if status != 0
                    && self
                        .connection
                        .as_ref()
                        .is_some_and(|link| link.target.op.phase == Phase::Stopping) =>
            {
                if status == 0x02 {
                    self.finish_link(emit);
                } else {
                    self.fail(emit);
                }
            }
            _ => {} // Name and connection cancellation still require their terminal events.
        }
        Ok(())
    }

    fn inquiry_result(
        &mut self,
        code: u8,
        result: &[u8; 14],
        name: InquiryName<'_>,
        now: u64,
        emit: &mut impl FnMut(Event<'_, T>),
    ) {
        let Some(scan) = &self.inquiry else { return };
        if scan.phase != Phase::Active {
            return;
        }
        let token = scan.token;
        let [a, b, c, d, e, f, repetition, _, rest @ ..] = *result;
        let addr = Addr([a, b, c, d, e, f]);
        let start = usize::from(code == 0x02);
        let [c0, c1, c2, clock_lo, clock_hi] = *rest[start..].first_chunk::<5>().unwrap();
        if repetition <= 2 {
            let index =
                self.hints.iter().position(|hint| hint.is_some_and(|hint| hint.addr == addr)).unwrap_or_else(
                    || {
                        let index = self.next_hint;
                        self.next_hint = (index + 1) % self.hints.len();
                        index
                    },
                );
            self.hints[index] = Some(PageHint {
                addr,
                repetition,
                clock: u16::from_le_bytes([clock_lo, clock_hi]) | 0x8000,
                expires: deadline_after(now, PAGE_HINT_MS),
            });
        }
        emit(Event::InquiryResult { token, addr, cod: [c0, c1, c2], name });
    }

    fn finish_inquiry(&mut self, emit: &mut impl FnMut(Event<'_, T>)) {
        if let Some(scan) = self.inquiry.take() {
            emit(Event::InquiryComplete(scan.token));
        }
    }

    fn finish_name(&mut self, name: &[u8], emit: &mut impl FnMut(Event<'_, T>)) {
        if let Some(target) = self.name.take() {
            emit(Event::RemoteName { token: target.op.token, addr: target.addr, name });
        }
    }

    fn finish_link(&mut self, emit: &mut impl FnMut(Event<'_, T>)) {
        if let Some(link) = self.connection.take() {
            emit(Event::LinkClosed(link.target.op.token));
        }
    }
}

fn is_waiting(phase: Phase) -> bool {
    matches!(phase, Phase::Active | Phase::StopQueued | Phase::Stopping)
}

fn local_name(mut eir: &[u8]) -> InquiryName<'_> {
    let mut name = InquiryName::Unknown;
    while let Some((&len, rest)) = eir.split_first() {
        let Some((element, tail)) = rest.split_at_checked(usize::from(len)) else { break };
        match element {
            [] => break,
            [0x09, complete @ ..] => return InquiryName::Complete(complete),
            [0x08, prefix @ ..] => name = InquiryName::Shortened(prefix),
            _ => {}
        }
        eir = tail;
    }
    name
}
