//! SDP discovery and local service records over BR/EDR.

use crate::timer::deadline_after;

use super::hci::Sdu;
use super::l2cap::{self, Channels, MIN_MTU, Service};

mod server;
pub use server::{MAX_RESPONSE, Server};

const AUDIO_SINK: u16 = 0x110b;
const L2CAP_UUID: u16 = 0x0100;
const AVDTP_UUID: u16 = 0x0019;
const SEARCH_ATTRIBUTE_REQUEST: u8 = 0x06;
const SEARCH_ATTRIBUTE_RESPONSE: u8 = 0x07;
const ERROR_RESPONSE: u8 = 0x01;
const CONTINUATION_CAPACITY: usize = 16;
const ATTRIBUTE_CAPACITY: usize = 1024;
const RESPONSE_OVERHEAD: u16 = 5 + 2 + 1 + CONTINUATION_CAPACITY as u16;
const TIMEOUT_MS: u32 = 3_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Malformed,
    Peer(u16),
    ResponseTooLarge,
    NoAudioSink,
    Timeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sink {
    /// AVDTP version from the protocol descriptor, with the major version first.
    pub avdtp_version: u16,
}

impl Sink {
    #[must_use]
    pub const fn avdtp_13(self) -> bool {
        self.avdtp_version >= 0x0103
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Waiting,
    Finished,
}

/// One A2DP sink discovery transaction and its continuation exchanges.
/// The caller polls with a monotonic clock and sends complete SDP SDUs.
pub struct Client {
    attributes: [u8; ATTRIBUTE_CAPACITY],
    continuation: [u8; CONTINUATION_CAPACITY],
    attribute_len: usize,
    continuation_len: usize,
    transaction: u16,
    max_attribute_bytes: u16,
    deadline: u64,
    state: State,
}

impl Client {
    /// The receive MTU is the local SDP channel limit, independent of the
    /// peer's receive MTU. All requests fit the minimum BR/EDR MTU.
    #[must_use]
    pub fn new(receive_mtu: u16, first_transaction: u16, now_ms: u64) -> Option<Self> {
        let mut client = Self::idle();
        client.begin(receive_mtu, first_transaction, now_ms).then_some(client)
    }

    const fn idle() -> Self {
        Self {
            attributes: [0; ATTRIBUTE_CAPACITY],
            continuation: [0; CONTINUATION_CAPACITY],
            attribute_len: 0,
            continuation_len: 0,
            transaction: 0,
            max_attribute_bytes: 0,
            deadline: 0,
            state: State::Finished,
        }
    }

    fn begin(&mut self, receive_mtu: u16, first_transaction: u16, now_ms: u64) -> bool {
        if receive_mtu < MIN_MTU {
            return false;
        }
        self.attribute_len = 0;
        self.continuation_len = 0;
        self.transaction = first_transaction;
        self.max_attribute_bytes = (receive_mtu - RESPONSE_OVERHEAD).min(ATTRIBUTE_CAPACITY as u16);
        self.deadline = deadline_after(now_ms, TIMEOUT_MS);
        self.state = State::Ready;
        true
    }

    /// Offer a request to the transport. If it returns false, retry the same
    /// bytes on a later poll.
    pub fn send_request(&mut self, now_ms: u64, send: impl FnOnce(&[u8]) -> bool) -> bool {
        if self.state != State::Ready || now_ms >= self.deadline {
            return false;
        }
        // Search for Audio Sink and request ServiceClassIDList (0x0001) and
        // ProtocolDescriptorList (0x0004).
        let mut packet = [0; 21 + CONTINUATION_CAPACITY];
        let [tid_hi, tid_lo] = self.transaction.to_be_bytes();
        let [uuid_hi, uuid_lo] = AUDIO_SINK.to_be_bytes();
        let [count_hi, count_lo] = self.max_attribute_bytes.to_be_bytes();
        packet[..21].copy_from_slice(&[
            SEARCH_ATTRIBUTE_REQUEST,
            tid_hi,
            tid_lo,
            0,
            (16 + self.continuation_len) as u8,
            0x35,
            3,
            0x19,
            uuid_hi,
            uuid_lo,
            count_hi,
            count_lo,
            0x35,
            6,
            0x09,
            0,
            1,
            0x09,
            0,
            4,
            self.continuation_len as u8,
        ]);
        let len = 21 + self.continuation_len;
        packet[21..len].copy_from_slice(&self.continuation[..self.continuation_len]);
        if !send(&packet[..len]) {
            return false;
        }
        self.state = State::Waiting;
        true
    }

