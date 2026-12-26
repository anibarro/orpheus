//! WAV files: written whole, read in pieces (a recording of a run is
//! gigabytes).

use std::fs::File;
#[cfg(test)]
use std::io::Cursor;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

trait Source: Read + Seek {}
impl<T: Read + Seek> Source for T {}

/// A PCM WAV file, 16, 24 or 32 bits.
pub struct Wav {
    src: Box<dyn Source>,
    pub rate: u32,
    pub channels: usize,
    bytes: usize,
    at: u64,
    pub frames: u64,
}

impl std::fmt::Debug for Wav {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} Hz, {} channels, {} bit, {} frames",
            self.rate,
            self.channels,
            self.bytes * 8,
            self.frames
        )
    }
}

impl Wav {
    pub fn open(p: &Path) -> Result<Wav> {
        let f = File::open(p).with_context(|| p.display().to_string())?;
        Self::of(Box::new(f)).with_context(|| p.display().to_string())
    }

    #[cfg(test)]
    pub fn bytes(b: Vec<u8>) -> Result<Wav> {
        Self::of(Box::new(Cursor::new(b)))
    }

    fn of(mut src: Box<dyn Source>) -> Result<Wav> {
        let size = src.seek(SeekFrom::End(0))?;
        src.seek(SeekFrom::Start(0))?;
        let mut h = [0; 12];
        src.read_exact(&mut h).context("not a WAV file")?;
        ensure!(matches!(&h[..4], b"RIFF" | b"RF64") && &h[8..] == b"WAVE", "not a WAV file");
        let (mut at, mut fmt) = (12u64, None);
        while at + 8 <= size {
            let mut c = [0; 8];
            src.seek(SeekFrom::Start(at))?;
            src.read_exact(&mut c)?;
            let len = u64::from(u32::from_le_bytes([c[4], c[5], c[6], c[7]]));
            if &c[..4] == b"fmt " {
                let mut f = [0; 16];
                src.read_exact(&mut f).context("a short fmt chunk")?;
                let w = |i: usize| u16::from_le_bytes([f[i], f[i + 1]]);
                ensure!(matches!(w(0), 1 | 0xFFFE), "not PCM");
                let (channels, bytes) = (usize::from(w(2)), usize::from(w(14)) / 8);
                ensure!(
                    (1..=8).contains(&channels) && (2..=4).contains(&bytes),
                    "{channels} channels, {} bits",
                    w(14)
                );
                fmt = Some((u32::from_le_bytes([f[4], f[5], f[6], f[7]]), channels, bytes));
            } else if &c[..4] == b"data" {
                let (rate, channels, bytes) = fmt.context("no format before the data")?;
                ensure!(rate >= 8000, "{rate} Hz");
                let there = size - at - 8;
                // A recorder that was cut off (0) or went past 4 GiB: all
                // there is.
                let len = if len == 0 || len > there || there > u64::from(u32::MAX) { there } else { len };
                let frames = len / (channels * bytes) as u64;
                return Ok(Wav { src, rate, channels, bytes, at: at + 8, frames });
            }
            at += 8 + len + len % 2;
        }
        bail!("no samples in it")
    }

    #[must_use]
    pub fn secs(&self) -> f64 {
        self.frames as f64 / f64::from(self.rate)
    }

