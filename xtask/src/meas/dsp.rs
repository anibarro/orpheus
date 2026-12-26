//! The arithmetic of the analysis: FFT, sine fits, band levels.

use std::f64::consts::PI;

pub type C = (f64, f64);

pub fn db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

pub fn undb(x: f64) -> f64 {
    10f64.powf(x / 20.0)
}

/// In place, radix 2, not scaled.
pub fn fft(x: &mut [C], inverse: bool) {
    let n = x.len();
    assert!(n.is_power_of_two());
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            x.swap(i, j);
        }
    }
    let sign = if inverse { 2.0 } else { -2.0 };
    let mut len = 2;
    while len <= n {
        let half = len / 2;
        let w: Vec<C> =
            (0..half).map(|k| (sign * PI * k as f64 / len as f64).sin_cos()).map(|(s, c)| (c, s)).collect();
        for c in x.chunks_exact_mut(len) {
            let (a, b) = c.split_at_mut(half);
            for ((a, b), w) in a.iter_mut().zip(b).zip(&w) {
                let t = mul(*b, *w);
                *b = (a.0 - t.0, a.1 - t.1);
                *a = (a.0 + t.0, a.1 + t.1);
            }
        }
        len *= 2;
    }
}

pub fn mul(a: C, b: C) -> C {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

pub fn norm(a: C) -> f64 {
    a.0 * a.0 + a.1 * a.1
}

/// The spectrum of `x`, filled up with zeros to `n`.
pub fn spectrum(x: &[f64], n: usize) -> Vec<C> {
    let mut v: Vec<C> = x.iter().map(|v| (*v, 0.0)).collect();
    v.resize(n, (0.0, 0.0));
    fft(&mut v, false);
    v
}

/// `x` with each frequency scaled by `gain(Hz)`.
pub fn filter(x: &[f64], fs: f64, gain: impl Fn(f64) -> f64) -> Vec<f64> {
    let n = (x.len() * 2).next_power_of_two();
    let mut s = spectrum(x, n);
    for (k, v) in s.iter_mut().enumerate() {
        let g = gain(k.min(n - k) as f64 * fs / n as f64) / n as f64;
        *v = (v.0 * g, v.1 * g);
    }
    fft(&mut s, true);
    s[..x.len()].iter().map(|v| v.0).collect()
}

/// IEC 61672 A-weighting, as a factor.
pub fn a_weight(f: f64) -> f64 {
    let f2 = f * f;
    let r = 12194f64.powi(2) * f2 * f2
        / ((f2 + 20.6f64.powi(2))
            * ((f2 + 107.7f64.powi(2)) * (f2 + 737.9f64.powi(2))).sqrt()
            * (f2 + 12194f64.powi(2)));
    r * 1.2589
}

/// RMS of `x` between `lo` and `hi`, each frequency scaled by `weight`
/// (Hann window).
pub fn band_rms(x: &[f64], fs: f64, lo: f64, hi: f64, weight: impl Fn(f64) -> f64) -> f64 {
    let len = x.len();
    let w = |i: usize| 0.5 - 0.5 * (2.0 * PI * i as f64 / len as f64).cos();
    let y: Vec<f64> = x.iter().enumerate().map(|(i, v)| v * w(i)).collect();
    let n = len.next_power_of_two();
    let s = spectrum(&y, n);
    let sum: f64 = (1..n / 2)
        .map(|k| (k as f64 * fs / n as f64, norm(s[k])))
        .filter(|(f, _)| (lo..=hi).contains(f))
        .map(|(f, p)| p * weight(f).powi(2))
        .sum();
    // Parseval, both halves of the spectrum, the window's mean square.
    (2.0 * sum / (n as f64 * len as f64 * 0.375)).sqrt()
}

/// Solve `a · x = b` (small, symmetric, well-conditioned).
#[allow(clippy::needless_range_loop)] // Matrices: indices as in the formulas.
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Vec<f64> {
    let n = b.len();
    for i in 0..n {
        let p = (i..n).max_by(|&x, &y| a[x][i].abs().total_cmp(&a[y][i].abs())).unwrap_or(i);
        a.swap(i, p);
        b.swap(i, p);
        let d = if a[i][i] == 0.0 { f64::MIN_POSITIVE } else { a[i][i] };
        for r in i + 1..n {
            let f = a[r][i] / d;
            for c in i..n {
                a[r][c] -= f * a[i][c];
            }
            b[r] -= f * b[i];
        }
    }
    for i in (0..n).rev() {
        let s: f64 = (i + 1..n).map(|c| a[i][c] * b[c]).sum();
        b[i] = (b[i] - s) / if a[i][i] == 0.0 { f64::MIN_POSITIVE } else { a[i][i] };
    }
    b
}

/// Least-squares cosine and sine amplitudes of `freqs` in `x`, with its DC
/// value taken into account.
#[allow(clippy::needless_range_loop)] // Matrices: indices as in the formulas.
pub fn fit(x: &[f64], fs: f64, freqs: &[f64]) -> Vec<C> {
    let m = 2 * freqs.len() + 1;
    let mut a = vec![vec![0.0; m]; m];
    let mut b = vec![0.0; m];
    let mut row = vec![1.0; m];
    for (i, v) in x.iter().enumerate() {
        for (k, f) in freqs.iter().enumerate() {
            let (s, c) = (2.0 * PI * f * i as f64 / fs).sin_cos();
            row[2 * k] = c;
            row[2 * k + 1] = s;
        }
        for p in 0..m {
            for q in p..m {
                a[p][q] += row[p] * row[q];
            }
            b[p] += row[p] * v;
        }
    }
    for p in 0..m {
        for q in 0..p {
            a[p][q] = a[q][p];
        }
    }
    solve(a, b).chunks_exact(2).map(|c| (c[0], c[1])).collect()
}

/// `x` without what [`fit`] found.
pub fn without(x: &[f64], fs: f64, freqs: &[f64], amps: &[C]) -> Vec<f64> {
    let mut y = x.to_vec();
    for (f, a) in freqs.iter().zip(amps) {
        for (i, v) in y.iter_mut().enumerate() {
            let (s, c) = (2.0 * PI * f * i as f64 / fs).sin_cos();
            *v -= a.0 * c + a.1 * s;
        }
    }
    y
}

/// The exact frequency of the sine near `f0` (within 1 %) in `x`: the
/// spectrum's peak, then twice the phase between two halves.
pub fn frequency(x: &[f64], fs: f64, f0: f64) -> f64 {
    let n = x.len().next_power_of_two() * 2;
    let y: Vec<f64> = x
        .iter()
        .enumerate()
        .map(|(i, v)| v * (0.5 - 0.5 * (2.0 * PI * i as f64 / x.len() as f64).cos()))
        .collect();
    let s = spectrum(&y, n);
    let bin = fs / n as f64;
    let (lo, hi) = ((f0 * 0.99 / bin) as usize, (f0 * 1.01 / bin).ceil() as usize);
    let (lo, hi) = (lo.min(hi.saturating_sub(8)).max(1), hi.max(lo + 8).min(n / 2 - 1));
    let k = (lo..=hi).max_by(|a, b| norm(s[*a]).total_cmp(&norm(s[*b]))).unwrap_or(lo);
    let mut f = k as f64 * bin;
    let half = x.len() / 2;
    for _ in 0..4 {
        let p = |x: &[f64]| fit(x, fs, &[f]).first().map_or(0.0, |a| (-a.1).atan2(a.0));
        let turn = 2.0 * PI * f * half as f64 / fs;
        let d = (p(&x[half..2 * half]) - p(&x[..half]) - turn + PI).rem_euclid(2.0 * PI) - PI;
        f += d * fs / (2.0 * PI * half as f64);
    }
    f
}

/// Where `chirp` lies in `x` and how well it fits (0–1): the highest
/// normalised correlation, both limited to `band`.
pub fn find(x: &[f64], chirp: &[f64], fs: f64, band: (f64, f64)) -> Option<(usize, f64)> {
    if x.len() < chirp.len() {
        return None;
    }
    let n = (x.len() + chirp.len()).next_power_of_two();
    let cut = |s: &mut [C]| {
        for (k, v) in s.iter_mut().enumerate() {
            let f = k.min(n - k) as f64 * fs / n as f64;
            if !(band.0..=band.1).contains(&f) {
                *v = (0.0, 0.0);
            }
        }
    };
    let (mut a, mut b) = (spectrum(x, n), spectrum(chirp, n));
    cut(&mut a);
    cut(&mut b);
    let mut c: Vec<C> = a.iter().zip(&b).map(|(a, b)| mul(*a, (b.0, -b.1))).collect();
    fft(&mut c, true);
    fft(&mut a, true);
    let e_chirp: f64 = b.iter().map(|v| norm(*v)).sum::<f64>() / n as f64;
    let mut sums = Vec::with_capacity(x.len() + 1);
    let mut sum = 0.0;
    sums.push(0.0);
    for v in &a[..x.len()] {
        sum += (v.0 / n as f64).powi(2);
        sums.push(sum);
    }
    let floor = 1e-12 * chirp.len() as f64;
    (0..=x.len() - chirp.len())
        .map(|i| {
            let e = (sums[i + chirp.len()] - sums[i]).max(floor);
            (i, c[i].0 / n as f64 / (e * e_chirp).sqrt())
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meas::wav::Rng;

    fn sine(f: f64, a: f64, fs: f64, n: usize) -> Vec<f64> {
        (0..n).map(|i| a * (2.0 * PI * f * i as f64 / fs + 0.3).sin()).collect()
    }

    #[test]
    fn frequencies_and_amplitudes() {
        let fs = 48_000.0;
        for f in [40.013, 997.05, 3150.3, 19_001.9] {
            let x = sine(f, 0.4, fs, 60_000);
            let g = frequency(&x, fs, f.round());
            assert!((g / f - 1.0).abs() < 1e-8, "{f}: {g}");
            let a = fit(&x, fs, &[g]);
            assert!((norm(a[0]).sqrt() - 0.4).abs() < 1e-6);
            assert!(without(&x, fs, &[g], &a).iter().all(|v| v.abs() < 1e-5));
        }
    }

    #[test]
    fn bands() {
        let fs = 48_000.0;
        let x: Vec<f64> = sine(1000.0, 0.1, fs, 96_000)
            .iter()
            .zip(sine(50.0, 0.2, fs, 96_000))
            .map(|(a, b)| a + b)
            .collect();
        let r = band_rms(&x, fs, 500.0, 2000.0, |_| 1.0);
        assert!((r - 0.1 / 2f64.sqrt()).abs() < 1e-5, "{r}");
        // A-weighting: 0 dB at 1 kHz, −30.2 at 50 Hz, −9.3 at 20 kHz.
        for (f, want) in [(1000.0, 0.0), (50.0, -30.2), (20_000.0, -9.3)] {
            assert!((db(a_weight(f)) - want).abs() < 0.1, "{f}: {}", db(a_weight(f)));
        }
        let y = filter(&x, fs, |f| if f > 500.0 { 1.0 } else { 0.0 });
        assert!(band_rms(&y, fs, 20.0, 100.0, |_| 1.0) < 1e-3);
        // White noise, σ = 0.01, in half the band.
        let mut r = Rng::new(3);
        let x: Vec<f64> = (0..200_000).map(|_| 0.01 * r.normal()).collect();
        let v = band_rms(&x, fs, 0.0, 12_000.0, |_| 1.0);
        assert!((db(v / 0.01) + 3.01).abs() < 0.1, "{}", db(v / 0.01));
    }
}
