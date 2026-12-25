//! Allocation-free Classic source transport over complete HCI packets.

use core::sync::atomic::{AtomicBool, Ordering};
use orpheus_bt::Addr;
use orpheus_bt::frame::MAX_RX_PARAMS;

use crate::timer::deadline_after;

use super::RECEIVE_CAPACITY;
use super::gap::{self, Gap};
use super::hci::{self, AclLink, Handle, MAX_ACL_PACKET, MAX_L2CAP_PAYLOAD, Sdu, Traffic};
use super::l2cap::{self, Channels, DEFAULT_MTU, MIN_MTU, SIGNAL_CID, Service};
use super::sdp::{Discovery, DiscoveryError, MAX_RESPONSE, Server, Sink};
use super::security::{self, LinkKey, Pairing, Security};
use super::transport::{Bond, Channel, Error, Event, Radio, Request, RtpSeed, Token};

mod bond_image;
pub mod bond_store;
mod queue;
pub use bond_image::{BOND_IMAGE_LEN, BondImageError};
use queue::{PacketQueue, Queue};

const BONDS: usize = 8;
const EVENTS: usize = 20;
const RESERVED_EVENTS: usize = 4;
const PUMP_STEPS: usize = 8;
const DRAIN_MS: u32 = 100;
const ACL_PROGRESS_MS: u32 = 5_000;
const NAME_BYTES: usize = MAX_RX_PARAMS - 6;
const _: () = assert!(MAX_RESPONSE <= RECEIVE_CAPACITY);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receive<'a> {
    Event(&'a [u8]),
    Acl(&'a [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transmit<'a> {
    Command(&'a [u8]),
    Acl(&'a [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveError {
    Gap(gap::Error),
    Acl(hci::Error),
    L2cap(l2cap::Error),
    Security(security::Error),
    QueueFull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Discovery(DiscoveryError),
    Security(security::Failure),
    Signaling(l2cap::Error),
    Queues,
    Controller,
    /// Startup or shutdown could not send a command. Reset the controller.
    CommandStalled(gap::CommandStall),
    /// The transport is tearing down a link whose ACL output stopped advancing.
    AclStalled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Name {
    bytes: [u8; NAME_BYTES],
    len: u8,
}

impl Name {
    const EMPTY: Self = Self { bytes: [0; NAME_BYTES], len: 0 };

    fn new(bytes: &[u8]) -> Self {
        let mut name = Self::EMPTY;
        let len = bytes.len().min(NAME_BYTES);
        name.bytes[..len].copy_from_slice(&bytes[..len]);
        name.len = len as u8;
        name
    }

    fn get(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StoredBond {
    addr: Addr,
    name: Name,
    key: LinkKey,
}

struct SecuredLink {
    token: Token,
    handle: Handle,
    addr: Addr,
    state: Security,
}

struct LinkInput {
    packets: PacketQueue<u16, { super::inbox::PACKETS }, MAX_L2CAP_PAYLOAD>,
    offset: usize,
    deferred_data: u8,
}

impl LinkInput {
    const fn new() -> Self {
        Self { packets: PacketQueue::new(), offset: 0, deferred_data: 0 }
    }

    fn push(&mut self, sdu: Sdu<'_>) -> bool {
        if !self.packets.push(sdu.cid, sdu.bytes) {
            return false;
        }
        self.deferred_data += u8::from(sdu.cid != SIGNAL_CID);
        true
    }

    fn clear(&mut self) {
        self.packets.clear();
        self.offset = 0;
        self.deferred_data = 0;
    }
}

enum InputStep {
    Idle,
    Advanced,
    Channel(l2cap::Event<'static>),
    Discovery(Result<Sink, DiscoveryError>),
}

struct Services {
    channels: Channels,
    discovery: Discovery,
    sdp_server: Server,
    reliable: PacketQueue<(Service, u16), 8, RECEIVE_CAPACITY>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    Open,
    Draining(u64),
    Disconnecting,
}

struct Link {
    token: Token,
    closing: Close,
    acl: AclLink,
    acl_deadline: Option<u64>,
    media_deadline: Option<u64>,
    services: Services,
    input: LinkInput,
}

// Keep the packet buffers in the module and reset their metadata at each
// connection. A half-initialized link is invisible to the transport loop.
struct LinkSlot {
    link: Link,
    active: bool,
}

impl LinkSlot {
    const fn new() -> Self {
        Self {
            link: Link {
                token: Token(0),
                closing: Close::Open,
                acl: AclLink::dormant(),
                acl_deadline: None,
                media_deadline: None,
                services: Services {
                    channels: Channels::new(),
                    discovery: Discovery::idle(RECEIVE_CAPACITY as u16),
                    sdp_server: Server::new(),
                    reliable: PacketQueue::new(),
                },
                input: LinkInput::new(),
            },
            active: false,
        }
    }

    fn as_ref(&self) -> Option<&Link> {
        self.active.then_some(&self.link)
    }

    fn as_mut(&mut self) -> Option<&mut Link> {
        self.active.then_some(&mut self.link)
    }

    fn clear(&mut self) {
        self.active = false;
    }

    fn open(
        &mut self,
        token: Token,
        handle: Handle,
        buffers: hci::Buffers,
        sdp_mtu: u16,
        now: u64,
    ) -> Result<(), l2cap::Error> {
        self.active = false;
        let link = &mut self.link;
        link.token = token;
        link.acl.reset_for_connection(buffers, handle);
        link.acl_deadline = None;
        link.media_deadline = None;
        link.closing = Close::Open;
        link.input.clear();
        let services = &mut link.services;
        services.reliable.clear();
        services.channels.reset();
        services.sdp_server = Server::new();
        services.channels.listen(Service::SdpServer, DEFAULT_MTU).expect("fresh SDP server channel");
        services.channels.listen(Service::Avctp, RECEIVE_CAPACITY as u16)?;
        services.discovery.open_sdp(&mut services.channels, sdp_mtu, now)?;
        self.active = true;
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Incoming {
    Event(Event<'static>),
    Name(Token, Name),
    Inquiry { token: Token, addr: Addr, cod: [u8; 3], name: Name },
    Sdu(Token, Channel),
}

struct Events {
    pending: Queue<Incoming, EVENTS>,
    payloads: PacketQueue<(), 3, RECEIVE_CAPACITY>,
    full: bool,
    signaling: u8,
    media_resizes: u8,
}

impl Events {
    const fn new() -> Self {
        Self {
            pending: Queue::new(),
            payloads: PacketQueue::new(),
            full: false,
            signaling: 0,
            media_resizes: 0,
        }
    }

    fn push(&mut self, event: Incoming) {
        self.full |= !self.pending.push(event);
    }

    fn post(&mut self, event: Event<'static>) {
        self.push(Incoming::Event(event));
        self.media_resizes += u8::from(!self.full && matches!(event, Event::MediaMtuChanged { .. }));
    }

    fn sdu(&mut self, token: Token, channel: Channel, bytes: &[u8]) -> bool {
        if self.pending.free() <= RESERVED_EVENTS || !self.payloads.push((), bytes) {
            return false;
        }
        self.push(Incoming::Sdu(token, channel));
        self.signaling += u8::from(channel == Channel::Signaling);
        true
    }

    fn can_receive_profile(&self) -> bool {
        self.pending.free() > RESERVED_EVENTS && self.payloads.has_room()
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.payloads.clear();
        self.full = false;
        self.signaling = 0;
        self.media_resizes = 0;
    }

    fn next<'a>(&mut self, buffer: &'a mut [u8]) -> Option<Event<'a>> {
        while let Some(event) = self.pending.pop() {
            return Some(match event {
                Incoming::Event(event) => {
                    self.media_resizes -= u8::from(matches!(event, Event::MediaMtuChanged { .. }));
                    event
                }
                Incoming::Name(token, name) => {
                    Event::RemoteName { token, name: copy(buffer, name.get()).unwrap_or(&[]) }
                }
                Incoming::Inquiry { token, addr, cod, name } => {
                    Event::InquiryResult { token, addr, cod, name: copy(buffer, name.get()).unwrap_or(&[]) }
                }
                Incoming::Sdu(token, channel) => {
                    self.signaling -= u8::from(channel == Channel::Signaling);
                    let Some(((), payload)) = self.payloads.front() else { continue };
                    let bytes = copy(buffer, payload);
                    self.payloads.discard_front();
                    let Some(bytes) = bytes else {
                        self.full = true;
                        return None;
                    };
                    Event::Sdu { token, channel, bytes }
                }
            });
        }
        None
    }
}

fn copy<'a>(buffer: &'a mut [u8], bytes: &[u8]) -> Option<&'a [u8]> {
    let dst = buffer.get_mut(..bytes.len())?;
    dst.copy_from_slice(bytes);
    Some(dst)
}

enum GapUpdate {
    Connected { token: Token, addr: Addr, handle: Handle },
    Renamed { addr: Addr, name: Name },
    Closed(Token),
    Fault(Failure),
}

struct PeerNames {
    entries: [Option<(Addr, Name)>; BONDS],
}

impl PeerNames {
    const fn new() -> Self {
        Self { entries: [None; BONDS] }
    }

    fn remember(&mut self, addr: Addr, name: Name) {
        if name.len != 0 {
            let index = self
                .entries
                .iter()
                .position(|entry| entry.is_none_or(|(other, _)| other == addr))
                .unwrap_or(BONDS - 1);
            self.entries.copy_within(..index, 1);
            self.entries[0] = Some((addr, name));
        }
    }

    fn get(&self, addr: Addr) -> Name {
        self.entries.iter().flatten().find(|(other, _)| *other == addr).map_or(Name::EMPTY, |(_, name)| *name)
    }
}

/// Board-neutral source controller host. HCI packets exclude transport
/// indicators. The board supplies a monotonic clock and transmits complete
/// packets, retaining ownership whenever its send callback returns false.
pub struct Native {
    now: u64,
    sdp_mtu: u16,
    seed: RtpSeed,
    events: Events,
    bonds: [Option<StoredBond>; BONDS],
    bonds_pending: AtomicBool,
    names: PeerNames,
    gap: Gap<Token>,
    security: Option<SecuredLink>,
    link: LinkSlot,
    shutting_down: bool,
    fault: bool,
    failure: Option<Failure>,
}

impl Native {
    #[must_use]
    pub const fn new(sdp_mtu: u16, seed: RtpSeed) -> Option<Self> {
        if sdp_mtu < MIN_MTU || sdp_mtu > DEFAULT_MTU {
            return None;
        }
        Some(Self {
            now: 0,
            sdp_mtu,
            seed,
            events: Events::new(),
            bonds: [None; BONDS],
            bonds_pending: AtomicBool::new(false),
            names: PeerNames::new(),
            gap: Gap::cold(),
            security: None,
            link: LinkSlot::new(),
            shutting_down: false,
            fault: false,
            failure: None,
        })
    }

    /// Use the same millisecond clock for UART and controller events.
    pub fn set_time(&mut self, now: u64) {
        self.now = now.max(self.now);
    }

    pub(crate) fn adopt_startup_command_credits(&mut self, credits: u8) -> bool {
        !self.fault && self.gap.adopt_startup_command_credits(credits)
    }

    pub(crate) fn set_boot_seed(&mut self, seed: RtpSeed) {
        self.seed = seed;
    }

    #[must_use]
    pub fn local_addr(&self) -> Option<Addr> {
        if self.fault || self.shutting_down { None } else { self.gap.local_addr() }
    }

    pub fn take_failure(&mut self) -> Option<Failure> {
        self.failure.take()
    }

    /// The board must reset the controller and restart the module session.
    #[must_use]
    pub fn requires_reset(&self) -> bool {
        self.fault
    }

    pub(crate) fn next_deadline(&self) -> Option<u64> {
        if self.fault {
            return None;
        }
        let (link, channels, acl, media) = match self.link.as_ref() {
            Some(link) if link.closing == Close::Open => (
                link.services.discovery.next_deadline(),
                link.services.channels.next_deadline(),
                link.acl_deadline,
                link.media_deadline.filter(|_| link.acl.media_pending(link.allows_new_media(&self.events))),
            ),
            Some(Link { closing: Close::Draining(deadline), .. }) => (Some(*deadline), None, None, None),
            _ => (None, None, None, None),
        };
        crate::timer::earliest_deadline(&[
            self.gap.next_deadline(),
            self.security.as_ref().and_then(|link| link.state.next_deadline()),
            link,
            channels,
            acl,
            media,
        ])
    }

    pub(crate) fn restart(&mut self, now: u64, seed: RtpSeed) {
        self.set_time(now);
        self.seed = seed;
        self.events.clear();
        self.names = PeerNames::new();
        self.gap.reset(1);
        self.security = None;
        self.link.clear();
        self.shutting_down = false;
        self.fault = false;
        self.failure = None;
    }

    pub(crate) fn has_pending_events(&self) -> bool {
        self.events.pending.front().is_some()
    }

    pub(super) fn can_receive_acl(&self) -> bool {
        self.link.as_ref().is_none_or(|link| {
            link.closing != Close::Open
                || (self.events.can_receive_profile() && link.input.packets.has_room())
        })
    }

    pub(super) fn link_handle(&self) -> Option<Handle> {
        self.gap.link_handle()
    }

    pub(crate) fn input_full(&self) -> bool {
        self.link.as_ref().is_some_and(|link| link.closing == Close::Open && !link.input.packets.has_room())
    }

    pub(crate) fn has_input_work(&self) -> bool {
        let Some(link) = self.link.as_ref().filter(|link| link.closing == Close::Open) else { return false };
        let Some((cid, _)) = link.input.packets.front() else { return false };
        if cid == SIGNAL_CID {
            !link.services.channels.response_pending()
        } else {
            self.events.can_receive_profile()
        }
    }

    pub(crate) fn media_open(&self) -> bool {
        self.avdtp_channel_open(Service::AvdtpMedia)
    }

    pub(crate) fn signaling_open(&self) -> bool {
        self.avdtp_channel_open(Service::AvdtpSignaling)
    }

    fn avdtp_channel_open(&self, service: Service) -> bool {
        self.link.as_ref().is_some_and(|link| {
            link.closing == Close::Open && link.services.channels.receive_mtu(service).is_some()
        })
    }

    /// Load a key supplied by the board's bond storage, newest entries last.
    pub fn load_bond(&mut self, addr: Addr, name: &[u8], key: LinkKey) {
        self.insert_bond(StoredBond { addr, name: Name::new(name), key });
    }

    /// Read one pairing record for storage. Keep its key in local storage.
    #[must_use]
    pub fn bond_key(&self, addr: Addr) -> Option<LinkKey> {
        self.bonds.iter().flatten().find(|bond| bond.addr == addr).map(|bond| bond.key)
    }

    /// Encode all current bonds, including deletions, for atomic replacement
    /// in board-owned storage. The image contains private link keys in clear.
    pub fn save_bonds(&self, image: &mut [u8; BOND_IMAGE_LEN]) {
        bond_image::encode(&self.bonds, image);
    }

    /// Whether the live bond table has changes awaiting a journal save.
    #[must_use]
    pub fn bonds_pending(&self) -> bool {
        self.bonds_pending.load(Ordering::Relaxed)
    }

    fn mark_bonds_saved(&self) {
        self.bonds_pending.store(false, Ordering::Relaxed);
    }

    /// Restore the local controller's saved bond table, normally at boot.
    /// Invalid images leave the current table intact.
    pub fn restore_bonds(&mut self, image: &[u8]) -> Result<(), BondImageError> {
        if self.gap.link_token().is_some() {
            return Err(BondImageError::Busy);
        }
        bond_image::decode(image, &mut self.bonds)?;
        *self.bonds_pending.get_mut() = false;
        Ok(())
    }

    fn insert_bond(&mut self, bond: StoredBond) {
        let index = self
            .bonds
            .iter()
            .position(|other| other.is_none_or(|other| other.addr == bond.addr))
            .unwrap_or(BONDS - 1);
        if index == 0 && self.bonds[0] == Some(bond) {
            return;
        }
        self.bonds.copy_within(..index, 1);
        self.bonds[0] = Some(bond);
        *self.bonds_pending.get_mut() = true;
    }

    fn forget_bonds(&mut self, addr: Option<Addr>) {
        if let Some(addr) = addr {
            let Some(index) = self.bonds.iter().position(|bond| bond.is_some_and(|bond| bond.addr == addr))
            else {
                return;
            };
            self.bonds.copy_within(index + 1.., index);
            self.bonds[BONDS - 1] = None;
        } else {
            if self.bonds[0].is_none() {
                return;
            }
            self.bonds.fill(None);
        }
        *self.bonds_pending.get_mut() = true;
    }

    pub fn receive(&mut self, packet: Receive<'_>) -> Result<(), ReceiveError> {
        if self.fault {
            return Ok(());
        }
        let result = match packet {
            Receive::Event(packet) => self.receive_event(packet),
            Receive::Acl(packet) => self.receive_acl(packet),
        };
        if self.events.full {
            self.controller_fault(Failure::Queues);
            return Err(ReceiveError::QueueFull);
        }
        result
    }

    fn receive_event(&mut self, packet: &[u8]) -> Result<(), ReceiveError> {
        if let Some(link) = self.link.as_mut()
            && let hci::Event::Completed(count) = link.acl.event(packet).map_err(ReceiveError::Acl)?
            && count != 0
        {
            link.refresh_acl_deadline(self.now);
        }
        let mut update = None;
        let events = &mut self.events;
        let names = &mut self.names;
        self.gap
            .receive(packet, self.now, |event| capture(event, events, names, &mut update))
            .map_err(ReceiveError::Gap)?;
        if let Some(update) = update {
            self.gap_update(update);
        }
        if let Some(secured) = &mut self.security
            && let Some(event) = secured.state.receive(packet).map_err(ReceiveError::Security)?
        {
            self.security_event(event);
        }
        Ok(())
    }

    fn receive_acl(&mut self, packet: &[u8]) -> Result<(), ReceiveError> {
        let Some(link) = self.link.as_mut().filter(|link| link.closing == Close::Open) else { return Ok(()) };
        let Some(sdu) = link.acl.receive(packet).map_err(ReceiveError::Acl)? else { return Ok(()) };
        // Keep the direct path when there is no older L2CAP work. Otherwise
        // defer CID lookup and profile delivery until the earlier SDU is applied.
        let result = if sdu.cid == SIGNAL_CID || link.input.packets.front().is_some() {
            if link.input.push(sdu) { Ok(InputStep::Advanced) } else { Err(ReceiveError::QueueFull) }
        } else {
            link.services.receive_data(link.token, sdu, self.now, &mut self.events)
        };
        match result {
            Ok(InputStep::Discovery(result)) => self.discovery_result(result.map(Some)),
            Ok(_) => {}
            Err(ReceiveError::QueueFull) => {
                self.abort(Failure::Queues);
                return Err(ReceiveError::QueueFull);
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Advance controller timers and offer a bounded number of outgoing HCI packets.
    pub fn poll(&mut self, mut send: impl FnMut(Transmit<'_>) -> bool) {
        if self.fault {
            return;
        }
        let now = self.now;
        let mut update = None;
        let events = &mut self.events;
        let names = &mut self.names;
        self.gap.expire(now, |event| capture(event, events, names, &mut update));
        if let Some(update) = update {
            self.gap_update(update);
        }
        if self.events.full {
            self.controller_fault(Failure::Queues);
        }
        if self.fault {
            return;
        }
        if let Some(secured) = &mut self.security
            && let Some(event) = secured.state.expire(now)
        {
            self.security_event(event);
        }
        if let Some(link) = self.link.as_mut() {
            match link.closing {
                Close::Draining(deadline) if link.tx_idle() || now >= deadline => {
                    let token = link.token;
                    if self.disconnect(token).is_err() {
                        self.controller_fault(Failure::Controller);
                        return;
                    }
                }
                Close::Open => {
                    if let Some(error) = link.services.discovery.expire(now) {
                        self.abort(Failure::Discovery(error));
                    }
                }
                _ => {}
            }
        }

        let mut command = |bytes: &[u8]| send(Transmit::Command(bytes));
        if !self.security.as_mut().is_some_and(|secured| {
            secured.state.send(|packet| self.gap.send_command(now, packet, &mut command))
        }) {
            self.gap.send(now, command);
        }

        let mut packet = [0; MAX_ACL_PACKET];
        for _ in 0..PUMP_STEPS {
            let Some(link) = self.link.as_mut() else { return };
            if link.closing == Close::Disconnecting {
                return;
            }
            link.acl.discard_unstarted_control(|cid| {
                cid != SIGNAL_CID && !link.services.channels.peer_cid_open(cid)
            });
            let mut advanced = false;
            if link.closing == Close::Open {
                if let Some(event) = link.services.channels.expire(now) {
                    self.channel_event(event);
                    continue;
                }
                match link.step_input(now, &mut self.events) {
                    Ok(InputStep::Idle) => {}
                    Ok(InputStep::Advanced) => advanced = true,
                    Ok(InputStep::Channel(event)) => {
                        self.channel_event(event);
                        continue;
                    }
                    Ok(InputStep::Discovery(result)) => {
                        self.discovery_result(result.map(Some));
                        continue;
                    }
                    Err(ReceiveError::L2cap(error)) => {
                        self.abort(Failure::Signaling(error));
                        return;
                    }
                    Err(_) => {
                        self.abort(Failure::Queues);
                        return;
                    }
                }
            }
            // Finish a staged reply during teardown without opening new channels.
            if link.closing == Close::Open || link.services.channels.response_pending() {
                advanced |= link.services.channels.send_signaling(now, |sdu| {
                    link.acl.enqueue(Traffic::Control, sdu.cid, sdu.bytes).is_ok()
                });
            }
            if link.closing == Close::Open {
                advanced |= link.services.discovery.send_request(&link.services.channels, now, |sdu| {
                    link.acl.enqueue(Traffic::Control, sdu.cid, sdu.bytes).is_ok()
                });
            }
            match link.queue_reliable() {
                Ok(added) => advanced |= added,
                Err(error) => {
                    self.abort(Failure::Signaling(error));
                    return;
                }
            }
            // A staged SDU may contain a Suspend, Close or Abort. Wait for
            // it and any queued AVDTP signaling before starting new media.
            let allow_new_media = link.allows_new_media(&self.events);
            let packet_sent = link
                .acl
                .send_next_with_media(&mut packet, allow_new_media, &mut |bytes| send(Transmit::Acl(bytes)))
                .unwrap_or(None);
            if link.closing == Close::Open && link.acl_stalled(now, packet_sent, allow_new_media) {
                self.abort(Failure::AclStalled);
                return;
            }
            if !(advanced || packet_sent.is_some()) {
                return;
            }
        }
    }

    fn gap_update(&mut self, update: GapUpdate) {
        match update {
            GapUpdate::Connected { token, addr, handle } => {
                let key = self.bond_key(addr);
                self.security = Some(SecuredLink {
                    token,
                    addr,
                    handle,
                    state: Security::new(handle, addr, key, Pairing::AllowNewJustWorks, self.now),
                });
            }
            GapUpdate::Renamed { addr, name } => {
                if let Some(bond) = self.bonds.iter_mut().flatten().find(|bond| bond.addr == addr)
                    && bond.name != name
                {
                    bond.name = name;
                    *self.bonds_pending.get_mut() = true;
                }
            }
            GapUpdate::Closed(token) => {
                self.link.clear();
                self.security = None;
                self.events.post(Event::LinkClosed(token));
                if self.shutting_down && self.gap.shutdown().is_err() {
                    self.controller_fault(Failure::Controller);
                }
            }
            GapUpdate::Fault(reason) => self.controller_fault(reason),
        }
    }

    fn security_event(&mut self, event: security::Event) {
        let Some(secured) = &mut self.security else { return };
        let SecuredLink { token, handle, addr, .. } = *secured;
        match event {
            security::Event::Failed(reason) => self.abort(Failure::Security(reason)),
            security::Event::Ready => {
                if let Some(key) = secured.state.take_new_key() {
                    let name = self.names.get(addr);
                    self.insert_bond(StoredBond { addr, name, key });
                } else if let Some(mut bond) =
                    self.bonds.iter().flatten().find(|bond| bond.addr == addr).copied()
                {
                    let name = self.names.get(addr);
                    if name.len != 0 {
                        bond.name = name;
                    }
                    self.insert_bond(bond);
                }
                let Some(buffers) = self.gap.buffers() else {
                    self.controller_fault(Failure::Controller);
                    return;
                };
                if let Err(error) = self.link.open(token, handle, buffers, self.sdp_mtu, self.now) {
                    self.abort(Failure::Discovery(DiscoveryError::Channel(error)));
                    return;
                }
                let [a, b, c, d, e, f] = addr.0;
                let seed = u32::from_le_bytes([a, b, c, d]) ^ u32::from(u16::from_le_bytes([e, f]));
                self.link.link.services.channels.seed_control_retry(seed ^ self.seed.ssrc);
            }
        }
    }

    fn discovery_result(&mut self, result: Result<Option<Sink>, DiscoveryError>) {
        match result {
            Ok(Some(sink)) => {
                if let Some(link) = self.link.as_ref() {
                    self.events.post(Event::SignalingOpened { token: link.token, avdtp_13: sink.avdtp_13() });
                }
            }
            Ok(None) => {}
            Err(error) => self.abort(Failure::Discovery(error)),
        }
    }

    fn channel_event(&mut self, event: l2cap::Event<'static>) {
        let Some(link) = self.link.as_mut() else { return };
        if let l2cap::Event::Closed { service: Service::SdpServer, .. } = event {
            link.services.sdp_server = Server::new();
            let _ = link.services.channels.listen(Service::SdpServer, DEFAULT_MTU);
            return;
        }
        let token = link.token;
        let result = link.services.discovery.on_channel(&mut link.services.channels, event, self.now);
        self.discovery_result(result);
        match event {
            l2cap::Event::Closed { service: Service::AvdtpSignaling, .. } => {
                if self.disconnect(token).is_err() {
                    self.controller_fault(Failure::Controller);
                }
            }
            l2cap::Event::Opened { service: Service::AvdtpMedia, peer_mtu } => {
                let seed = self.seed;
                self.seed.sequence = self.seed.sequence.wrapping_add(1);
                self.seed.timestamp = self.seed.timestamp.wrapping_add(0x9e37_79b9);
                self.seed.ssrc = self.seed.ssrc.wrapping_add(1);
                self.events.post(Event::MediaOpened { token, peer_mtu: usize::from(peer_mtu), seed });
            }
            l2cap::Event::PeerMtuChanged { service: Service::AvdtpMedia, peer_mtu } => {
                let Some(link) = self.link.as_mut() else { return };
                let discarded = link.discard_media();
                self.events.post(Event::MediaMtuChanged {
                    token,
                    peer_mtu: usize::from(peer_mtu),
                    discarded,
                });
            }
            l2cap::Event::Opened { service: Service::Avctp, peer_mtu } => {
                self.events.post(Event::ControlOpened { token, peer_mtu: usize::from(peer_mtu) });
            }
            l2cap::Event::PeerMtuChanged {
                service: service @ (Service::Avctp | Service::SdpServer),
                peer_mtu,
            } => {
                if let Some(link) = self.link.as_mut() {
                    link.close_with_oversized_reply(service, usize::from(peer_mtu), self.now);
                }
            }
            l2cap::Event::Closed { service: Service::AvdtpMedia, .. } => {
                self.discard_media(token);
                self.events.post(Event::MediaClosed(token));
            }
            l2cap::Event::Closed { service: Service::Avctp, .. } => {
                let Some(link) = self.link.as_mut() else { return };
                let _ = link.services.channels.listen(Service::Avctp, RECEIVE_CAPACITY as u16);
                self.events.post(Event::ControlClosed(token));
            }
            _ => {}
        }
    }

    fn abort(&mut self, failure: Failure) {
        self.failure = Some(failure);
        if let Some(token) = self.gap.link_token()
            && self.disconnect(token).is_err()
        {
            self.controller_fault(Failure::Controller);
        }
    }

    pub(crate) fn controller_fault(&mut self, failure: Failure) {
        self.failure = Some(failure);
        self.fault = true;
        self.link.clear();
        self.security = None;
        self.events.clear();
        if let Some(token) = self.gap.link_token() {
            self.events.post(Event::LinkClosed(token));
        }
    }

    fn disconnect(&mut self, token: Token) -> Result<(), Error> {
        // A peer can close the signaling channel itself. Its reply is
        // already staged when the channel-close event requests disconnect.
        if let Some(link) = self.link.as_mut()
            && link.token == token
            && link.closing == Close::Open
            && link.services.channels.disconnect_response_pending()
        {
            link.discard_media();
            link.closing = Close::Draining(deadline_after(self.now, DRAIN_MS));
            return Ok(());
        }
        let mut update = None;
        let events = &mut self.events;
        let names = &mut self.names;
        self.gap
            .disconnect(token, self.now, |event| capture(event, events, names, &mut update))
            .map_err(gap_error)?;
        self.security = None;
        if let Some(link) = self.link.as_mut() {
            link.closing = Close::Disconnecting;
        }
        if let Some(update) = update {
            self.gap_update(update);
        }
        Ok(())
    }

    fn close_link(&mut self, token: Token) -> Result<(), Error> {
        if let Some(link) = self.link.as_mut().filter(|link| link.token == token) {
            if link.closing != Close::Open {
                return Ok(());
            }
            link.discard_media();
            if !link.tx_idle() {
                link.closing = Close::Draining(deadline_after(self.now, DRAIN_MS));
                return Ok(());
            }
        }
        self.disconnect(token)
    }

    fn session(&mut self, token: Token) -> Result<&mut Link, Error> {
        self.link
            .as_mut()
            .filter(|link| link.token == token && link.closing == Close::Open)
            .ok_or(Error::Failed)
    }
}

impl Link {
    fn allows_new_media(&self, events: &Events) -> bool {
        events.signaling == 0 && self.input.deferred_data == 0
    }

    fn close_with_oversized_reply(&mut self, service: Service, mtu: usize, now: u64) {
        let services = &mut self.services;
        if let Ok(sdu) = services.channels.outbound(service, &[])
            && (self.acl.oversized_unstarted_control(sdu.cid, mtu)
                || services.reliable.any(|(_, cid), len| cid == sdu.cid && len > mtu))
        {
            // A queued reply may belong to a continuation already in progress.
            // Closing this channel retires its replies and preserves audio.
            let _ = services.channels.close(service, now);
        }
    }

    // Keep L2CAP command processing out of the foreground HCI send loop.
    #[inline(never)]
    fn step_input(&mut self, now: u64, events: &mut Events) -> Result<InputStep, ReceiveError> {
        let input = &mut self.input;
        let Some((cid, packet)) = input.packets.front() else { return Ok(InputStep::Idle) };
        if cid != SIGNAL_CID {
            if !events.can_receive_profile() {
                return Ok(InputStep::Idle);
            }
            let processed = self.services.receive_data(self.token, Sdu { cid, bytes: packet }, now, events);
            input.packets.discard_front();
            input.deferred_data -= 1;
            return processed;
        }

        let mut remaining = &packet[input.offset..];
        let result = self.services.channels.receive_signaling(&mut remaining, now);
        if result == Err(l2cap::Error::Busy) {
            return Ok(InputStep::Idle);
        }
        if remaining.is_empty() {
            input.packets.discard_front();
            input.offset = 0;
        } else {
            input.offset = packet.len() - remaining.len();
        }
        result.map(|event| event.map_or(InputStep::Advanced, InputStep::Channel)).map_err(ReceiveError::L2cap)
    }

    fn refresh_acl_deadline(&mut self, now: u64) {
        self.acl_deadline = (!self.acl.tx_idle()).then(|| deadline_after(now, ACL_PROGRESS_MS));
    }

    fn acl_stalled(&mut self, now: u64, sent: Option<Traffic>, allow_new_media: bool) -> bool {
        fn stalled(deadline: &mut Option<u64>, now: u64, pending: bool, advanced: bool) -> bool {
            if !pending {
                *deadline = None;
            } else if advanced || deadline.is_none() {
                *deadline = Some(deadline_after(now, ACL_PROGRESS_MS));
            }
            deadline.is_some_and(|deadline| now >= deadline)
        }

        if stalled(&mut self.acl_deadline, now, !self.acl.tx_idle_with_media(allow_new_media), sent.is_some())
        {
            return true;
        }
        let eligible = self.acl.media_pending(allow_new_media);
        // A signaling hold defers checking the timer without resetting it.
        if !eligible && self.acl.media_pending(true) {
            return false;
        }
        stalled(&mut self.media_deadline, now, eligible, sent == Some(Traffic::Media))
    }

    fn discard_media(&mut self) -> bool {
        let discarded = self.acl.discard_media();
        if discarded {
            self.media_deadline = None;
        }
        discarded
    }

    fn tx_idle(&self) -> bool {
        !self.services.channels.response_pending()
            && self.services.reliable.front().is_none()
            && self.acl.tx_idle()
    }

    fn queue_reliable(&mut self) -> Result<bool, l2cap::Error> {
        let Some(((service, cid), bytes)) = self.services.reliable.front() else { return Ok(false) };
        match self.services.channels.outbound(service, bytes) {
            Ok(sdu) if sdu.cid == cid => {
                if self.acl.enqueue(Traffic::Control, sdu.cid, sdu.bytes) == Err(hci::Error::Busy) {
                    return Ok(false);
                }
            }
            Ok(_) | Err(l2cap::Error::NotOpen) => {} // The original channel closed.
            Err(error) => return Err(error),
        }
        self.services.reliable.discard_front();
        Ok(true)
    }

    fn send(&mut self, channel: Channel, bytes: &[u8]) -> Result<(), Error> {
        let service = service(channel);
        let sdu = self.services.channels.outbound(service, bytes).map_err(channel_error)?;
        if channel == Channel::Media {
            return self
                .acl
                .enqueue(Traffic::Media, sdu.cid, sdu.bytes)
                .map_err(|error| if error == hci::Error::Busy { Error::Busy } else { Error::Failed });
        }
        if bytes.len() > RECEIVE_CAPACITY {
            return Err(Error::Failed);
        }
        if self.services.reliable.push((service, sdu.cid), sdu.bytes) { Ok(()) } else { Err(Error::Busy) }
    }
}

impl Services {
    fn receive_data(
        &mut self,
        token: Token,
        sdu: Sdu<'_>,
        now: u64,
        events: &mut Events,
    ) -> Result<InputStep, ReceiveError> {
        let Some(l2cap::Event::Data { service, bytes }) =
            self.channels.inbound(sdu).map_err(ReceiveError::L2cap)?
        else {
            return Ok(InputStep::Advanced);
        };
        match service {
            Service::Sdp => {
                let event = l2cap::Event::Data { service, bytes };
                return Ok(match self.discovery.on_channel(&mut self.channels, event, now) {
                    Ok(Some(sink)) => InputStep::Discovery(Ok(sink)),
                    Ok(None) => InputStep::Advanced,
                    Err(error) => InputStep::Discovery(Err(error)),
                });
            }
            Service::SdpServer => {
                let mut output = [0; MAX_RESPONSE];
                let Some(mtu) = self.channels.peer_mtu(Service::SdpServer) else {
                    return Ok(InputStep::Advanced);
                };
                let Some(reply) = self.sdp_server.respond(bytes, mtu, &mut output) else {
                    return Ok(InputStep::Advanced);
                };
                let sent = self
                    .channels
                    .outbound(Service::SdpServer, reply)
                    .is_ok_and(|reply| self.reliable.push((Service::SdpServer, reply.cid), reply.bytes));
                if !sent {
                    return Err(ReceiveError::QueueFull);
                }
            }
            _ => {
                if let Some(channel) = profile_channel(service)
                    && !events.sdu(token, channel, bytes)
                {
                    return Err(ReceiveError::QueueFull);
                }
            }
        }
        Ok(InputStep::Advanced)
    }
}

impl Radio for Native {
    fn now_ms(&self) -> u64 {
        self.now
    }

    fn bonds_pending(&self) -> bool {
        Native::bonds_pending(self)
    }

    fn request(&mut self, request: Request<'_>) -> Result<(), Error> {
        if self.fault {
            return Err(Error::Failed);
        }
        let now = self.now;
        match request {
            Request::Inquiry(token) => self.gap.inquiry(token, now).map_err(gap_error),
            Request::CancelInquiry(token) => {
                let events = &mut self.events;
                self.gap
                    .cancel_inquiry(token, now, |event| {
                        if let gap::Event::InquiryComplete(token) = event {
                            events.post(Event::InquiryComplete(token));
                        }
                    })
                    .map_err(gap_error)
            }
            Request::RemoteName { token, addr } => self.gap.remote_name(token, addr, now).map_err(gap_error),
            Request::Connect { token, addr } => self.gap.connect(token, addr, now).map_err(gap_error),
            Request::Disconnect(token) => self.close_link(token),
            Request::OpenMedia(token) => self
                .session(token)?
                .services
                .channels
                .open(Service::AvdtpMedia, DEFAULT_MTU, now)
                .map_err(channel_error),
            Request::AwaitMedia(token) => self
                .session(token)?
                .services
                .channels
                .listen(Service::AvdtpMedia, DEFAULT_MTU)
                .map_err(channel_error),
            Request::CloseMedia(token) => {
                let link = self.session(token)?;
                link.discard_media();
                link.services.channels.close(Service::AvdtpMedia, now).map_err(channel_error)
            }
            Request::OpenControl(token) => {
                let channels = &mut self.session(token)?.services.channels;
                channels.cancel_listen(Service::Avctp);
                channels.open(Service::Avctp, RECEIVE_CAPACITY as u16, now).map_err(channel_error)
            }
            Request::CloseControl(token) => {
                self.session(token)?.services.channels.close(Service::Avctp, now).map_err(channel_error)
            }
            Request::Send { token, channel, bytes } => {
                let resizing = channel == Channel::Media && self.events.media_resizes != 0;
                let link = self.session(token)?;
                if resizing { Err(Error::Busy) } else { link.send(channel, bytes) }
            }
            Request::Forget(addr) => {
                self.forget_bonds(addr);
                if let Some((token, target)) = self.gap.link_target()
                    && addr.is_none_or(|addr| addr == target)
                {
                    return self.disconnect(token);
                }
                Ok(())
            }
            Request::Shutdown => {
                self.shutting_down = true;
                if let Some(token) = self.gap.link_token() {
                    self.close_link(token)
                } else {
                    self.gap.shutdown().map_err(gap_error)
                }
            }
        }
    }

    fn discard_media(&mut self, token: Token) -> usize {
        usize::from(self.session(token).is_ok_and(Link::discard_media))
    }

    fn control_mtu(&self, token: Token) -> Option<u16> {
        let link = self.link.as_ref().filter(|link| link.token == token && link.closing == Close::Open)?;
        link.services.channels.peer_mtu(Service::Avctp)
    }

    fn next_event<'a>(&mut self, buffer: &'a mut [u8]) -> Option<Event<'a>> {
        if self.events.full {
            self.controller_fault(Failure::Queues);
        }
        self.events.next(buffer)
    }

    fn bond(&self, index: usize) -> Option<Bond<'_>> {
        let bond = self.bonds.get(index)?.as_ref()?;
        Some(Bond { addr: bond.addr, name: bond.name.get() })
    }
}

fn capture(
    event: gap::Event<'_, Token>,
    events: &mut Events,
    names: &mut PeerNames,
    update: &mut Option<GapUpdate>,
) {
    match event {
        gap::Event::Connected { token, addr, handle } => {
            *update = Some(GapUpdate::Connected { token, addr, handle })
        }
        gap::Event::LinkClosed(token) => *update = Some(GapUpdate::Closed(token)),
        gap::Event::ControllerStopped => events.post(Event::ShutdownComplete),
        gap::Event::ControllerFault => *update = Some(GapUpdate::Fault(Failure::Controller)),
        gap::Event::CommandStalled(stall) => *update = Some(GapUpdate::Fault(Failure::CommandStalled(stall))),
        gap::Event::InquiryComplete(token) => events.post(Event::InquiryComplete(token)),
        gap::Event::InquiryResult { token, addr, cod, name } => {
            let can_append = events.pending.free() > RESERVED_EVENTS;
            // Each peer has at most one queued result per scan.
            let queued = events.pending.iter_slots_mut().find_map(|event| match event {
                Incoming::Inquiry { token: scan, addr: peer, cod, name }
                    if *scan == token && *peer == addr =>
                {
                    Some((cod, name))
                }
                _ => None,
            });
            if !can_append && queued.is_none() {
                return;
            }
            let name = match name {
                gap::InquiryName::Shortened(prefix)
                    if queued.as_ref().is_none_or(|(_, queued_name)| queued_name.len == 0) =>
                {
                    let prefix = Name::new(prefix);
                    if !names.get(addr).get().starts_with(prefix.get()) {
                        names.remember(addr, prefix);
                    }
                    // An empty UART name prompts the player to request the full name.
                    Name::EMPTY
                }
                gap::InquiryName::Shortened(_) | gap::InquiryName::Unknown => Name::EMPTY,
                gap::InquiryName::Complete(name) => {
                    let name = Name::new(name);
                    names.remember(addr, name);
                    name
                }
            };
            if let Some((queued_cod, queued_name)) = queued {
                *queued_cod = cod;
                if name.len != 0 {
                    *queued_name = name;
                }
            } else {
                events.push(Incoming::Inquiry { token, addr, cod, name });
            }
        }
        gap::Event::RemoteName { token, addr, name } => {
            let name = if name.is_empty() {
                names.get(addr)
            } else {
                let name = Name::new(name);
                names.remember(addr, name);
                *update = Some(GapUpdate::Renamed { addr, name });
                name
            };
            events.push(Incoming::Name(token, name));
        }
    }
}

fn gap_error(error: gap::Error) -> Error {
    if error == gap::Error::Busy { Error::Busy } else { Error::Failed }
}

fn channel_error(error: l2cap::Error) -> Error {
    if error == l2cap::Error::Busy { Error::Busy } else { Error::Failed }
}

fn profile_channel(service: Service) -> Option<Channel> {
    match service {
        Service::AvdtpSignaling => Some(Channel::Signaling),
        Service::AvdtpMedia => None,
        Service::Avctp => Some(Channel::Control),
        Service::Sdp | Service::SdpServer => None,
    }
}

fn service(channel: Channel) -> Service {
    match channel {
        Channel::Signaling => Service::AvdtpSignaling,
        Channel::Media => Service::AvdtpMedia,
        Channel::Control => Service::Avctp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_channel(source: &mut Channels, peer: &mut Channels, service: Service) {
        source.open(service, DEFAULT_MTU, 0).unwrap();
        peer.listen(service, DEFAULT_MTU).unwrap();
        finish_channel_setup(source, peer, service);
    }

    fn finish_channel_setup(source: &mut Channels, peer: &mut Channels, service: Service) {
        for _ in 0..8 {
            source.send_signaling(0, |sdu| {
                let mut bytes = sdu.bytes;
                peer.receive_signaling(&mut bytes, 0).unwrap();
                true
            });
            peer.send_signaling(0, |sdu| {
                let mut bytes = sdu.bytes;
                source.receive_signaling(&mut bytes, 0).unwrap();
                true
            });
        }
        assert!(source.receive_mtu(service).is_some());
    }

    fn media_link() -> (Native, Channels, Token) {
        let seed = RtpSeed { sequence: 7, timestamp: 100, ssrc: 1 };
        let mut radio = Native::new(256, seed).unwrap();
        let token = Token(1);
        let handle = Handle::new(1).unwrap();
        let link = &mut radio.link.link;
        link.token = token;
        link.acl.reset_for_connection(hci::Buffers::new(64, 3).unwrap(), handle);
        let mut peer = Channels::new();
        open_channel(&mut link.services.channels, &mut peer, Service::AvdtpSignaling);
        open_channel(&mut link.services.channels, &mut peer, Service::AvdtpMedia);
        radio.link.active = true;
        (radio, peer, token)
    }

    /// 2026-11-30. A peer could not open AVCTP during initial SDP discovery.
    #[test]
    fn regress_accepts_peer_control_during_sdp_discovery() {
        let seed = RtpSeed { sequence: 7, timestamp: 100, ssrc: 1 };
        let mut radio = Native::new(256, seed).unwrap();
        let token = Token(1);
        let handle = Handle::new(1).unwrap();
        radio.link.open(token, handle, hci::Buffers::new(64, 3).unwrap(), 256, 0).unwrap();

        let mut peer = Channels::new();
        peer.listen(Service::SdpServer, DEFAULT_MTU).unwrap();
        peer.open(Service::Avctp, 128, 0).unwrap();
        finish_channel_setup(&mut peer, &mut radio.session(token).unwrap().services.channels, Service::Avctp);
        assert_eq!(radio.control_mtu(token), Some(128));
        assert_eq!(radio.request(Request::OpenControl(token)), Err(Error::Busy));
        assert_eq!(radio.control_mtu(token), Some(128));
    }

    /// 2026-11-30. A crossed AVRCP open left no foreground deadline for
    /// another attempt while the audio link remained active.
    #[test]
    fn regress_avrcp_collision_wakes_the_runtime_for_the_retry() {
        let (mut radio, _, token) = media_link();
        radio.request(Request::OpenControl(token)).unwrap();
        let opens = core::cell::Cell::new([None, None]);
        let mut observe = |packet: Transmit<'_>| {
            if let Transmit::Acl(bytes) = packet
                && bytes.get(6..9) == Some(&[1, 0, 2])
            {
                let [first, second] = opens.get();
                assert!(second.is_none());
                let request = Some((bytes[9], bytes[14]));
                opens.set(if first.is_some() { [first, request] } else { [request, None] });
            }
            true
        };
        radio.poll(&mut observe);
        let (id, old_cid) = opens.get()[0].unwrap();
        receive_l2cap(&mut radio, SIGNAL_CID, &[2, 37, 4, 0, 0x17, 0, 0x70, 0]);
        receive_l2cap(&mut radio, SIGNAL_CID, &[3, id, 8, 0, 0, 0, old_cid, 0, 4, 0, 0, 0]);
        radio.poll(&mut observe);
        assert_eq!(radio.next_event(&mut [0; RECEIVE_CAPACITY]), None);
        let retry = radio.next_deadline().unwrap();
        assert!((100..=1_000).contains(&retry));
        radio.set_time(retry - 1);
        radio.poll(&mut observe);
        assert_eq!(opens.get()[1], None);
        radio.set_time(retry);
        radio.poll(observe);
        let (new_id, new_cid) = opens.get()[1].unwrap();
        assert_ne!(new_id, id);
        assert_ne!(new_cid, old_cid);
        assert!(radio.media_open());
    }

    #[test]
    fn retained_control_credit_cannot_hide_stalled_media() {
        let (mut radio, _, token) = media_link();
        radio.gap = Gap::new(0xcc10, 1);
        assert!(radio.gap.send(0, |command| command == hci::READ_BUFFER_SIZE));
        radio.receive(Receive::Event(&[0x0e, 11, 1, 5, 0x10, 0, 64, 0, 0, 2, 0, 0, 0])).unwrap();
        let link = radio.link.as_mut().unwrap();
        link.acl.reset_for_connection(hci::Buffers::new(64, 2).unwrap(), Handle::new(1).unwrap());
        let control = Request::Send { token, channel: Channel::Signaling, bytes: b"control" };
        let mut send = |packet: Transmit<'_>| {
            let Transmit::Acl(bytes) = packet else { return false };
            assert_eq!(&bytes[8..], b"control");
            true
        };
        radio.request(control).unwrap();
        radio.poll(&mut send); // The controller keeps one fragment outstanding.
        assert_eq!(radio.link.as_ref().unwrap().acl.available_credits(), 1);
        radio.request(Request::Send { token, channel: Channel::Media, bytes: b"queued audio" }).unwrap();
        radio.poll(&mut send);

        for elapsed in (1_000..=5_000).step_by(1_000) {
            radio.set_time(elapsed);
            radio.request(control).unwrap();
            radio.poll(&mut send);
            assert_eq!(radio.link.as_ref().unwrap().acl.available_credits(), 0);
            radio.receive(Receive::Event(&[0x13, 5, 1, 1, 0, 1, 0])).unwrap();
            if elapsed < 5_000 {
                assert_eq!(radio.take_failure(), None);
            }
        }
        assert_eq!(radio.take_failure(), Some(Failure::AclStalled));
    }

    /// 2026-11-29. A peer L2CAP disconnect left an unstarted media PDU
    /// eligible for transmission after its channel closed.
    #[test]
    fn regress_peer_media_close_discards_unsent_acl() {
        let (mut radio, mut peer, token) = media_link();
        radio.request(Request::Send { token, channel: Channel::Media, bytes: b"queued audio" }).unwrap();

        peer_closes_channel(&mut radio, &mut peer, Service::AvdtpMedia);
        let mut disconnect_responses = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[6..9], &[1, 0, 7], "ACL output must be the L2CAP disconnect response");
                disconnect_responses += 1;
            }
            true
        });
        assert_eq!(disconnect_responses, 1);
        assert_eq!(radio.next_event(&mut [0; RECEIVE_CAPACITY]), Some(Event::MediaClosed(token)));
        assert!(!radio.media_open());
    }

    /// 2026-11-30. A peer MTU reduction could send queued audio larger than
    /// the new L2CAP limit after acknowledging that limit.
    #[test]
    fn regress_peer_media_mtu_reduction_discards_old_acl_packet() {
        let (mut radio, peer, token) = media_link();
        radio.request(Request::Send { token, channel: Channel::Media, bytes: &[0xa5; 80] }).unwrap();

        peer_requests_mtu(&mut radio, &peer, Service::AvdtpMedia, 48);
        let mut replies = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[6..10], &[1, 0, 5, 23], "expected only the Configuration Response");
                replies += 1;
            }
            true
        });
        assert_eq!(replies, 1);
        let audio = Request::Send { token, channel: Channel::Media, bytes: &[0x5a; 48] };
        assert_eq!(radio.request(audio), Err(Error::Busy));
        assert_eq!(
            radio.next_event(&mut [0; RECEIVE_CAPACITY]),
            Some(Event::MediaMtuChanged { token, peer_mtu: 48, discarded: true })
        );
        assert_eq!(radio.request(audio), Ok(()));
        assert!(radio.media_open());
    }

    /// 2026-11-30. A peer AVRCP disconnect left a staged reply eligible
    /// for transmission when HCI output resumed.
    #[test]
    fn regress_peer_control_close_discards_unsent_acl() {
        let (mut radio, mut peer, token) = media_link();
        open_channel(&mut radio.link.as_mut().unwrap().services.channels, &mut peer, Service::Avctp);
        radio.request(Request::Send { token, channel: Channel::Control, bytes: b"queued reply" }).unwrap();
        radio.poll(|_| false);
        assert!(radio.link.as_ref().unwrap().services.reliable.front().is_none());

        peer_closes_channel(&mut radio, &mut peer, Service::Avctp);
        radio.request(Request::Send { token, channel: Channel::Media, bytes: b"audio" }).unwrap();
        let mut sent = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                if sent == 0 {
                    assert_eq!(&bytes[6..9], &[1, 0, 7]); // L2CAP Disconnect Response.
                } else {
                    assert_eq!(&bytes[8..], b"audio");
                }
                sent += 1;
            }
            true
        });
        assert_eq!(sent, 2);
        assert_eq!(radio.next_event(&mut [0; RECEIVE_CAPACITY]), Some(Event::ControlClosed(token)));
        assert!(radio.media_open());
    }

    /// 2026-11-30. A smaller AVCTP MTU could send an oversized reply from
    /// ACL staging or abort the whole link when the reply was still queued.
    #[test]
    fn regress_peer_control_mtu_retires_oversized_replies_without_losing_audio() {
        for staged in [false, true] {
            let (mut radio, mut peer, token) = media_link();
            open_channel(&mut radio.link.as_mut().unwrap().services.channels, &mut peer, Service::Avctp);
            let reply = Request::Send { token, channel: Channel::Control, bytes: &[0xa5; 80] };
            radio.request(reply).unwrap();
            if staged {
                radio.poll(|_| false);
                assert!(radio.link.as_ref().unwrap().services.reliable.front().is_none());
            }

            peer_requests_mtu(&mut radio, &peer, Service::Avctp, 48);
            let mut expected = [5, 6].into_iter(); // Configuration Response, then Disconnect Request.
            radio.poll(|packet| {
                if let Transmit::Acl(bytes) = packet {
                    assert_eq!(&bytes[6..8], &[1, 0]);
                    assert_eq!(Some(bytes[8]), expected.next());
                }
                true
            });
            assert_eq!(expected.next(), None);
            assert_eq!(radio.take_failure(), None);
            assert_eq!(radio.request(reply), Err(Error::Failed));
            assert!(radio.media_open());
            let audio = Request::Send { token, channel: Channel::Media, bytes: b"audio" };
            assert_eq!(radio.request(audio), Ok(()));
        }
    }

    #[test]
    fn control_mtu_change_finishes_the_started_pdu_and_keeps_a_reply_that_fits() {
        let (mut radio, mut peer, token) = media_link();
        open_channel(&mut radio.link.as_mut().unwrap().services.channels, &mut peer, Service::Avctp);
        let started = [0xa5; 80];
        radio.request(Request::Send { token, channel: Channel::Control, bytes: &started }).unwrap();
        let mut accepted = false;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet
                && !accepted
            {
                assert_eq!(&bytes[8..], &started[..60]);
                accepted = true;
                return true;
            }
            false
        });
        assert!(accepted);

        let reply = [0x5a; 48];
        radio.request(Request::Send { token, channel: Channel::Control, bytes: &reply }).unwrap();
        peer_requests_mtu(&mut radio, &peer, Service::Avctp, 48);
        let mut sent = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                match sent {
                    0 => {
                        assert_eq!(&bytes[..4], &[1, 0x10, 20, 0]);
                        assert_eq!(&bytes[4..], &started[60..]);
                    }
                    1 => assert_eq!(&bytes[6..10], &[1, 0, 5, 23]),
                    _ => panic!("the first two replies exhaust the remaining credits"),
                }
                sent += 1;
            }
            true
        });
        assert_eq!(sent, 2);
        assert_eq!(radio.control_mtu(token), Some(48));
        radio.receive(Receive::Event(&[0x13, 5, 1, 1, 0, 3, 0])).unwrap();
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[8..], &reply);
                sent += 1;
            }
            true
        });
        assert_eq!(sent, 3);
        assert_eq!(radio.take_failure(), None);
    }

    fn peer_requests_mtu(radio: &mut Native, peer: &Channels, service: Service, mtu: u16) {
        let [lo, hi] = peer.outbound(service, &[]).unwrap().cid.to_le_bytes();
        let [mtu_lo, mtu_hi] = mtu.to_le_bytes();
        let configure = [4, 23, 8, 0, lo, hi, 0, 0, 1, 2, mtu_lo, mtu_hi];
        receive_l2cap(radio, SIGNAL_CID, &configure);
    }

    fn receive_l2cap(radio: &mut Native, cid: u16, payload: &[u8]) {
        let mut packet = [0; MAX_ACL_PACKET];
        packet[..2].copy_from_slice(&[1, 0x20]);
        packet[2..4].copy_from_slice(&((4 + payload.len()) as u16).to_le_bytes());
        packet[4..6].copy_from_slice(&(payload.len() as u16).to_le_bytes());
        packet[6..8].copy_from_slice(&cid.to_le_bytes());
        let end = 8 + payload.len();
        packet[8..end].copy_from_slice(payload);
        radio.receive(Receive::Acl(&packet[..end])).unwrap();
    }

    /// 2026-11-30. A staged SDP attribute response could exceed a newly
    /// accepted L2CAP MTU. The peer can retry discovery on a fresh channel.
    #[test]
    fn regress_peer_sdp_mtu_retires_the_staged_reply_and_rearms_discovery() {
        let (mut radio, mut peer, token) = media_link();
        let service = Service::SdpServer;
        radio.link.as_mut().unwrap().services.channels.listen(service, DEFAULT_MTU).unwrap();
        peer.open(service, 64, 0).unwrap();
        finish_channel_setup(&mut peer, &mut radio.link.as_mut().unwrap().services.channels, service);
        let request = [4, 0, 42, 0, 14, 0, 1, 0, 0, 2, 0, 0x35, 5, 0x0a, 0, 0, 0xff, 0xff, 0];
        receive_l2cap(&mut radio, peer.outbound(service, &[]).unwrap().cid, &request);
        radio.poll(|_| false);
        let link = radio.link.as_ref().unwrap();
        let peer_cid = link.services.channels.outbound(service, &[]).unwrap().cid;
        assert!(link.acl.oversized_unstarted_control(peer_cid, 48));

        peer_requests_mtu(&mut radio, &peer, service, 48);
        let mut expected = [5, 6].into_iter();
        let mut disconnect = [0; 8];
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[6..8], &[1, 0]);
                assert_eq!(Some(bytes[8]), expected.next());
                if bytes[8] == 6 {
                    disconnect.copy_from_slice(&bytes[8..]);
                }
            }
            true
        });
        assert_eq!(expected.next(), None);
        assert!(matches!(
            peer.receive_signaling(&mut disconnect.as_slice(), 0),
            Ok(Some(l2cap::Event::Closed { reason: l2cap::Closed::Peer, .. }))
        ));
        assert!(peer.send_signaling(0, |sdu| {
            receive_l2cap(&mut radio, sdu.cid, sdu.bytes);
            true
        }));
        radio.poll(|_| false);

        peer.open(service, 48, 0).unwrap();
        finish_channel_setup(&mut peer, &mut radio.link.as_mut().unwrap().services.channels, service);
        receive_l2cap(&mut radio, peer.outbound(service, &[]).unwrap().cid, &request);
        let mut replies = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[8..11], &[5, 0, 42]);
                assert_eq!(bytes.len() - 8, 48);
                replies += 1;
            }
            true
        });
        assert_eq!(replies, 1);
        assert_eq!(radio.take_failure(), None);
        assert!(radio.media_open());
        assert_eq!(radio.request(Request::Send { token, channel: Channel::Media, bytes: b"audio" }), Ok(()));
        radio.receive(Receive::Event(&[0x13, 5, 1, 1, 0, 3, 0])).unwrap();
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[8..], b"audio");
                replies += 1;
            }
            true
        });
        assert_eq!(replies, 2);
    }

    #[test]
    fn peer_control_close_finishes_a_started_acl_pdu() {
        let (mut radio, mut peer, token) = media_link();
        open_channel(&mut radio.link.as_mut().unwrap().services.channels, &mut peer, Service::Avctp);
        let reply = [0x45; 70];
        radio.request(Request::Send { token, channel: Channel::Control, bytes: &reply }).unwrap();
        let mut sending_first = true;
        radio.poll(|packet| {
            if sending_first && let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[8..], &reply[..60]);
                sending_first = false;
                return true;
            }
            false
        });
        assert!(!sending_first);

        peer_closes_channel(&mut radio, &mut peer, Service::Avctp);
        let mut sent = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                if sent == 0 {
                    assert_eq!(&bytes[..4], &[1, 0x10, 10, 0]);
                    assert_eq!(&bytes[4..], &reply[60..]);
                } else {
                    assert_eq!(&bytes[6..9], &[1, 0, 7]);
                }
                sent += 1;
            }
            true
        });
        assert_eq!(sent, 2);
    }

    fn peer_closes_channel(radio: &mut Native, peer: &mut Channels, service: Service) {
        peer.close(service, 0).unwrap();
        assert!(peer.send_signaling(0, |sdu| {
            let mut packet = [1, 0x20, 12, 0, 8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            packet[8..].copy_from_slice(sdu.bytes);
            radio.receive(Receive::Acl(&packet)).unwrap();
            true
        }));
    }

    /// 2026-11-30. Link teardown left a peer's staged L2CAP Disconnect
    /// Response behind when an earlier control PDU occupied the ACL slot.
    #[test]
    fn regress_draining_link_retries_the_staged_disconnect_response() {
        let (mut radio, mut peer, token) = media_link();
        let echo = [1, 0x20, 9, 0, 5, 0, 1, 0, 8, 0x61, 1, 0, 0xa5];
        radio.receive(Receive::Acl(&echo)).unwrap();
        radio.poll(|_| false); // The response to Echo occupies the ACL control slot.
        peer_closes_channel(&mut radio, &mut peer, Service::AvdtpMedia);
        radio.poll(|_| false);
        assert_eq!(radio.next_event(&mut [0; RECEIVE_CAPACITY]), Some(Event::MediaClosed(token)));
        radio.request(Request::Disconnect(token)).unwrap();

        let mut replies = [9, 7].into_iter();
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(bytes[6], SIGNAL_CID as u8);
                assert_eq!(Some(bytes[8]), replies.next());
            }
            true
        });
        assert_eq!(replies.next(), None); // Echo Response, then Disconnect Response.
    }

    /// 2026-11-30. AVDTP data could reach the profile before an earlier
    /// L2CAP channel transition in the same controller burst.
    #[test]
    fn regress_profile_data_follows_earlier_l2cap_channel_events() {
        let (mut radio, mut peer, token) = media_link();
        let start = [0x60, 7, 4];
        let sdu = peer.outbound(Service::AvdtpSignaling, &start).unwrap();
        let [lo, hi] = sdu.cid.to_le_bytes();
        let mut acl = [1, 0x20, 7, 0, 3, 0, lo, hi, 0, 0, 0];
        acl[8..].copy_from_slice(sdu.bytes);

        for _ in 0..3 {
            radio.receive(Receive::Acl(&acl)).unwrap();
        }
        peer_closes_channel(&mut radio, &mut peer, Service::AvdtpMedia);
        radio.receive(Receive::Acl(&acl)).unwrap();
        radio.poll(|_| true);
        assert!(!radio.has_input_work());

        let mut buffer = [0; RECEIVE_CAPACITY];
        let command = Some(Event::Sdu { token, channel: Channel::Signaling, bytes: &start });
        for _ in 0..3 {
            assert_eq!(radio.next_event(&mut buffer), command);
        }
        assert_eq!(radio.next_event(&mut buffer), Some(Event::MediaClosed(token)));
        assert_eq!(radio.next_event(&mut buffer), None);
        assert!(radio.has_input_work());
        radio.poll(|_| true);
        assert_eq!(radio.next_event(&mut buffer), command);
        assert_eq!(radio.next_event(&mut buffer), None);
    }

    /// 2026-11-30. A full profile queue made the inbox discard the last
    /// packet of a normal controller burst and fault the connection.
    #[test]
    fn regress_hci_inbox_defers_acl_until_profile_room_is_available() {
        use core::num::NonZeroU32;

        use crate::avdtp::{Endpoint, Seid};
        use crate::classic::inbox::Inbox;
        use crate::module::Module;
        use crate::radio_controller::service::{self, Progress};

        let (mut radio, mut peer, token) = media_link();
        let channels = &mut radio.link.as_mut().unwrap().services.channels;
        open_channel(channels, &mut peer, Service::Avctp);
        let endpoint = Endpoint {
            seid: Seid::new(1).unwrap(),
            sample_rate: 48_000,
            channels: 2,
            preferred_bitpool: 53,
            media_mtu: 672,
            timeout_ms: 3_000,
        };
        let mut module = Module::new(endpoint, 256, radio.seed).unwrap();
        *module.radio_mut() = radio;
        let inbox = Inbox::new();
        let sdu = peer.outbound(Service::Avctp, &[]).unwrap();
        let [cid_lo, cid_hi] = sdu.cid.to_le_bytes();
        let unit_info = |label| [label, 0x11, 0x0e, 1, 0xff, 0x30, 7, 0xff, 0xff, 0xff, 0xff];
        for label in 0..4 {
            let mut acl = [0; 19];
            acl[..8].copy_from_slice(&[1, 0x20, 15, 0, 11, 0, cid_lo, cid_hi]);
            acl[8..].copy_from_slice(&unit_info(label << 4));
            inbox.enqueue(Receive::Acl(&acl)).unwrap();
        }

        let mut progress = Progress::default();
        let budget = NonZeroU32::new(2).unwrap();
        assert_eq!(
            service::poll(&inbox, &mut module, 0, budget, || panic!("inbox waiting"), &mut progress),
            Ok(true)
        );
        assert_eq!(progress.inbound_packets, 3);
        assert!(inbox.needs_service());

        let mut buffer = [0; RECEIVE_CAPACITY];
        let next_control = |module: &mut Module, buffer: &mut [u8], label| {
            assert_eq!(
                module.radio_mut().next_event(buffer),
                Some(Event::Sdu { token, channel: Channel::Control, bytes: &unit_info(label) })
            );
        };
        next_control(&mut module, &mut buffer, 0x00);
        assert_eq!(inbox.drain_one(&mut module, 1), Ok(true));
        assert!(!inbox.needs_service());
        inbox.enqueue(Receive::Event(&[0xff, 0])).unwrap();
        assert_eq!(inbox.drain_one(&mut module, 1), Ok(true));
        assert!(!module.radio_mut().requires_reset());
        for label in [0x10, 0x20, 0x30] {
            next_control(&mut module, &mut buffer, label);
        }
        assert_eq!(module.radio_mut().next_event(&mut buffer), None);
    }

    /// 2026-11-30. A full HCI inbox of L2CAP requests overflowed the two
    /// signaling slots before the foreground could process any of them.
    #[test]
    fn regress_controller_yields_after_a_full_signaling_burst() {
        use core::num::NonZeroU32;

        use crate::avdtp::{Endpoint, Seid};
        use crate::classic::inbox::{Inbox, PACKETS};
        use crate::module::Module;
        use crate::radio_controller::service::{self, Progress};

        let (mut radio, _, _) = media_link();
        let acl = &mut radio.link.as_mut().unwrap().acl;
        // Start with all three controller credits in use.
        for _ in 0..3 {
            acl.enqueue(Traffic::Control, SIGNAL_CID, &[]).unwrap();
            assert_eq!(acl.send_next(&mut [0; 8], &mut |_| true), Ok(true));
        }
        let endpoint = Endpoint {
            seid: Seid::new(1).unwrap(),
            sample_rate: 48_000,
            channels: 2,
            preferred_bitpool: 53,
            media_mtu: 672,
            timeout_ms: 3_000,
        };
        let mut module = Module::new(endpoint, 256, radio.seed).unwrap();
        *module.radio_mut() = radio;
        let inbox = Inbox::new();
        let mut progress = Progress::default();
        let mut calls = 0;
        let budget = NonZeroU32::new(2).unwrap();
        assert_eq!(
            service::poll(
                &inbox,
                &mut module,
                0,
                budget,
                || {
                    calls += 1;
                    assert_eq!(calls, 1, "foreground must service the first burst");
                    for id in 1..=PACKETS as u8 {
                        inbox.enqueue(Receive::Acl(&[1, 0x20, 9, 0, 5, 0, 1, 0, 8, id, 1, 0, id])).unwrap();
                    }
                    1
                },
                &mut progress
            ),
            Ok(true)
        );
        assert_eq!(progress.inbound_packets, PACKETS as u32);
        assert!(!inbox.needs_service());

        // The next pass can run the worker to regain credits even though
        // the foreground has yet to remove any of the signaling requests.
        let completed = [0x13, 5, 1, 1, 0, 3, 0];
        assert_eq!(
            service::poll(
                &inbox,
                &mut module,
                1,
                budget,
                || {
                    inbox.enqueue(Receive::Event(&completed)).unwrap();
                    0
                },
                &mut progress
            ),
            Ok(false)
        );
        assert_eq!(progress.worker_steps, 1);

        let mut reply = 1;
        let mut send = |packet: Transmit<'_>| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[8..], &[9, reply, 1, 0, reply]);
                reply += 1;
            }
            true
        };
        let radio = module.radio_mut();
        radio.poll(&mut send);
        // The model exposes three controller credits.
        radio.receive(Receive::Event(&completed)).unwrap();
        radio.poll(&mut send);
        assert_eq!(reply, PACKETS as u8 + 1);
        assert!(!radio.requires_reset());
        assert_eq!(radio.take_failure(), None);
    }

    /// 2026-11-30. A credit completion queued behind a deferred ACL packet
    /// could never reach the radio that needed the credit to make room.
    #[test]
    fn regress_credit_completion_unblocks_deferred_acl() {
        use crate::avdtp::{Endpoint, Seid};
        use crate::classic::inbox::Inbox;
        use crate::module::Module;

        let (mut radio, _, _) = media_link();
        let acl = &mut radio.link.as_mut().unwrap().acl;
        for _ in 0..3 {
            acl.enqueue(Traffic::Control, SIGNAL_CID, &[]).unwrap();
            assert_eq!(acl.send_next(&mut [0; 8], &mut |_| true), Ok(true));
        }
        let request = |id| [1, 0x20, 9, 0, 5, 0, 1, 0, 8, id, 1, 0, id];
        let mut id = 1;
        for _ in 0..16 {
            if radio.input_full() {
                break;
            }
            radio.receive(Receive::Acl(&request(id))).unwrap();
            radio.poll(|packet| {
                assert!(matches!(packet, Transmit::Command(_)), "no ACL credits");
                false
            });
            id += 1;
        }
        assert!(radio.input_full());

        let endpoint = Endpoint {
            seid: Seid::new(1).unwrap(),
            sample_rate: 48_000,
            channels: 2,
            preferred_bitpool: 53,
            media_mtu: 672,
            timeout_ms: 3_000,
        };
        let mut module = Module::new(endpoint, 256, radio.seed).unwrap();
        *module.radio_mut() = radio;
        let inbox = Inbox::new();
        for id in [id, id + 1] {
            inbox.enqueue(Receive::Acl(&request(id))).unwrap();
        }
        assert!(inbox.needs_service());
        assert!(!inbox.runnable(&module));
        let completed = |count| [0x13, 5, 1, 1, 0, count, 0];
        inbox.enqueue(Receive::Event(&completed(3))).unwrap();
        assert!(inbox.runnable(&module));
        assert_eq!(inbox.drain_one(&mut module, 1), Ok(true));
        assert!(!inbox.runnable(&module));
        assert_eq!(inbox.drain_one(&mut module, 1), Ok(false));
        assert!(inbox.needs_service());

        let mut expected = 1;
        for now in 2..=9 {
            let mut sent = 0;
            module.radio_mut().poll(|packet| {
                let Transmit::Acl(bytes) = packet else { return false };
                assert_eq!(&bytes[8..], &[9, expected, 1, 0, expected]);
                expected += 1;
                sent += 1;
                true
            });
            while inbox.drain_one(&mut module, now).unwrap() {}
            module.receive_hci(now, Receive::Event(&completed(sent))).unwrap();
        }
        assert_eq!(expected, id + 2);
        assert!(!inbox.needs_service());
        assert_eq!(module.radio_mut().take_failure(), None);
    }

    /// 2026-11-29. The first transport poll could send queued audio
    /// before the profile serviced an inbound AVDTP Suspend.
    #[test]
    fn regress_pending_avdtp_signaling_holds_new_media() {
        let (mut radio, _, token) = media_link();
        radio.request(Request::Send { token, channel: Channel::Media, bytes: b"queued audio" }).unwrap();
        let suspend = [0x60, 9, 4];
        let start = [0x70, 7, 4];
        assert!(radio.events.sdu(token, Channel::Signaling, &suspend));
        assert!(radio.events.sdu(token, Channel::Signaling, &start));
        assert!(radio.events.sdu(token, Channel::Control, b"AVRCP"));

        let link = radio.link.as_mut().unwrap();
        link.acl_deadline = Some(1);
        link.media_deadline = Some(1);
        assert!(!link.acl_stalled(2, None, false));
        assert_eq!(link.acl_deadline, None);
        assert_eq!(link.media_deadline, Some(1));

        let reply = [0x52, 8];
        radio.request(Request::Send { token, channel: Channel::Signaling, bytes: &reply }).unwrap();
        let mut control_sent = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[8..], &reply);
                control_sent += 1;
            }
            true
        });
        assert_eq!(control_sent, 1);

        let mut buffer = [0; RECEIVE_CAPACITY];
        assert_eq!(
            radio.next_event(&mut buffer),
            Some(Event::Sdu { token, channel: Channel::Signaling, bytes: &suspend })
        );
        radio.poll(|packet| {
            assert!(!matches!(packet, Transmit::Acl(_)));
            true
        });
        assert_eq!(
            radio.next_event(&mut buffer),
            Some(Event::Sdu { token, channel: Channel::Signaling, bytes: &start })
        );
        let mut media_sent = 0;
        radio.poll(|packet| {
            if let Transmit::Acl(bytes) = packet {
                assert_eq!(&bytes[8..], b"queued audio");
                media_sent += 1;
            }
            true
        });
        assert_eq!(media_sent, 1);
    }

    /// 2026-11-30. Temporarily holding unsent audio for inbound AVDTP
    /// signaling restarted its stall timer after every profile request.
    #[test]
    fn regress_avdtp_input_does_not_restart_the_media_stall_timer() {
        let (mut radio, _, token) = media_link();
        radio.request(Request::Send { token, channel: Channel::Media, bytes: b"stalled audio" }).unwrap();
        let link = radio.link.as_mut().unwrap();
        assert!(!link.acl_stalled(0, None, true));
        assert_eq!(radio.next_deadline(), Some(5_000));

        let discover = [0x60, 1];
        assert!(radio.events.sdu(token, Channel::Signaling, &discover));
        let link = radio.link.as_mut().unwrap();
        assert!(!link.acl_stalled(1_000, None, false));
        assert_eq!(radio.next_deadline(), None);

        assert!(radio.next_event(&mut [0; RECEIVE_CAPACITY]).is_some());
        let link = radio.link.as_mut().unwrap();
        assert!(!link.acl_stalled(1_000, Some(Traffic::Control), true));
        assert_eq!(radio.next_deadline(), Some(5_000));

        let link = radio.link.as_mut().unwrap();
        assert!(link.acl_stalled(5_000, None, true));
        assert!(link.discard_media());
        assert!(!link.acl_stalled(5_000, None, true));
        assert_eq!(radio.next_deadline(), None);
    }
}
