//! The sound card's descriptors, through `embassy-usb`'s builder (USB
//! Audio 2.0 §4, 1.0 §4; golden bytes in `tests/uac.rs`).
//!
//! ```text
//!  computer → [4 USB stream] → (5 volume, mute) → [6 headphones]     clock 1
//!  computer ← [9 USB stream] ← (8 gain, mute) ← [7 microphone]       clock 3 ← 2 or 1
//! ```
//!
//! The clocks exist in USB Audio 2.0 only; 1.0 sets each data endpoint's
//! rate. Every streaming interface has the alternate settings 0 (closed),
//! 1 (16 bits) and 2 (24 bits), all with the same endpoint address:
//! `embassy-usb` enables and disables that address once per alternate
//! setting, so the driver must set the endpoint up from
//! [`super::class::Host::stream`], which comes last.

use embassy_usb::Builder;
use embassy_usb::descriptor::{SynchronizationType, UsageType};
use embassy_usb_driver::{Driver, EndpointAddress, EndpointInfo, EndpointType};

use super::{CAPTURE_RATES, Card, Dir, PLAY_RATES, Version, Width, entity, ep, keys};

const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;
const AUDIO: u8 = 0x01;
const AUDIO_CONTROL: u8 = 0x01;
const AUDIO_STREAMING: u8 = 0x02;
/// Function and interface protocol of USB Audio 2.0.
const IP_2: u8 = 0x20;
const TERMINAL_USB: u16 = 0x0101;
const TERMINAL_MICROPHONE: u16 = 0x0201;
const TERMINAL_HEADPHONES: u16 = 0x0302;

/// Where things ended up.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Map {
    /// Interface numbers (audio control is always 0: the class requests
    /// name it).
    pub play_if: Option<u8>,
    pub capture_if: Option<u8>,
    pub keys_if: Option<u8>,
    /// Driver FIFOs, in allocation order.
    pub play_fifo: Option<u8>,
    pub feedback_fifo: Option<u8>,
    pub capture_fifo: Option<u8>,
    pub notify_fifo: Option<u8>,
    pub keys_fifo: Option<u8>,
}

/// What [`build`] gives back: the driver's endpoints and [`Map`]. The
/// interrupt endpoint that shares its FIFO has no handle of its own.
pub struct Built<'d, D: Driver<'d>> {
    pub play: Option<D::EndpointOut>,
    pub feedback: Option<D::EndpointIn>,
    pub capture: Option<D::EndpointIn>,
    pub notify: Option<D::EndpointIn>,
    pub keys: Option<D::EndpointIn>,
    pub map: Map,
}

/// A small buffer for one descriptor's body.
struct Body {
    b: [u8; 40],
    n: usize,
}

