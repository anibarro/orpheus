//! Legacy UART backend for a single A2DP source and AVRCP control channel.

use orpheus_bt::proto::{Addr, Command, Event as Uart, LinkState};
use orpheus_bt::responder::Backend;
use orpheus_bt::transmitter::{MAX_FOUND, TrackInfo};

use crate::a2dp::SbcSource;
use crate::timer::deadline_after;
use crate::{avdtp, avrcp};

pub mod gap;
pub mod h4;
pub mod hci;
pub mod inbox;
pub mod l2cap;
pub mod native;
mod pcm;
pub mod sdp;
pub mod security;
pub mod transport;
pub use pcm::Capture;
use pcm::Pcm;
use transport::{Channel, Error, Event, Radio, Request, Token};

const CONNECT_MS: u32 = 14_000;
const INQUIRY_MS: u32 = 16_000;
const NAME_MS: u32 = 5_000;
const CLOSE_MS: u32 = 800;
const SHUTDOWN_CLOSE_MS: u32 = 300;
const SHUTDOWN_MS: u32 = 900;
const MAX_BONDS: usize = 8;
const EVENTS_PER_POLL: usize = 8;
const UART_RECORD_OVERHEAD: usize = 6; // Wire framing plus the batch's record length.
const MAX_UART_RECORD: usize = orpheus_bt::frame::MAX_RX_PARAMS + UART_RECORD_OVERHEAD;
// Each inbound event emits one full name record or a smaller bundle.
// Allow for empty-name replies plus scan, link, volume and audio followups.
pub(crate) const UART_POLL_BYTES: usize =
    (EVENTS_PER_POLL + 3) * MAX_UART_RECORD + MAX_FOUND * (UART_RECORD_OVERHEAD + 6);
pub(super) const RECEIVE_CAPACITY: usize = 515;
const MEDIA_CAPACITY: usize = 672;

