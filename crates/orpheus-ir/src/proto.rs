//! Protocols: a [`Code`] and its encoder.
//!
//! Each encoder names the page its timings come from; the decoder that
//! checks them (`receiver`) uses another source.

use crate::signal::{Full, Signal};
use crate::text::{Out, same_name};

/// The protocols the encoders know.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Protocol {
    /// NEC: 32 bits, the short repeat code while held.
    Nec,
    /// NEC, the whole frame again while held.
    Nec2,
    /// Samsung, 32 bits (NECx2).
    Samsung,
    /// Sony SIRC.
    Sirc12,
    Sirc15,
    Sirc20,
    /// Philips RC-5, with the 7th command bit (RC-5X).
    Rc5,
    /// Philips RC-6 mode 0.
    Rc6,
    /// Panasonic: Kaseikyo with its maker code and check byte.
    Panasonic,
    /// Kaseikyo of any maker, with the family's nominal check nibbles.
    Kaseikyo,
    Jvc,
    Sharp,
}

impl Protocol {
    pub const ALL: [Protocol; 12] = [
        Protocol::Nec,
        Protocol::Nec2,
        Protocol::Samsung,
        Protocol::Sirc12,
        Protocol::Sirc15,
        Protocol::Sirc20,
        Protocol::Rc5,
        Protocol::Rc6,
        Protocol::Panasonic,
        Protocol::Kaseikyo,
        Protocol::Jvc,
        Protocol::Sharp,
    ];

    /// As shown on the screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Protocol::Nec => "NEC",
            Protocol::Nec2 => "NEC2",
            Protocol::Samsung => "Samsung",
            Protocol::Sirc12 => "Sony12",
            Protocol::Sirc15 => "Sony15",
            Protocol::Sirc20 => "Sony20",
            Protocol::Rc5 => "RC5",
            Protocol::Rc6 => "RC6",
            Protocol::Panasonic => "Panasonic",
            Protocol::Kaseikyo => "Kaseikyo",
            Protocol::Jvc => "JVC",
            Protocol::Sharp => "Sharp",
        }
    }

    /// The protocol a file calls `s` (case, spaces and signs ignored).
    #[must_use]
    pub fn from_name(s: &[u8]) -> Option<Protocol> {
        const NAMES: &[(&[u8], Protocol)] = &[
            (b"nec", Protocol::Nec),
            (b"nec1", Protocol::Nec),
            (b"necext", Protocol::Nec),
            (b"nec2", Protocol::Nec2),
            (b"samsung", Protocol::Samsung),
            (b"samsung32", Protocol::Samsung),
            (b"necx2", Protocol::Samsung),
            (b"sony", Protocol::Sirc12),
            (b"sirc", Protocol::Sirc12),
            (b"sony12", Protocol::Sirc12),
            (b"sirc12", Protocol::Sirc12),
            (b"sony15", Protocol::Sirc15),
            (b"sirc15", Protocol::Sirc15),
            (b"sony20", Protocol::Sirc20),
            (b"sirc20", Protocol::Sirc20),
            (b"rc5", Protocol::Rc5),
            (b"rc-5", Protocol::Rc5),
            (b"rc5x", Protocol::Rc5),
            (b"rc6", Protocol::Rc6),
            (b"rc-6", Protocol::Rc6),
            (b"panasonic", Protocol::Panasonic),
            (b"kaseikyo", Protocol::Kaseikyo),
            (b"jvc", Protocol::Jvc),
            (b"sharp", Protocol::Sharp),
        ];
        NAMES.iter().find(|(n, _)| same_name(n, s)).map(|&(_, p)| p)
    }
}

/// One function of a device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Code {
    pub proto: Protocol,
    /// Kaseikyo's maker code (0 otherwise).
    pub maker: u16,
    pub device: u16,
    /// The second address byte where a protocol has one: NEC's (without
    /// it, the inverse of the first; a device above 255 holds both),
    /// Samsung's (without it, the first again), SIRC-20's extension,
    /// Panasonic's and Kaseikyo's sub-device.
    pub sub: Option<u8>,
    pub function: u16,
}

/// Why a code cannot be sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CodeError {
    /// The device number is out of the protocol's range.
    Device,
    /// The protocol has no sub-device.
    Sub,
    /// The function number is out of the protocol's range.
    Function,
    /// Too many times for the buffer.
    TooLong,
}

