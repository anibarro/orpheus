//! AVDTP Basic transport signaling for one local SBC source endpoint.
//! The transport supplies the signaling SDUs, media channel events and time.

use crate::a2dp::{SbcConfiguration, rate_mask};
use crate::timer::deadline_after;

mod wire;
pub use wire::Packet;
use wire::{Decoder, Header, Kind, Message};

const DISCOVER: u8 = 0x01;
const GET_CAPABILITIES: u8 = 0x02;
const SET_CONFIGURATION: u8 = 0x03;
const GET_CONFIGURATION: u8 = 0x04;
const RECONFIGURE: u8 = 0x05;
const OPEN: u8 = 0x06;
const START: u8 = 0x07;
const CLOSE: u8 = 0x08;
const SUSPEND: u8 = 0x09;
const ABORT: u8 = 0x0a;
const SECURITY_CONTROL: u8 = 0x0b;
const GET_ALL_CAPABILITIES: u8 = 0x0c;
const DELAY_REPORT: u8 = 0x0d;

const MEDIA_TRANSPORT: u8 = 0x01;
const MEDIA_CODEC: u8 = 0x07;
const DELAY_REPORTING: u8 = 0x08;
const MAX_CAPABILITY_BYTES: usize = 12;
const BAD_LENGTH: u8 = 0x11;
const BAD_SEID: u8 = 0x12;
const SEP_IN_USE: u8 = 0x13;
const SEP_NOT_IN_USE: u8 = 0x14;
const BAD_SERVICE_CATEGORY: u8 = 0x17;
const BAD_PAYLOAD: u8 = 0x18;
const NOT_SUPPORTED: u8 = 0x19;
const INVALID_CAPABILITIES: u8 = 0x1a;
const BAD_MEDIA_TRANSPORT: u8 = 0x23;
const UNSUPPORTED_CONFIGURATION: u8 = 0x29;
const BAD_STATE: u8 = 0x31;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seid(u8);

impl Seid {
    #[must_use]
    pub const fn new(id: u8) -> Option<Self> {
        if id >= 1 && id <= 62 { Some(Self(id)) } else { None }
    }

    const fn encode(self) -> u8 {
        self.0 << 2
    }

    const fn decode(byte: u8) -> Option<Self> {
        Self::new(byte >> 2)
    }
}

#[derive(Clone, Copy)]
pub struct Endpoint {
    pub seid: Seid,
    pub sample_rate: u32,
    pub channels: u8,
    pub preferred_bitpool: u8,
    /// Upper bound before L2CAP reports the actual media MTU.
    pub media_mtu: usize,
    pub timeout_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Negotiating,
    Configured,
    AwaitingMedia,
    Open,
    Streaming,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Start,
    Suspend,
    Close,
    Abort,
}

