//! The stream's parameters: AudioSpecificConfig, program config element.

use orpheus_audio::bits::BitReader;
use orpheus_audio::probe::AAC_RATES;
use orpheus_audio::{Unsupported, View};

/// What the frames need to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Config {
    /// Rate the frames play at (the core's, for HE-AAC).
    pub rate: u32,
    /// Whose band tables apply.
    pub rate_index: u8,
    pub channels: u8,
}

/// Audio object type 2, AAC low complexity.
const LC: u32 = 2;

fn object(r: &mut BitReader<'_>) -> u32 {
    match r.read(5) {
        31 => 32 + r.read(6),
        n => n,
    }
}

/// A sampling frequency: its value and the table it uses.
fn rate(r: &mut BitReader<'_>) -> Option<(u32, u8)> {
    let i = r.read(4);
    if i == 15 {
        let v = r.read(24);
        // The nearest table (ISO 14496-3 table 4.82).
        const FROM: [u32; 11] =
            [92_017, 75_132, 55_426, 46_009, 37_566, 27_713, 23_004, 18_783, 13_856, 11_502, 9391];
        let k = FROM.iter().position(|&f| v >= f).unwrap_or(FROM.len());
        return (v > 0).then_some((v, k as u8));
    }
    AAC_RATES.get(i as usize).map(|&v| (v, i as u8))
}

impl Config {
    /// From an AudioSpecificConfig (ISO 14496-3 §1.6.2.1). HE-AAC gives
    /// the parameters of its LC core.
    pub(crate) fn parse(asc: &[u8]) -> Result<Self, Unsupported> {
        let mut r = BitReader::new(View::new(asc, &[]));
        let mut kind = object(&mut r);
        let (hz, rate_index) = rate(&mut r).ok_or(Unsupported::BadHeader)?;
        let mut channels = r.read(4) as u8;
        // SBR (5) and PS (29) wrap the core's type.
        if kind == 5 || kind == 29 {
            rate(&mut r).ok_or(Unsupported::BadHeader)?;
            kind = object(&mut r);
        }
        if kind != LC {
            return Err(Unsupported::Encoding);
        }
        if r.bit() {
            // Frames of 960 samples (broadcast).
            return Err(Unsupported::Encoding);
        }
        if r.bit() {
            r.read(14);
        }
        r.bit();
        if channels == 0 {
            channels = program(&mut r).ok_or(Unsupported::BadHeader)?;
        }
        if r.overrun() {
            return Err(Unsupported::BadHeader);
        }
        Self::new(hz, rate_index, channels)
    }

    pub(crate) fn new(rate: u32, rate_index: u8, channels: u8) -> Result<Self, Unsupported> {
        // 7 is eight channels.
        match channels {
            1 | 2 => Ok(Self { rate, rate_index, channels }),
            7 => Err(Unsupported::Channels(8)),
            n => Err(Unsupported::Channels(n)),
        }
    }
}

/// A program config element, after its element code: how many channels it
/// lists. `r` is left behind it.
pub(crate) fn program(r: &mut BitReader<'_>) -> Option<u8> {
    // Instance, profile, rate.
    r.read(10);
    let front_side_back = [r.read(4), r.read(4), r.read(4)];
    let (lfe, assoc, coupling) = (r.read(2), r.read(3), r.read(4));
    for bits in [4, 4, 3] {
        // Mixdown elements.
        if r.bit() {
            r.read(bits);
        }
    }
    let mut channels = lfe;
    for n in front_side_back {
        for _ in 0..n {
            channels += 1 + r.read(1);
            r.read(4);
        }
    }
    r.skip((4 * (lfe + assoc) + 5 * coupling) as usize);
    r.align();
    let comment = r.read(8);
    r.skip(8 * comment as usize);
    (!r.overrun()).then_some(channels as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs() {
        let ok = |rate, rate_index, channels| Ok(Config { rate, rate_index, channels });
        assert_eq!(Config::parse(&[0x12, 0x10]), ok(44_100, 4, 2));
        assert_eq!(Config::parse(&[0x15, 0x88]), ok(8000, 11, 1));
        // With the backward compatible SBR extension behind it.
        assert_eq!(Config::parse(&[0x13, 0x90, 0x56, 0xE5, 0xA5, 0x48, 0x80]), ok(22_050, 7, 2));
        // HE-AAC v1: SBR, core 24 kHz, output 48 kHz.
        assert_eq!(Config::parse(&[0x2B, 0x11, 0x88, 0x00]), ok(24_000, 6, 2));
        // An explicit 44,056 Hz.
        assert_eq!(Config::parse(&[0x17, 0x80, 0x56, 0x0C, 0x10]), ok(44_056, 4, 2));
        // Main profile, 960-sample frames, 5.1, 7.1, nothing.
        assert_eq!(Config::parse(&[0x0A, 0x10]), Err(Unsupported::Encoding));
        assert_eq!(Config::parse(&[0x12, 0x14]), Err(Unsupported::Encoding));
        assert_eq!(Config::parse(&[0x12, 0x30]), Err(Unsupported::Channels(6)));
        assert_eq!(Config::parse(&[0x12, 0x38]), Err(Unsupported::Channels(8)));
        assert_eq!(Config::parse(&[0x12]), Err(Unsupported::BadHeader));
        assert_eq!(Config::parse(&[]), Err(Unsupported::Encoding));
    }
}
