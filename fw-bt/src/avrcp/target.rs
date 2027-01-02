use orpheus_bt::proto::{Event, Key};
use orpheus_bt::transmitter::TrackInfo;

use super::wire::{COMPANY, PANEL, Vendor, Wire};
use super::{
    ACCEPTED, CHANGED, CONTROL, GET_CAPABILITIES, INTERIM, NOT_IMPLEMENTED, NOTIFY, REGISTER_NOTIFICATION,
    REJECTED, STABLE, STATUS,
};

const GET_ELEMENT_ATTRIBUTES: u8 = 0x20;
const GET_PLAY_STATUS: u8 = 0x30;
const PLAYBACK_CHANGED: u8 = 1;
const TRACK_CHANGED: u8 = 2;
const INVALID_PARAMETER: u8 = 1;
const SUPPORTED_ATTRIBUTES: [u32; 5] = [1, 2, 3, 6, 7];
const FIELD_BYTES: [usize; 4] = TrackInfo::FIELD_BYTES;
const FIELD_OFFSETS: [usize; 4] =
    [0, FIELD_BYTES[0], FIELD_BYTES[0] + FIELD_BYTES[1], FIELD_BYTES[0] + FIELD_BYTES[1] + FIELD_BYTES[2]];
const TRACK_BYTES: usize = FIELD_OFFSETS[3] + FIELD_BYTES[3];
const MAX_ATTRIBUTES: usize = 1 + 7 * 8 + TRACK_BYTES + 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playback {
    Stopped = 0,
    Playing = 1,
    Paused = 2,
}

#[derive(PartialEq, Eq)]
struct Track {
    length_ms: u32,
    lengths: [u8; 4],
    bytes: [u8; TRACK_BYTES],
}

impl Track {
    fn new(info: TrackInfo<'_>) -> Self {
        let mut track =
            Self { length_ms: u32::from(info.length_s) * 1000, lengths: [0; 4], bytes: [0; TRACK_BYTES] };
        for (i, field) in info.fields.into_iter().enumerate() {
            let length = field.floor_char_boundary(field.len().min(FIELD_BYTES[i]));
            let start = FIELD_OFFSETS[i];
            track.lengths[i] = length as u8;
            track.bytes[start..start + length].copy_from_slice(&field.as_bytes()[..length]);
        }
        track
    }

    fn field(&self, index: usize) -> &[u8] {
        let start = FIELD_OFFSETS[index];
        &self.bytes[start..start + usize::from(self.lengths[index])]
    }
}

pub(super) struct Target {
    playback: Playback,
    position_ms: Option<u32>,
    track: Option<Track>,
    playback_notify: Option<u8>,
    track_notify: Option<u8>,
    held_keys: u8,
}

impl Target {
    pub const fn new() -> Self {
        Self {
            playback: Playback::Stopped,
            position_ms: None,
            track: None,
            playback_notify: None,
            track_notify: None,
            held_keys: 0,
        }
    }

    pub fn disconnected(&mut self) {
        self.playback_notify = None;
        self.track_notify = None;
        self.held_keys = 0;
    }

    pub fn clear_playback(&mut self) {
        self.playback = Playback::Stopped;
        self.position_ms = None;
        self.track = None;
    }

    pub fn playback(
        &mut self,
        state: Playback,
        position_ms: Option<u32>,
        wire: Option<Wire<'_, impl FnMut(&[u8])>>,
    ) {
        self.position_ms = position_ms;
        if state != self.playback {
            self.playback = state;
            if let (Some(label), Some(mut wire)) = (self.playback_notify.take(), wire) {
                wire.vendor(label, true, CHANGED, REGISTER_NOTIFICATION, &[PLAYBACK_CHANGED, state as u8]);
            }
        }
    }

    pub fn track(&mut self, info: Option<TrackInfo<'_>>, wire: Option<Wire<'_, impl FnMut(&[u8])>>) {
        let track = info.map(Track::new);
        if track != self.track {
            self.track = track;
            self.position_ms = None;
            if let (Some(label), Some(mut wire)) = (self.track_notify.take(), wire) {
                wire.vendor(label, true, CHANGED, REGISTER_NOTIFICATION, &self.track_notification());
            }
        }
    }