impl Control {
    const fn signal(self) -> u8 {
        match self {
            Self::Start => START,
            Self::Suspend => SUSPEND,
            Self::Close => CLOSE,
            Self::Abort => ABORT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Timeout,
    MalformedResponse,
    InadequateMediaMtu,
    MediaLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    NoCompatibleSink,
    Rejected {
        signal: u8,
        code: Option<u8>,
    },
    /// The signaling initiator should open the separate media L2CAP channel.
    OpenMedia,
    /// The transport should accept the initiator's incoming media channel.
    AwaitMedia,
    MediaReady(SbcConfiguration),
    Reconfigured(SbcConfiguration),
    Started,
    Suspended,
    /// The sink initiated suspension while the media channel stays open.
    PeerSuspended,
    CloseMedia,
    /// Stop media and let the peer release its transport channel.
    AwaitMediaClose,
    Closed,
    /// Drop the signaling and media channels to unwind the peer's state.
    ResetTransport(Fault),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
    pub signal: Option<Packet>,
    pub event: Option<Event>,
}

impl Step {
    fn signal(packet: Packet) -> Self {
        Self { signal: Some(packet), event: None }
    }

    fn event(event: Event) -> Self {
        Self { signal: None, event: Some(event) }
    }
}

/// An allocation-free signaling session for one peer and one media channel.
pub struct Source {
    decoder: Decoder,
    session: Session,
}

impl Source {
    #[must_use]
    pub const fn new(endpoint: Endpoint) -> Option<Self> {
        let Some(offer) = endpoint_offer(endpoint) else { return None };
        Some(Self {
            decoder: Decoder::new(),
            session: Session {
                endpoint,
                offer,
                state: State::Idle,
                stream: None,
                candidates: 0,
                pending: None,
                next_label: 0,
                all_capabilities: false,
                media_deadline: None,
                media_mtu: None,
                sink_delay: None,
            },
        })
    }

    pub(crate) fn set_boot_sample_rate(&mut self, sample_rate: u32) -> bool {
        let session = &mut self.session;
        let endpoint = Endpoint { sample_rate, ..session.endpoint };
        let Some(offer) = endpoint_offer(endpoint) else { return false };
        session.endpoint = endpoint;
        session.offer = offer;
        true
    }

    #[must_use]
    pub const fn state(&self) -> State {
        self.session.state
    }

    /// The latest sink delay report in tenths of a millisecond for this stream.
    #[must_use]
    pub const fn sink_delay_tenths_ms(&self) -> Option<u16> {
        self.session.sink_delay
    }

    /// Start finding a sink. Use Get All Capabilities for an AVDTP 1.3 peer.
    #[must_use]
    pub fn discover(&mut self, now: u64, all_capabilities: bool) -> Option<Packet> {
        let session = &mut self.session;
        if session.state != State::Idle {
            return None;
        }
        session.state = State::Negotiating;
        session.all_capabilities = all_capabilities;
        Some(session.send(Request::Discover, now))
    }

    /// Request a stream transition. Only one local command can be outstanding.
    #[must_use]
    pub fn control(&mut self, control: Control, now: u64) -> Option<Packet> {
        let session = &mut self.session;
        let valid = match control {
            Control::Start => session.state == State::Open,
            Control::Suspend => session.state == State::Streaming,
            Control::Close => matches!(session.state, State::Open | State::Streaming),
            Control::Abort => session.stream.is_some() && session.state != State::Closing,
        };
        if !valid || session.pending.is_some() {
            return None;
        }
        Some(session.send(Request::Control(control), now))
    }

    /// Deliver a signaling SDU and send any returned response before applying
    /// its transport event. `now` is a monotonic time in milliseconds.
    #[must_use]
    pub fn receive(&mut self, sdu: &[u8], now: u64) -> Step {
        if let Some(event) = self.poll(now) {
            return Step::event(event);
        }
        let Some(message) = self.decoder.receive(sdu) else { return Step::default() };
        if message.header.kind == Kind::Command {
            self.session.command(message, now)
        } else {
            self.session.response(message, now)
        }
    }

    /// Report that the media channel has opened at the actual peer MTU.
    #[must_use]
    pub fn media_opened(&mut self, mtu: usize, now: u64) -> Option<Event> {
        if let Some(event) = self.poll(now) {
            return Some(event);
        }
        let session = &mut self.session;
        if session.state != State::AwaitingMedia {
            return None;
        }
        let endpoint = Endpoint { media_mtu: mtu.min(session.endpoint.media_mtu), ..session.endpoint };
        let stream = session.stream?;
        let Some(config) = select(endpoint, stream.capabilities.codec) else {
            self.reset();
            return Some(Event::ResetTransport(Fault::InadequateMediaMtu));
        };
        session.media_deadline = None;
        session.media_mtu = Some(endpoint.media_mtu);
        session.state = State::Open;
        Some(Event::MediaReady(config))
    }

    pub(crate) fn update_media_mtu(&mut self, mtu: usize) -> Option<usize> {
        let previous = self.session.media_mtu.as_mut()?;
        *previous = mtu.min(self.session.endpoint.media_mtu);
        Some(*previous)
    }

    #[must_use]
    pub fn media_closed(&mut self) -> Option<Event> {
        let session = &mut self.session;
        if let Some(Pending { request: Request::Control(Control::Close | Control::Abort), .. }) =
            session.pending
        {
            // Media and signaling travel on separate channels. The close may
            // be observed before the corresponding signaling response.
            session.media_mtu = None;
            session.sink_delay = None;
            session.state = State::Closing;
            return None;
        }
        if session.state == State::Closing {
            session.clear_stream();
            return Some(Event::Closed);
        }
        if matches!(session.state, State::AwaitingMedia | State::Open | State::Streaming) {
            self.reset();
            return Some(Event::ResetTransport(Fault::MediaLost));
        }
        None
    }

    pub(crate) fn next_deadline(&self) -> Option<u64> {
        let session = &self.session;
        crate::timer::earliest_deadline(&[
            session.pending.map(|pending| pending.deadline),
            session.media_deadline,
        ])
    }

    #[must_use]
    pub fn poll(&mut self, now: u64) -> Option<Event> {
        if self.next_deadline().is_some_and(|deadline| now >= deadline) {
            self.reset();
            return Some(Event::ResetTransport(Fault::Timeout));
        }
        None
    }

    /// Clear state after the signaling channel is lost or explicitly reset.
    pub fn reset(&mut self) {
        self.decoder.reset();
        self.session.clear_stream();
    }
}

#[derive(Clone, Copy)]
struct Stream {
    remote: Seid,
    capabilities: SbcCapabilities,
}

#[derive(Clone, Copy)]
enum Request {
    Discover,
    Capabilities(Seid),
    Configure(Stream),
    Open,
    Control(Control),
}

#[derive(Clone, Copy)]
struct Pending {
    request: Request,
    label: u8,
    signal: u8,
    deadline: u64,
}

struct Session {
    endpoint: Endpoint,
    offer: [u8; 4],
    state: State,
    stream: Option<Stream>,
    candidates: u64,
    pending: Option<Pending>,
    next_label: u8,
    all_capabilities: bool,
    media_deadline: Option<u64>,
    media_mtu: Option<usize>,
    sink_delay: Option<u16>,
}

impl Session {
    #[inline(never)]
    fn clear_stream(&mut self) {
        self.state = State::Idle;
        self.stream = None;
        self.candidates = 0;
        self.pending = None;
        self.media_deadline = None;
        self.media_mtu = None;
        self.sink_delay = None;
    }

    fn deadline(&self, now: u64) -> u64 {
        deadline_after(now, self.endpoint.timeout_ms)
    }

    fn send(&mut self, request: Request, now: u64) -> Packet {
        let label = self.next_label;
        self.next_label = (label + 1) & 15;
        let (signal, packet) = match request {
            Request::Discover => (DISCOVER, Packet::new(label, Kind::Command, DISCOVER, &[])),
            Request::Capabilities(seid) => {
                let signal = if self.all_capabilities { GET_ALL_CAPABILITIES } else { GET_CAPABILITIES };
                (signal, Packet::new(label, Kind::Command, signal, &[seid.encode()]))
            }
            Request::Configure(stream) => {
                let mut config = [0; 2 + MAX_CAPABILITY_BYTES];
                config[..2].copy_from_slice(&[stream.remote.encode(), self.endpoint.seid.encode()]);
                let end = 2 + stream.capabilities.write(&mut config[2..]).len();
                (SET_CONFIGURATION, Packet::new(label, Kind::Command, SET_CONFIGURATION, &config[..end]))
            }
            Request::Open | Request::Control(_) => {
                let signal = if let Request::Control(control) = request { control.signal() } else { OPEN };
                let stream = self.stream.expect("stream selected before its control command");
                (signal, Packet::new(label, Kind::Command, signal, &[stream.remote.encode()]))
            }
        };
        self.pending = Some(Pending { request, label, signal, deadline: self.deadline(now) });
        packet
    }

    fn try_next_sink(&mut self, now: u64) -> Step {
        let Some(seid) = Seid::new(self.candidates.trailing_zeros() as u8) else {
            self.clear_stream();
            return Step::event(Event::NoCompatibleSink);
        };
        self.candidates &= !(1u64 << seid.0);
        Step::signal(self.send(Request::Capabilities(seid), now))
    }

    fn response(&mut self, Message { header, payload }: Message<'_>, now: u64) -> Step {
        let Some(pending) = self.pending else { return Step::default() };
        if pending.label != header.label || pending.signal != header.signal {
            return Step::default();
        }
        self.pending = None;
        if header.kind != Kind::Accept {
            return self.rejected(pending, header.kind, payload, now);
        }
        match pending.request {
            Request::Discover if !payload.is_empty() && payload.len().is_multiple_of(2) => {
                for &[endpoint, role] in payload.as_chunks::<2>().0 {
                    if endpoint & 2 == 0
                        && role & 0xf8 == 8
                        && let Some(seid) = Seid::decode(endpoint)
                    {
                        self.candidates |= 1u64 << seid.0;
                    }
                }
                self.try_next_sink(now)
            }
            Request::Capabilities(remote) => {
                let Ok(caps) = sbc_capabilities(payload, Capabilities::Offer) else {
                    return self.try_next_sink(now);
                };
                let Some(config) = select(self.endpoint, caps.codec) else { return self.try_next_sink(now) };
                let mut codec = config.codec_information();
                // The media channel opens later. Retain the sink's lower
                // bound so the encoder can fit one frame to the actual MTU.
                codec[2] = caps.codec[2];
                let capabilities =
                    SbcCapabilities { codec, delay_reporting: self.all_capabilities && caps.delay_reporting };
                let stream = Stream { remote, capabilities };
                Step::signal(self.send(Request::Configure(stream), now))
            }
            Request::Configure(stream) if payload.is_empty() => {
                self.stream = Some(stream);
                self.state = State::Configured;
                Step::signal(self.send(Request::Open, now))
            }
            Request::Open if payload.is_empty() => Step::event(self.await_media(now, true)),
            Request::Control(control) if payload.is_empty() => Step::event(self.applied(control, now, true)),
            _ => self.fault(Fault::MalformedResponse),
        }
    }

    fn rejected(&mut self, pending: Pending, kind: Kind, payload: &[u8], now: u64) -> Step {
        let code = match (kind, pending.signal, payload) {
            (Kind::GeneralReject, _, []) => None,
            (Kind::Reject, SET_CONFIGURATION | START | SUSPEND, [_, code]) => Some(*code),
            (Kind::Reject, DISCOVER | GET_CAPABILITIES | GET_ALL_CAPABILITIES | OPEN | CLOSE, [code]) => {
                Some(*code)
            }
            _ => return self.fault(Fault::MalformedResponse),
        };
        match pending.request {
            Request::Capabilities(seid)
                if self.all_capabilities && (code.is_none() || code == Some(NOT_SUPPORTED)) =>
            {
                self.all_capabilities = false;
                Step::signal(self.send(Request::Capabilities(seid), now))
            }
            Request::Configure(mut stream)
                if stream.capabilities.delay_reporting
                    && matches!((kind, payload), (Kind::Reject, [DELAY_REPORTING, _])) =>
            {
                stream.capabilities.delay_reporting = false;
                Step::signal(self.send(Request::Configure(stream), now))
            }
            Request::Capabilities(_) | Request::Configure(_) => self.try_next_sink(now),
            Request::Discover => {
                self.clear_stream();
                Step::event(Event::Rejected { signal: pending.signal, code })
            }
            Request::Control(Control::Close) if self.media_mtu.is_none() => self.fault(Fault::MediaLost),
            Request::Open | Request::Control(_) => {
                Step::event(Event::Rejected { signal: pending.signal, code })
            }
        }
    }

    fn await_media(&mut self, now: u64, initiator: bool) -> Event {
        self.state = State::AwaitingMedia;
        self.media_deadline = Some(self.deadline(now));
        if initiator { Event::OpenMedia } else { Event::AwaitMedia }
    }

    fn applied(&mut self, control: Control, now: u64, initiator: bool) -> Event {
        match control {
            Control::Start => {
                self.state = State::Streaming;
                Event::Started
            }
            Control::Suspend => {
                self.state = State::Open;
                if initiator { Event::Suspended } else { Event::PeerSuspended }
            }
            Control::Close | Control::Abort if self.media_mtu.is_some() => {
                self.state = State::Closing;
                self.sink_delay = None;
                if self.media_deadline.is_none() {
                    self.media_deadline = Some(self.deadline(now));
                }
                if initiator { Event::CloseMedia } else { Event::AwaitMediaClose }
            }
            Control::Close | Control::Abort => {
                self.clear_stream();
                Event::Closed
            }
        }
    }

    fn fault(&mut self, fault: Fault) -> Step {
        self.clear_stream();
        Step::event(Event::ResetTransport(fault))
    }

    fn command(&mut self, Message { header, payload }: Message<'_>, now: u64) -> Step {
        let accept = |body: &[u8]| Step::signal(header.reply(Kind::Accept, body));
        let accepted = |event| Step { event: Some(event), ..accept(&[]) };
        let reject = |context, code| reject_command(header, context, code);
        match header.signal {
            0 => Step::default(),
            DISCOVER if payload.is_empty() => {
                let in_use = u8::from(self.state != State::Idle) << 1;
                accept(&[self.endpoint.seid.encode() | in_use, 0])
            }
            DISCOVER => reject(0, BAD_LENGTH),
            GET_CAPABILITIES | GET_ALL_CAPABILITIES | GET_CONFIGURATION => {
                if let Err((context, code)) = self.target(payload, false) {
                    return reject(context, code);
                }
                if header.signal == GET_CONFIGURATION {
                    match self.stream {
                        Some(stream) => accept(stream.capabilities.write(&mut [0; MAX_CAPABILITY_BYTES])),
                        None => reject(0, BAD_STATE),
                    }
                } else {
                    let caps = SbcCapabilities {
                        codec: self.offer,
                        delay_reporting: header.signal == GET_ALL_CAPABILITIES,
                    };
                    accept(caps.write(&mut [0; MAX_CAPABILITY_BYTES]))
                }
            }
            SET_CONFIGURATION => match self.set_configuration(payload, now) {
                Ok(()) => accept(&[]),
                Err((context, code)) => reject(context, code),
            },
            RECONFIGURE => match self.reconfigure(payload) {
                Ok(config) => accepted(Event::Reconfigured(config)),
                Err((context, code)) => reject(context, code),
            },
            DELAY_REPORT => match self.report_delay(payload) {
                Ok(()) => accept(&[]),
                Err(code) => reject(0, code),
            },
            OPEN | START | SUSPEND | CLOSE => {
                let list = matches!(header.signal, START | SUSPEND);
                let target = self.endpoint.seid.encode();
                if let Err((context, code)) = self.target(payload, list) {
                    return reject(context, code);
                }
                let crossed = self.pending.is_some_and(|pending| pending.signal == header.signal);
                if crossed && !list {
                    return reject(target, BAD_STATE);
                }
                match (header.signal, self.state) {
                    (OPEN, State::Configured) => accepted(self.await_media(now, false)),
                    (START, State::Open) | (SUSPEND, State::Streaming) => {
                        // The peer has carried out the same transition. Its eventual
                        // reply to our request should no longer change this stream.
                        if crossed {
                            self.pending = None;
                        }
                        let control = if header.signal == START { Control::Start } else { Control::Suspend };
                        accepted(self.applied(control, now, false))
                    }
                    (CLOSE, State::Open | State::Streaming) => {
                        self.pending = None;
                        accepted(self.applied(Control::Close, now, false))
                    }
                    _ => reject(target, BAD_STATE),
                }
            }
            ABORT => {
                if self.target(payload, false).is_err() {
                    return Step::default();
                }
                if self.stream.is_none()
                    && !self.pending.is_some_and(|p| matches!(p.request, Request::Configure(_)))
                {
                    return accept(&[]);
                }
                self.pending = None;
                accepted(self.applied(Control::Abort, now, false))
            }
            SECURITY_CONTROL => reject(0, NOT_SUPPORTED),
            _ => Step::signal(header.reply(Kind::GeneralReject, &[])),
        }
    }

    fn target(&self, payload: &[u8], accepts_list: bool) -> Result<(), (u8, u8)> {
        let Some((&first, rest)) = payload.split_first() else { return Err((0, BAD_LENGTH)) };
        if !accepts_list && !rest.is_empty() {
            return Err((0, BAD_LENGTH));
        }
        if Seid::decode(first) != Some(self.endpoint.seid) {
            return Err((first & 0xfc, BAD_SEID));
        }
        if let Some(&other) = rest.first() {
            let code = if Seid::decode(other) == Some(self.endpoint.seid) { BAD_PAYLOAD } else { BAD_SEID };
            return Err((other & 0xfc, code));
        }
        Ok(())
    }

    fn set_configuration(&mut self, payload: &[u8], now: u64) -> Result<(), (u8, u8)> {
        let ([local, remote], caps) = payload.split_first_chunk::<2>().ok_or((0, BAD_LENGTH))?;
        self.target(core::slice::from_ref(local), false)?;
        if self.state != State::Idle {
            return Err((0, SEP_IN_USE));
        }
        let remote = Seid::decode(*remote).ok_or((0, BAD_PAYLOAD))?;
        let capabilities = configured_sbc(caps, Capabilities::Set)?;
        select(self.endpoint, capabilities.codec).ok_or((MEDIA_CODEC, UNSUPPORTED_CONFIGURATION))?;
        self.stream = Some(Stream { remote, capabilities });
        self.state = State::Configured;
        self.media_deadline = Some(self.deadline(now));
        Ok(())
    }

    fn reconfigure(&mut self, payload: &[u8]) -> Result<SbcConfiguration, (u8, u8)> {
        let (local, caps) = payload.split_at_checked(1).ok_or((0, BAD_LENGTH))?;
        self.target(local, false).map_err(|(_, code)| (0, code))?;
        let stream = self.stream.as_mut().ok_or((0, SEP_NOT_IN_USE))?;
        let media_mtu = self.media_mtu.ok_or((0, BAD_STATE))?;
        if self.state != State::Open || self.pending.is_some() {
            return Err((0, BAD_STATE));
        }
        if caps.is_empty() {
            return Err((0, BAD_LENGTH));
        }
        let capabilities = configured_sbc(caps, Capabilities::Reconfigure)?;
        let endpoint = Endpoint { media_mtu, ..self.endpoint };
        let config = select(endpoint, capabilities.codec).ok_or((MEDIA_CODEC, UNSUPPORTED_CONFIGURATION))?;
        stream.capabilities.codec = capabilities.codec;
        Ok(config)
    }

    fn report_delay(&mut self, payload: &[u8]) -> Result<(), u8> {
        let [seid, high, low] = payload else { return Err(BAD_LENGTH) };
        self.target(core::slice::from_ref(seid), false).map_err(|(_, code)| code)?;
        if !self.stream.is_some_and(|stream| stream.capabilities.delay_reporting)
            || !matches!(
                self.state,
                State::Configured | State::AwaitingMedia | State::Open | State::Streaming
            )
        {
            return Err(BAD_STATE);
        }
        self.sink_delay = Some(u16::from_be_bytes([*high, *low]));
        Ok(())
    }
}

// Many command branches use the same reject encoder.
#[inline(never)]
fn reject_command(header: Header, context: u8, reason: u8) -> Step {
    let packet = if matches!(header.signal, SET_CONFIGURATION | RECONFIGURE | START | SUSPEND) {
        header.reply(Kind::Reject, &[context, reason])
    } else {
        header.reply(Kind::Reject, &[reason])
    };
    Step::signal(packet)
}

const fn select(endpoint: Endpoint, caps: [u8; 4]) -> Option<SbcConfiguration> {
    SbcConfiguration::select_media(
        caps,
        endpoint.sample_rate,
        endpoint.channels,
        endpoint.preferred_bitpool,
        endpoint.media_mtu,
    )
}

const fn endpoint_offer(endpoint: Endpoint) -> Option<[u8; 4]> {
    let channel_modes = match endpoint.channels {
        1 => 0x08,
        2 => 0x07,
        _ => return None,
    };
    let Some(rate) = rate_mask(endpoint.sample_rate) else { return None };
    let offer = [rate | channel_modes, 0xff, 2, 250];
    if endpoint.timeout_ms == 0 || select(endpoint, offer).is_none() {
        return None;
    }
    Some(offer)
}

#[derive(Clone, Copy)]
struct SbcCapabilities {
    codec: [u8; 4],
    delay_reporting: bool,
}

impl SbcCapabilities {
    fn write(self, output: &mut [u8]) -> &[u8] {
        let [a, b, min, max] = self.codec;
        let caps = [MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, 0, 0, a, b, min, max, DELAY_REPORTING, 0];
        let len = if self.delay_reporting { caps.len() } else { caps.len() - 2 };
        let output = &mut output[..len];
        output.copy_from_slice(&caps[..len]);
        output
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Capabilities {
    Offer,
    Set,
    Reconfigure,
}

fn configured_sbc(bytes: &[u8], use_in: Capabilities) -> Result<SbcCapabilities, (u8, u8)> {
    let capabilities = sbc_capabilities(bytes, use_in)?;
    let [format, framing, _, _] = capabilities.codec;
    if [format & 0xf0, format & 0x0f, framing & 0xf0, framing & 0x0c, framing & 3]
        .into_iter()
        .any(|field| field.count_ones() != 1)
    {
        return Err((MEDIA_CODEC, BAD_PAYLOAD));
    }
    Ok(capabilities)
}

fn sbc_capabilities(mut bytes: &[u8], use_in: Capabilities) -> Result<SbcCapabilities, (u8, u8)> {
    let mut transport = false;
    let mut codec = None;
    let mut delay_reporting = false;
    while !bytes.is_empty() {
        let ([category, size], rest) = bytes.split_first_chunk::<2>().ok_or((0, BAD_LENGTH))?;
        let (value, rest) = rest.split_at_checked(usize::from(*size)).ok_or((*category, BAD_LENGTH))?;
        bytes = rest;
        match (*category, value) {
            (1..=3 | 5..=6 | DELAY_REPORTING, _) if use_in == Capabilities::Reconfigure => {
                return Err((*category, INVALID_CAPABILITIES));
            }
            (MEDIA_TRANSPORT, []) if !transport => transport = true,
            (MEDIA_TRANSPORT, _) => return Err((MEDIA_TRANSPORT, BAD_MEDIA_TRANSPORT)),
            (MEDIA_CODEC, [0, 0, a, b, min, max]) if codec.is_none() => codec = Some([*a, *b, *min, *max]),
            (MEDIA_CODEC, _) => return Err((MEDIA_CODEC, UNSUPPORTED_CONFIGURATION)),
            (DELAY_REPORTING, []) if !delay_reporting => delay_reporting = true,
            (DELAY_REPORTING, _) if use_in == Capabilities::Set => {
                return Err((DELAY_REPORTING, BAD_PAYLOAD));
            }
            (1..=8, _) if use_in != Capabilities::Offer => {
                return Err((*category, UNSUPPORTED_CONFIGURATION));
            }
            (_, _) if use_in != Capabilities::Offer => return Err((*category, BAD_SERVICE_CATEGORY)),
            _ => {}
        }
    }
    if !transport && use_in != Capabilities::Reconfigure {
        return Err((MEDIA_TRANSPORT, BAD_MEDIA_TRANSPORT));
    }
    Ok(SbcCapabilities { codec: codec.ok_or((MEDIA_CODEC, UNSUPPORTED_CONFIGURATION))?, delay_reporting })
}
