//! Host-side BR/EDR authentication and encryption for one outgoing ACL link.

use orpheus_bt::Addr;

use crate::timer::deadline_after;

use super::hci::Handle;

const AUTHENTICATE: u16 = 0x0411;
const LINK_KEY_REPLY: u16 = 0x040b;
const LINK_KEY_NEGATIVE: u16 = 0x040c;
const PIN_NEGATIVE: u16 = 0x040e;
const IO_CAPABILITY_REPLY: u16 = 0x042b;
const IO_CAPABILITY_NEGATIVE: u16 = 0x0434;
const CONFIRM: u16 = 0x042c;
const CONFIRM_NEGATIVE: u16 = 0x042d;
const PASSKEY_NEGATIVE: u16 = 0x042f;
const OOB_NEGATIVE: u16 = 0x0433;
const ENABLE_ENCRYPTION: u16 = 0x0413;
const READ_KEY_SIZE: u16 = 0x1408;
const MIN_KEY_SIZE: u8 = 7;
const TIMEOUT_MS: u32 = 8_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkKey {
    bytes: [u8; 16],
    kind: u8,
}

impl LinkKey {
    /// Accept SSP combination keys. Legacy and debug keys are excluded.
    #[must_use]
    pub fn new(bytes: [u8; 16], kind: u8) -> Option<Self> {
        if Self::supports_kind(kind) { Some(Self { bytes, kind }) } else { None }
    }

    pub(super) const fn supports_kind(kind: u8) -> bool {
        matches!(kind, 4 | 5 | 7 | 8)
    }

    #[must_use]
    pub const fn bytes(&self) -> &[u8; 16] {
        &self.bytes
    }

