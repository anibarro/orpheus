//! The Levels view's numbers (05 §7.1; 04 §5.1): stereo peaks with a hold
//! mark and a 16-band spectrum from a 256-point FFT, computed only when the
//! view draws (at most 15 times a second).
//!
//! The FFT is a 128-point complex one over the even and odd samples
//! (radix 2, decimation in time, `i16` with a halving per stage after the
//! block is scaled to full scale), split into the 256-point real spectrum:
//! 512 B of work ([`WORK`] samples, the caller's), one quarter-wave table.
//! Own derivation from the textbook algorithm (Cooley–Tukey).

/// Samples of one spectrum and of its work buffer.
pub const WORK: usize = 256;
/// Bands of the view.
pub const BANDS: usize = 16;
/// The first bin of each band and the end of the last: about a third of an
/// octave apart, from 172 Hz to 20 kHz at 44.1 kHz.
const EDGES: [u8; BANDS + 1] = [1, 2, 3, 4, 5, 6, 8, 10, 13, 17, 22, 29, 38, 50, 66, 87, 116];
/// What an empty meter means, dBFS.
const FLOOR_DB: i32 = 60;

/// `sin(2π·k / 256)` in Q15 for a quarter wave.
const SINE: [i16; 65] = {
    // By the angle sum from sin and cos of one step (f64: the error after
    // 64 steps is far below a Q15 step).
    let (s1, c1) = (0.024_541_228_522_912_288_f64, 0.999_698_818_696_204_2_f64);
    let (mut s, mut c) = (0.0f64, 1.0f64);
    let mut t = [0i16; 65];
    let mut k = 0;
    while k < 65 {
        let v = (s * 32768.0 + 0.5) as i32;
        t[k] = if v > 32767 { 32767 } else { v as i16 };
        (s, c) = (s * c1 + c * s1, c * c1 - s * s1);
        k += 1;
    }
    t
};

/// `sin(2π·k / 256)`, Q15.
fn sin(k: usize) -> i32 {
    let k = k % 256;
    let q = |k: usize| i32::from(SINE.get(k).copied().unwrap_or(0));
    match k / 64 {
        0 => q(k),
        1 => q(128 - k),
        2 => -q(k - 128),
        _ => -q(256 - k),
    }
}

/// `cos(2π·k / 256)`, Q15.
fn cos(k: usize) -> i32 {
    sin(k + 64)
}

/// A value of full scale 32768 as a meter reading: −60 dBFS and below 0,
/// 0 dBFS 255.
#[must_use]
pub fn reading(v: u16) -> u8 {
    // 0.1 dB, as `meter::db10`, which the firmware would keep resident for
    // this (resident.toml, `meter::*`).
    let db = (crate::math::lin_to_db(f32::from(v.max(1)) / 32768.0) * 10.0) as i32;
    ((db + FLOOR_DB * 10).max(0) * 255 / (FLOOR_DB * 10)).min(255) as u8
}

/// The bands of [`WORK`] mono samples (overwritten), as [`reading`]s: a
/// full-scale sine reads 255 in its band.
#[must_use]
pub fn bands(x: &mut [i16; WORK]) -> [u8; BANDS] {
    let peak = x.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
    let mut out = [0u8; BANDS];
    if peak == 0 {
        return out;
    }
    // Hann window, and the block up to full scale: the quiet passages keep
    // their bits through the stages' halvings.
    let up = peak.leading_zeros().saturating_sub(1);
    for (i, v) in x.iter_mut().enumerate() {
        let w = (32768 - cos(i)) >> 1; // 0 ..= 1, Q15
        *v = (((i32::from(*v) << up) * w) >> 15) as i16;
    }
    fft128(x);
    // The 256-point real spectrum from the 128-point one of the pairs, its
    // power per band.
    let z = |k: usize| {
        let k = k % 128 * 2;
        (i32::from(x[k]), i32::from(x[k + 1]))
    };
    for (o, e) in out.iter_mut().zip(EDGES.windows(2)) {
        let mut power = 0u64;
        for k in usize::from(e[0])..usize::from(e[1]) {
            let ((ar, ai), (br, bi)) = (z(k), z(128 - k));
            // Even part, odd part (both × 2), the odd one turned by −2πk/256.
            let (er, ei) = (ar + br, ai - bi);
            let (or, oi) = (ai + bi, br - ar);
            let (c, s) = (i64::from(cos(k)), i64::from(sin(k)));
            let re = i64::from(er) + ((i64::from(or) * c + i64::from(oi) * s) >> 15);
            let im = i64::from(ei) + ((i64::from(oi) * c - i64::from(or) * s) >> 15);
            power += (re * re + im * im) as u64;
        }
        // The stages halved 7 times (/ 128) and the sums doubled: a sine of
        // amplitude A gives A · 128 · 0.5 (Hann) / 128 · 2 = A in its bin,
        // √1.5 of it over the three bins it spreads into.
        let amp = (power * 2 / 3).isqrt() >> up;
        *o = reading(amp.min(32768) as u16);
    }
    out
}

