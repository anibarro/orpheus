//! AVRCP for a media source. The target serves track data and accepts headset
//! keys. The controller monitors and sets the rendering sink's volume.

use orpheus_bt::proto::{Command, Event};
use orpheus_bt::transmitter::TrackInfo;

mod target;
mod volume;
mod wire;

pub use target::Playback;
pub use wire::CONTROL_PSM;

use target::Target;
use volume::Volume;
use wire::{AVRCP, Decoder, MIN_MTU, Vendor, Wire};

const CONTROL: u8 = 0;
const STATUS: u8 = 1;
const NOTIFY: u8 = 3;
const NOT_IMPLEMENTED: u8 = 8;
const ACCEPTED: u8 = 9;
const REJECTED: u8 = 0x0a;
const STABLE: u8 = 0x0c;
const CHANGED: u8 = 0x0d;
const INTERIM: u8 = 0x0f;
const GET_CAPABILITIES: u8 = 0x10;
const REGISTER_NOTIFICATION: u8 = 0x31;

/// One AVCTP control channel. The transport supplies L2CAP SDUs and a
/// monotonic clock in milliseconds. The send callback consumes each complete
/// SDU synchronously and preserves their order.
pub struct Session {
    mtu: Option<usize>,
    decoder: Decoder,
    target: Target,
    volume: Volume,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    #[must_use]
    pub const fn new() -> Self {
        Self { mtu: None, decoder: Decoder::new(), target: Target::new(), volume: Volume::new() }
    }

    /// Attach a control channel and discover the sink's volume capabilities.
    pub fn connected(&mut self, peer_mtu: usize, now: u64, send: &mut impl FnMut(&[u8])) -> bool {
        if self.mtu.is_some() || peer_mtu < MIN_MTU {
            return false;
        }
        self.mtu = Some(peer_mtu);
        self.volume.discover(now, &mut Wire { mtu: peer_mtu, send });
        true
    }

    pub(crate) fn update_peer_mtu(&mut self, peer_mtu: usize) {
        if self.mtu.is_some() && peer_mtu >= MIN_MTU {
            self.mtu = Some(peer_mtu);
        }
    }

    /// Release channel-specific transaction labels and pressed keys.
    pub fn disconnected(&mut self, event: &mut impl FnMut(Event<'static>)) {
        self.mtu = None;
        self.decoder.reset();
        self.target.disconnected();
        self.volume.disconnected(event);
    }

    // Keep attribute serialization's scratch space off the idle poll stack.
    #[inline(never)]
    pub fn receive(
        &mut self,
        sdu: &[u8],
        now: u64,
        send: &mut impl FnMut(&[u8]),
        event: &mut impl FnMut(Event<'static>),
    ) {
        self.poll(now, send, event);
        let Some(mtu) = self.mtu else { return };
        let Some(message) = self.decoder.receive(sdu) else { return };
        let mut wire = Wire { mtu, send };
        let header = message.header;
        if header.pid != AVRCP {
            if !header.response {
                wire.invalid_pid(header);
            }
        } else if !header.response {
            self.target.command(header.label, message.avc, &mut wire, event);
        } else if header.invalid_pid {
            self.volume.response(header.label, None, now, &mut wire, event);
        } else if let Some(vendor) = Vendor::parse(message.avc) {
            self.volume.response(header.label, Some(vendor), now, &mut wire, event);
        }
    }

    /// Route the legacy UART's absolute volume operations. `true` means that
    /// the command was consumed by AVRCP. The UART acknowledgments are owned
    /// by `orpheus_bt::responder`.
    pub fn uart_command(
        &mut self,
        command: Command<'_>,
        now: u64,
        send: &mut impl FnMut(&[u8]),
        event: &mut impl FnMut(Event<'static>),
    ) -> bool {
        match command {
            Command::ReadAbsVolume => {
                self.poll(now, send, event);
                self.volume.read(event);
            }
            Command::SetAbsVolume(level) => {
                self.poll(now, send, event);
                self.volume.set(level, now, self.mtu.map(|mtu| Wire { mtu, send }));
            }
            _ => return false,
        }
        true
    }

    /// Publish track attributes after the UART responder commits all fields.
    // The staged track object is only needed during a metadata update.
    #[inline(never)]
    pub fn track(&mut self, track: Option<TrackInfo<'_>>, send: &mut impl FnMut(&[u8])) {
        self.target.track(track, self.mtu.map(|mtu| Wire { mtu, send }));
    }

    /// Set playback state after the corresponding media action is applied.
    pub fn playback(&mut self, playback: Playback, position_ms: Option<u32>, send: &mut impl FnMut(&[u8])) {
        self.target.playback(playback, position_ms, self.mtu.map(|mtu| Wire { mtu, send }));
    }

    /// Drop the player state after the control channel has been disconnected.
    pub(crate) fn clear_playback(&mut self) {
        self.target.clear_playback();
    }

    pub(crate) fn next_deadline(&self) -> Option<u64> {
        self.volume.next_deadline()
    }

    pub fn poll(&mut self, now: u64, send: &mut impl FnMut(&[u8]), event: &mut impl FnMut(Event<'static>)) {
        self.volume.poll(now, self.mtu.map(|mtu| Wire { mtu, send }), event);
    }
}
