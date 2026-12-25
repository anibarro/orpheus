//! The `embassy-usb` handler of the sound card: class requests to
//! [`super::request`], the HID interface's requests, stream openings.

use embassy_usb::Handler;
use embassy_usb::control::{InResponse, OutResponse, Recipient, Request, RequestType};
use embassy_usb::types::InterfaceNumber;

use super::desc::Map;
use super::request::{self, ClassRequest, To};
use super::{Card, Change, Controls, Dir, Width, keys};

/// What the class needs from the player.
pub trait Host {
    /// Run `f` on the shared controls.
    fn controls<R>(&mut self, f: impl FnOnce(&mut Controls) -> R) -> R;
    /// The computer changed a control (already in the controls).
    fn changed(&mut self, what: Change);
    /// The computer opened (`Some`) or closed a stream. Set the endpoint
    /// up here (see [`super::desc`]).
    fn stream(&mut self, dir: Dir, width: Option<Width>);
    /// The computer configured the device, or the bus was reset (`false`:
    /// both streams are closed).
    fn configured(&mut self, on: bool);
    /// The bus went to sleep or woke up.
    fn suspended(&mut self, _on: bool) {}
}

/// The sound card's class state.
pub struct SoundCard<H: Host> {
    pub card: Card,
    pub map: Map,
    pub host: H,
    /// HID idle rate (4 ms units; stored for `GET_IDLE`, reports are sent on
    /// change only).
    idle: u8,
}

impl<H: Host> SoundCard<H> {
    pub const fn new(card: Card, map: Map, host: H) -> Self {
        Self { card, map, host, idle: 0 }
    }

    fn dir_of(&self, iface: u8) -> Option<Dir> {
        if self.map.play_if == Some(iface) {
            Some(Dir::Playback)
        } else if self.map.capture_if == Some(iface) {
            Some(Dir::Capture)
        } else {
            None
        }
    }

    /// The request is for the HID interface.
    fn for_keys(&self, r: &Request) -> bool {
        r.recipient == Recipient::Interface && self.map.keys_if.is_some_and(|i| r.index == u16::from(i))
    }

    /// An audio class request (`None`: someone else's).
    fn audio(&self, r: &Request) -> Option<ClassRequest> {
        if r.request_type != RequestType::Class {
            return None;
        }
        let to = match r.recipient {
            Recipient::Interface => To::Interface,
            Recipient::Endpoint => To::Endpoint,
            _ => return None,
        };
        Some(ClassRequest { to, request: r.request, value: r.value, index: r.index })
    }
}

impl<H: Host> Handler for SoundCard<H> {
    fn reset(&mut self) {
        self.host.configured(false);
    }

    fn configured(&mut self, on: bool) {
        self.host.configured(on);
    }

    fn suspended(&mut self, on: bool) {
        self.host.suspended(on);
    }

    fn set_alternate_setting(&mut self, iface: InterfaceNumber, alt: u8) {
        if let Some(d) = self.dir_of(iface.into()) {
            self.host.stream(d, Width::from_alt(alt));
        }
    }

    fn control_out(&mut self, r: Request, data: &[u8]) -> Option<OutResponse> {
        if self.for_keys(&r) && r.request_type == RequestType::Class {
            return Some(if r.request == keys::SET_IDLE && data.is_empty() {
                self.idle = (r.value >> 8) as u8;
                OutResponse::Accepted
            } else {
                OutResponse::Rejected
            });
        }
        let c = self.audio(&r)?;
        let card = self.card;
        Some(match self.host.controls(|k| request::set(&card, k, &c, data)) {
            Ok(what) => {
                self.host.changed(what);
                OutResponse::Accepted
            }
            Err(request::Refused) => OutResponse::Rejected,
        })
    }

    fn control_in<'a>(&'a mut self, r: Request, buf: &'a mut [u8]) -> Option<InResponse<'a>> {
        let want = usize::from(r.length);
        if self.for_keys(&r) {
            let reply: &[u8] = match (r.request_type, r.request, (r.value >> 8) as u8) {
                (RequestType::Standard, Request::GET_DESCRIPTOR, keys::DESC_REPORT) => {
                    &keys::REPORT_DESCRIPTOR
                }
                (RequestType::Standard, Request::GET_DESCRIPTOR, keys::DESC_HID) => {
                    let h = &keys::HID_DESCRIPTOR;
                    let n = h.len() + 2;
                    let b = buf.get_mut(..n)?;
                    b[0] = n as u8;
                    b[1] = keys::DESC_HID;
                    b[2..].copy_from_slice(h);
                    &buf[..n]
                }
                // The input report: nothing is held.
                (RequestType::Class, keys::GET_REPORT, 1) => &[0; keys::REPORT_LEN],
                (RequestType::Class, keys::GET_IDLE, _) => core::slice::from_ref(&self.idle),
                (RequestType::Class, ..) => return Some(InResponse::Rejected),
                _ => return None,
            };
            return Some(InResponse::Accepted(&reply[..reply.len().min(want)]));
        }
        let c = self.audio(&r)?;
        let card = self.card;
        Some(match self.host.controls(|k| request::get(&card, k, &c, buf)) {
            Ok(n) => InResponse::Accepted(&buf[..n.min(want)]),
            Err(request::Refused) => InResponse::Rejected,
        })
    }
}