impl From<Full> for CodeError {
    fn from(_: Full) -> CodeError {
        CodeError::TooLong
    }
}

impl Code {
    #[must_use]
    pub const fn new(proto: Protocol, device: u16, sub: Option<u8>, function: u16) -> Code {
        Code { proto, maker: 0, device, sub, function }
    }

    /// The highest device and function numbers, and whether there is a
    /// sub-device.
    const fn range(self) -> (u16, u16, bool) {
        match self.proto {
            // A device above 255 holds the sub-device already.
            Protocol::Nec | Protocol::Nec2 => (if self.sub.is_some() { 255 } else { u16::MAX }, 255, true),
            Protocol::Samsung | Protocol::Panasonic => (255, 255, true),
            Protocol::Kaseikyo => (15, 255, true),
            Protocol::Sirc12 => (31, 127, false),
            Protocol::Sirc15 => (255, 127, false),
            Protocol::Sirc20 => (31, 127, true),
            Protocol::Rc5 => (31, 127, false),
            Protocol::Rc6 | Protocol::Jvc => (255, 255, false),
            Protocol::Sharp => (31, 255, false),
        }
    }

    /// Whether the protocol can carry it.
    pub fn check(self) -> Result<(), CodeError> {
        let (device, function, sub) = self.range();
        if self.device > device {
            Err(CodeError::Device)
        } else if self.sub.is_some() && !sub {
            Err(CodeError::Sub)
        } else if self.function > function {
            Err(CodeError::Function)
        } else {
            Ok(())
        }
    }

    /// The mark and space times of the code into `out`. `toggle` is
    /// RC-5's and RC-6's bit that changes with every new press.
    pub fn encode(self, toggle: bool, out: &mut Signal) -> Result<(), CodeError> {
        self.check()?;
        let (d, f) = (u32::from(self.device), u32::from(self.function));
        let r = match self.proto {
            Protocol::Nec | Protocol::Nec2 => {
                let addr = match self.sub {
                    Some(s) => d | (u32::from(s) << 8),
                    None if d > 255 => d,
                    None => d | ((d ^ 0xFF) << 8),
                };
                nec(out, addr, f, self.proto == Protocol::Nec)
            }
            Protocol::Samsung => {
                let s = self.sub.map_or(d, u32::from);
                samsung(out, d | (s << 8), f)
            }
            Protocol::Sirc12 => sirc(out, f | (d << 7), 12),
            Protocol::Sirc15 => sirc(out, f | (d << 7), 15),
            Protocol::Sirc20 => sirc(out, f | (d << 7) | (u32::from(self.sub.unwrap_or(0)) << 12), 20),
            Protocol::Rc5 => rc5(out, d, f, toggle),
            Protocol::Rc6 => rc6(out, d, f, toggle),
            Protocol::Panasonic => {
                let s = u32::from(self.sub.unwrap_or(0));
                kaseikyo(out, [0x02, 0x20, d, s, f, d ^ s ^ f])
            }
            Protocol::Kaseikyo => {
                let [n, m] = self.maker.to_be_bytes().map(u32::from);
                let s = u32::from(self.sub.unwrap_or(0));
                let x = (m ^ (m >> 4) ^ n ^ (n >> 4)) & 15;
                let c = (d ^ s ^ (s >> 4) ^ f ^ (f >> 4)) & 15;
                kaseikyo(out, [m, n, x | (d << 4), s, f, c << 4])
            }
            Protocol::Jvc => jvc(out, d | (f << 8)),
            Protocol::Sharp => sharp(out, d, f),
        };
        Ok(r?)
    }

    /// The code in the remote file format ("nec 4.251 8").
    pub fn write(self, o: &mut Out<'_>) {
        for c in self.proto.label().bytes() {
            o.bytes(&[c.to_ascii_lowercase()]);
        }
        o.str(" ");
        self.write_numbers(o);
    }

    /// As shown on the screen ("NEC 4.251 8").
    pub fn show(self, o: &mut Out<'_>) {
        o.str(self.proto.label());
        o.str(" ");
        self.write_numbers(o);
    }

