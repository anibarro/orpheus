//! Writes valid ALAC streams with what ffmpeg's encoder never uses: any
//! prediction order and shift, the extra first-order pass, 20-bit samples,
//! low bits coded apart, coder parameters, frames of any length, a short
//! last frame. Random residuals:
//! the signal is noise, and only another decoder says what it is.

use crate::aacgen::Bits;
use crate::rng::Rng;

/// A stream's shape.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub depth: u32,
    pub channels: usize,
    pub frame: u32,
    pub rate: u32,
}

/// Initial mean, mean weight, longest code: Apple's encoder's.
const RICE: [u32; 3] = [10, 40, 14];

/// The configuration ("magic cookie").
#[must_use]
pub fn config(s: Shape) -> Vec<u8> {
    let mut v = s.frame.to_be_bytes().to_vec();
    v.extend([0, s.depth as u8, RICE[1] as u8, RICE[0] as u8, RICE[2] as u8, s.channels as u8]);
    v.extend(255u16.to_be_bytes());
    v.extend([0; 8]);
    v.extend(s.rate.to_be_bytes());
    v
}

fn code(b: &mut Bits, n: u32, k: u32, m: u32, bits: u32) {
    let (q, r) = (n / m, n % m);
    if q >= 9 {
        b.put(0x1FF, 9);
        b.put(n, bits);
        return;
    }
    b.put((1 << (q + 1)) - 2, q + 1);
    if r == 0 { b.put(0, k - 1) } else { b.put(r + 1, k) }
}

/// The adaptive Golomb coder, the other way round.
pub fn residuals(b: &mut Bits, v: &[i32], pb: u32, bits: u32) {
    let kb = RICE[2];
    let mut mean = RICE[0];
    let mut after = 0;
    let mut i = 0;
    while i < v.len() {
        let k = (31 - ((mean >> 9) + 3).leading_zeros()).min(kb);
        let u = if v[i] < 0 { 2 * v[i].unsigned_abs() - 1 } else { 2 * v[i] as u32 };
        let n = u - after;
        code(b, n, k, (1 << k) - 1, bits);
        mean = if n > 0xFFFF { 0xFFFF } else { pb * u + mean - ((pb * mean) >> 9) };
        after = 0;
        i += 1;
        if mean << 2 < 512 && i < v.len() {
            let z = v[i..].iter().take_while(|&&x| x == 0).count() as u32;
            let k = mean.leading_zeros() - 24 + ((mean + 16) >> 6);
            code(b, z, k, ((1 << k) - 1) & ((1 << kb) - 1), 16);
            i += z as usize;
            after = 1;
            mean = 0;
        }
    }
}

fn element(b: &mut Bits, rng: &mut Rng, s: Shape, channels: u32, n: u32) {
    b.put(u32::from(channels == 2), 3);
    b.put(0, 4);
    b.put(0, 12);
    b.put(u32::from(n != s.frame), 1);
    let plain = rng.below(6) == 0;
    let low = if s.depth > 16 && !plain { rng.below(2) as u32 } else { 0 };
    b.put(low, 2);
    b.put(u32::from(plain), 1);
    if n != s.frame {
        b.put(n, 32);
    }
    if plain {
        for _ in 0..n * channels {
            b.put(rng.next_u64() as u32 >> (32 - s.depth), s.depth);
        }
        return;
    }
    let bits = s.depth - 8 * low + channels - 1;
    if channels == 2 {
        b.put(rng.below(5) as u32, 8);
        b.put(rng.below(9) as u32, 8);
    } else {
        b.put(0, 16);
    }
    let mut factors = Vec::new();
    for _ in 0..channels {
        b.put(if rng.below(4) == 0 { 15 } else { 0 }, 4);
        b.put(1 + rng.below(12) as u32, 4);
        // Not 0: the mean would stay 0, where ffmpeg takes another code
        // length than Apple's decoder. No encoder writes it.
        let f = 1 + rng.below(7) as u32;
        b.put(f, 3);
        factors.push(f);
        let order = [4, 8, 31, rng.below(32) as u32][rng.below(4) as usize];
        b.put(order, 5);
        for _ in 0..order {
            b.put(rng.next_u64() as u32 & 0xFFFF, 16);
        }
    }
    for _ in 0..n * channels * low {
        b.put(rng.next_u64() as u32 & 0xFF, 8);
    }
    for f in factors {
        let mut size = 8;
        let mut quiet = 0u64;
        let v: Vec<i32> = (0..n)
            .map(|_| {
                if rng.below(100) == 0 {
                    size = 1 + rng.below(u64::from(bits) - 1);
                }
                if rng.below(200) == 0 {
                    quiet = rng.below(120);
                }
                if quiet > 0 {
                    quiet -= 1;
                    return 0;
                }
                rng.below(1 << size) as i32 - (1 << (size - 1))
            })
            .collect();
        residuals(b, &v, RICE[1] * f / 4, bits);
    }
}

/// `n` frames, the last one shorter by `cut` samples.
#[must_use]
pub fn frames(s: Shape, n: usize, cut: u32, rng: &mut Rng) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| {
            let mut b = Bits::default();
            let len = if i + 1 == n { s.frame - cut } else { s.frame };
            element(&mut b, rng, s, s.channels as u32, len);
            b.put(7, 3);
            b.finish()
        })
        .collect()
}

/// The generated part of the corpus: name, file, samples.
#[must_use]
pub fn corpus() -> Vec<(String, Vec<u8>, bool)> {
    let mut rng = Rng::new(0xA1AC);
    let mut out = Vec::new();
    for (depth, channels, frame) in [
        (16, 2, 4096),
        (16, 1, 4096),
        (20, 2, 4096),
        (24, 2, 4096),
        (24, 1, 1024),
        (16, 2, 777),
        (24, 2, 256),
    ] {
        let s = Shape { depth, channels, frame, rate: 44_100 };
        let m = crate::mp4gen::Mp4 {
            alac: true,
            config: config(s),
            samples: frames(s, 60, 100, &mut rng),
            delta: frame,
            last_delta: frame - 100,
            per_chunk: vec![1, 3],
            ..Default::default()
        };
        out.push((format!("all{depth}_{channels}_{frame}.m4a"), m.write(), depth > 16));
    }
    out
}