    pub fn command(
        &mut self,
        label: u8,
        avc: &[u8],
        wire: &mut Wire<'_, impl FnMut(&[u8])>,
        event: &mut impl FnMut(Event<'static>),
    ) {
        let [code, address, opcode, operands @ ..] = avc else { return };
        let code = code & 0xf;
        if let Some(vendor) = Vendor::parse(avc) {
            self.vendor(label, vendor, wire);
            return;
        }
        match (code, *address, *opcode, operands) {
            (STATUS, 0xff, 0x30, [_, _, _, _, _]) => {
                wire.avc(label, true, &[STABLE, 0xff, 0x30, 7, PANEL, 0xff, 0xff, 0xff])
            }
            (STATUS, 0xff, 0x31, [7, _, _, _, _]) => {
                wire.avc(label, true, &[STABLE, 0xff, 0x31, 7, PANEL, 0xff, 0xff, 0xff])
            }
            (CONTROL | 2, PANEL, 0x7c, [operation, 0]) => {
                let key = Key::from_code(operation & 0x7f);
                let mask = match key {
                    Key::Play => 1,
                    Key::Stop => 2,
                    Key::Pause => 4,
                    Key::Next => 8,
                    Key::Previous => 16,
                    Key::Other(_) => 0,
                };
                let response = match (mask, code) {
                    (0, _) => NOT_IMPLEMENTED,
                    (_, CONTROL) => ACCEPTED,
                    _ => STABLE,
                };
                wire.avc(label, true, &[response, PANEL, 0x7c, *operation, 0]);
                if response == ACCEPTED {
                    if operation & 0x80 != 0 {
                        self.held_keys &= !mask;
                    } else if self.held_keys & mask == 0 {
                        self.held_keys |= mask;
                        event(Event::Key(key));
                    }
                }
            }
            _ if code <= 4 => wire.avc_response(label, NOT_IMPLEMENTED, &avc[1..]),
            _ => {}
        }
    }

    fn vendor(&mut self, label: u8, pdu: Vendor<'_>, wire: &mut Wire<'_, impl FnMut(&[u8])>) {
        let reject =
            |wire: &mut Wire<'_, _>| wire.vendor(label, true, REJECTED, pdu.pdu, &[INVALID_PARAMETER]);
        match (pdu.pdu, pdu.code, pdu.params) {
            (GET_CAPABILITIES, STATUS, [2]) => {
                wire.vendor(label, true, STABLE, pdu.pdu, &[2, 1, COMPANY[0], COMPANY[1], COMPANY[2]])
            }
            (GET_CAPABILITIES, STATUS, [3]) => {
                wire.vendor(label, true, STABLE, pdu.pdu, &[3, 2, PLAYBACK_CHANGED, TRACK_CHANGED])
            }
            (GET_PLAY_STATUS, STATUS, []) => {
                let mut data = [0; 9];
                let length = self.track.as_ref().map_or(u32::MAX, |track| track.length_ms);
                data[..4].copy_from_slice(&length.to_be_bytes());
                data[4..8].copy_from_slice(&self.position_ms.unwrap_or(u32::MAX).to_be_bytes());
                data[8] = self.playback as u8;
                wire.vendor(label, true, STABLE, pdu.pdu, &data);
            }
            (GET_ELEMENT_ATTRIBUTES, STATUS, _) => {
                let mut data = [0; MAX_ATTRIBUTES];
                if let Some(n) = self.attributes(pdu.params, &mut data) {
                    wire.vendor(label, true, STABLE, pdu.pdu, &data[..n]);
                } else {
                    reject(wire);
                }
            }
            (REGISTER_NOTIFICATION, NOTIFY, [PLAYBACK_CHANGED, _, _, _, _])
                if self.playback_notify.is_none() =>
            {
                self.playback_notify = Some(label);
                wire.vendor(label, true, INTERIM, pdu.pdu, &[PLAYBACK_CHANGED, self.playback as u8]);
            }
            (REGISTER_NOTIFICATION, NOTIFY, [TRACK_CHANGED, _, _, _, _]) if self.track_notify.is_none() => {
                self.track_notify = Some(label);
                wire.vendor(label, true, INTERIM, pdu.pdu, &self.track_notification());
            }
            (GET_CAPABILITIES | GET_PLAY_STATUS | GET_ELEMENT_ATTRIBUTES | REGISTER_NOTIFICATION, _, _) => {
                reject(wire)
            }
            _ if pdu.code <= 4 => wire.vendor(label, true, NOT_IMPLEMENTED, pdu.pdu, &[]),
            _ => {}
        }
    }

    fn track_notification(&self) -> [u8; 9] {
        let mut params = [if self.track.is_some() { 0 } else { 0xff }; 9];
        params[0] = TRACK_CHANGED;
        params
    }

    fn attributes(&self, params: &[u8], output: &mut [u8; MAX_ATTRIBUTES]) -> Option<usize> {
        let track = self.track.as_ref()?;
        let (identifier, body) = params.split_first_chunk::<8>()?;
        let (&count, ids) = body.split_first()?;
        if *identifier != [0; 8] || ids.len() != usize::from(count) * 4 {
            return None;
        }
        let mut remaining = 0u8;
        let mut cursor = 1;
        let mut duration = [0; 8];
        let digits = decimal(track.length_ms, &mut duration);
        let attributes = if count == 0 { SUPPORTED_ATTRIBUTES.as_slice() } else { &[] };
        for attribute in
            attributes.iter().copied().chain(ids.as_chunks::<4>().0.iter().copied().map(u32::from_be_bytes))
        {
            if !(1..=7).contains(&attribute) || remaining & (1 << attribute) != 0 {
                continue;
            }
            remaining |= 1 << attribute;
            let text = match attribute {
                1..=3 => track.field(attribute as usize - 1),
                6 => track.field(3),
                7 => digits,
                _ => &[],
            };
            let length = text.len() as u16;
            output[cursor..cursor + 4].copy_from_slice(&attribute.to_be_bytes());
            output[cursor + 4..cursor + 8].copy_from_slice(&[0, 106, (length >> 8) as u8, length as u8]);
            cursor += 8;
            output[cursor..cursor + text.len()].copy_from_slice(text);
            cursor += text.len();
        }
        output[0] = remaining.count_ones() as u8;
        (remaining != 0).then_some(cursor)
    }
}

fn decimal(mut value: u32, storage: &mut [u8; 8]) -> &[u8] {
    let mut start = storage.len();
    loop {
        start -= 1;
        storage[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return &storage[start..];
        }
    }
}
