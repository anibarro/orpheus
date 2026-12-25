//! Module side of the YM03 UART protocol. The radio backend owns discovery,
//! pairing, media and connection state. UART acknowledgments confirm receipt.

use crate::frame::{self, CommandDecoder, CommandFrame, DecodeStats, MAX_RX_PARAMS};
use crate::proto::{Addr, Command, Event, Key, LinkState, META_FIELD_ORDER, META_FIELDS};
use crate::transmitter::TrackInfo;

/// Module identity and initial serial settings to report during boot.
#[derive(Clone, Copy)]
pub struct Identity {
    pub build: u32,
    pub baud_index: u8,
    pub tx_power: u8,
}

/// A command can produce immediate events and can queue later completions
/// for `poll`. Event data only needs to live for the callback.
pub trait Backend {
    fn command(&mut self, command: Command<'_>, event: &mut impl FnMut(Event<'_>));
    /// Called once per complete track update.
    fn metadata(&mut self, _track: TrackInfo<'_>, _event: &mut impl FnMut(Event<'_>)) {}
    fn shutdown(&mut self, event: &mut impl FnMut(Event<'_>));
    fn poll(&mut self, _event: &mut impl FnMut(Event<'_>)) {}
}

/// The firmware build can run its serial protocol before radio bring-up.
/// In this mode discovery finishes empty and connection requests fail.
pub struct UnavailableRadio;

impl Backend for UnavailableRadio {
    fn command(&mut self, command: Command<'_>, event: &mut impl FnMut(Event<'_>)) {
        match command {
            Command::StartInquiry | Command::StopInquiry => event(Event::InquiryDone),
            Command::RemoteName(addr) => event(Event::RemoteName { addr, name: &[] }),
            Command::Connect(addr) => event(Event::Link { state: LinkState::Failed, extra: 0, addr }),
            Command::ReadAbsVolume => event(Event::AbsVolume(None)),
            Command::CancelConnect => event(Event::CancelConnect { status: 1 }),
            _ => {}
        }
    }

    fn shutdown(&mut self, event: &mut impl FnMut(Event<'_>)) {
        event(Event::CancelConnect { status: 1 });
        event(Event::ShutdownComplete);
    }
}

/// UART responder for a module image or host harness. The output callback
/// consumes each complete frame before returning. A buffered UART driver
/// must reserve sufficient space or apply backpressure before feeding input.
pub struct Responder<B> {
    decoder: CommandDecoder,
    identity: Identity,
    backend: B,
    track: TrackAssembly,
}

impl<B: Backend> Responder<B> {
    pub const fn new(identity: Identity, backend: B) -> Self {
        Self { decoder: CommandDecoder::new(), identity, backend, track: TrackAssembly::new() }
    }

    /// Emit the power-on ready frame and discard any partial command.
    pub fn ready(&mut self, write: &mut impl FnMut(&[u8])) {
        self.reset_session();
        encode_event(Event::Ready, write);
    }

    /// Discard partially received commands and track updates.
    pub fn reset_session(&mut self) {
        self.decoder.reset();
        self.track.received = None;
    }

    pub fn receive(&mut self, bytes: &[u8], write: &mut impl FnMut(&[u8])) {
        let Self { decoder, identity, backend, track } = self;
        decoder.feed(bytes, |frame| handle(&frame, *identity, backend, track, write));
    }

    /// Decode one byte without dispatching commands. A corrupt candidate can
    /// release several intact frames, in wire order, during resynchronization.
    pub fn decode_byte(&mut self, byte: u8, out: &mut impl FnMut(CommandFrame)) {
        self.decoder.push(byte, out);
    }

    /// Handle a frame decoded by `decode_byte`. Call in wire order.
    pub fn dispatch(&mut self, frame: &CommandFrame, write: &mut impl FnMut(&[u8])) {
        handle(frame, self.identity, &mut self.backend, &mut self.track, write);
    }

    pub fn poll(&mut self, write: &mut impl FnMut(&[u8])) {
        self.backend.poll(&mut |event| encode_event(event, write));
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    #[must_use]
    pub fn stats(&self) -> DecodeStats {
        self.decoder.stats
    }
}

fn handle(
    frame: &CommandFrame,
    identity: Identity,
    backend: &mut impl Backend,
    track: &mut TrackAssembly,
    write: &mut impl FnMut(&[u8]),
) {
    let params = frame.params();

    // Both the update path and persistent settings writes require a separate
    // implementation. Neither is accepted by this responder.
    if matches!(frame.id, 0x20..=0x23 | 0x28 | 0x7f) {
        return;
    }
    encode_event(Event::Ack { cmd: frame.id }, write);
    match (frame.id, params) {
        (0x06, [1]) => encode_event(Event::Identity(&[1, 0]), write),
        (0x06, [2]) => encode_event(Event::Identity(b"ATS2851\0"), write),
        (0x06, [3]) => {
            let [a, b, c, d] = identity.build.to_be_bytes();
            encode_event(Event::Identity(&[a, b, c, d, 0]), write);
        }
        (0x24, []) => {
            track.received = None;
            backend.shutdown(&mut |event| encode_event(event, write));
        }
        (0x2c, []) => {
            encode_event(
                Event::Settings { baud_index: identity.baud_index, power: identity.tx_power },
                write,
            );
        }
        _ => {
            if let Some(command) = decode_command(frame.id, params) {
                match command {
                    Command::MetaBegin => track.received = Some(0),
                    Command::MetaLength(seconds) => track.set_length(seconds),
                    Command::MetaField(index, text) => track.set_field(usize::from(index), text),
                    Command::MetaEnd => {
                        if let Some(complete) = track.commit() {
                            backend.metadata(complete, &mut |event| encode_event(event, write));
                        }
                    }
                    other => backend.command(other, &mut |event| encode_event(event, write)),
                }
            }
        }
    }
}

fn decode_command(id: u8, params: &[u8]) -> Option<Command<'_>> {
    Some(match (id, params) {
        (0x00, [0x0f, 0x0c, 0x03]) => Command::StartInquiry,
        (0x01, [0]) => Command::StopInquiry,
        (0x02, addr) => Command::RemoteName(Addr(addr.try_into().ok()?)),
        (0x03, addr) => Command::Connect(Addr(addr.try_into().ok()?)),
        (0x04, [0]) => Command::Disconnect,
        (0x05, [0x14 | 0x15, 0]) => Command::Audio(params[0] == 0x14),
        (0x25, []) => Command::ReadAbsVolume,
        (0x26, [level @ 0..=127]) => Command::SetAbsVolume(*level),
        (0x29, []) => Command::CancelConnect,
        (0x2a, [0xff]) => Command::ReadPaired,
        (0x2b, [0xff]) => Command::ForgetAll,
        (0x2b, addr) => Command::Forget(Addr(addr.try_into().ok()?)),
        (0x30, [1, 1]) => Command::StartupMagic,
        (0x31, [0]) => Command::MetaBegin,
        (0x31, [1, hi, lo]) => Command::MetaLength(u16::from_be_bytes([*hi, *lo])),
        (0x31, [field @ 2..=5, text @ ..]) => {
            let index = field - 2;
            if text.len() != META_FIELDS[usize::from(index)] {
                return None;
            }
            let text = text.split(|&byte| byte == 0).next().unwrap_or(&[]);
            Command::MetaField(index, core::str::from_utf8(text).ok()?)
        }
        (0x31, [0xff]) => Command::MetaEnd,
        _ => return None,
    })
}

// Share framing code between command replies and asynchronous events.
#[inline(never)]
fn encode_event(event: Event<'_>, write: &mut dyn FnMut(&[u8])) {
    let mut emit = |id, params: &[u8]| {
        let mut frame = [0; MAX_RX_PARAMS + 5];
        if let Ok(n) = frame::encode_unchecked(id, params, &mut frame) {
            write(&frame[..n]);
        }
    };
    match event {
        Event::Ack { cmd } => emit(0, &[cmd]),
        Event::Key(key) => {
            let code = match key {
                Key::Play => 0x44,
                Key::Stop => 0x45,
                Key::Pause => 0x46,
                Key::Next => 0x4b,
                Key::Previous => 0x4c,
                Key::Other(code) => code,
            };
            emit(1, &[code]);
        }
        Event::Link { state, extra, addr } => {
            let code = match state {
                LinkState::Connected => 0,
                LinkState::Disconnected => 1,
                LinkState::ControlUp => 2,
                LinkState::ControlDown => 3,
                LinkState::Failed => 4,
                LinkState::Connecting => 5,
                LinkState::Other(code) => code,
            };
            emit_named(&mut emit, 2, &[code, extra], addr, &[], &[]);
        }
        Event::InquiryResult { addr, extra, cod, name } => {
            emit_named(&mut emit, 3, &[], addr, &[extra, cod[0], cod[1], cod[2]], name);
        }
        Event::InquiryDone => emit(4, &[]),
        Event::RemoteName { addr, name } => emit_named(&mut emit, 5, &[], addr, &[], name),
        Event::Identity(value) => emit(6, value),
        Event::Ready => emit(0x23, &[]),
        Event::ShutdownComplete => emit(0x24, &[]),
        Event::AbsVolume(level) => emit(0x25, &[level.map_or(0x81, |v| v.min(127))]),
        Event::SinkVolume(level) => emit(0x26, &[level.min(127)]),
        Event::CancelConnect { status } => emit(0x29, &[status]),
        Event::Paired { total, extra, addr, name } => {
            emit_named(&mut emit, 0x2a, &[total, extra], addr, &[], name);
        }
        Event::Settings { baud_index, power } => emit(0x2c, &[baud_index, power]),
        Event::Other { .. } | Event::Upgrade { .. } => {}
    }
}

fn emit_named(
    emit: &mut impl FnMut(u8, &[u8]),
    id: u8,
    before: &[u8],
    addr: Addr,
    after: &[u8],
    name: &[u8],
) {
    let mut params = [0; MAX_RX_PARAMS];
    let mut len = 0;
    for &byte in before.iter().chain(&addr.0).chain(after).chain(name).take(MAX_RX_PARAMS) {
        params[len] = byte;
        len += 1;
    }
    emit(id, &params[..len]);
}

// The host sends the duration and all four fields before commit. Unfinished
// transactions are discarded, and re-acknowledging a repeated commit does
// not publish the previous track twice.
const FIELD_OFFSETS: [usize; 4] =
    [0, META_FIELDS[0], META_FIELDS[0] + META_FIELDS[1], META_FIELDS[0] + META_FIELDS[1] + META_FIELDS[2]];
const TRACK_BYTES: usize = FIELD_OFFSETS[3] + META_FIELDS[3];
const COMPLETE_TRACK: u8 = 0b1_1111;

struct TrackAssembly {
    received: Option<u8>,
    length_s: u16,
    lengths: [usize; 4],
    bytes: [u8; TRACK_BYTES],
}

impl TrackAssembly {
    const fn new() -> Self {
        Self { received: None, length_s: 0, lengths: [0; 4], bytes: [0; TRACK_BYTES] }
    }

    fn set_length(&mut self, seconds: u16) {
        if let Some(received) = &mut self.received {
            self.length_s = seconds;
            *received |= 1;
        }
    }

    fn set_field(&mut self, index: usize, text: &str) {
        if let Some(received) = &mut self.received {
            let start = FIELD_OFFSETS[index];
            self.bytes[start..start + text.len()].copy_from_slice(text.as_bytes());
            self.lengths[index] = text.len();
            *received |= 1 << (index + 1);
        }
    }

    fn commit(&mut self) -> Option<TrackInfo<'_>> {
        if self.received.take() != Some(COMPLETE_TRACK) {
            return None;
        }
        let mut fields = [""; 4];
        for (wire, field) in META_FIELD_ORDER.into_iter().enumerate() {
            let start = FIELD_OFFSETS[wire];
            fields[field] =
                core::str::from_utf8(&self.bytes[start..start + self.lengths[wire]]).unwrap_or_default();
        }
        Some(TrackInfo { length_s: self.length_s, fields })
    }
}
