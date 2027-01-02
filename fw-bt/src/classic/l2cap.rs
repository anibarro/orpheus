//! Connection-oriented Basic L2CAP over a single established BR/EDR link.

use crate::timer::deadline_after;

use super::hci::{MAX_L2CAP_PAYLOAD, Sdu};

pub const SIGNAL_CID: u16 = 0x0001;
pub const MIN_MTU: u16 = 48;
pub const DEFAULT_MTU: u16 = 672;
const FIRST_DYNAMIC_CID: u16 = 0x0040;
const RTX_MS: u32 = 2_000;
const ERTX_MS: u32 = 60_000;
const CONFIG_MS: u32 = 5_000;
const CONFIG_TOTAL_MS: u32 = 120_000;

const REJECT: u8 = 0x01;
const CONNECT: u8 = 0x02;
const CONNECT_RESPONSE: u8 = 0x03;
const CONFIGURE: u8 = 0x04;
const CONFIGURE_RESPONSE: u8 = 0x05;
const DISCONNECT: u8 = 0x06;
const DISCONNECT_RESPONSE: u8 = 0x07;
const ECHO: u8 = 0x08;
const ECHO_RESPONSE: u8 = 0x09;
const INFORMATION: u8 = 0x0a;
const INFORMATION_RESPONSE: u8 = 0x0b;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Sdp,
    AvdtpSignaling,
    AvdtpMedia,
    Avctp,
    SdpServer,
}

impl Service {
    const ALL: [Self; 5] = [Self::Sdp, Self::AvdtpSignaling, Self::AvdtpMedia, Self::Avctp, Self::SdpServer];

