//! The audio class requests (USB Audio 2.0 §5.2, USB Audio 1.0 §5.2), as
//! functions over [`Controls`]: no USB stack, no hardware. Whatever is not
//! listed here is refused (a stall), whatever its fields hold.

use super::{
    CAPTURE_RANGE, CAPTURE_RATES, Card, Change, Controls, Dir, Level, PLAY_RANGE, PLAY_RATES, Range, Version,
    entity, ep,
};

/// USB Audio 2.0 request codes (§A.14).
pub const CUR: u8 = 0x01;
pub const RANGE: u8 = 0x02;
/// USB Audio 1.0 request codes (§A.9).
pub const SET_CUR: u8 = 0x01;
pub const GET_CUR: u8 = 0x81;
pub const GET_MIN: u8 = 0x82;
pub const GET_MAX: u8 = 0x83;
pub const GET_RES: u8 = 0x84;

/// Control selectors.
pub const CS_SAM_FREQ: u8 = 0x01;
pub const CS_CLOCK_VALID: u8 = 0x02;
pub const CX_CLOCK_SELECTOR: u8 = 0x01;
pub const FU_MUTE: u8 = 0x01;
pub const FU_VOLUME: u8 = 0x02;
pub const EP_SAMPLING_FREQ: u8 = 0x01;

/// Whom a request is addressed to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum To {
    Interface,
    Endpoint,
}

/// A class request, without its data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClassRequest {
    pub to: To,
    pub request: u8,
    /// Control selector (high byte), channel or pin (low byte).
    pub value: u16,
    /// Entity (high byte) and interface, or the endpoint.
    pub index: u16,
}

/// The request is not one this card answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Refused;

/// Longest reply: two sampling-frequency sub-ranges.
pub const MAX_REPLY: usize = 2 + 12 * 2;

struct Reply<'a> {
    b: &'a mut [u8],
    n: usize,
}

impl Reply<'_> {
    fn put(&mut self, v: &[u8]) -> Result<(), Refused> {
        self.b.get_mut(self.n..self.n + v.len()).ok_or(Refused)?.copy_from_slice(v);
        self.n += v.len();
        Ok(())
    }
}

impl ClassRequest {
    const fn selector(&self) -> u8 {
        (self.value >> 8) as u8
    }
    const fn channel(&self) -> u8 {
        self.value as u8
    }
}

/// The feature unit `id` of `card`: its direction.
fn feature(card: &Card, id: u8) -> Option<Dir> {
    match id {
        entity::PLAY_FEATURE if card.playback => Some(Dir::Playback),
        entity::CAPTURE_FEATURE if card.capture > 0 => Some(Dir::Capture),
        _ => None,
    }
}

const fn range(d: Dir) -> Range {
    match d {
        Dir::Playback => PLAY_RANGE,
        Dir::Capture => CAPTURE_RANGE,
    }
}

const fn level(c: &Controls, d: Dir) -> Level {
    match d {
        Dir::Playback => c.play,
        Dir::Capture => c.capture,
    }
}

/// The clock source `id`: its direction and rates.
fn clock(card: &Card, id: u8) -> Option<(Dir, &'static [u32])> {
    match id {
        entity::PLAY_CLOCK if card.playback => Some((Dir::Playback, &PLAY_RATES)),
        entity::CAPTURE_CLOCK if card.capture > 0 => Some((Dir::Capture, &CAPTURE_RATES)),
        _ => None,
    }
}

const fn rate(c: &Controls, d: Dir) -> u32 {
    match d {
        Dir::Playback => c.play_rate,
        Dir::Capture => c.capture_rate,
    }
}

fn set_rate(c: &mut Controls, d: Dir, rates: &[u32], v: u32) -> Result<Change, Refused> {
    if !rates.contains(&v) {
        return Err(Refused);
    }
    Ok(match d {
        Dir::Playback => {
            c.play_rate = v;
            Change::PlayRate
        }
        Dir::Capture => {
            c.capture_rate = v;
            Change::CaptureRate
        }
    })
}

/// The selector exists when there is a playback clock to choose.
fn has_selector(card: &Card) -> bool {
    card.playback && card.capture > 0
}

/// A device-to-host request: the reply into `buf` (the caller cuts it to
/// wLength); its length.
pub fn get(card: &Card, c: &Controls, r: &ClassRequest, buf: &mut [u8]) -> Result<usize, Refused> {
    let mut out = Reply { b: buf, n: 0 };
    match card.version {
        Version::Uac2 => get2(card, c, r, &mut out)?,
        Version::Uac1 => get1(card, c, r, &mut out)?,
    }
    Ok(out.n)
}

