//! Samples between the bus and the converters. The DAC's FIFO takes 16
//! bits, the ADC's gives 24 left-justified in a word (01-hardware §9).

use orpheus_dsp::dither::{round16, tpdf};

use super::{Version, Width};

/// Playback: bus bytes to the DAC's 16-bit samples.
#[derive(Clone, Debug)]
pub struct Playback {
    rng: u32,
}

impl Default for Playback {
    fn default() -> Self {
        Self::new()
    }
}

fn next(s: &mut u32) -> u32 {
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *s = x;
    x
}

/// One 24-bit sample of the bus, left-justified in a word (the slot's
/// eight spare bits, if any, dropped).
fn s24(b: &[u8]) -> i32 {
    match *b {
        [a, b, c] => i32::from_le_bytes([0, a, b, c]),
        [_, a, b, c] => i32::from_le_bytes([0, a, b, c]),
        _ => 0,
    }
}

impl Playback {
    #[must_use]
    pub const fn new() -> Self {
        Self { rng: orpheus_dsp::dither::SEED }
    }

    /// Convert whole samples of `src` into `dst`; returns how many.
    /// 16-bit samples pass unchanged. 24-bit ones get TPDF dither, except
    /// in a packet whose samples have nothing below 16 bits (16-bit music
    /// from a player that opened the 24-bit format): that passes unchanged
    /// too.
    pub fn convert(&mut self, v: Version, w: Width, src: &[u8], dst: &mut [i16]) -> usize {
        // Never 0; said here, the compiler leaves out a panic that would
        // have to be resident.
        let slot = w.slot(v).max(1);
        let samples = src.chunks_exact(slot).zip(dst.iter_mut());
        let mut n = 0;
        if w == Width::S16 {
            for (s, d) in samples {
                *d = i16::from_le_bytes([s[0], s[1]]);
                n += 1;
            }
            return n;
        }
        let exact = src.chunks_exact(slot).all(|s| s24(s) & 0xFFFF == 0);
        for (s, d) in samples {
            let x = s24(s);
            *d = if exact {
                (x >> 16) as i16
            } else {
                // Q4.27: full scale is 2^27.
                round16((x >> 4) + tpdf(next(&mut self.rng))) as i16
            };
            n += 1;
        }
        n
    }
}

/// Capture: left-justified mono samples to bus bytes, on every one of
/// `channels`. Returns the bytes written (whole frames that fit). Muted:
/// silence of the same length.
pub fn capture(v: Version, w: Width, channels: u8, mute: bool, src: &[i32], dst: &mut [u8]) -> usize {
    let slot = w.slot(v);
    let frame = slot * usize::from(channels);
    if frame == 0 {
        return 0;
    }
    let mut n = 0;
    for (x, f) in src.iter().zip(dst.chunks_exact_mut(frame)) {
        let x = if mute { 0 } else { *x };
        let b = x.to_le_bytes();
        for s in f.chunks_exact_mut(slot) {
            match (w, s) {
                (Width::S16, s) => {
                    // To nearest; the microphone's noise is dither enough.
                    let r = (x.saturating_add(0x8000) >> 16) as i16;
                    s.copy_from_slice(&r.to_le_bytes());
                }
                (Width::S24, s) if s.len() == 3 => s.copy_from_slice(&b[1..]),
                (Width::S24, s) => s.copy_from_slice(&[0, b[1], b[2], b[3]]),
            }
        }
        n += frame;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn sixteen_bits_pass_unchanged_in_every_format() {
        let samples: Vec<i16> = (0..=u16::MAX).step_by(7).map(|x| x as i16).collect();
        for v in [Version::Uac1, Version::Uac2] {
            for w in [Width::S16, Width::S24] {
                let mut bytes = Vec::new();
                for s in &samples {
                    let l = (i32::from(*s) << 16).to_le_bytes();
                    bytes.extend_from_slice(&l[4 - w.slot(v)..]);
                }
                let mut out = std::vec![0i16; samples.len()];
                assert_eq!(Playback::new().convert(v, w, &bytes, &mut out), samples.len());
                assert_eq!(out, samples, "{v:?} {w:?}");
            }
        }
    }

    /// 24-bit: the level half-way between two 16-bit steps comes out as
    /// both, half the time each, and the mean is right (that is what the
    /// dither is for); full scale does not wrap.
    #[test]
    fn twenty_four_bits_are_dithered() {
        for level in [0.5f64, 0.25, -0.75, 3.1] {
            let x = ((level * 65536.0) as i32) & !0xFF;
            let bytes: Vec<u8> = x.to_le_bytes().repeat(40_000);
            let mut out = std::vec![0i16; 40_000];
            Playback::new().convert(Version::Uac2, Width::S24, &bytes, &mut out);
            let mean = out.iter().map(|&s| f64::from(s)).sum::<f64>() / 40_000.0;
            assert!((mean - level).abs() < 0.02, "{level} {mean}");
            assert!(out.iter().any(|s| *s != out[0]));
        }
        for x in [i32::MAX & !0xFF, i32::MIN] {
            let mut out = [0i16; 64];
            // One odd sample keeps the packet from being "exact".
            let mut bytes = x.to_le_bytes().repeat(63);
            bytes.extend_from_slice(&0x0001_0100i32.to_le_bytes());
            Playback::new().convert(Version::Uac2, Width::S24, &bytes, &mut out);
            assert!(out[..63].iter().all(|s| (i32::from(*s) - (x >> 16)).abs() <= 1), "{x:#x}");
        }
    }

    /// The spare byte of the 4-byte slot is noise to us.
    #[test]
    fn spare_bits_are_ignored() {
        let mut a = [0i16; 1];
        Playback::new().convert(Version::Uac2, Width::S24, &[0xFF, 0, 0x34, 0x12], &mut a);
        assert_eq!(a, [0x1234]);
    }

    #[test]
    fn capture_formats() {
        let x = [0x1234_5678i32, -0x0100_0000];
        let mut b = [0u8; 16];
        assert_eq!(capture(Version::Uac2, Width::S16, 1, false, &x, &mut b), 4);
        assert_eq!(b[..4], [0x34, 0x12, 0x00, 0xFF]);
        assert_eq!(capture(Version::Uac2, Width::S16, 2, false, &x, &mut b), 8);
        assert_eq!(b[..4], [0x34, 0x12, 0x34, 0x12]);
        assert_eq!(capture(Version::Uac1, Width::S24, 1, false, &x, &mut b), 6);
        assert_eq!(b[..3], [0x56, 0x34, 0x12]);
        assert_eq!(capture(Version::Uac2, Width::S24, 1, false, &x, &mut b), 8);
        assert_eq!(b[..4], [0, 0x56, 0x34, 0x12]);
        assert_eq!(capture(Version::Uac2, Width::S24, 1, true, &x, &mut b), 8);
        assert_eq!(b[..8], [0; 8]);
        // Whole frames only; no channels, no bytes.
        assert_eq!(capture(Version::Uac2, Width::S24, 2, false, &x, &mut b[..15]), 8);
        assert_eq!(capture(Version::Uac2, Width::S24, 0, false, &x, &mut b), 0);
        assert_eq!(capture(Version::Uac2, Width::S16, 1, false, &[i32::MAX], &mut b), 2);
        assert_eq!(b[..2], i16::MAX.to_le_bytes());
    }
}