    /// Consume one SDP response. Unrelated transactions and intermediate
    /// responses return None. A terminal result finishes this client.
    pub fn receive(&mut self, bytes: &[u8], now_ms: u64) -> Result<Option<Sink>, Error> {
        if self.expire(now_ms) {
            return Err(Error::Timeout);
        }
        let [kind, tid_hi, tid_lo, tail @ ..] = bytes else { return Ok(None) };
        if self.state != State::Waiting || self.transaction != u16::from_be_bytes([*tid_hi, *tid_lo]) {
            return Ok(None);
        }
        self.state = State::Finished;
        let [len_hi, len_lo, payload @ ..] = tail else { return Err(Error::Malformed) };
        if payload.len() != usize::from(u16::from_be_bytes([*len_hi, *len_lo])) {
            return Err(Error::Malformed);
        }
        match (*kind, payload) {
            (ERROR_RESPONSE, [hi, lo, ..]) => return Err(Error::Peer(u16::from_be_bytes([*hi, *lo]))),
            (SEARCH_ATTRIBUTE_RESPONSE, [hi, lo, body @ ..]) => {
                let count = usize::from(u16::from_be_bytes([*hi, *lo]));
                if count == 0 || count > usize::from(self.max_attribute_bytes) {
                    return Err(Error::Malformed);
                }
                let (fragment, state) = body.split_at_checked(count).ok_or(Error::Malformed)?;
                let [len, continuation @ ..] = state else { return Err(Error::Malformed) };
                if usize::from(*len) != continuation.len() || continuation.len() > CONTINUATION_CAPACITY {
                    return Err(Error::Malformed);
                }
                let end = self.attribute_len + fragment.len();
                self.attributes
                    .get_mut(self.attribute_len..end)
                    .ok_or(Error::ResponseTooLarge)?
                    .copy_from_slice(fragment);
                self.attribute_len = end;
                if continuation.is_empty() {
                    return select_sink(&self.attributes[..end]).map(Some);
                }
                if end == ATTRIBUTE_CAPACITY {
                    return Err(Error::ResponseTooLarge);
                }
                self.continuation[..continuation.len()].copy_from_slice(continuation);
                self.continuation_len = continuation.len();
                self.transaction = self.transaction.wrapping_add(1);
                self.state = State::Ready;
            }
            _ => return Err(Error::Malformed),
        }
        Ok(None)
    }

    fn next_deadline(&self) -> Option<u64> {
        (self.state != State::Finished).then_some(self.deadline)
    }

    /// Return true once when the overall discovery deadline is reached.
    pub fn expire(&mut self, now_ms: u64) -> bool {
        if self.next_deadline().is_none_or(|deadline| now_ms < deadline) {
            return false;
        }
        self.state = State::Finished;
        true
    }
}

const UINT: u8 = 1;
const UUID: u8 = 3;
const SEQUENCE: u8 = 6;
const ALTERNATIVE: u8 = 7;

#[derive(Clone, Copy)]
struct Element<'a> {
    kind: u8,
    value: &'a [u8],
}

impl<'a> Element<'a> {
    fn read(bytes: &mut &'a [u8]) -> Result<Self, Error> {
        let (&tag, tail) = bytes.split_first().ok_or(Error::Malformed)?;
        let kind = tag >> 3;
        let size_index = tag & 7;
        let valid = match kind {
            0 | 5 => size_index == 0,
            1 | 2 => size_index <= 4,
            3 => matches!(size_index, 1 | 2 | 4),
            4 | 6 | 7 | 8 => size_index >= 5,
            _ => true,
        };
        if !valid {
            return Err(Error::Malformed);
        }
        let (len, body) = match (kind, size_index, tail) {
            (0, 0, _) => (0, tail),
            (_, 0..=4, _) => (1 << size_index, tail),
            (_, 5, [size, body @ ..]) => (usize::from(*size), body),
            (_, 6, [hi, lo, body @ ..]) => (usize::from(u16::from_be_bytes([*hi, *lo])), body),
            (_, 7, [a, b, c, d, body @ ..]) => {
                (usize::try_from(u32::from_be_bytes([*a, *b, *c, *d])).map_err(|_| Error::Malformed)?, body)
            }
            _ => return Err(Error::Malformed),
        };
        let (value, rest) = body.split_at_checked(len).ok_or(Error::Malformed)?;
        *bytes = rest;
        Ok(Self { kind, value })
    }

