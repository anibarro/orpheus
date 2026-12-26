//! The generator's presets: built-in ones, and the user's four in one
//! small file (`/.orpheus/jack/presets.bin`).
//!
//! The file, little-endian: `"OJP1"`, [`SLOTS`] records of
//! [`RECORD`] bytes (first byte 0: empty, 1: a [`Config`]), the CRC-32 of
//! all of it. A record that is not a valid configuration (any value out of
//! range) reads as an empty slot, a file with a wrong length, sign or CRC
//! as four empty ones: whatever is on the card, only a configuration that
//! [`Config::check`] passes comes out.

use crate::generator::{Channels, Config, Sweep, Tone, Wave};
use crate::limits::Limits;

/// The user's presets.
pub const SLOTS: usize = 4;
/// Bytes of one.
pub const RECORD: usize = 38;
/// Bytes of the file.
pub const FILE: usize = 4 + SLOTS * RECORD + 4;
const SIGN: &[u8; 4] = b"OJP1";

/// The built-in presets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BuiltIn {
    /// 1 kHz, −20 dBFS.
    Reference,
    /// 440 Hz, −20 dBFS.
    A440,
    /// 20 Hz to 20 kHz in 10 s, once, −20 dBFS.
    Sweep,
    /// Pink noise, −20 dBFS (speaker checks).
    Pink,
    /// Left 440 Hz, right 880 Hz: which side is which.
    Sides,
    /// 100 Hz, the right contact upside down: polarity and wiring.
    Polarity,
    /// 997 Hz at −1 dBFS: distortion on the measuring rig (M13).
    Distortion,
    /// Ten steps from 20 Hz to 20 kHz: the frequency response.
    Response,
}

impl BuiltIn {
    pub const ALL: [BuiltIn; 8] = [
        BuiltIn::Reference,
        BuiltIn::A440,
        BuiltIn::Sweep,
        BuiltIn::Pink,
        BuiltIn::Sides,
        BuiltIn::Polarity,
        BuiltIn::Distortion,
        BuiltIn::Response,
    ];

    /// What it plays.
    #[must_use]
    pub const fn config(self) -> Config {
        let d = Config::DEFAULT;
        match self {
            BuiltIn::Reference => d,
            BuiltIn::A440 => Config { left: Tone { chz: 44_000, ..d.left }, ..d },
            BuiltIn::Sweep => Config {
                left: Tone { wave: Wave::Sweep, ..d.left },
                sweep: Sweep { repeat: false, ..d.sweep },
                ..d
            },
            BuiltIn::Pink => Config { left: Tone { wave: Wave::Pink, ..d.left }, ..d },
            BuiltIn::Sides => Config {
                left: Tone { chz: 44_000, ..d.left },
                right: Tone { chz: 88_000, ..d.right },
                channels: Channels::Separate,
                ..d
            },
            BuiltIn::Polarity => Config { left: Tone { chz: 10_000, ..d.left }, invert: true, ..d },
            BuiltIn::Distortion => Config { left: Tone { chz: 99_700, db10: -10, ..d.left }, ..d },
            BuiltIn::Response => Config { left: Tone { wave: Wave::Steps, ..d.left }, ..d },
        }
    }
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, b| {
        (0..8).fold(c ^ u32::from(*b), |c, _| if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 })
    })
}

/// Reads fields one after the other.
struct Cur<'a> {
    b: &'a [u8],
    at: usize,
}

impl Cur<'_> {
    fn u8(&mut self) -> u8 {
        let v = self.b.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.u8(), self.u8()])
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes([self.u8(), self.u8(), self.u8(), self.u8()])
    }
}

fn put(c: &Config, out: &mut [u8]) {
    let mut at = 0;
    let mut w = |b: &[u8]| {
        if let Some(d) = out.get_mut(at..at + b.len()) {
            d.copy_from_slice(b);
        }
        at += b.len();
    };
    w(&[1, c.left.wave as u8, c.right.wave as u8, c.channels as u8]);
    w(&c.left.chz.to_le_bytes());
    w(&c.right.chz.to_le_bytes());
    w(&c.left.db10.to_le_bytes());
    w(&c.right.db10.to_le_bytes());
    let bit = |b: bool, n: u8| u8::from(b) << n;
    w(&[
        bit(c.invert, 0)
            | bit(c.hard, 1)
            | bit(c.sweep.log, 2)
            | bit(c.sweep.repeat, 3)
            | bit(c.rate == 44_100, 4),
        c.duty,
    ]);
    w(&c.phase.to_le_bytes());
    w(&c.sweep.from.to_le_bytes());
    w(&c.sweep.to.to_le_bytes());
    w(&c.sweep.secs.to_le_bytes());
    w(&[c.sweep.steps, c.sweep.lines]);
    w(&c.burst_on.to_le_bytes());
    w(&c.burst_off.to_le_bytes());
    w(&c.timer.to_le_bytes());
}

fn take(b: &[u8]) -> Option<Config> {
    let mut r = Cur { b, at: 0 };
    if r.u8() != 1 {
        return None;
    }
    let wave = |v: u8| Wave::ALL.get(usize::from(v)).copied();
    let (left, right) = (wave(r.u8())?, wave(r.u8())?);
    let channels = match r.u8() {
        0 => Channels::Both,
        1 => Channels::Left,
        2 => Channels::Right,
        3 => Channels::Separate,
        _ => return None,
    };
    let (lf, rf) = (r.u32(), r.u32());
    let (ll, rl) = (r.u16() as i16, r.u16() as i16);
    let flags = r.u8();
    let duty = r.u8();
    let phase = r.u16();
    let sweep = Sweep {
        from: r.u32(),
        to: r.u32(),
        secs: r.u16(),
        log: flags & 4 != 0,
        repeat: flags & 8 != 0,
        steps: r.u8(),
        lines: r.u8(),
    };
    let c = Config {
        left: Tone { wave: left, chz: lf, db10: ll },
        right: Tone { wave: right, chz: rf, db10: rl },
        channels,
        phase,
        invert: flags & 1 != 0,
        duty,
        sweep,
        burst_on: r.u16(),
        burst_off: r.u16(),
        rate: if flags & 16 != 0 { 44_100 } else { 48_000 },
        hard: flags & 2 != 0,
        timer: r.u16(),
    };
    (flags < 32 && c.check(&Limits::UNMEASURED).is_ok()).then_some(c)
}

/// The user's presets.
pub type Slots = [Option<Config>; SLOTS];

/// The file for `slots`.
#[must_use]
pub fn write(slots: &Slots) -> [u8; FILE] {
    let mut f = [0u8; FILE];
    f[..4].copy_from_slice(SIGN);
    for (s, r) in slots.iter().zip(f[4..].chunks_exact_mut(RECORD)) {
        if let Some(c) = s {
            put(c, r);
        }
    }
    let crc = crc32(&f[..FILE - 4]);
    f[FILE - 4..].copy_from_slice(&crc.to_le_bytes());
    f
}

/// What a file holds (four empty slots if it is damaged).
#[must_use]
pub fn read(file: &[u8]) -> Slots {
    let mut out = [None; SLOTS];
    let Some((body, crc)) = file.split_last_chunk::<4>().filter(|(b, _)| b.len() == FILE - 4) else {
        return out;
    };
    if body[..4] != *SIGN || crc32(body) != u32::from_le_bytes(*crc) {
        return out;
    }
    for (s, r) in out.iter_mut().zip(body[4..].chunks_exact(RECORD)) {
        *s = take(r);
    }
    out
}