    #[must_use]
    pub const fn kind(self) -> u8 {
        self.kind
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pairing {
    BondedOnly,
    /// The user selected this address and allowed pairing for audio.
    AllowNewJustWorks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Controller(u8),
    PairingDenied,
    MissingKey,
    UnsupportedKey,
    Encryption,
    KeySize(u8),
    Timeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The caller may open profiles and store a newly negotiated key.
    Ready,
    /// The caller must close the ACL connection.
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MalformedEvent,
    QueueFull,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Start,
    Authenticating,
    Authenticated,
    Encrypting,
    KeySize,
    Ready,
    Failed,
}

#[derive(Clone, Copy)]
enum Action {
    Authenticate,
    LinkKey,
    NoLinkKey,
    IoCapability,
    Deny(u16),
    Confirm,
    Encrypt,
    KeySize,
}

impl Action {
    fn opcode(self) -> u16 {
        match self {
            Self::Authenticate => AUTHENTICATE,
            Self::LinkKey => LINK_KEY_REPLY,
            Self::NoLinkKey => LINK_KEY_NEGATIVE,
            Self::IoCapability => IO_CAPABILITY_REPLY,
            Self::Deny(opcode) => opcode,
            Self::Confirm => CONFIRM,
            Self::Encrypt => ENABLE_ENCRYPTION,
            Self::KeySize => READ_KEY_SIZE,
        }
    }

    fn address_reply(self) -> bool {
        matches!(self, Self::LinkKey | Self::NoLinkKey | Self::IoCapability | Self::Deny(_) | Self::Confirm)
    }
}

/// Authenticate this link with a host-managed bond or explicitly authorized SSP.
/// Enable SSP on the controller before creating the link. The HCI transport
/// grants command credits and delivers status, completion and security events.
pub struct Security {
    addr: Addr,
    handle: Handle,
    pairing: Pairing,
    stored: Option<LinkKey>,
    new: Option<LinkKey>,
    deadline: u64,
    phase: Phase,
    mode: u8,
    queued: Option<Action>,
    outstanding: Option<Action>,
    supplied_key: bool,
    offered_io: bool,
    peer_allows_just_works: bool,
    confirmed: bool,
}

impl Security {
    #[must_use]
    pub const fn new(
        handle: Handle,
        addr: Addr,
        stored: Option<LinkKey>,
        pairing: Pairing,
        now: u64,
    ) -> Self {
        Self {
            addr,
            handle,
            pairing,
            stored,
            new: None,
            deadline: deadline_after(now, TIMEOUT_MS),
            phase: Phase::Start,
            mode: 0,
            queued: Some(Action::Authenticate),
            outstanding: None,
            supplied_key: false,
            offered_io: false,
            peer_allows_just_works: false,
            confirmed: false,
        }
    }

    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    pub fn take_new_key(&mut self) -> Option<LinkKey> {
        if self.is_ready() { self.new.take() } else { None }
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        (!matches!(self.phase, Phase::Ready | Phase::Failed)).then_some(self.deadline)
    }

    pub fn expire(&mut self, now: u64) -> Option<Event> {
        if self.next_deadline().is_some_and(|deadline| now >= deadline) {
            Some(self.fail(Failure::Timeout))
        } else {
            None
        }
    }

    /// Offer one complete HCI command. Retry unchanged if the transport is busy.
    pub fn send(&mut self, send: impl FnOnce(&[u8]) -> bool) -> bool {
        if self.outstanding.is_some() || self.phase == Phase::Failed {
            return false;
        }
        let Some(action) = self.queued else { return false };
        let mut wire = [0; 25];
        let payload = &mut wire[3..];
        let size = if action.address_reply() {
            payload[..6].copy_from_slice(&self.addr.0);
            match action {
                Action::LinkKey => {
                    let Some(key) = self.stored else { return false };
                    payload[6..22].copy_from_slice(key.bytes());
                    22
                }
                Action::IoCapability => {
                    // NoInputNoOutput, no OOB data, General Bonding without MITM.
                    payload[6..9].copy_from_slice(&[3, 0, 4]);
                    9
                }
                Action::Deny(IO_CAPABILITY_NEGATIVE) => {
                    payload[6] = 0x18; // Pairing Not Allowed
                    7
                }
                _ => 6,
            }
        } else {
            payload[..2].copy_from_slice(&self.handle.value().to_le_bytes());
            if matches!(action, Action::Encrypt) {
                payload[2] = 1;
                3
            } else {
                2
            }
        };
        let [lo, hi] = action.opcode().to_le_bytes();
        wire[..3].copy_from_slice(&[lo, hi, size as u8]);
        if !send(&wire[..3 + size]) {
            return false;
        }
        self.queued = None;
        self.outstanding = Some(action);
        match action {
            Action::LinkKey => self.supplied_key = true,
            Action::IoCapability => self.offered_io = true,
            Action::Confirm => self.confirmed = true,
            _ => {}
        }
        true
    }

    pub fn receive(&mut self, packet: &[u8]) -> Result<Option<Event>, Error> {
        let [code, len, fields @ ..] = packet else { return Err(Error::MalformedEvent) };
        if usize::from(*len) != fields.len() {
            return Err(Error::MalformedEvent);
        }
        if self.phase == Phase::Failed {
            return Ok(None);
        }
        let event = match (*code, fields) {
            (0x0f, [status, _, lo, hi]) => self.ack(u16::from_le_bytes([*lo, *hi]), *status, None)?,
            (0x0e, [_, lo, hi, status, rest @ ..]) => {
                self.ack(u16::from_le_bytes([*lo, *hi]), *status, Some(rest))?
            }
            (0x06, [status, lo, hi])
                if self.matches_handle(*lo, *hi) && self.phase == Phase::Authenticating =>
            {
                if *status != 0 {
                    Some(self.fail(Failure::Controller(*status)))
                } else if !self.supplied_key && self.new.is_none() {
                    Some(self.fail(Failure::MissingKey))
                } else {
                    self.queue(Action::Encrypt)?;
                    self.phase = Phase::Authenticated;
                    None
                }
            }
            (0x06, [status, lo, hi]) if self.matches_handle(*lo, *hi) && self.is_ready() && *status != 0 => {
                Some(self.fail(Failure::Controller(*status)))
            }
            (0x08, [status, lo, hi, mode]) if self.matches_handle(*lo, *hi) => {
                self.encryption(*status, *mode, None)?
            }
            (0x59, [status, lo, hi, mode, size]) if self.matches_handle(*lo, *hi) => {
                self.encryption(*status, *mode, Some(*size))?
            }
            (0x30, [status, lo, hi]) if self.matches_handle(*lo, *hi) && self.is_ready() && *status != 0 => {
                Some(self.fail(Failure::Controller(*status)))
            }
            (0x36, [status, addr @ ..])
                if addr == self.addr.0 && self.phase == Phase::Authenticating && *status != 0 =>
            {
                Some(self.fail(Failure::Controller(*status)))
            }
            (0x18, fields)
                if fields.len() == 23
                    && fields[..6] == self.addr.0
                    && self.phase == Phase::Authenticating =>
            {
                if self.confirmed && self.can_pair() {
                    let key = LinkKey::new(
                        fields[6..22].try_into().map_err(|_| Error::MalformedEvent)?,
                        fields[22],
                    );
                    if let Some(key) = key {
                        self.new = Some(key);
                        None
                    } else {
                        Some(self.fail(Failure::UnsupportedKey))
                    }
                } else {
                    Some(self.fail(Failure::PairingDenied))
                }
            }
            (0x32, [a, b, c, d, e, f, io, oob, requirements]) if [*a, *b, *c, *d, *e, *f] == self.addr.0 => {
                self.peer_allows_just_works = *io <= 4 && *oob == 0 && matches!(*requirements, 0 | 2 | 4);
                None
            }
            (0x33, [a, b, c, d, e, f, n0, n1, n2, n3]) if [*a, *b, *c, *d, *e, *f] == self.addr.0 => {
                let numeric = u32::from_le_bytes([*n0, *n1, *n2, *n3]);
                let action = if self.can_pair()
                    && self.offered_io
                    && self.peer_allows_just_works
                    && numeric <= 999_999
                {
                    Action::Confirm
                } else {
                    Action::Deny(CONFIRM_NEGATIVE)
                };
                self.queue(action)?;
                None
            }
            (0x16 | 0x17 | 0x31 | 0x34 | 0x35, addr) if addr == self.addr.0 => {
                let action = match *code {
                    0x17 if self.stored.is_some()
                        && matches!(self.phase, Phase::Authenticating | Phase::Ready) =>
                    {
                        Action::LinkKey
                    }
                    0x17 => Action::NoLinkKey,
                    0x31 if self.can_pair() => Action::IoCapability,
                    0x31 => Action::Deny(IO_CAPABILITY_NEGATIVE),
                    0x34 => Action::Deny(PASSKEY_NEGATIVE),
                    0x35 => Action::Deny(OOB_NEGATIVE),
                    _ => Action::Deny(PIN_NEGATIVE),
                };
                self.queue(action)?;
                None
            }
            _ => None,
        };
        Ok(event)
    }

    fn can_pair(&self) -> bool {
        self.phase == Phase::Authenticating
            && self.stored.is_none()
            && self.pairing == Pairing::AllowNewJustWorks
    }

    fn matches_handle(&self, lo: u8, hi: u8) -> bool {
        u16::from_le_bytes([lo, hi]) & 0x0fff == self.handle.value()
    }

    fn queue(&mut self, action: Action) -> Result<(), Error> {
        if self.queued.is_some() {
            return Err(Error::QueueFull);
        }
        self.queued = Some(action);
        Ok(())
    }

    fn ack(&mut self, opcode: u16, status: u8, returned: Option<&[u8]>) -> Result<Option<Event>, Error> {
        let Some(action) = self.outstanding.filter(|action| action.opcode() == opcode) else {
            return Ok(None);
        };
        if status != 0 {
            return Ok(Some(self.fail(Failure::Controller(status))));
        }
        if action.address_reply() && returned != Some(self.addr.0.as_slice()) {
            return Err(Error::MalformedEvent);
        }
        let event = match action {
            Action::Authenticate if returned.is_none() => {
                self.phase = Phase::Authenticating;
                None
            }
            Action::Encrypt if returned.is_none() => {
                self.phase = Phase::Encrypting;
                None
            }
            Action::Authenticate | Action::Encrypt => return Err(Error::MalformedEvent),
            Action::KeySize => {
                let Some([lo, hi, size]) = returned else { return Err(Error::MalformedEvent) };
                if !self.matches_handle(*lo, *hi) {
                    return Err(Error::MalformedEvent);
                }
                Some(self.encrypted(*size))
            }
            Action::Deny(_) => Some(self.fail(Failure::PairingDenied)),
            _ => None,
        };
        self.outstanding = None;
        Ok(event)
    }

    fn encryption(&mut self, status: u8, mode: u8, size: Option<u8>) -> Result<Option<Event>, Error> {
        if !matches!(self.phase, Phase::Encrypting | Phase::KeySize | Phase::Ready) {
            return Ok(None);
        }
        if status != 0 || !matches!(mode, 1 | 2) {
            return Ok(Some(self.fail(Failure::Encryption)));
        }
        if self.phase == Phase::Ready {
            if mode != self.mode {
                return Ok(Some(self.fail(Failure::Encryption)));
            }
            return Ok(size
                .filter(|size| !valid_size(mode, *size))
                .map(|size| self.fail(Failure::KeySize(size))));
        }
        if self.phase == Phase::KeySize {
            return Ok((mode != self.mode).then(|| self.fail(Failure::Encryption)));
        }
        self.mode = mode;
        if let Some(size) = size {
            return Ok(Some(self.encrypted(size)));
        }
        self.phase = Phase::KeySize;
        self.queue(Action::KeySize)?;
        Ok(None)
    }

    fn encrypted(&mut self, size: u8) -> Event {
        if !valid_size(self.mode, size) {
            return self.fail(Failure::KeySize(size));
        }
        if self.new.is_some() {
            self.stored = self.new;
        }
        self.phase = Phase::Ready;
        Event::Ready
    }

    fn fail(&mut self, reason: Failure) -> Event {
        self.phase = Phase::Failed;
        self.queued = None;
        self.outstanding = None;
        self.new = None;
        Event::Failed(reason)
    }
}

fn valid_size(mode: u8, size: u8) -> bool {
    if mode == 2 { size == 16 } else { (MIN_KEY_SIZE..=16).contains(&size) }
}
