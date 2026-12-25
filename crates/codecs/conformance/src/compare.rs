//! Comparisons against reference decodes.

use md5::{Digest, Md5};

#[derive(Debug, Clone, Copy, Default)]
pub struct Diff {
    pub len_ours: usize,
    pub len_ref: usize,
    pub first_mismatch: Option<usize>,
    pub max_abs: i64,
    /// RMS of the difference over the common length, in dB relative to full
    /// scale (`f64::NEG_INFINITY` when identical).
    pub rms_db: f64,
}

impl Diff {
    #[must_use]
    pub fn exact(&self) -> bool {
        self.len_ours == self.len_ref && self.first_mismatch.is_none()
    }
}

/// Compare two sample streams at the same scale; `full` is full scale
/// (32768 for 16-bit, 2³¹ for 32-bit).
#[must_use]
pub fn diff(ours: &[i32], reference: &[i32], full: f64) -> Diff {
    let n = ours.len().min(reference.len());
    let mut d = Diff { len_ours: ours.len(), len_ref: reference.len(), ..Diff::default() };
    let mut sum = 0f64;
    for (i, (&a, &b)) in ours[..n].iter().zip(&reference[..n]).enumerate() {
        let e = i64::from(a) - i64::from(b);
        if e != 0 && d.first_mismatch.is_none() {
            d.first_mismatch = Some(i);
        }
        d.max_abs = d.max_abs.max(e.abs());
        let ef = e as f64;
        sum += ef * ef;
    }
    let rms = if n == 0 { 0.0 } else { (sum / n as f64).sqrt() };
    d.rms_db = if rms == 0.0 { f64::NEG_INFINITY } else { 20.0 * (rms / full).log10() };
    d
}

/// Raw little-endian reference samples (`s16` or `s32`) widened to `i32`.
#[must_use]
pub fn load_raw(bytes: &[u8], wide: bool) -> Vec<i32> {
    if wide {
        bytes.as_chunks::<4>().0.iter().map(|c| i32::from_le_bytes(*c)).collect()
    } else {
        bytes.as_chunks::<2>().0.iter().map(|c| i32::from(i16::from_le_bytes(*c))).collect()
    }
}

/// The FLAC STREAMINFO MD5 over our output: each sample shifted back to
/// `bits` bits and written little-endian in `ceil(bits / 8)` bytes.
#[must_use]
pub fn flac_md5(pcm: &[i32], wide: bool, bits: u8) -> [u8; 16] {
    let shift = if wide { 32 - u32::from(bits) } else { 16 - u32::from(bits) };
    let bytes = usize::from(bits).div_ceil(8);
    let mut h = Md5::new();
    let mut buf = Vec::with_capacity(pcm.len() * bytes);
    for &s in pcm {
        let v = s >> shift;
        buf.extend_from_slice(&v.to_le_bytes()[..bytes]);
    }
    h.update(&buf);
    h.finalize().into()
}

/// STREAMINFO MD5 of a native FLAC file, if present and non-zero.
#[must_use]
pub fn flac_streaminfo_md5(file: &[u8]) -> Option<[u8; 16]> {
    if file.get(..4)? != b"fLaC" {
        return None;
    }
    let m: [u8; 16] = file.get(26..42)?.try_into().ok()?;
    (m != [0; 16]).then_some(m)
}

/// The MD5 of the samples in a lossless WavPack file of 16 or 24 bits
/// (`wavpack -m`: metadata 0x26, in the last block), if there is one.
#[must_use]
pub fn wavpack_md5(file: &[u8]) -> Option<[u8; 16]> {
    let word = |o: usize| Some(u32::from_le_bytes(file.get(o..o + 4)?.try_into().ok()?) as usize);
    let mut o = 0;
    while file.get(o..o + 4)? == b"wvpk" {
        let flags = word(o + 24)?;
        // One byte per sample, or hybrid (the last block has no flags).
        if word(o + 20)? > 0 && (flags & 3 == 0 || flags & 8 != 0) {
            return None;
        }
        let end = o + 8 + word(o + 4)?;
        o += 32;
        while o + 2 <= end {
            let id = *file.get(o)?;
            let (mut size, mut head) = (usize::from(*file.get(o + 1)?) * 2, 2);
            if id & 0x80 != 0 {
                size += (word(o)? >> 16) << 9;
                head = 4;
            }
            if id == 0x26 && size == 16 {
                return file.get(o + head..o + head + 16)?.try_into().ok();
            }
            o += head + size;
        }
        o = end;
    }
    None
}

/// Whether a Monkey's Audio file's own MD5 is right: of the original
/// file's header, the frames, the original's end, then the APE header and
/// the seek table. `None` without one.
#[must_use]
pub fn ape_file_md5_ok(file: &[u8]) -> Option<bool> {
    let word = |i: usize| {
        let o = 8 + 4 * i;
        Some(u32::from_le_bytes(file.get(o..o + 4)?.try_into().ok()?) as usize)
    };
    let body = word(0)? + word(1)? + word(2)?;
    let want = file.get(36..52)?;
    if want == [0; 16] {
        return None;
    }
    let mut h = Md5::new();
    h.update(file.get(body..body + word(3)? + word(4)? + word(6)?)?);
    h.update(file.get(word(0)?..body)?);
    Some(h.finalize()[..] == *want)
}

/// FLAC STREAMINFO maximum block size.
#[must_use]
pub fn flac_max_block(file: &[u8]) -> Option<u16> {
    if file.get(..4)? != b"fLaC" {
        return None;
    }
    Some(u16::from_be_bytes([*file.get(10)?, *file.get(11)?]))
}

/// The largest difference in dB between the long-term levels of two
/// signals in any of 32 equal bands of any channel. Bands 50 dB below the
/// channel's loudest are left out: there a few random lines of a few
/// frames make the level (`mix_noise_96k.m4a`, 2026-12-25: 0.8 dB of
/// standard deviation over 24 seeds of our own noise in a band at −65 dB,
/// at most 0.13 dB in every band above −42 dB).
#[must_use]
pub fn spectra(a: &[i32], b: &[i32], channels: usize) -> f64 {
    const N: usize = 512;
    let levels = |x: &[i32], c: usize| -> Vec<f64> {
        let x: Vec<f64> = x.iter().skip(c).step_by(channels).map(|&v| f64::from(v)).collect();
        let mut out = vec![0.0; 32];
        // Eight Hann-windowed Goertzel filters per band.
        for (band, out) in out.iter_mut().enumerate() {
            for line in [0, 1, 2, 3, 4, 5, 6, 7].map(|k| 8 * band + k) {
                let w = 2.0 * std::f64::consts::PI * (line as f64 + 0.5) / N as f64;
                for s in x.windows(N).step_by(N / 2) {
                    let (mut p, mut q) = (0.0, 0.0);
                    for (i, &v) in s.iter().enumerate() {
                        let h = (std::f64::consts::PI * (i as f64 + 0.5) / N as f64).sin().powi(2);
                        let y = v * h + 2.0 * w.cos() * p - q;
                        (q, p) = (p, y);
                    }
                    *out += p * p + q * q - 2.0 * w.cos() * p * q;
                }
            }
        }
        out
    };
    let mut worst = 0.0f64;
    for c in 0..channels {
        let (a, b) = (levels(a, c), levels(b, c));
        let top = b.iter().copied().fold(0.0, f64::max);
        for (a, b) in a.iter().zip(&b).filter(|(_, b)| **b > top * 1e-5) {
            worst = worst.max((10.0 * (a / b).log10()).abs());
        }
    }
    worst
}