impl Body {
    fn new(b: &[u8]) -> Self {
        let mut s = Self { b: [0; 40], n: 0 };
        s.add(b);
        s
    }
    fn add(&mut self, b: &[u8]) -> &mut Self {
        self.b[self.n..self.n + b.len()].copy_from_slice(b);
        self.n += b.len();
        self
    }
    fn bytes(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

fn input_terminal(v: Version, id: u8, kind: u16, clock: u8, channels: u8) -> Body {
    let t = kind.to_le_bytes();
    // Front left and right; one channel is just mono (0: no position).
    let config = if channels == 2 { 3 } else { 0 };
    match v {
        Version::Uac2 => Body::new(&[0x02, id, t[0], t[1], 0, clock, channels, config, 0, 0, 0, 0, 0, 0, 0]),
        Version::Uac1 => Body::new(&[0x02, id, t[0], t[1], 0, channels, config, 0, 0, 0]),
    }
}

fn output_terminal(v: Version, id: u8, kind: u16, source: u8, clock: u8) -> Body {
    let t = kind.to_le_bytes();
    match v {
        Version::Uac2 => Body::new(&[0x03, id, t[0], t[1], 0, source, clock, 0, 0, 0]),
        Version::Uac1 => Body::new(&[0x03, id, t[0], t[1], 0, source, 0]),
    }
}

/// Mute and volume on the master channel, both settable.
fn feature_unit(v: Version, id: u8, source: u8, channels: u8) -> Body {
    let mut d = Body::new(&[0x06, id, source]);
    match v {
        Version::Uac2 => {
            d.add(&[0x0F, 0, 0, 0]);
            for _ in 0..channels {
                d.add(&[0; 4]);
            }
        }
        Version::Uac1 => {
            d.add(&[1, 0x03]);
            for _ in 0..channels {
                d.add(&[0]);
            }
        }
    }
    d.add(&[0]);
    d
}

/// The units of the audio control interface, in order, to `f`.
fn units(card: &Card, mut f: impl FnMut(&[u8])) {
    let v = card.version;
    let two = v == Version::Uac2;
    if two {
        // Internal, programmable; frequency settable, validity readable.
        if card.playback {
            f(&[0x0A, entity::PLAY_CLOCK, 0x03, 0x07, 0, 0]);
        }
        if card.capture > 0 {
            f(&[0x0A, entity::CAPTURE_CLOCK, 0x03, 0x07, 0, 0]);
        }
    }
    let capture_clock = if card.playback { entity::CAPTURE_SELECTOR } else { entity::CAPTURE_CLOCK };
    if two && card.playback && card.capture > 0 {
        f(&[0x0B, entity::CAPTURE_SELECTOR, 2, entity::CAPTURE_CLOCK, entity::PLAY_CLOCK, 0x03, 0]);
    }
    if card.playback {
        f(input_terminal(v, entity::PLAY_IN, TERMINAL_USB, entity::PLAY_CLOCK, 2).bytes());
        f(feature_unit(v, entity::PLAY_FEATURE, entity::PLAY_IN, 2).bytes());
        f(output_terminal(
            v,
            entity::PLAY_OUT,
            TERMINAL_HEADPHONES,
            entity::PLAY_FEATURE,
            entity::PLAY_CLOCK,
        )
        .bytes());
    }
    if card.capture > 0 {
        let ch = card.capture;
        f(input_terminal(v, entity::CAPTURE_IN, TERMINAL_MICROPHONE, capture_clock, ch).bytes());
        f(feature_unit(v, entity::CAPTURE_FEATURE, entity::CAPTURE_IN, ch).bytes());
        f(output_terminal(v, entity::CAPTURE_OUT, TERMINAL_USB, entity::CAPTURE_FEATURE, capture_clock)
            .bytes());
    }
}

/// bInterval of 1 ms (data, feedback) and of 8 ms (interrupts).
const fn interval(v: Version, ms8: bool) -> u8 {
    match (v, ms8) {
        // 2^(n − 1) microframes.
        (Version::Uac2, false) => 4,
        (Version::Uac2, true) => 7,
        // Frames.
        (Version::Uac1, false) => 1,
        (Version::Uac1, true) => 8,
    }
}

/// Bytes of the feedback value: 16.16 at high speed, 10.14 at full speed.
#[must_use]
pub const fn feedback_bytes(v: Version) -> u16 {
    match v {
        Version::Uac2 => 4,
        Version::Uac1 => 3,
    }
}

/// The 1.0 feedback endpoint's bRefresh: a new value every 2^3 ms.
const REFRESH: u8 = 3;

fn info(addr: u8, ep_type: EndpointType, mps: u16, interval_ms: u8) -> EndpointInfo {
    EndpointInfo { addr: EndpointAddress::from(addr), ep_type, max_packet_size: mps, interval_ms }
}

/// Write the card's interfaces and allocate its endpoints. Must be the
/// builder's first function (audio control = interface 0).
///
/// Endpoint FIFOs: the driver hands them out in the order playback,
/// feedback, capture, then the interrupts ([`Map`]); [`Card::plan`] keeps
/// the number within the controller's.
pub fn build<'d, D: Driver<'d>>(b: &mut Builder<'d, D>, card: &Card) -> Built<'d, D> {
    let v = card.version;
    let protocol = if v == Version::Uac2 { IP_2 } else { 0 };
    let mut out =
        Built { play: None, feedback: None, capture: None, notify: None, keys: None, map: Map::default() };
    let mut fifo = 0u8;
    let mut take = || {
        fifo += 1;
        Some(fifo - 1)
    };
    let streams = u8::from(card.playback) + u8::from(card.capture > 0);
    let mut f = b.function(AUDIO, 0, protocol);
    // --- audio control. The interrupt endpoint's FIFO comes after the
    // audio ones, but its descriptor belongs here: written now, allocated
    // below.
    {
        let mut i = f.interface();
        let mut a = i.alt_setting(AUDIO, AUDIO_CONTROL, protocol, None);
        let mut total = 0usize;
        units(card, |d| total += d.len() + 2);
        match v {
            Version::Uac2 => {
                let t = (total + 9) as u16;
                // Category: headset.
                a.descriptor(CS_INTERFACE, &[0x01, 0x00, 0x02, 0x04, t as u8, (t >> 8) as u8, 0]);
            }
            Version::Uac1 => {
                let t = (total + 8 + usize::from(streams)) as u16;
                let mut h = Body::new(&[0x01, 0x00, 0x01, t as u8, (t >> 8) as u8, streams]);
                for n in 1..=streams {
                    h.add(&[n]);
                }
                a.descriptor(CS_INTERFACE, h.bytes());
            }
        }
        units(card, |d| a.descriptor(CS_INTERFACE, d));
        if card.notify {
            let (len, extra): (u16, &[u8]) = match v {
                Version::Uac2 => (6, &[]),
                Version::Uac1 => (2, &[0, 0]),
            };
            a.endpoint_descriptor(
                &info(ep::NOTIFY, EndpointType::Interrupt, len, interval(v, true)),
                SynchronizationType::NoSynchronization,
                UsageType::DataEndpoint,
                extra,
            );
        }
    }
    // --- the streams.
    for dir in [Dir::Playback, Dir::Capture] {
        let there = match dir {
            Dir::Playback => card.playback,
            Dir::Capture => card.capture > 0,
        };
        if !there {
            continue;
        }
        let (addr, terminal, channels, rates) = match dir {
            Dir::Playback => (ep::PLAY, entity::PLAY_IN, 2, &PLAY_RATES[..]),
            Dir::Capture => (ep::CAPTURE, entity::CAPTURE_OUT, card.capture, &CAPTURE_RATES[..]),
        };
        let mut i = f.interface();
        let number = u8::from(i.interface_number());
        // Closed: no endpoint, no bandwidth.
        let _ = i.alt_setting(AUDIO, AUDIO_STREAMING, protocol, None);
        for w in [Width::S16, Width::S24] {
            let mut a = i.alt_setting(AUDIO, AUDIO_STREAMING, protocol, None);
            let slot = w.slot(v) as u8;
            let config = if channels == 2 { 3 } else { 0 };
            match v {
                Version::Uac2 => {
                    // PCM, no controls; type I format.
                    a.descriptor(
                        CS_INTERFACE,
                        &[0x01, terminal, 0, 1, 1, 0, 0, 0, channels, config, 0, 0, 0, 0],
                    );
                    a.descriptor(CS_INTERFACE, &[0x02, 1, slot, w.bits()]);
                }
                Version::Uac1 => {
                    a.descriptor(CS_INTERFACE, &[0x01, terminal, 1, 1, 0]);
                    let mut t = Body::new(&[0x02, 1, channels, slot, w.bits(), rates.len() as u8]);
                    for r in rates {
                        t.add(&r.to_le_bytes()[..3]);
                    }
                    a.descriptor(CS_INTERFACE, t.bytes());
                }
            }
            let mps = card.max_packet(dir, w) as u16;
            let biggest = card.max_packet(dir, Width::S24).max(card.max_packet(dir, Width::S16)) as u16;
            let first = w == Width::S16;
            let int = interval(v, false);
            let mut sync = SynchronizationType::Asynchronous;
            if dir == Dir::Playback {
                if !card.feedback {
                    sync = SynchronizationType::Adaptive;
                }
                if first {
                    let e = a.alloc_endpoint_out(EndpointType::Isochronous, Some(addr.into()), biggest, int);
                    out.play = Some(e);
                    out.map.play_fifo = take();
                }
            } else if first {
                let e = a.alloc_endpoint_in(EndpointType::Isochronous, Some(addr.into()), biggest, int);
                out.capture = Some(e);
                out.map.capture_fifo = take();
            }
            let with_feedback = dir == Dir::Playback && card.feedback;
            // 1.0's endpoint descriptors have two bytes more: bRefresh and
            // the feedback endpoint's address.
            let extra = [0, if with_feedback { ep::FEEDBACK } else { 0 }];
            let extra: &[u8] = if v == Version::Uac1 { &extra } else { &[] };
            a.endpoint_descriptor(
                &info(addr, EndpointType::Isochronous, mps, int),
                sync,
                UsageType::DataEndpoint,
                extra,
            );
            match v {
                Version::Uac2 => a.descriptor(CS_ENDPOINT, &[0x01, 0, 0, 0, 0, 0]),
                // The sampling frequency is the endpoint's control.
                Version::Uac1 => a.descriptor(CS_ENDPOINT, &[0x01, 0x01, 0, 0, 0]),
            }
            if with_feedback {
                let len = feedback_bytes(v);
                if first {
                    let e =
                        a.alloc_endpoint_in(EndpointType::Isochronous, Some(ep::FEEDBACK.into()), len, int);
                    out.feedback = Some(e);
                    out.map.feedback_fifo = take();
                }
                // 1.0 predates the usage bits: a plain isochronous endpoint
                // that the data endpoint's bSynchAddress names.
                let (usage, extra): (_, &[u8]) = match v {
                    Version::Uac2 => (UsageType::FeedbackEndpoint, &[]),
                    Version::Uac1 => (UsageType::DataEndpoint, &[REFRESH, 0]),
                };
                a.endpoint_descriptor(
                    &info(ep::FEEDBACK, EndpointType::Isochronous, len, int),
                    SynchronizationType::NoSynchronization,
                    usage,
                    extra,
                );
            }
        }
        match dir {
            Dir::Playback => out.map.play_if = Some(number),
            Dir::Capture => out.map.capture_if = Some(number),
        }
    }
    drop(f);
    if !card.keys {
        return out;
    }
    // --- the media keys.
    let mut f = b.function(keys::CLASS, 0, 0);
    let mut i = f.interface();
    out.map.keys_if = Some(i.interface_number().into());
    let mut a = i.alt_setting(keys::CLASS, 0, 0, None);
    a.descriptor(keys::DESC_HID, &keys::HID_DESCRIPTOR);
    let mps = keys::REPORT_LEN as u16;
    a.endpoint_descriptor(
        &info(ep::KEYS, EndpointType::Interrupt, mps, interval(v, true)),
        SynchronizationType::NoSynchronization,
        UsageType::DataEndpoint,
        &[],
    );
    // The interrupt FIFOs, last: keys first, then the notifications, or
    // one for both.
    let e = a.alloc_endpoint_in(EndpointType::Interrupt, Some(ep::KEYS.into()), 8, interval(v, true));
    out.keys = Some(e);
    out.map.keys_fifo = take();
    if card.notify {
        if card.shares_interrupt() {
            out.map.notify_fifo = out.map.keys_fifo;
        } else {
            let e =
                a.alloc_endpoint_in(EndpointType::Interrupt, Some(ep::NOTIFY.into()), 8, interval(v, true));
            out.notify = Some(e);
            out.map.notify_fifo = take();
        }
    }
    out
}