/// 128-point complex FFT in place (pairs of real and imaginary), divided by
/// 128.
fn fft128(x: &mut [i16; WORK]) {
    for i in 0..128usize {
        let j = (i as u8).reverse_bits() as usize >> 1;
        if j > i {
            x.swap(2 * i, 2 * j);
            x.swap(2 * i + 1, 2 * j + 1);
        }
    }
    let mut half = 1;
    while half < 128 {
        let step = 128 / half;
        for g in 0..half {
            // −2π·g / (2·half).
            let (c, s) = (cos(g * step), sin(g * step));
            let mut a = g;
            while a < 128 {
                let b = a + half;
                let (br, bi) = (i32::from(x[2 * b]), i32::from(x[2 * b + 1]));
                let tr = (br * c + bi * s) >> 15;
                let ti = (bi * c - br * s) >> 15;
                let (ar, ai) = (i32::from(x[2 * a]), i32::from(x[2 * a + 1]));
                x[2 * a] = ((ar + tr) >> 1) as i16;
                x[2 * a + 1] = ((ai + ti) >> 1) as i16;
                x[2 * b] = ((ar - tr) >> 1) as i16;
                x[2 * b + 1] = ((ai - ti) >> 1) as i16;
                a += 2 * half;
            }
        }
        half *= 2;
    }
}

/// The hold marks over the peaks: a mark stays [`Hold::WAIT`] updates, then
/// falls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hold {
    mark: [u8; 2],
    wait: [u8; 2],
}

impl Hold {
    /// Updates a mark stands still (1 s at 15 a second).
    pub const WAIT: u8 = 15;
    /// What it falls by an update after that (from full to empty in 2 s).
    const FALL: u8 = 9;

    #[must_use]
    pub const fn new() -> Self {
        Self { mark: [0; 2], wait: [0; 2] }
    }

    /// The marks after new peak readings.
    pub fn update(&mut self, peak: [u8; 2]) -> [u8; 2] {
        for ((m, w), p) in self.mark.iter_mut().zip(&mut self.wait).zip(peak) {
            if p >= *m {
                *m = p;
                *w = Self::WAIT;
            } else if *w > 0 {
                *w -= 1;
            } else {
                *m = m.saturating_sub(Self::FALL).max(p);
            }
        }
        self.mark
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(bin: f64, amp: f64) -> [i16; WORK] {
        core::array::from_fn(|i| {
            ((i as f64 * bin * std::f64::consts::TAU / 256.0 + 0.3).sin() * amp * 32767.0).round() as i16
        })
    }

    fn band_of(bin: usize) -> usize {
        EDGES.windows(2).position(|e| (usize::from(e[0])..usize::from(e[1])).contains(&bin)).unwrap()
    }

    /// Against a DFT in floating point: every bin of the FFT within 4 LSB.
    #[test]
    fn fft_is_the_dft() {
        let mut seed = 1u32;
        let mut x: [i16; WORK] = core::array::from_fn(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as i16 / 2
        });
        let y = x;
        fft128(&mut x);
        for k in 0..128 {
            let (mut re, mut im) = (0.0, 0.0);
            for i in 0..128 {
                let (s, c) = (-(((i * k) % 128) as f64) * std::f64::consts::TAU / 128.0).sin_cos();
                let (a, b) = (f64::from(y[2 * i]), f64::from(y[2 * i + 1]));
                re += a * c - b * s;
                im += a * s + b * c;
            }
            assert!((re / 128.0 - f64::from(x[2 * k])).abs() < 4.0, "{k}");
            assert!((im / 128.0 - f64::from(x[2 * k + 1])).abs() < 4.0, "{k}");
        }
    }

    /// A sine at any level lights its band at that level (within 2 dB: a band of one bin misses the two the window
    /// spreads into)
    /// and leaves the bands not next to it at least 30 dB lower.
    #[test]
    fn a_sine_reads_its_level_in_its_band() {
        for bin in 1..115 {
            for db in [0.0, -6.0, -20.0, -40.0] {
                let b = bands(&mut sine(bin as f64, 10f64.powf(db / 20.0)));
                let at = band_of(bin);
                let want = (db + 60.0) * 255.0 / 60.0;
                // Between two bands half of it falls in the other one.
                let got = b[at.saturating_sub(1)..(at + 2).min(BANDS)].iter().max().unwrap();
                assert!((f64::from(*got) - want).abs() <= 2.0 * 255.0 / 60.0 + 1.0, "{bin} {db}: {b:?}");
                for (i, v) in b.iter().enumerate() {
                    if i.abs_diff(at) > 1
                        && EDGES[i + 1].abs_diff(bin as u8) > 2
                        && EDGES[i].abs_diff(bin as u8) > 2
                    {
                        assert!(f64::from(*v) <= (want - 127.0).max(12.0), "{bin} {db} band {i}: {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn silence_and_full_scale() {
        assert_eq!(bands(&mut [0; WORK]), [0; BANDS]);
        let _ = bands(&mut [i16::MIN; WORK]);
        let _ = bands(&mut core::array::from_fn(|i| if i % 2 == 0 { i16::MIN } else { i16::MAX }));
        assert_eq!((reading(0), reading(32768), reading(32767)), (0, 255, 255));
        assert_eq!(reading(33), 0);
        assert!((126..=128).contains(&reading(1036)), "-30 dB: {}", reading(1036));
    }

    #[test]
    fn hold_marks_wait_then_fall() {
        let mut h = Hold::new();
        assert_eq!(h.update([200, 10]), [200, 10]);
        for _ in 0..Hold::WAIT {
            assert_eq!(h.update([50, 10]), [200, 10]);
        }
        assert_eq!(h.update([50, 10])[0], 191);
        let mut last = 191;
        for _ in 0..40 {
            let m = h.update([50, 0])[0];
            assert!(m <= last && m >= 50);
            last = m;
        }
        assert_eq!(last, 50);
        assert_eq!(h.update([51, 0])[0], 51);
    }
}