    fn write_numbers(self, o: &mut Out<'_>) {
        if self.proto == Protocol::Kaseikyo {
            o.num(u32::from(self.maker));
            o.str(":");
        }
        o.num(u32::from(self.device));
        if let Some(s) = self.sub {
            o.str(".");
            o.num(u32::from(s));
        }
        o.str(" ");
        o.num(u32::from(self.function));
    }
}

/// `n` bits of `v`, lowest first, by the space after a fixed mark.
fn distance(s: &mut Signal, v: u32, n: u32, mark: u32, zero: u32, one: u32) -> Result<(), Full> {
    (0..n).try_for_each(|i| s.pair(mark, if v >> i & 1 == 1 { one } else { zero }))
}

/// NEC [sbprojects.net/knowledge/ir/nec.php]: 9 ms and 4.5 ms, bits of
/// 560 µs with 1.125 ms (0) and 2.25 ms (1) in all, lowest first; address,
/// address inverted or its high byte, command, command inverted. Held:
/// 9 ms, 2.25 ms, 560 µs. A frame every 108 ms (JP1; "110 ms" there).
fn nec(s: &mut Signal, addr: u32, f: u32, short_repeat: bool) -> Result<(), Full> {
    s.clear(38_000);
    s.pair(9000, 4500)?;
    distance(s, addr | (f << 16) | ((f ^ 0xFF) << 24), 32, 560, 565, 1690)?;
    s.push(true, 560)?;
    s.pad_to(108_000, 10_000)?;
    if short_repeat {
        s.end_once()?;
        s.pair(9000, 2250)?;
        s.push(true, 560)?;
        s.pad_to(108_000, 10_000)?;
    } else {
        s.min_repeats = 1;
    }
    s.finish()
}

/// Samsung [JP1 NECx2, {38.4k,564}<1,-1|1,-3>(8,-8,D:8,S:8,F:8,~F:8,1,^108m)+]:
/// NEC's bits after 4.5 ms and 4.5 ms; the whole frame again while held.
fn samsung(s: &mut Signal, addr: u32, f: u32) -> Result<(), Full> {
    s.clear(38_000);
    s.min_repeats = 1;
    s.pair(4500, 4500)?;
    distance(s, addr | (f << 16) | ((f ^ 0xFF) << 24), 32, 560, 565, 1690)?;
    s.push(true, 560)?;
    s.pad_to(108_000, 10_000)?;
    s.finish()
}

/// Sony SIRC [sbprojects.net/knowledge/ir/sirc.php]: 40 kHz; 2.4 ms and
/// 0.6 ms, bits of 1.2 ms (1) or 0.6 ms (0) with 0.6 ms between, lowest
/// first, command then address; every 45 ms. Sony's receivers want the
/// frame three times.
fn sirc(s: &mut Signal, v: u32, n: u32) -> Result<(), Full> {
    s.clear(40_000);
    s.min_repeats = 3;
    s.push(true, 2400)?;
    for i in 0..n {
        s.push(false, 600)?;
        s.push(true, if v >> i & 1 == 1 { 1200 } else { 600 })?;
    }
    s.pad_to(45_000, 6000)?;
    s.finish()
}

/// `bit` as two halves of `t`: the mark first or last.
fn biphase(s: &mut Signal, mark_first: bool, t: u32) -> Result<(), Full> {
    s.push(mark_first, t)?;
    s.push(!mark_first, t)
}

/// RC-5 [sbprojects.net/knowledge/ir/rc5.php]: 36 kHz, bits of 1.778 ms,
/// a 1 has its mark in the second half; a start bit, the inverted 7th
/// command bit, toggle, 5 address and 6 command bits, highest first.
/// Every 114 ms.
fn rc5(s: &mut Signal, d: u32, f: u32, toggle: bool) -> Result<(), Full> {
    s.clear(36_000);
    s.min_repeats = 1;
    let v = 1 << 13 | (!f >> 6 & 1) << 12 | u32::from(toggle) << 11 | d << 6 | (f & 63);
    for i in (0..14).rev() {
        biphase(s, v >> i & 1 == 0, 889)?;
    }
    // The first half bit is silent and not in the times: from the first
    // mark to the next frame's first mark is still the period.
    s.pad_to(114_000, 10_000)?;
    s.finish()
}