    fn sequence(self) -> Result<&'a [u8], Error> {
        if self.kind == SEQUENCE { Ok(self.value) } else { Err(Error::Malformed) }
    }

    // Share typed reads across attribute lists and protocol descriptors.
    #[inline(never)]
    fn read_sequence(bytes: &mut &'a [u8]) -> Result<&'a [u8], Error> {
        Self::read(bytes)?.sequence()
    }

    #[inline(never)]
    fn read_uint16(bytes: &mut &'a [u8]) -> Result<u16, Error> {
        let element = Self::read(bytes)?;
        match (element.kind, element.value) {
            (UINT, [hi, lo]) => Ok(u16::from_be_bytes([*hi, *lo])),
            _ => Err(Error::Malformed),
        }
    }

    fn is_uuid(self, short: u16) -> bool {
        if self.kind != UUID {
            return false;
        }
        let [hi, lo] = short.to_be_bytes();
        // The short forms are aliases inside the Bluetooth Base UUID.
        self.value == [hi, lo]
            || self.value == [0, 0, hi, lo]
            || self.value == [0, 0, hi, lo, 0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb]
    }
}

fn select_sink(mut bytes: &[u8]) -> Result<Sink, Error> {
    let mut lists = Element::read_sequence(&mut bytes)?;
    if !bytes.is_empty() {
        return Err(Error::Malformed);
    }

    let mut best_version = None;
    while !lists.is_empty() {
        let mut record = Element::read_sequence(&mut lists)?;
        let mut class_matches = false;
        let mut protocols = None;
        let mut previous_id = None;
        while !record.is_empty() {
            let id = Element::read_uint16(&mut record)?;
            if previous_id.is_some_and(|previous| previous >= id) {
                return Err(Error::Malformed);
            }
            previous_id = Some(id);
            let value = Element::read(&mut record)?;
            match id {
                1 => {
                    let mut classes = value.sequence()?;
                    while !classes.is_empty() {
                        class_matches |= Element::read(&mut classes)?.is_uuid(AUDIO_SINK);
                    }
                }
                4 => protocols = Some(value),
                _ => {}
            }
        }
        if class_matches
            && let Some(protocols) = protocols
            && let Some(version) = supported_version(protocols)?
        {
            best_version = best_version.max(Some(version));
        }
    }

    best_version.map(|avdtp_version| Sink { avdtp_version }).ok_or(Error::NoAudioSink)
}

fn supported_version(protocols: Element<'_>) -> Result<Option<u16>, Error> {
    if protocols.kind != ALTERNATIVE {
        return stack_version(protocols.sequence()?);
    }
    let mut alternatives = protocols.value;
    let mut best = None;
    while !alternatives.is_empty() {
        let stack = Element::read_sequence(&mut alternatives)?;
        best = best.max(stack_version(stack)?);
    }
    Ok(best)
}