    /// `n` frames from `from` (may be before the start), by channel, full
    /// scale 1; silence outside the file.
    pub fn read(&mut self, from: i64, n: usize) -> Result<Vec<Vec<f64>>> {
        let mut out = vec![vec![0.0; n]; self.channels];
        let a = from.max(0) as u64;
        let b = (from + n as i64).clamp(0, self.frames as i64) as u64;
        if a >= b {
            return Ok(out);
        }
        let size = self.channels * self.bytes;
        let mut raw = vec![0; (b - a) as usize * size];
        self.src.seek(SeekFrom::Start(self.at + a * size as u64))?;
        self.src.read_exact(&mut raw)?;
        let first = (a as i64 - from) as usize;
        for (i, f) in raw.chunks_exact(size).enumerate() {
            for (c, s) in f.chunks_exact(self.bytes).enumerate() {
                let mut x = [0; 4];
                x[4 - self.bytes..].copy_from_slice(s);
                out[c][first + i] = f64::from(i32::from_le_bytes(x)) / 2f64.powi(31);
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub fn all(&mut self) -> Result<Vec<Vec<f64>>> {
        self.read(0, self.frames as usize)
    }
}

/// A small generator for dither and simulated noise (xorshift): the files
/// come out the same every time.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    /// Uniform in −0.5…0.5.
    pub fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 - 0.5
    }
    /// About normal, σ = 1.
    #[cfg(test)]
    pub fn normal(&mut self) -> f64 {
        (0..12).map(|_| self.uniform()).sum()
    }
}

/// A PCM file of `ch` (channels of the same length, full scale 1), with
/// TPDF dither where there is a signal: a digital silence stays one.
#[must_use]
pub fn write(rate: u32, bits: u16, ch: &[Vec<f64>]) -> Vec<u8> {
    let bytes = usize::from(bits / 8);
    let frames = ch.first().map_or(0, Vec::len);
    let len = (frames * bytes * ch.len()) as u32;
    let mut o = Vec::with_capacity(44 + len as usize);
    o.extend(b"RIFF");
    o.extend((36 + len).to_le_bytes());
    o.extend(b"WAVEfmt ");
    o.extend(16u32.to_le_bytes());
    o.extend(1u16.to_le_bytes());
    o.extend((ch.len() as u16).to_le_bytes());
    o.extend(rate.to_le_bytes());
    let block = (bytes * ch.len()) as u16;
    o.extend((rate * u32::from(block)).to_le_bytes());
    o.extend(block.to_le_bytes());
    o.extend(bits.to_le_bytes());
    o.extend(b"data");
    o.extend(len.to_le_bytes());
    let top = 2f64.powi(i32::from(bits) - 1);
    let mut r = Rng::new(7);
    for i in 0..frames {
        for c in ch {
            let d = if c[i] == 0.0 { 0.0 } else { r.uniform() + r.uniform() };
            let v = (c[i] * top + d).round().clamp(-top, top - 1.0) as i32;
            o.extend(&v.to_le_bytes()[..bytes]);
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let x: Vec<f64> = (0..500).map(|i| (f64::from(i) * 0.1).sin() * 0.5).collect();
        let y: Vec<f64> = x.iter().map(|v| -v / 2.0).collect();
        for bits in [16, 24] {
            let mut w = Wav::bytes(write(44_100, bits, &[x.clone(), y.clone()])).unwrap();
            assert_eq!((w.rate, w.channels, w.frames), (44_100, 2, 500));
            let r = w.read(-10, 520).unwrap();
            assert!(r[0][..10].iter().chain(&r[1][510..]).all(|v| *v == 0.0));
            let lsb = 2.1 / 2f64.powi(i32::from(bits) - 1);
            assert!((0..500).all(|i| (r[0][i + 10] - x[i]).abs() < lsb && (r[1][i + 10] - y[i]).abs() < lsb));
        }
        assert_eq!(Wav::bytes(write(44_100, 16, &[vec![0.0; 50]])).unwrap().all().unwrap()[0], vec![0.0; 50]);
    }

    /// A recorder that was killed: its length field is 0 or too big.
    #[test]
    fn a_cut_off_recording() {
        for len in [0u32, u32::MAX] {
            let mut b = write(48_000, 16, &[vec![0.25; 100]]);
            b[40..44].copy_from_slice(&len.to_le_bytes());
            b.pop();
            assert_eq!(Wav::bytes(b).unwrap().frames, 99);
        }
    }

    #[test]
    fn not_a_wav() {
        let b = write(48_000, 16, &[vec![0.25; 10]]);
        for n in 0..44 {
            assert!(Wav::bytes(b[..n].to_vec()).is_err(), "{n}");
        }
        for i in 0..44 {
            for v in [0, 1, 0x7F, 0xFF] {
                let mut x = b.clone();
                x[i] = v;
                // No panic, no endless loop; what it takes can be read.
                if let Ok(mut w) = Wav::bytes(x) {
                    let _ = w.all();
                }
            }
        }
    }
}