    pub const fn psm(self) -> u16 {
        match self {
            Self::Sdp | Self::SdpServer => 0x0001,
            Self::AvdtpSignaling | Self::AvdtpMedia => 0x0019,
            Self::Avctp => 0x0017,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    NotOpen,
    InvalidMtu,
    TooLong,
    Malformed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    Local,
    Peer,
    TimedOut,
    Refused(u16),
    Configuration,
    CommandRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    Opened { service: Service, peer_mtu: u16 },
    PeerMtuChanged { service: Service, peer_mtu: u16 },
    Closed { service: Service, reason: Closed },
    Data { service: Service, bytes: &'a [u8] },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Configure {
    Send,
    More { failed: bool },
    Waiting { id: u8, failed: bool },
    Done,
}

#[derive(Clone, Copy)]
enum Phase {
    Connecting(Option<u8>),
    Retry,
    Configuring { local: Configure, peer_done: bool },
    Open,
    Closing { id: Option<u8>, reason: Closed },
}

struct Channel {
    local_cid: u16,
    peer_cid: u16,
    local_mtu: u16,
    peer_mtu: u16,
    peer_offer: Option<u16>,
    peer_failed: bool,
    incoming_id: Option<u8>,
    phase: Phase,
    deadline: u64,
    config_limit: u64,
    extended: bool,
    collision: bool,
}

impl Channel {
    fn pending_deadline(&self) -> Option<u64> {
        (!matches!(self.phase, Phase::Open)).then_some(self.deadline)
    }

    #[inline(never)]
    fn new(local_cid: u16, local_mtu: u16, now: u64) -> Self {
        Self {
            local_cid,
            peer_cid: 0,
            local_mtu,
            peer_mtu: DEFAULT_MTU,
            peer_offer: None,
            peer_failed: false,
            incoming_id: None,
            phase: Phase::Connecting(None),
            deadline: deadline_after(now, CONFIG_MS),
            config_limit: u64::MAX,
            extended: false,
            collision: false,
        }
    }

    fn configure(&mut self, peer_cid: u16, now: u64) {
        self.peer_cid = peer_cid;
        if self.collision {
            self.close(Closed::Local, now);
            return;
        }
        self.phase = Phase::Configuring { local: Configure::Send, peer_done: false };
        self.deadline = deadline_after(now, CONFIG_MS);
        self.config_limit = deadline_after(now, CONFIG_TOTAL_MS);
        self.extended = false;
    }

    fn close(&mut self, reason: Closed, now: u64) {
        self.phase = Phase::Closing { id: None, reason };
        self.deadline = deadline_after(now, RTX_MS);
        self.config_limit = u64::MAX;
        self.extended = false;
    }

    fn set_deadline(&mut self, now: u64, interval: u32) {
        self.deadline = deadline_after(now, interval).min(self.config_limit);
    }

    fn identifier(&self) -> Option<u8> {
        match self.phase {
            Phase::Connecting(id) | Phase::Closing { id, .. } => id,
            Phase::Configuring { local: Configure::Waiting { id, .. }, .. } => Some(id),
            _ => None,
        }
    }

    fn extend(&mut self, now: u64) {
        if !self.extended {
            self.set_deadline(now, ERTX_MS);
            self.extended = true;
        }
    }

    fn opened(&mut self, service: Service) -> Option<Event<'static>> {
        if !matches!(self.phase, Phase::Configuring { local: Configure::Done, peer_done: true }) {
            return None;
        }
        self.phase = Phase::Open;
        Some(Event::Opened { service, peer_mtu: self.peer_mtu })
    }
}

struct Signal {
    bytes: [u8; MAX_L2CAP_PAYLOAD],
    len: usize,
}

impl Signal {
    const fn new() -> Self {
        Self { bytes: [0; MAX_L2CAP_PAYLOAD], len: 0 }
    }

    fn set(&mut self, code: u8, id: u8, fields: &[u16], tail: &[u8]) {
        self.len = encode(&mut self.bytes, code, id, fields, tail);
    }
}

fn encode(output: &mut [u8], code: u8, id: u8, fields: &[u16], tail: &[u8]) -> usize {
    let size = fields.len() * 2 + tail.len();
    let [lo, hi] = (size as u16).to_le_bytes();
    output[..4].copy_from_slice(&[code, id, lo, hi]);
    for (field, target) in fields.iter().zip(output[4..].as_chunks_mut::<2>().0) {
        *target = field.to_le_bytes();
    }
    output[4 + fields.len() * 2..4 + size].copy_from_slice(tail);
    4 + size
}

fn valid_mtu(mtu: u16) -> bool {
    (MIN_MTU..=MAX_L2CAP_PAYLOAD as u16).contains(&mtu)
}

fn words<const N: usize>(bytes: &[[u8; 2]; N]) -> [u16; N] {
    bytes.map(u16::from_le_bytes)
}

fn split_words<const N: usize>(bytes: &[u8]) -> Option<([u16; N], &[u8])> {
    let (prefix, rest) = bytes.split_at_checked(N * 2)?;
    let (prefix, _) = prefix.as_chunks::<2>();
    Some((words(prefix.try_into().ok()?), rest))
}

struct Options<'a>(&'a [u8]);

impl<'a> Iterator for Options<'a> {
    type Item = Result<(u8, &'a [u8], &'a [u8]), Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let option = self.0;
        if let [kind, len, body @ ..] = option
            && let Some((value, rest)) = body.split_at_checked(usize::from(*len))
        {
            self.0 = rest;
            return Some(Ok((*kind, value, &option[..2 + value.len()])));
        }
        self.0 = &[];
        Some(Err(Error::Malformed))
    }
}

/// Channel state for SDP, AVDTP signaling and media, and AVCTP on one ACL link.
/// The caller owns link security and decides which peer services to accept.
pub struct Channels {
    channels: [Option<Channel>; Service::ALL.len()],
    listeners: [Option<u16>; Service::ALL.len()],
    next_cid: u16,
    last_id: u8,
    control_seed: u32,
    response: Signal,
}