/// RC-6 mode 0 [sbprojects.net/knowledge/ir/rc6.php]: 36 kHz, units of 16
/// carrier periods (444 µs); 6 and 2 units, a 1 has its mark in the first
/// half; a start bit 1, three mode bits 0, the toggle bit of twice the
/// length, 8 address and 8 command bits, highest first. Every 107 ms.
fn rc6(s: &mut Signal, d: u32, f: u32, toggle: bool) -> Result<(), Full> {
    const T: u32 = 444;
    s.clear(36_000);
    s.min_repeats = 1;
    s.pair(6 * T, 2 * T)?;
    for i in (0..4).rev() {
        biphase(s, 0b1000 >> i & 1 == 1, T)?;
    }
    biphase(s, toggle, 2 * T)?;
    let v = d << 8 | f;
    for i in (0..16).rev() {
        biphase(s, v >> i & 1 == 1, T)?;
    }
    s.pad_to(107_000, 6 * T)?;
    s.finish()
}

/// Kaseikyo [JP1 Panasonic, {37k,432}<1,-1|1,-3>(8,-4,2:8,32:8,D:8,S:8,
/// F:8,(D^S^F):8,1,-173)+; Kaseikyo, …(8,-4,M:8,N:8,X:4,D:4,S:8,F:8,E:4,
/// C:4,1,-173)+]: six bytes, each lowest bit first.
fn kaseikyo(s: &mut Signal, bytes: [u32; 6]) -> Result<(), Full> {
    const T: u32 = 432;
    s.clear(37_000);
    s.min_repeats = 1;
    s.pair(8 * T, 4 * T)?;
    for b in bytes {
        distance(s, b, 8, T, T, 3 * T)?;
    }
    s.pair(T, 173 * T)?;
    s.finish()
}

/// JVC [sbprojects.net/knowledge/ir/jvc.php]: 8.4 ms and 4.2 ms before the
/// first frame only; bits of 526 µs with 1.05 ms (0) and 2.10 ms (1) in
/// all, lowest first, address then command; repeated every 50 to 60 ms.
fn jvc(s: &mut Signal, v: u32) -> Result<(), Full> {
    let frame = |s: &mut Signal| {
        distance(s, v, 16, 526, 524, 1574)?;
        s.push(true, 526)
    };
    s.clear(38_000);
    s.pair(8400, 4200)?;
    frame(s)?;
    s.pad_to(12_600 + 55_000, 15_000)?;
    s.end_once()?;
    frame(s)?;
    s.pad_to(55_000, 15_000)?;
    s.finish()
}

/// Sharp [sbprojects.net/knowledge/ir/sharp.php]: marks of 320 µs, 1 ms (0)
/// and 2 ms (1) in all; 5 address and 8 command bits, lowest first, then
/// the expansion bit 1 and the check bit 0; after 40 ms again with all but
/// the address inverted.
fn sharp(s: &mut Signal, d: u32, f: u32) -> Result<(), Full> {
    s.clear(38_000);
    s.min_repeats = 1;
    let v = d | f << 5 | 1 << 13;
    for v in [v, v ^ 0x7FE0] {
        distance(s, v, 15, 320, 680, 1680)?;
        s.pair(320, 40_000)?;
    }
    s.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for p in Protocol::ALL {
            assert_eq!(Protocol::from_name(p.label().as_bytes()), Some(p));
        }
        assert_eq!(Protocol::from_name(b"SAMSUNG32"), Some(Protocol::Samsung));
        assert_eq!(Protocol::from_name(b"RC-5"), Some(Protocol::Rc5));
        assert_eq!(Protocol::from_name(b"rc7"), None);
    }

    #[test]
    fn ranges() {
        let c = |p, d, s, f| Code::new(p, d, s, f).check();
        assert_eq!(c(Protocol::Nec, 0x4E87, None, 58), Ok(()));
        assert_eq!(c(Protocol::Nec, 0x4E87, Some(1), 58), Err(CodeError::Device));
        assert_eq!(c(Protocol::Nec, 4, None, 256), Err(CodeError::Function));
        assert_eq!(c(Protocol::Rc5, 32, None, 1), Err(CodeError::Device));
        assert_eq!(c(Protocol::Rc5, 0, None, 128), Err(CodeError::Function));
        assert_eq!(c(Protocol::Jvc, 3, Some(0), 1), Err(CodeError::Sub));
        assert_eq!(c(Protocol::Sirc20, 26, Some(73), 21), Ok(()));
    }
}