fn stack_version(mut stack: &[u8]) -> Result<Option<u16>, Error> {
    let mut avdtp_psm = false;
    let mut version = None;
    while !stack.is_empty() {
        let mut descriptor = Element::read_sequence(&mut stack)?;
        let uuid = Element::read(&mut descriptor)?;
        if uuid.kind != UUID {
            return Err(Error::Malformed);
        }
        if uuid.is_uuid(AVDTP_UUID) && avdtp_psm && !descriptor.is_empty() {
            let peer_version = Element::read_uint16(&mut descriptor)?;
            if peer_version >> 8 == 1 {
                version = version.max(Some(peer_version));
            }
        }
        avdtp_psm = uuid.is_uuid(L2CAP_UUID)
            && !descriptor.is_empty()
            && Element::read_uint16(&mut descriptor)? == Service::AvdtpSignaling.psm();
        while !descriptor.is_empty() {
            Element::read(&mut descriptor)?;
        }
    }
    Ok(version)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryError {
    Protocol(Error),
    Channel(l2cap::Error),
    Closed(l2cap::Closed),
}

enum Phase {
    OpeningSdp,
    Querying,
    ClosingSdp(Sink),
    OpeningAvdtp(Sink),
    Done,
}

/// Start SDP on an authenticated ACL link, close it when discovery finishes,
/// and open AVDTP signaling only after finding a compatible Audio Sink.
pub struct Discovery {
    phase: Phase,
    client: Client,
    signaling_mtu: u16,
}

impl Discovery {
    pub fn start(
        channels: &mut Channels,
        sdp_mtu: u16,
        signaling_mtu: u16,
        now_ms: u64,
    ) -> Result<Self, l2cap::Error> {
        let mut discovery = Self::idle(signaling_mtu);
        discovery.open_sdp(channels, sdp_mtu, now_ms)?;
        Ok(discovery)
    }

    pub(crate) const fn idle(signaling_mtu: u16) -> Self {
        Self { phase: Phase::Done, client: Client::idle(), signaling_mtu }
    }

    pub(crate) fn open_sdp(
        &mut self,
        channels: &mut Channels,
        sdp_mtu: u16,
        now_ms: u64,
    ) -> Result<(), l2cap::Error> {
        channels.open(Service::Sdp, sdp_mtu, now_ms)?;
        self.phase = Phase::OpeningSdp;
        Ok(())
    }

    pub fn send_request(
        &mut self,
        channels: &Channels,
        now_ms: u64,
        send: impl FnOnce(Sdu<'_>) -> bool,
    ) -> bool {
        matches!(self.phase, Phase::Querying)
            && self
                .client
                .send_request(now_ms, |packet| channels.outbound(Service::Sdp, packet).is_ok_and(send))
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        if matches!(self.phase, Phase::Querying) { self.client.next_deadline() } else { None }
    }

    pub fn expire(&mut self, now_ms: u64) -> Option<DiscoveryError> {
        if matches!(self.phase, Phase::Querying) && self.client.expire(now_ms) {
            self.phase = Phase::Done;
            Some(DiscoveryError::Protocol(Error::Timeout))
        } else {
            None
        }
    }

    /// A successful result reports the AVDTP version after signaling opens.
    /// A terminal error leaves the caller responsible for closing the ACL link.
    pub fn on_channel(
        &mut self,
        channels: &mut Channels,
        event: l2cap::Event<'_>,
        now_ms: u64,
    ) -> Result<Option<Sink>, DiscoveryError> {
        let result = self.advance(channels, event, now_ms);
        if result.is_err() {
            self.phase = Phase::Done;
        }
        result
    }

    fn advance(
        &mut self,
        channels: &mut Channels,
        event: l2cap::Event<'_>,
        now_ms: u64,
    ) -> Result<Option<Sink>, DiscoveryError> {
        use l2cap::Event;
        match (&self.phase, event) {
            (Phase::OpeningSdp, Event::Opened { service: Service::Sdp, .. }) => {
                let mtu = channels
                    .receive_mtu(Service::Sdp)
                    .ok_or(l2cap::Error::NotOpen)
                    .map_err(DiscoveryError::Channel)?;
                if !self.client.begin(mtu, 1, now_ms) {
                    return Err(DiscoveryError::Channel(l2cap::Error::InvalidMtu));
                }
                self.phase = Phase::Querying;
            }
            (Phase::Querying, Event::Data { service: Service::Sdp, bytes }) => {
                if let Some(sink) = self.client.receive(bytes, now_ms).map_err(DiscoveryError::Protocol)? {
                    channels.close(Service::Sdp, now_ms).map_err(DiscoveryError::Channel)?;
                    self.phase = Phase::ClosingSdp(sink);
                }
            }
            (
                Phase::ClosingSdp(sink),
                Event::Closed { service: Service::Sdp, reason: l2cap::Closed::Local | l2cap::Closed::Peer },
            ) => {
                channels
                    .open(Service::AvdtpSignaling, self.signaling_mtu, now_ms)
                    .map_err(DiscoveryError::Channel)?;
                self.phase = Phase::OpeningAvdtp(*sink);
            }
            (Phase::OpeningAvdtp(sink), Event::Opened { service: Service::AvdtpSignaling, .. }) => {
                let sink = *sink;
                self.phase = Phase::Done;
                return Ok(Some(sink));
            }
            (
                Phase::OpeningSdp | Phase::Querying | Phase::ClosingSdp(_),
                Event::Closed { service: Service::Sdp, reason },
            )
            | (Phase::OpeningAvdtp(_), Event::Closed { service: Service::AvdtpSignaling, reason }) => {
                return Err(DiscoveryError::Closed(reason));
            }
            _ => {}
        }
        Ok(None)
    }
}