impl Channels {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            channels: [const { None }; Service::ALL.len()],
            listeners: [None; Service::ALL.len()],
            next_cid: FIRST_DYNAMIC_CID,
            last_id: 0,
            control_seed: 0,
            response: Signal::new(),
        }
    }

    /// Seed the noncryptographic AVRCP collision delay independently at each endpoint.
    pub fn seed_control_retry(&mut self, seed: u32) {
        self.control_seed = seed.rotate_left(16);
    }

    /// Release channels, listeners and staged replies when the ACL link leaves.
    pub fn reset(&mut self) {
        self.channels = [const { None }; Service::ALL.len()];
        self.listeners = [None; Service::ALL.len()];
        self.next_cid = FIRST_DYNAMIC_CID;
        self.last_id = 0;
        self.response.len = 0;
    }

    /// Accept the next incoming connection for this service. Arm only the
    /// appropriate AVDTP service for the current profile state.
    pub fn listen(&mut self, service: Service, mtu: u16) -> Result<(), Error> {
        self.check_available(service, mtu)?;
        self.listeners[service as usize] = Some(mtu);
        Ok(())
    }

    pub fn cancel_listen(&mut self, service: Service) {
        self.listeners[service as usize] = None;
    }

    pub fn open(&mut self, service: Service, mtu: u16, now: u64) -> Result<(), Error> {
        self.check_available(service, mtu)?;
        self.channels[service as usize] = Some(Channel::new(self.allocate_cid(), mtu, now));
        Ok(())
    }

    pub fn close(&mut self, service: Service, now: u64) -> Result<(), Error> {
        let channel = self.channels[service as usize].as_mut().ok_or(Error::NotOpen)?;
        match channel.phase {
            Phase::Configuring { .. } | Phase::Open => channel.close(Closed::Local, now),
            Phase::Closing { .. } => {}
            Phase::Connecting(_) | Phase::Retry => return Err(Error::Busy),
        }
        Ok(())
    }

    fn check_available(&self, service: Service, mtu: u16) -> Result<(), Error> {
        if !valid_mtu(mtu) {
            return Err(Error::InvalidMtu);
        }
        if self.channels[service as usize].is_some() || self.listeners[service as usize].is_some() {
            return Err(Error::Busy);
        }
        Ok(())
    }

    fn allocate_cid(&mut self) -> u16 {
        loop {
            let cid = self.next_cid;
            self.next_cid = cid.checked_add(1).unwrap_or(FIRST_DYNAMIC_CID);
            if self.local_service(cid).is_none() {
                return cid;
            }
        }
    }

    fn local_service(&self, cid: u16) -> Option<Service> {
        Service::ALL.into_iter().find(|service| {
            self.channels[*service as usize].as_ref().is_some_and(|channel| channel.local_cid == cid)
        })
    }

    fn peer_service(&self, cid: u16) -> Option<Service> {
        Service::ALL.into_iter().find(|service| {
            self.channels[*service as usize].as_ref().is_some_and(|channel| channel.peer_cid == cid)
        })
    }

    pub(super) fn peer_cid_open(&self, cid: u16) -> bool {
        self.peer_service(cid).is_some_and(|service| self.peer_mtu(service).is_some())
    }

    fn allocate_id(&self) -> u8 {
        let mut id = self.last_id;
        loop {
            id = id.checked_add(1).unwrap_or(1);
            if self.request_service(id).is_none() {
                return id;
            }
        }
    }

    fn request_service(&self, id: u8) -> Option<Service> {
        Service::ALL.into_iter().find(|service| {
            self.channels[*service as usize].as_ref().is_some_and(|channel| channel.identifier() == Some(id))
        })
    }

    /// Offer one outbound signaling packet. A failed send leaves the reply
    /// staged or the request unsent. Drain signaling before sending user data.
    pub fn send_signaling(&mut self, now: u64, mut send: impl FnMut(Sdu<'_>) -> bool) -> bool {
        if self.response_pending() {
            let sent = send(Sdu { cid: SIGNAL_CID, bytes: &self.response.bytes[..self.response.len] });
            if sent {
                self.response.len = 0;
            }
            return sent;
        }
        let id = self.allocate_id();
        for service in Service::ALL {
            let Some(channel) = self.channels[service as usize].as_mut() else { continue };
            if now >= channel.deadline {
                continue;
            }
            let mut packet = [0; 12];
            let (len, phase, timeout) = match channel.phase {
                Phase::Connecting(None) => (
                    encode(&mut packet, CONNECT, id, &[service.psm(), channel.local_cid], &[]),
                    Phase::Connecting(Some(id)),
                    RTX_MS,
                ),
                Phase::Configuring {
                    local: local @ (Configure::Send | Configure::More { .. }),
                    peer_done,
                } => {
                    let [lo, hi] = channel.local_mtu.to_le_bytes();
                    let mtu = [1, 2, lo, hi];
                    let options = if channel.local_mtu != DEFAULT_MTU && local == Configure::Send {
                        &mtu
                    } else {
                        &[][..]
                    };
                    let failed = matches!(local, Configure::More { failed: true });
                    (
                        encode(&mut packet, CONFIGURE, id, &[channel.peer_cid, 0], options),
                        Phase::Configuring { local: Configure::Waiting { id, failed }, peer_done },
                        CONFIG_MS,
                    )
                }
                Phase::Closing { id: None, reason } => (
                    encode(&mut packet, DISCONNECT, id, &[channel.peer_cid, channel.local_cid], &[]),
                    Phase::Closing { id: Some(id), reason },
                    RTX_MS,
                ),
                _ => continue,
            };
            let sent = send(Sdu { cid: SIGNAL_CID, bytes: &packet[..len] });
            if sent {
                self.last_id = id;
                channel.phase = phase;
                channel.set_deadline(now, timeout);
                channel.extended = false;
            }
            return sent;
        }
        false
    }

    /// Process one command in a Basic signaling PDU. On Busy the remaining
    /// slice is untouched so the caller can send the pending reply and retry.
    /// An invalid length consumes the remainder because the next command
    /// boundary cannot be determined.
    pub fn receive_signaling(
        &mut self,
        commands: &mut &[u8],
        now: u64,
    ) -> Result<Option<Event<'static>>, Error> {
        if commands.is_empty() {
            return Ok(None);
        }
        if self.response_pending() {
            return Err(Error::Busy);
        }
        let data = core::mem::take(commands);
        let [code, id, lo, hi, body @ ..] = data else { return Err(Error::Malformed) };
        let size = usize::from(u16::from_le_bytes([*lo, *hi]));
        let (command, rest) = body.split_at_checked(size).ok_or(Error::Malformed)?;
        *commands = rest;
        if *id == 0 {
            return Ok(None);
        }
        if size > MAX_L2CAP_PAYLOAD - 4 {
            return Err(Error::TooLong);
        }
        self.command(*code, *id, command, now)
    }

    pub(super) fn response_pending(&self) -> bool {
        self.response.len != 0
    }

    pub(super) fn disconnect_response_pending(&self) -> bool {
        self.response_pending() && self.response.bytes[0] == DISCONNECT_RESPONSE
    }

    #[inline(never)]
    pub(super) fn next_deadline(&self) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        for channel in self.channels.iter().flatten() {
            if let Some(deadline) = channel.pending_deadline() {
                earliest = Some(earliest.map_or(deadline, |current| current.min(deadline)));
            }
        }
        earliest
    }

    /// Timeout of one channel. Poll repeatedly to drain simultaneous timeouts.
    pub fn expire(&mut self, now: u64) -> Option<Event<'static>> {
        let service = Service::ALL.into_iter().find(|service| {
            let Some(channel) = self.channels[*service as usize].as_mut() else { return false };
            if channel.pending_deadline().is_none_or(|deadline| now < deadline) {
                return false;
            }
            if matches!(channel.phase, Phase::Retry) {
                channel.phase = Phase::Connecting(None);
                channel.set_deadline(now, CONFIG_MS);
                return false;
            }
            true
        })?;
        let channel = self.channels[service as usize].as_ref()?;
        let reason = match channel.phase {
            Phase::Closing { reason: Closed::Configuration, .. } => Closed::Configuration,
            _ => Closed::TimedOut,
        };
        self.remove(service, reason, now)
    }

    pub fn outbound<'a>(&self, service: Service, bytes: &'a [u8]) -> Result<Sdu<'a>, Error> {
        let channel = self.channels[service as usize].as_ref().ok_or(Error::NotOpen)?;
        if !matches!(channel.phase, Phase::Open) {
            return Err(Error::NotOpen);
        }
        if bytes.len() > usize::from(channel.peer_mtu) || bytes.len() > MAX_L2CAP_PAYLOAD {
            return Err(Error::TooLong);
        }
        Ok(Sdu { cid: channel.peer_cid, bytes })
    }

    #[must_use]
    pub fn receive_mtu(&self, service: Service) -> Option<u16> {
        let channel = self.channels[service as usize].as_ref()?;
        matches!(channel.phase, Phase::Open).then_some(channel.local_mtu)
    }

    #[must_use]
    pub fn peer_mtu(&self, service: Service) -> Option<u16> {
        let channel = self.channels[service as usize].as_ref()?;
        matches!(channel.phase, Phase::Open).then_some(channel.peer_mtu)
    }

    pub fn inbound<'a>(&self, sdu: Sdu<'a>) -> Result<Option<Event<'a>>, Error> {
        let Some(service) = self.local_service(sdu.cid) else { return Ok(None) };
        let channel = self.channels[service as usize].as_ref().unwrap();
        if !matches!(channel.phase, Phase::Open) {
            return Ok(None);
        }
        if sdu.bytes.len() > usize::from(channel.local_mtu) {
            return Err(Error::TooLong);
        }
        Ok(Some(Event::Data { service, bytes: sdu.bytes }))
    }

    fn command(&mut self, code: u8, id: u8, body: &[u8], now: u64) -> Result<Option<Event<'static>>, Error> {
        match code {
            CONNECT => {
                let (fields, []) = split_words(body).ok_or(Error::Malformed)? else {
                    return Err(Error::Malformed);
                };
                self.connect_request(id, fields, now);
            }
            CONNECT_RESPONSE => {
                let (fields, []) = split_words(body).ok_or(Error::Malformed)? else {
                    return Err(Error::Malformed);
                };
                return Ok(self.connect_response(id, fields, now));
            }
            CONFIGURE => {
                let ([cid, flags], options) = split_words(body).ok_or(Error::Malformed)?;
                return self.configure_request(id, cid, flags & 1 != 0, options, now);
            }
            CONFIGURE_RESPONSE => {
                let ([cid, flags, result], options) = split_words(body).ok_or(Error::Malformed)?;
                return self.configure_response(id, cid, flags & 1 != 0, result, options, now);
            }
            DISCONNECT | DISCONNECT_RESPONSE => {
                let (fields, []) = split_words(body).ok_or(Error::Malformed)? else {
                    return Err(Error::Malformed);
                };
                return Ok(self.disconnect(code, id, fields, now));
            }
            ECHO => self.response.set(ECHO_RESPONSE, id, &[], body),
            INFORMATION => {
                let ([kind], []) = split_words(body).ok_or(Error::Malformed)? else {
                    return Err(Error::Malformed);
                };
                match kind {
                    2 => self.response.set(INFORMATION_RESPONSE, id, &[kind, 0, 0x0080, 0], &[]),
                    3 => self.response.set(INFORMATION_RESPONSE, id, &[kind, 0, 2, 0, 0, 0], &[]),
                    _ => self.response.set(INFORMATION_RESPONSE, id, &[kind, 1], &[]),
                }
            }
            REJECT if body.len() >= 2 => {
                return Ok(self
                    .request_service(id)
                    .and_then(|service| self.remove(service, Closed::CommandRejected, now)));
            }
            REJECT => return Err(Error::Malformed),
            ECHO_RESPONSE | INFORMATION_RESPONSE | 0x18 | 0x1a => {}
            _ => self.response.set(REJECT, id, &[0], &[]),
        }
        Ok(None)
    }

    #[inline(never)]
    fn connect_request(&mut self, id: u8, [psm, peer_cid]: [u16; 2], now: u64) {
        let mut result = 2;
        let mut local_cid = 0;
        if peer_cid < FIRST_DYNAMIC_CID {
            result = 6;
        } else if let Some(service) = self.peer_service(peer_cid) {
            let channel = self.channels[service as usize].as_ref().unwrap();
            if service.psm() == psm && channel.incoming_id == Some(id) {
                result = 0;
                local_cid = channel.local_cid;
            } else {
                result = 7;
            }
        } else if let Some(service) = Service::ALL
            .into_iter()
            .find(|service| service.psm() == psm && self.listeners[*service as usize].is_some())
        {
            let mtu = self.listeners[service as usize].take().unwrap();
            local_cid = self.allocate_cid();
            let mut channel = Channel::new(local_cid, mtu, now);
            channel.configure(peer_cid, now);
            channel.incoming_id = Some(id);
            self.channels[service as usize] = Some(channel);
            result = 0;
        } else if psm == Service::Avctp.psm()
            && let Some(channel) = self.channels[Service::Avctp as usize].as_mut()
        {
            // An accepted channel is never published twice. Refuse a
            // crossed request and unwind any successful outgoing attempt.
            result = 4;
            match channel.phase {
                Phase::Retry | Phase::Connecting(None) => {
                    local_cid = channel.local_cid;
                    channel.incoming_id = Some(id);
                    channel.configure(peer_cid, now);
                    result = 0;
                }
                Phase::Connecting(Some(_)) => channel.collision = true,
                Phase::Configuring { .. } if channel.incoming_id.is_none() => {
                    channel.collision = true;
                    channel.close(Closed::Local, now);
                }
                _ => {}
            }
        }
        self.response.set(CONNECT_RESPONSE, id, &[local_cid, peer_cid, result, 0], &[]);
    }

    fn connect_response(
        &mut self,
        id: u8,
        [peer_cid, cid, result, _]: [u16; 4],
        now: u64,
    ) -> Option<Event<'static>> {
        let service = self.request_service(id)?;
        let valid_peer = peer_cid >= FIRST_DYNAMIC_CID && self.peer_service(peer_cid).is_none();
        let channel = self.channels[service as usize].as_mut()?;
        if !matches!(channel.phase, Phase::Connecting(Some(_))) {
            return None;
        }
        match result {
            0 if valid_peer && cid == channel.local_cid => channel.configure(peer_cid, now),
            0 => {}
            // Pending and refusal responses are matched by identifier. Both CIDs may be invalid.
            1 => channel.extend(now),
            other => return self.remove(service, Closed::Refused(other), now),
        }
        None
    }

    fn configure_request(
        &mut self,
        id: u8,
        cid: u16,
        more: bool,
        options: &[u8],
        now: u64,
    ) -> Result<Option<Event<'static>>, Error> {
        let Some(service) = self.local_service(cid) else {
            self.response.set(REJECT, id, &[2, cid, 0], &[]);
            return Ok(None);
        };
        let channel = self.channels[service as usize].as_mut().unwrap();
        match channel.phase {
            Phase::Open => {}
            Phase::Configuring { .. } if now < channel.config_limit => {}
            Phase::Connecting(_) | Phase::Retry => {
                self.response.set(REJECT, id, &[2, cid, 0], &[]);
                return Ok(None);
            }
            _ => return Ok(None),
        }
        let peer_cid = channel.peer_cid;
        let flags = u16::from(more);
        let mut offer = channel.peer_offer;
        let mut unsupported_mode = false;
        let mut unknown_len = 0;
        const RESPONSE_HEADER: usize = 10;
        for option in Options(options) {
            let (kind, value, encoded) = option?;
            match (kind & 0x7f, value) {
                (1, [lo, hi]) => offer = Some(u16::from_le_bytes([*lo, *hi])),
                (2, [_, _]) => {} // The peer's flush timeout applies to its own transmission.
                (4, [mode, _, _, _, _, _, _, _, _]) => unsupported_mode |= *mode != 0,
                (1 | 2 | 4, _) => return Err(Error::Malformed),
                _ if kind & 0x80 == 0 => {
                    let start = RESPONSE_HEADER + unknown_len;
                    let end = start + encoded.len();
                    let Some(output) = self.response.bytes.get_mut(start..end) else {
                        self.response.set(REJECT, id, &[0], &[]);
                        channel.peer_offer = None;
                        channel.peer_failed = more;
                        return Ok(None);
                    };
                    output.copy_from_slice(encoded);
                    unknown_len += encoded.len();
                }
                _ => {}
            }
        }

        let mtu_too_small = offer.is_some_and(|mtu| mtu < MIN_MTU);
        if unknown_len != 0 {
            encode(&mut self.response.bytes, CONFIGURE_RESPONSE, id, &[peer_cid, flags, 3], &[]);
            self.response.bytes[2..4].copy_from_slice(&((6 + unknown_len) as u16).to_le_bytes());
            self.response.len = RESPONSE_HEADER + unknown_len;
        } else if unsupported_mode || mtu_too_small {
            let mut acceptable = [0; 15];
            let mut len = 0;
            if mtu_too_small {
                let [lo, hi] = MIN_MTU.to_le_bytes();
                acceptable[..4].copy_from_slice(&[1, 2, lo, hi]);
                len = 4;
            }
            if unsupported_mode {
                acceptable[len..len + 2].copy_from_slice(&[4, 9]);
                len += 11;
            }
            self.response.set(CONFIGURE_RESPONSE, id, &[peer_cid, flags, 1], &acceptable[..len]);
        } else if more {
            channel.peer_offer = offer;
            self.response.set(CONFIGURE_RESPONSE, id, &[peer_cid, flags, 0], &[]);
            return Ok(None);
        } else {
            channel.peer_offer = None;
            let mtu = offer.unwrap_or(channel.peer_mtu).min(MAX_L2CAP_PAYLOAD as u16);
            self.response.set(CONFIGURE_RESPONSE, id, &[peer_cid, 0, 0], &mtu_option(mtu));
            if core::mem::take(&mut channel.peer_failed) {
                return Ok(None);
            }
            let changed = channel.peer_mtu != mtu;
            channel.peer_mtu = mtu;
            if let Phase::Configuring { local, .. } = channel.phase {
                channel.phase = Phase::Configuring { local, peer_done: true };
                return Ok(channel.opened(service));
            }
            return Ok(changed.then_some(Event::PeerMtuChanged { service, peer_mtu: mtu }));
        }
        channel.peer_offer = None;
        channel.peer_failed = more;
        Ok(None)
    }

    fn configure_response(
        &mut self,
        id: u8,
        cid: u16,
        more: bool,
        result: u16,
        options: &[u8],
        now: u64,
    ) -> Result<Option<Event<'static>>, Error> {
        let Some(service) = self.request_service(id) else { return Ok(None) };
        let channel = self.channels[service as usize].as_mut().unwrap();
        let Phase::Configuring { local: Configure::Waiting { failed, .. }, peer_done } = channel.phase else {
            return Ok(None);
        };
        if channel.local_cid != cid || now >= channel.config_limit {
            return Ok(None);
        }
        let mut mtu = None;
        for option in Options(options) {
            let (kind, value, _) = option?;
            if kind & 0x7f == 1 {
                let [lo, hi] = *value else { return Err(Error::Malformed) };
                mtu = Some(u16::from_le_bytes([lo, hi]));
            }
        }
        let mtu = mtu.unwrap_or(channel.local_mtu);
        let failed = match result {
            0 if mtu >= MIN_MTU => {
                channel.local_mtu = channel.local_mtu.min(mtu);
                failed
            }
            4 => {
                channel.extend(now);
                return Ok(None);
            }
            _ => true,
        };
        // Collect every response segment before applying the overall result.
        let local = if more {
            Configure::More { failed }
        } else if failed {
            channel.close(Closed::Configuration, now);
            return Ok(None);
        } else {
            Configure::Done
        };
        channel.phase = Phase::Configuring { local, peer_done };
        channel.set_deadline(now, CONFIG_MS);
        Ok(channel.opened(service))
    }

    fn disconnect(&mut self, code: u8, id: u8, fields: [u16; 2], now: u64) -> Option<Event<'static>> {
        let [dcid, scid] = fields;
        if code == DISCONNECT {
            let Some(service) = self.local_service(dcid) else {
                self.response.set(REJECT, id, &[2, dcid, scid], &[]);
                return None;
            };
            let channel = self.channels[service as usize].as_ref()?;
            if scid < FIRST_DYNAMIC_CID || scid != channel.peer_cid {
                return None;
            }
            self.response.set(DISCONNECT_RESPONSE, id, &fields, &[]);
            return self.remove(service, Closed::Peer, now);
        }
        let service = self.request_service(id)?;
        let channel = self.channels[service as usize].as_ref()?;
        match channel.phase {
            Phase::Closing { reason, .. } if channel.peer_cid == dcid && channel.local_cid == scid => {
                self.remove(service, reason, now)
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn remove(&mut self, service: Service, reason: Closed, now: u64) -> Option<Event<'static>> {
        let closed = self.channels[service as usize].as_ref()?;
        if closed.collision {
            let mtu = closed.local_mtu;
            let mut channel = Channel::new(self.allocate_cid(), mtu, now);
            self.control_seed = self.control_seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let delay = 100 + (((self.control_seed >> 16) * 901) >> 16);
            channel.phase = Phase::Retry;
            channel.set_deadline(now, delay);
            self.channels[service as usize] = Some(channel);
            return None;
        }
        self.channels[service as usize] = None;
        Some(Event::Closed { service, reason })
    }
}

impl Default for Channels {
    fn default() -> Self {
        Self::new()
    }
}

fn mtu_option(mtu: u16) -> [u8; 4] {
    let [lo, hi] = mtu.to_le_bytes();
    [1, 2, lo, hi]
}