fn get2(card: &Card, c: &Controls, r: &ClassRequest, out: &mut Reply) -> Result<(), Refused> {
    // The audio control interface is 0; the streaming interfaces and
    // endpoints declare no controls.
    if r.to != To::Interface || r.index & 0xFF != 0 {
        return Err(Refused);
    }
    let id = (r.index >> 8) as u8;
    if let Some((d, rates)) = clock(card, id) {
        if r.channel() != 0 {
            return Err(Refused);
        }
        return match (r.request, r.selector()) {
            (CUR, CS_SAM_FREQ) => out.put(&rate(c, d).to_le_bytes()),
            (CUR, CS_CLOCK_VALID) => out.put(&[1]),
            (RANGE, CS_SAM_FREQ) => {
                out.put(&(rates.len() as u16).to_le_bytes())?;
                for f in rates {
                    out.put(&f.to_le_bytes())?;
                    out.put(&f.to_le_bytes())?;
                    out.put(&0u32.to_le_bytes())?;
                }
                Ok(())
            }
            _ => Err(Refused),
        };
    }
    if id == entity::CAPTURE_SELECTOR && has_selector(card) {
        return match (r.request, r.selector(), r.channel()) {
            (CUR, CX_CLOCK_SELECTOR, 0) => out.put(&[c.capture_clock]),
            _ => Err(Refused),
        };
    }
    let d = feature(card, id).ok_or(Refused)?;
    if r.channel() != 0 {
        return Err(Refused);
    }
    let l = level(c, d);
    match (r.request, r.selector()) {
        (CUR, FU_MUTE) => out.put(&[u8::from(l.mute)]),
        (CUR, FU_VOLUME) => out.put(&l.volume.to_le_bytes()),
        (RANGE, FU_VOLUME) => {
            let g = range(d);
            out.put(&1u16.to_le_bytes())?;
            for v in [g.min, g.max, g.res] {
                out.put(&v.to_le_bytes())?;
            }
            Ok(())
        }
        _ => Err(Refused),
    }
}

/// The stream of a data endpoint (USB Audio 1.0's sampling frequency
/// control lives there).
fn endpoint(card: &Card, index: u16) -> Option<(Dir, &'static [u32])> {
    match index {
        i if i == u16::from(ep::PLAY) && card.playback => Some((Dir::Playback, &PLAY_RATES)),
        i if i == u16::from(ep::CAPTURE) && card.capture > 0 => Some((Dir::Capture, &CAPTURE_RATES)),
        _ => None,
    }
}

fn get1(card: &Card, c: &Controls, r: &ClassRequest, out: &mut Reply) -> Result<(), Refused> {
    if r.to == To::Endpoint {
        let (d, rates) = endpoint(card, r.index).ok_or(Refused)?;
        if r.selector() != EP_SAMPLING_FREQ || r.channel() != 0 {
            return Err(Refused);
        }
        let v = match r.request {
            GET_CUR => rate(c, d),
            GET_MIN => rates[0],
            GET_MAX => rates[rates.len() - 1],
            _ => return Err(Refused),
        };
        return out.put(&v.to_le_bytes()[..3]);
    }
    if r.index & 0xFF != 0 {
        return Err(Refused);
    }
    let d = feature(card, (r.index >> 8) as u8).ok_or(Refused)?;
    if r.channel() != 0 {
        return Err(Refused);
    }
    let (l, g) = (level(c, d), range(d));
    match (r.request, r.selector()) {
        (GET_CUR, FU_MUTE) => out.put(&[u8::from(l.mute)]),
        (GET_CUR, FU_VOLUME) => out.put(&l.volume.to_le_bytes()),
        (GET_MIN, FU_VOLUME) => out.put(&g.min.to_le_bytes()),
        (GET_MAX, FU_VOLUME) => out.put(&g.max.to_le_bytes()),
        (GET_RES, FU_VOLUME) => out.put(&g.res.to_le_bytes()),
        _ => Err(Refused),
    }
}

/// A host-to-device request: `c` changed as asked (volumes to the nearest
/// step, as the class allows) and what changed. The data must have exactly
/// the control's length. Nothing is changed when it is refused.
pub fn set(card: &Card, c: &mut Controls, r: &ClassRequest, data: &[u8]) -> Result<Change, Refused> {
    if r.request != CUR {
        // CUR and SET_CUR have the same code; nothing else can be set.
        return Err(Refused);
    }
    if r.to == To::Endpoint {
        if card.version != Version::Uac1 {
            return Err(Refused);
        }
        let (d, rates) = endpoint(card, r.index).ok_or(Refused)?;
        return match (r.selector(), r.channel(), data) {
            (EP_SAMPLING_FREQ, 0, &[a, b, e]) => set_rate(c, d, rates, u32::from_le_bytes([a, b, e, 0])),
            _ => Err(Refused),
        };
    }
    if r.index & 0xFF != 0 || r.channel() != 0 {
        return Err(Refused);
    }
    let id = (r.index >> 8) as u8;
    if card.version == Version::Uac2 {
        if let Some((d, rates)) = clock(card, id) {
            let v = <[u8; 4]>::try_from(data).map_err(|_| Refused)?;
            if r.selector() != CS_SAM_FREQ {
                return Err(Refused);
            }
            return set_rate(c, d, rates, u32::from_le_bytes(v));
        }
        if id == entity::CAPTURE_SELECTOR && has_selector(card) {
            return match (r.selector(), data) {
                (CX_CLOCK_SELECTOR, &[pin @ 1..=2]) => {
                    c.capture_clock = pin;
                    Ok(Change::CaptureClock)
                }
                _ => Err(Refused),
            };
        }
    }
    let d = feature(card, id).ok_or(Refused)?;
    let l = match d {
        Dir::Playback => &mut c.play,
        Dir::Capture => &mut c.capture,
    };
    match (r.selector(), data) {
        (FU_MUTE, &[m @ 0..=1]) => {
            l.mute = m == 1;
            Ok(if d == Dir::Playback { Change::PlayMute } else { Change::CaptureMute })
        }
        (FU_VOLUME, &[a, b]) => {
            l.volume = range(d).snap(i16::from_le_bytes([a, b]));
            Ok(if d == Dir::Playback { Change::PlayVolume } else { Change::CaptureVolume })
        }
        _ => Err(Refused),
    }
}