enum AvrcpOperation<'a> {
    Connect { peer_mtu: usize, now: u64 },
    Receive { bytes: &'a [u8], now: u64 },
    Poll(u64),
    Volume { command: Command<'a>, now: u64 },
    Track(Option<TrackInfo<'a>>),
    Playback(avrcp::Playback),
}

pub(crate) const fn media_endpoint(mut endpoint: avdtp::Endpoint) -> avdtp::Endpoint {
    if endpoint.media_mtu > MEDIA_CAPACITY {
        endpoint.media_mtu = MEDIA_CAPACITY;
    }
    endpoint
}

struct Scan {
    token: Token,
    deadline: u64,
    phase: ScanPhase,
    results: [Option<ScanResult>; MAX_FOUND],
}

struct ScanResult {
    addr: Addr,
    named: bool,
}

impl Scan {
    fn report(&mut self, addr: Addr, named: bool) -> bool {
        // Track the first results, in the order the player's list accepts them.
        if let Some(slot) = self.results.iter_mut().find(|slot| slot.as_ref().is_none_or(|r| r.addr == addr))
        {
            let result = slot.get_or_insert(ScanResult { addr, named: false });
            if result.named && !named {
                return false;
            }
            result.named = named;
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanPhase {
    Active,
    CancelPending,
    Canceling,
}

#[derive(Clone, Copy)]
struct NameRequest {
    token: Token,
    deadline: u64,
    submitted: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Opening,
    Negotiating,
    Ready,
    Closing { notice: Notice, submitted: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Notice {
    Failed,
    Disconnected,
    Canceled,
}

#[derive(Clone, Copy)]
struct Link {
    token: Token,
    addr: Addr,
    phase: Phase,
    deadline: u64,
}

#[derive(Clone, Copy)]
enum Power {
    On,
    Closing { until: u64, deadline: u64 },
    Stopping { deadline: u64, phase: StopPhase },
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopPhase {
    RequestReset,
    AwaitReset,
    FlushBonds,
}

/// Drives the profile state machines over a supplied Classic transport.
/// Caller owns the UART responder and must poll it even with no incoming bytes.
pub struct Classic<R> {
    radio: R,
    next_token: u32,
    power: Power,
    flush_bonds_on_shutdown: bool,
    scan: Option<Scan>,
    name_queue: [Option<Addr>; MAX_FOUND],
    name_request: Option<NameRequest>,
    link: Option<Link>,
    after_close: Option<Addr>,
    audio_signaling: avdtp::Source,
    remote_control: avrcp::Session,
    control_open: bool,
    control_announced: bool,
    encoder: Option<SbcSource>,
    want_audio: bool,
    peer_suspended: bool,
    want_disconnect: bool,
    pcm: Pcm,
    pcm_packet: [u8; MEDIA_CAPACITY],
    pcm_packet_len: u16,
    pcm_packet_offset: u16,
    pcm_failed: bool,
}

impl<R: Radio> Classic<R> {
    pub fn new(radio: R, endpoint: avdtp::Endpoint) -> Option<Self> {
        let endpoint = media_endpoint(endpoint);
        let audio_signaling = avdtp::Source::new(endpoint)?;
        Some(Self::with_source(radio, endpoint, audio_signaling))
    }

    pub(crate) const fn with_source(
        radio: R,
        endpoint: avdtp::Endpoint,
        audio_signaling: avdtp::Source,
    ) -> Self {
        Self {
            radio,
            next_token: 0,
            power: Power::On,
            flush_bonds_on_shutdown: false,
            scan: None,
            name_queue: [None; MAX_FOUND],
            name_request: None,
            link: None,
            after_close: None,
            audio_signaling,
            remote_control: avrcp::Session::new(),
            control_open: false,
            control_announced: false,
            encoder: None,
            want_audio: false,
            peer_suspended: false,
            want_disconnect: false,
            pcm: Pcm::new(endpoint.sample_rate, endpoint.channels),
            pcm_packet: [0; MEDIA_CAPACITY],
            pcm_packet_len: 0,
            pcm_packet_offset: 0,
            pcm_failed: false,
        }
    }

    pub fn radio_mut(&mut self) -> &mut R {
        &mut self.radio
    }

    pub(crate) fn radio(&self) -> &R {
        &self.radio
    }

    pub(crate) fn can_service_events(&self) -> bool {
        !matches!(self.power, Power::Off)
    }

    pub(crate) fn set_shutdown_bond_flush(&mut self, enabled: bool) {
        self.flush_bonds_on_shutdown = enabled;
    }

    pub(crate) fn next_deadline(&self) -> Option<u64> {
        let shutdown = match self.power {
            Power::On => None,
            Power::Closing { until, deadline } => Some(until.min(deadline)),
            Power::Stopping { deadline, .. } => return Some(deadline),
            Power::Off => return None,
        };
        let link = self.link.filter(|link| link.phase != Phase::Ready || self.want_disconnect);
        crate::timer::earliest_deadline(&[
            shutdown,
            self.scan.as_ref().map(|scan| scan.deadline),
            self.name_request.map(|request| request.deadline),
            link.map(|link| link.deadline),
            self.audio_signaling.next_deadline(),
            self.remote_control.next_deadline(),
        ])
    }

    pub(crate) fn set_boot_sample_rate(&mut self, sample_rate: u32) -> bool {
        if !self.audio_signaling.set_boot_sample_rate(sample_rate) {
            return false;
        }
        self.pcm.set_boot_sample_rate(sample_rate);
        true
    }

    pub(crate) fn restart_profiles(&mut self) {
        self.scan = None;
        self.name_queue.fill(None);
        self.name_request = None;
        self.link = None;
        self.after_close = None;
        self.clear_profiles(&mut |_| {});
        self.remote_control = avrcp::Session::new();
        self.control_announced = false;
        self.power = Power::On;
    }

    /// Queue interleaved PCM during playback. Returns accepted samples across
    /// all channels. An incomplete channel frame stays with the caller.
    #[must_use]
    pub fn push_pcm(&mut self, pcm: &[i16]) -> usize {
        if !self.capturing() {
            return 0;
        }
        self.pcm.push(pcm)
    }

    pub(crate) fn capture(&self) -> Option<Capture> {
        self.capturing().then(|| self.pcm.capture())
    }

    pub(crate) fn sink_delay_tenths_ms(&self) -> Option<u16> {
        self.audio_signaling.sink_delay_tenths_ms()
    }

    fn capturing(&self) -> bool {
        self.want_audio && !self.pcm_failed && self.audio_signaling.state() == avdtp::State::Streaming
    }

    fn token(&mut self) -> Token {
        self.next_token = self.next_token.wrapping_add(1);
        Token(self.next_token)
    }

    fn start_inquiry(&mut self, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        if self.scan.is_some() {
            return;
        }
        if self.link.is_some() {
            emit(Uart::InquiryDone);
            return;
        }
        let token = self.token();
        if self.radio.request(Request::Inquiry(token)).is_ok() {
            self.scan = Some(Scan {
                token,
                deadline: deadline_after(now, INQUIRY_MS),
                phase: ScanPhase::Active,
                results: [const { None }; MAX_FOUND],
            });
        } else {
            emit(Uart::InquiryDone);
        }
    }

    fn stop_inquiry(&mut self, now: u64) {
        if let Some(scan) = &mut self.scan
            && scan.phase == ScanPhase::Active
        {
            scan.phase = ScanPhase::CancelPending;
            scan.deadline = deadline_after(now, CLOSE_MS);
        }
    }

    fn finish_inquiry(&mut self, emit: &mut dyn FnMut(Uart<'_>)) {
        self.scan = None;
        emit(Uart::InquiryDone);
    }

    fn remote_name(&mut self, addr: Addr, emit: &mut dyn FnMut(Uart<'_>)) {
        if self.name_queue.contains(&Some(addr)) {
            return;
        }
        if let Some(slot) = self.name_queue.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(addr);
        } else {
            emit(Uart::RemoteName { addr, name: &[] });
        }
    }

    fn finish_name(&mut self, name: &[u8], emit: &mut dyn FnMut(Uart<'_>)) {
        if let Some(addr) = self.name_queue[0].take() {
            self.name_queue.rotate_left(1);
            self.name_request = None;
            emit(Uart::RemoteName { addr, name });
        }
    }

    fn service_names(&mut self, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        let setup_pending = self.scan.is_some() || self.link.is_some_and(|link| link.phase != Phase::Ready);
        while let Some(addr) = self.name_queue[0] {
            if setup_pending && self.name_request.is_none_or(|request| !request.submitted) {
                self.name_request = None;
                return;
            }
            // A queued lookup starts its dispatch timer when it reaches the front.
            let deadline = deadline_after(now, NAME_MS);
            let request = match self.name_request {
                Some(request) => request,
                None => {
                    let request = NameRequest { token: self.token(), deadline, submitted: false };
                    self.name_request = Some(request);
                    request
                }
            };
            if now < request.deadline {
                if request.submitted {
                    return;
                }
                match self.radio.request(Request::RemoteName { token: request.token, addr }) {
                    Ok(()) => {
                        self.name_request = Some(NameRequest { submitted: true, deadline, ..request });
                        return;
                    }
                    Err(Error::Busy) => return,
                    Err(Error::Failed) => {}
                }
            }
            self.finish_name(&[], emit);
        }
    }

    fn connect(&mut self, addr: Addr, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        if let Some(pending) = self.after_close {
            if pending != addr {
                emit_link(emit, LinkState::Failed, addr);
            }
            return;
        }
        if let Some(link) = self.link {
            if matches!(link.phase, Phase::Closing { .. }) || self.want_disconnect {
                self.after_close = Some(addr);
            } else if link.addr != addr {
                emit_link(emit, LinkState::Failed, addr);
            }
            return;
        }
        self.link = Some(Link {
            token: self.token(),
            addr,
            phase: Phase::Queued,
            deadline: deadline_after(now, CONNECT_MS),
        });
        self.stop_inquiry(now);
        emit_link(emit, LinkState::Connecting, addr);
        self.start_connect(emit);
    }

    fn start_connect(&mut self, emit: &mut dyn FnMut(Uart<'_>)) {
        if let Some(link) = &mut self.link
            && link.phase == Phase::Queued
            && self.scan.is_none()
        {
            match self.radio.request(Request::Connect { token: link.token, addr: link.addr }) {
                Ok(()) => link.phase = Phase::Opening,
                Err(Error::Failed) => self.finish_link(Notice::Failed, emit),
                Err(Error::Busy) => {}
            }
        }
    }

    // Share teardown code across commands, controller events, and restart.
    #[inline(never)]
    fn clear_profiles(&mut self, emit: &mut dyn FnMut(Uart<'_>)) {
        self.clear_control(emit);
        self.remote_control.clear_playback();
        self.audio_signaling.reset();
        self.encoder = None;
        self.want_audio = false;
        self.peer_suspended = false;
        self.want_disconnect = false;
        self.pcm_failed = false;
        self.discard_audio();
    }

    fn discard_audio(&mut self) {
        self.discard_audio_with_gap(0);
    }

    pub(crate) fn discard_audio_with_gap(&mut self, missing_frames: u32) {
        let skipped_frames = (missing_frames != 0).then(|| {
            let queued_frames = self.pcm.queued().len() as u32 / u32::from(self.pcm.capture().channels());
            missing_frames.wrapping_add(queued_frames)
        });
        self.pcm.discard();
        let discarded = self.link.map_or(0, |link| self.radio.discard_media(link.token));
        self.discard_encoded_audio(discarded, skipped_frames);
    }

    fn discard_encoded_audio(&mut self, discarded: usize, skipped_frames: Option<u32>) {
        let discarded = discarded + usize::from(core::mem::take(&mut self.pcm_packet_len) != 0);
        if (discarded != 0 || skipped_frames.is_some())
            && let Some(encoder) = &mut self.encoder
        {
            encoder.discontinuity(discarded, skipped_frames.unwrap_or(0));
        }
    }

    fn clear_control(&mut self, emit: &mut dyn FnMut(Uart<'_>)) {
        if core::mem::take(&mut self.control_open) {
            self.remote_control.disconnected(&mut |event| emit(event));
            if core::mem::take(&mut self.control_announced)
                && let Some(link) = self.link
            {
                emit_link(emit, LinkState::ControlDown, link.addr);
            }
        }
    }

    fn announce_control(&mut self, addr: Addr, emit: &mut dyn FnMut(Uart<'_>)) {
        if self.control_open && !self.control_announced {
            self.control_announced = true;
            emit_link(emit, LinkState::ControlUp, addr);
        }
    }

    #[inline(never)]
    fn close_link(&mut self, notice: Notice, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        let Some(link) = self.link else { return };
        match link.phase {
            Phase::Closing { .. } => return,
            Phase::Queued => {
                self.finish_link(notice, emit);
                return;
            }
            _ => {}
        }
        self.clear_profiles(emit);
        let submitted = self.radio.request(Request::Disconnect(link.token)).is_ok();
        self.link = Some(Link {
            phase: Phase::Closing { notice, submitted },
            deadline: deadline_after(now, CLOSE_MS),
            ..link
        });
    }

    #[inline(never)]
    fn finish_link(&mut self, notice: Notice, emit: &mut dyn FnMut(Uart<'_>)) {
        self.clear_profiles(emit);
        if let Some(link) = self.link.take()
            && matches!(self.power, Power::On)
        {
            match notice {
                Notice::Failed => emit_link(emit, LinkState::Failed, link.addr),
                Notice::Disconnected => emit_link(emit, LinkState::Disconnected, link.addr),
                Notice::Canceled => emit(Uart::CancelConnect { status: 0 }),
            }
        }
    }

    fn begin_media_close(&mut self, deadline: u64) -> bool {
        let Some(link) = self.link.as_mut().filter(|link| link.phase == Phase::Ready) else { return false };
        link.deadline = if self.want_disconnect { link.deadline.min(deadline) } else { deadline };
        self.want_disconnect = true;
        self.want_audio = false;
        self.discard_audio();
        true
    }

    fn end_reason(&self) -> Notice {
        match self.link.map(|link| link.phase) {
            Some(Phase::Ready) => Notice::Disconnected,
            Some(Phase::Closing { notice, .. }) => notice,
            _ => Notice::Failed,
        }
    }

    fn read_bonds(&self, emit: &mut dyn FnMut(Uart<'_>)) {
        let total = (0..MAX_BONDS).take_while(|&index| self.radio.bond(index).is_some()).count();
        for index in 0..total {
            if let Some(bond) = self.radio.bond(index) {
                emit(Uart::Paired { total: total as u8, extra: 0, addr: bond.addr, name: bond.name });
            }
        }
    }

    fn forget(&mut self, addr: Option<Addr>, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        let _ = self.radio.request(Request::Forget(addr));
        if let Some(pending) = self.after_close.filter(|pending| addr.is_none_or(|addr| addr == *pending)) {
            self.after_close = None;
            emit_link(emit, LinkState::Failed, pending);
        }
        if self.link.is_some_and(|link| addr.is_none_or(|addr| addr == link.addr)) {
            self.close_link(self.end_reason(), now, emit);
        }
    }

    // Share the send failure and channel teardown path across AVRCP operations.
    #[inline(never)]
    fn avrcp_io(&mut self, emit: &mut dyn FnMut(Uart<'_>), operation: AvrcpOperation<'_>) -> bool {
        let active = self.link.filter(|_| self.control_open);
        let mtu = active.and_then(|link| self.radio.control_mtu(link.token)).map(usize::from);
        let mut failed = false;
        let mut send = |bytes: &[u8]| {
            if let Some(link) = active
                && !failed
            {
                failed = self
                    .radio
                    .request(Request::Send { token: link.token, channel: Channel::Control, bytes })
                    .is_err();
            }
        };
        let mut event = |event: Uart<'static>| emit(event);
        let control = &mut self.remote_control;
        if let Some(mtu) = mtu {
            control.update_peer_mtu(mtu);
        }
        let mut opened = false;
        match operation {
            AvrcpOperation::Connect { peer_mtu, now } => {
                opened = control.connected(mtu.unwrap_or(peer_mtu), now, &mut send);
            }
            AvrcpOperation::Receive { bytes, now } => control.receive(bytes, now, &mut send, &mut event),
            AvrcpOperation::Poll(now) => control.poll(now, &mut send, &mut event),
            AvrcpOperation::Volume { command, now } => {
                control.uart_command(command, now, &mut send, &mut event);
            }
            AvrcpOperation::Track(track) => control.track(track, &mut send),
            AvrcpOperation::Playback(playback) => control.playback(playback, None, &mut send),
        }
        if let Some(link) = active
            && failed
        {
            self.clear_control(emit);
            let _ = self.radio.request(Request::CloseControl(link.token));
        }
        opened
    }

    fn avdtp_step(&mut self, step: avdtp::Step, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        let Some(link) = self.link else { return };
        if let Some(packet) = step.signal
            && self
                .radio
                .request(Request::Send {
                    token: link.token,
                    channel: Channel::Signaling,
                    bytes: packet.as_bytes(),
                })
                .is_err()
        {
            self.close_link(self.end_reason(), now, emit);
            return;
        }
        if let Some(event) = step.event {
            self.avdtp_event(event, now, emit);
        }
    }

    #[inline(never)]
    fn avdtp_event(&mut self, event: avdtp::Event, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        use avdtp::Event::*;
        let Some(link) = self.link else { return };
        let request = match event {
            OpenMedia => Request::OpenMedia(link.token),
            AwaitMedia => Request::AwaitMedia(link.token),
            CloseMedia => Request::CloseMedia(link.token),
            AwaitMediaClose => {
                self.discard_audio();
                return;
            }
            MediaReady(_) => return,
            Reconfigured(configuration) => {
                self.discard_audio();
                if self.encoder.as_mut().is_none_or(|encoder| encoder.reconfigure(configuration).is_err()) {
                    self.close_link(self.end_reason(), now, emit);
                }
                return;
            }
            Started | Suspended | PeerSuspended => {
                if matches!(event, Started | PeerSuspended) {
                    self.peer_suspended = matches!(event, PeerSuspended);
                }
                let playback = if matches!(event, Started) && self.want_audio {
                    avrcp::Playback::Playing
                } else {
                    self.discard_audio();
                    avrcp::Playback::Paused
                };
                self.avrcp_io(emit, AvrcpOperation::Playback(playback));
                return;
            }
            NoCompatibleSink | Rejected { .. } | Closed | ResetTransport(_) => {
                self.close_link(self.end_reason(), now, emit);
                return;
            }
        };
        if self.radio.request(request).is_err() {
            self.close_link(self.end_reason(), now, emit);
        }
    }

    fn on_link(&mut self, link: Link, event: Event<'_>, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        if link.phase == Phase::Opening
            && !matches!(
                event,
                Event::SignalingOpened { .. }
                    | Event::ControlOpened { .. }
                    | Event::ControlClosed(_)
                    | Event::Sdu { channel: Channel::Control, .. }
            )
        {
            return;
        }
        match event {
            Event::SignalingOpened { token, avdtp_13 }
                if token == link.token && link.phase == Phase::Opening =>
            {
                self.link = Some(Link { phase: Phase::Negotiating, ..link });
                let signal = self.audio_signaling.discover(now, avdtp_13);
                self.avdtp_step(avdtp::Step { signal, event: None }, now, emit);
                if !self.control_open && self.link.is_some_and(|current| current.phase == Phase::Negotiating)
                {
                    let _ = self.radio.request(Request::OpenControl(token));
                }
            }
            Event::Sdu { token, channel: Channel::Signaling, bytes } if token == link.token => {
                let step = self.audio_signaling.receive(bytes, now);
                self.avdtp_step(step, now, emit);
            }
            Event::MediaOpened { token, peer_mtu, seed } if token == link.token => {
                if let Some(event) = self.audio_signaling.media_opened(peer_mtu, now) {
                    if let avdtp::Event::MediaReady(configuration) = event {
                        match SbcSource::new(configuration, seed.sequence, seed.timestamp, seed.ssrc) {
                            Ok(encoder) => {
                                self.encoder = Some(encoder);
                                self.link = Some(Link { phase: Phase::Ready, ..link });
                                emit_link(emit, LinkState::Connected, link.addr);
                                self.announce_control(link.addr, emit);
                            }
                            Err(_) => self.close_link(self.end_reason(), now, emit),
                        }
                    } else {
                        self.avdtp_event(event, now, emit);
                    }
                }
            }
            Event::MediaMtuChanged { token, peer_mtu, discarded }
                if token == link.token && link.phase == Phase::Ready =>
            {
                self.discard_encoded_audio(usize::from(discarded), None);
                if let (Some(mtu), Some(encoder)) =
                    (self.audio_signaling.update_media_mtu(peer_mtu), self.encoder.as_mut())
                {
                    self.pcm_failed |= !encoder.update_media_mtu(mtu);
                }
            }
            Event::MediaClosed(token) if token == link.token => {
                if let Some(event) = self.audio_signaling.media_closed() {
                    self.avdtp_event(event, now, emit);
                }
            }
            Event::ControlOpened { token, peer_mtu } if token == link.token && !self.control_open => {
                self.control_open = true;
                let opened = self.avrcp_io(emit, AvrcpOperation::Connect { peer_mtu, now });
                if !opened {
                    self.control_open = false;
                    let _ = self.radio.request(Request::CloseControl(token));
                } else if link.phase == Phase::Ready {
                    self.announce_control(link.addr, emit);
                }
            }
            Event::ControlClosed(token) if token == link.token => self.clear_control(emit),
            Event::Sdu { token, channel: Channel::Control, bytes }
                if token == link.token && self.control_open =>
            {
                self.avrcp_io(emit, AvrcpOperation::Receive { bytes, now });
            }
            _ => {}
        }
    }

    // Keep the event dispatcher outside the foreground UART poll.
    #[inline(never)]
    fn on_event(&mut self, event: Event<'_>, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        match self.power {
            Power::Stopping { phase: StopPhase::AwaitReset, deadline }
                if event == Event::ShutdownComplete =>
            {
                self.power = Power::Stopping { deadline, phase: StopPhase::FlushBonds };
                self.service_shutdown(now, emit);
                return;
            }
            Power::On | Power::Closing { .. } => {}
            _ => return,
        }
        match event {
            Event::InquiryResult { token, addr, cod, name } => {
                if let Some(scan) = &mut self.scan
                    && scan.token == token
                    && scan.phase == ScanPhase::Active
                    && scan.report(addr, !name.is_empty())
                {
                    emit(Uart::InquiryResult { addr, extra: 0, cod, name });
                }
            }
            Event::InquiryComplete(token) if self.scan.as_ref().is_some_and(|scan| scan.token == token) => {
                self.finish_inquiry(emit)
            }
            Event::RemoteName { token, name } => {
                if self.name_request.is_some_and(|request| request.submitted && request.token == token) {
                    self.finish_name(name, emit);
                }
            }
            Event::LinkClosed(token)
                if self.link.is_some_and(|link| link.token == token && link.phase != Phase::Queued) =>
            {
                self.finish_link(self.end_reason(), emit)
            }
            _ => {
                if let Some(link) = self.link
                    && matches!(link.phase, Phase::Opening | Phase::Negotiating | Phase::Ready)
                {
                    self.on_link(link, event, now, emit);
                }
            }
        }
    }

    #[inline(never)]
    fn service_shutdown(&mut self, now: u64, emit: &mut dyn FnMut(Uart<'_>)) -> bool {
        if let Power::Closing { until, deadline } = self.power
            && (now >= until || self.link.is_none())
        {
            self.power = Power::Stopping { deadline, phase: StopPhase::RequestReset };
            self.clear_profiles(emit);
            self.link = None;
        }
        if let Power::Stopping { deadline, phase } = self.power {
            if phase == StopPhase::FlushBonds {
                if !self.flush_bonds_on_shutdown || !self.radio.bonds_pending() || now >= deadline {
                    self.power = Power::Off;
                    emit(Uart::CancelConnect { status: 1 });
                    emit(Uart::ShutdownComplete);
                }
            } else if now >= deadline {
                self.power = Power::Off;
            } else if phase == StopPhase::RequestReset {
                match self.radio.request(Request::Shutdown) {
                    Ok(()) => self.power = Power::Stopping { deadline, phase: StopPhase::AwaitReset },
                    Err(Error::Failed) => self.power = Power::Off,
                    Err(Error::Busy) => {}
                }
            }
            return true;
        }
        matches!(self.power, Power::Off)
    }

    fn timers(&mut self, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        if self.service_shutdown(now, emit) {
            return;
        }
        if let Some(scan) = &self.scan
            && now >= scan.deadline
        {
            if scan.phase == ScanPhase::Active {
                self.stop_inquiry(now);
            } else {
                self.finish_inquiry(emit);
            }
        }
        if let Some(scan) = &mut self.scan
            && scan.phase == ScanPhase::CancelPending
            && self.radio.request(Request::CancelInquiry(scan.token)).is_ok()
        {
            scan.phase = ScanPhase::Canceling;
        }
        if let Some(link) = self.link {
            match link.phase {
                Phase::Closing { notice, .. } if now >= link.deadline => self.finish_link(notice, emit),
                Phase::Closing { notice, submitted: false } => {
                    if self.radio.request(Request::Disconnect(link.token)).is_ok() {
                        self.link = Some(Link { phase: Phase::Closing { notice, submitted: true }, ..link });
                    }
                }
                Phase::Queued | Phase::Opening | Phase::Negotiating if now >= link.deadline => {
                    self.close_link(Notice::Failed, now, emit);
                }
                Phase::Ready if self.want_disconnect && now >= link.deadline => {
                    self.close_link(Notice::Disconnected, now, emit);
                }
                _ => {}
            }
        }
        if let Some(event) = self.audio_signaling.poll(now) {
            self.avdtp_event(event, now, emit);
        }
        self.avrcp_io(emit, AvrcpOperation::Poll(now));
    }

    fn drive_audio(&mut self, now: u64, emit: &mut dyn FnMut(Uart<'_>)) {
        if !self.link.is_some_and(|link| link.phase == Phase::Ready) {
            return;
        }
        if self.pcm_failed {
            self.close_link(Notice::Disconnected, now, emit);
            return;
        }
        let state = self.audio_signaling.state();
        let control = match (state, self.want_disconnect, self.want_audio) {
            (avdtp::State::Open | avdtp::State::Streaming, true, _) => Some(avdtp::Control::Close),
            (avdtp::State::Open, false, true) if !self.peer_suspended => Some(avdtp::Control::Start),
            (avdtp::State::Streaming, false, false) => Some(avdtp::Control::Suspend),
            _ => None,
        };
        if let Some(control) = control
            && let Some(signal) = self.audio_signaling.control(control, now)
        {
            self.avdtp_step(avdtp::Step { signal: Some(signal), event: None }, now, emit);
        }
        self.pump_pcm();
        if self.pcm_failed {
            self.close_link(Notice::Disconnected, now, emit);
        }
    }

    /// Forward one media packet independently of UART TX. Report a failed
    /// stream through the responder on its next poll.
    pub(crate) fn pump_pcm(&mut self) {
        let Some(link) = self.link.filter(|link| link.phase == Phase::Ready) else { return };
        if !self.capturing() {
            return;
        }
        let Some(encoder) = &mut self.encoder else { return };
        if self.pcm_packet_len == 0 {
            match encoder.encode_media(self.pcm.queued(), &mut self.pcm_packet) {
                Ok(Some(packet)) => {
                    self.pcm.consume(packet.consumed);
                    self.pcm_packet_len = packet.bytes as u16;
                    self.pcm_packet_offset = 0;
                }
                Ok(None) => return,
                Err(_) => {
                    self.pcm_failed = true;
                    return;
                }
            }
        }
        let start = usize::from(self.pcm_packet_offset);
        let len = usize::from(self.pcm_packet_len);
        let end = (start + encoder.media_mtu()).min(len);
        match self.radio.request(Request::Send {
            token: link.token,
            channel: Channel::Media,
            bytes: &self.pcm_packet[start..end],
        }) {
            Ok(()) if end < len => {
                self.pcm_packet_offset = encoder.advance_fragment(&mut self.pcm_packet, start) as u16;
            }
            Ok(()) => self.pcm_packet_len = 0,
            Err(Error::Busy) => {}
            Err(Error::Failed) => self.pcm_failed = true,
        }
    }
}

impl<R: Radio> Backend for Classic<R> {
    fn command(&mut self, command: Command<'_>, emit: &mut impl FnMut(Uart<'_>)) {
        if !matches!(self.power, Power::On) {
            return;
        }
        let now = self.radio.now_ms();
        match command {
            Command::StartInquiry => self.start_inquiry(now, emit),
            Command::StopInquiry => self.stop_inquiry(now),
            Command::RemoteName(addr) => self.remote_name(addr, emit),
            Command::Connect(addr) => self.connect(addr, now, emit),
            Command::Disconnect => {
                if let Some(pending) = self.after_close.take() {
                    emit_link(emit, LinkState::Failed, pending);
                }
                if !self.begin_media_close(deadline_after(now, CLOSE_MS)) {
                    self.close_link(self.end_reason(), now, emit);
                }
            }
            Command::CancelConnect => {
                let canceled_retry = self.after_close.take().is_some();
                if self.link.is_some_and(|link| {
                    matches!(link.phase, Phase::Queued | Phase::Opening | Phase::Negotiating)
                }) {
                    self.close_link(Notice::Canceled, now, emit);
                } else if !self
                    .link
                    .is_some_and(|l| matches!(l.phase, Phase::Closing { notice: Notice::Canceled, .. }))
                {
                    emit(Uart::CancelConnect { status: u8::from(!canceled_retry) });
                }
            }
            Command::Audio(enabled) => {
                self.want_audio = enabled && !self.want_disconnect;
                if enabled {
                    self.peer_suspended = false;
                } else {
                    self.discard_audio();
                }
            }
            Command::ReadPaired => self.read_bonds(emit),
            Command::Forget(addr) => self.forget(Some(addr), now, emit),
            Command::ForgetAll => self.forget(None, now, emit),
            Command::ReadAbsVolume | Command::SetAbsVolume(_) => {
                self.avrcp_io(emit, AvrcpOperation::Volume { command, now });
            }
            _ => {}
        }
    }

    fn metadata(&mut self, track: TrackInfo<'_>, emit: &mut impl FnMut(Uart<'_>)) {
        if matches!(self.power, Power::On) {
            let track = (track != TrackInfo::default()).then_some(track);
            self.avrcp_io(emit, AvrcpOperation::Track(track));
        }
    }

    fn shutdown(&mut self, emit: &mut impl FnMut(Uart<'_>)) {
        if matches!(self.power, Power::On) {
            let now = self.radio.now_ms();
            let deadline = deadline_after(now, SHUTDOWN_MS);
            let until = deadline_after(now, SHUTDOWN_CLOSE_MS);
            let wait_for_link = self.begin_media_close(until)
                || self.link.is_some_and(|link| matches!(link.phase, Phase::Closing { .. }));
            self.power = Power::Closing { until: if wait_for_link { until } else { now }, deadline };
            self.scan = None;
            self.name_queue.fill(None);
            self.name_request = None;
            self.after_close = None;
            self.service_shutdown(now, emit);
        }
    }

    fn poll(&mut self, emit: &mut impl FnMut(Uart<'_>)) {
        let now = self.radio.now_ms();
        self.timers(now, emit);
        if !self.can_service_events() {
            return;
        }
        let mut buffer = [0; RECEIVE_CAPACITY];
        for _ in 0..EVENTS_PER_POLL {
            let Some(event) = self.radio.next_event(&mut buffer) else { break };
            self.on_event(event, now, emit);
        }
        if matches!(self.power, Power::Closing { .. }) && self.service_shutdown(now, emit) {
            return;
        }
        if self.link.is_none()
            && let Some(addr) = self.after_close.take()
        {
            self.connect(addr, now, emit);
        } else {
            self.start_connect(emit);
        }
        self.service_names(now, emit);
        self.drive_audio(now, emit);
    }
}

fn emit_link(emit: &mut dyn FnMut(Uart<'_>), state: LinkState, addr: Addr) {
    emit(Uart::Link { state, extra: 0, addr });
}
