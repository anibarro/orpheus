//! Byte-stream framing for a Classic HCI host over an H4 link.

use super::hci::{ACL_HEADER, MAX_ACL_PACKET, acl_bytes, command_bytes};
use super::native::{Receive, Transmit};
use crate::ByteSender;
pub use crate::{SendError, WriteError};

const COMMAND: u8 = 0x01;
const ACL: u8 = 0x02;
const EVENT: u8 = 0x04;
const EVENT_HEADER: usize = 2;

/// Buffer size including the H4 packet indicator.
pub const MAX_FRAME: usize = 1 + MAX_ACL_PACKET;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramingError {
    UnexpectedIndicator(u8),
    AclTooLong(u16),
}

#[derive(Clone, Copy)]
enum Kind {
    Event,
    Acl,
}

#[derive(Clone, Copy)]
enum RxState {
    Indicator,
    Header(Kind),
    Payload(Kind, usize),
    Complete(Kind),
    Fault(FramingError),
}

/// Stages one controller event or ACL packet across partial reads.
pub struct Receiver {
    bytes: [u8; MAX_ACL_PACKET],
    len: usize,
    state: RxState,
}

impl Receiver {
    #[must_use]
    pub const fn new() -> Self {
        Self { bytes: [0; MAX_ACL_PACKET], len: 0, state: RxState::Indicator }
    }

    /// Accept bytes through at most one complete packet. Retain any suffix
    /// after the returned count until after calling [`Self::consume`]. A
    /// complete packet waiting to be consumed returns `Ok(0)`.
    /// A framing error stops the receiver until the transport is reset.
    pub fn feed(&mut self, mut input: &[u8]) -> Result<usize, FramingError> {
        let offered = input.len();
        loop {
            match self.state {
                RxState::Indicator => {
                    let Some((&indicator, tail)) = input.split_first() else { break };
                    input = tail;
                    self.state = match indicator {
                        EVENT => RxState::Header(Kind::Event),
                        ACL => RxState::Header(Kind::Acl),
                        other => RxState::Fault(FramingError::UnexpectedIndicator(other)),
                    };
                }
                RxState::Header(kind) => {
                    let header = match kind {
                        Kind::Event => EVENT_HEADER,
                        Kind::Acl => ACL_HEADER,
                    };
                    if !self.fill_to(header, &mut input) {
                        break;
                    }
                    let size = match kind {
                        Kind::Event => u16::from(self.bytes[1]),
                        Kind::Acl => u16::from_le_bytes([self.bytes[2], self.bytes[3]]),
                    };
                    let end = header + usize::from(size);
                    self.state = if end <= self.bytes.len() {
                        RxState::Payload(kind, end)
                    } else {
                        RxState::Fault(FramingError::AclTooLong(size))
                    };
                }
                RxState::Payload(kind, end) => {
                    if self.fill_to(end, &mut input) {
                        self.state = RxState::Complete(kind);
                    }
                    break;
                }
                RxState::Complete(_) => break,
                RxState::Fault(error) => return Err(error),
            }
        }
        Ok(offered - input.len())
    }

    fn fill_to(&mut self, end: usize, input: &mut &[u8]) -> bool {
        let count = (end - self.len).min(input.len());
        let (head, tail) = input.split_at(count);
        self.bytes[self.len..self.len + count].copy_from_slice(head);
        self.len += count;
        *input = tail;
        self.len == end
    }

    #[must_use]
    pub fn packet(&self) -> Option<Receive<'_>> {
        let bytes = &self.bytes[..self.len];
        match self.state {
            RxState::Complete(Kind::Event) => Some(Receive::Event(bytes)),
            RxState::Complete(Kind::Acl) => Some(Receive::Acl(bytes)),
            _ => None,
        }
    }

    /// Release the complete packet. A partial packet remains staged.
    pub fn consume(&mut self) {
        if matches!(self.state, RxState::Complete(_)) {
            self.reset();
        }
    }

    /// Clear staging and faults after establishing a fresh H4 boundary.
    pub fn reset(&mut self) {
        self.len = 0;
        self.state = RxState::Indicator;
    }
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new()
    }
}

/// Owns one accepted command or ACL packet until the byte sink sends it.
pub struct Sender {
    frame: ByteSender<MAX_FRAME>,
}

impl Sender {
    #[must_use]
    pub const fn new() -> Self {
        Self { frame: ByteSender::new() }
    }

    /// Copy a complete HCI packet. Busy and malformed inputs leave the
    /// staged frame untouched. After success, finish sending the frame,
    /// including across pauses or link closure.
    pub fn enqueue(&mut self, packet: Transmit<'_>) -> Result<(), SendError> {
        if !self.pending().is_empty() {
            return Err(SendError::Busy);
        }
        let (indicator, bytes, declared) = match packet {
            Transmit::Command(bytes) => (COMMAND, bytes, command_bytes(bytes)),
            Transmit::Acl(bytes) => (ACL, bytes, acl_bytes(bytes)),
        };
        if declared != Some(bytes.len()) || bytes.len() > MAX_ACL_PACKET {
            return Err(SendError::InvalidPacket);
        }
        self.frame.enqueue_prefixed(&[indicator], bytes)
    }

    #[must_use]
    pub fn pending(&self) -> &[u8] {
        self.frame.pending()
    }

    /// Give a nonblocking byte sink one write attempt. Zero bytes means
    /// backpressure or an empty sender. The sink must report the exact
    /// accepted count and consume zero bytes when it returns an error.
    pub fn write_pending<E>(
        &mut self,
        write: impl FnOnce(&[u8]) -> Result<usize, E>,
    ) -> Result<usize, WriteError<E>> {
        self.frame.write_pending(write)
    }

    /// Advance by the accepted byte count. Return false and keep the
    /// frame intact if the count exceeds the pending length.
    #[must_use]
    pub fn advance(&mut self, count: usize) -> bool {
        self.frame.advance(count)
    }

    /// Discard staged bytes when the controller and transport are reset.
    pub fn reset(&mut self) {
        self.frame.reset();
    }
}

impl Default for Sender {
    fn default() -> Self {
        Self::new()
    }
}
