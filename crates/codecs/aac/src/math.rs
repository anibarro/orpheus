//! Single-precision maths without `libm`, and the inverse transform of
//! AAC's filter bank: both window lengths over one quarter-wave table.

/// Steps of the sine table in a quarter turn.
pub(crate) const QUARTER: usize = 2048;

/// `x^(1/N)` for `x` ≥ 0, `N` = 2 or 3: a guess from the exponent, then
/// Newton's iteration.
fn root<const N: i32>(x: f32, bias: u32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let n = N as f32;
    let mut y = f32::from_bits(x.to_bits() / N as u32 + bias);
    for _ in 0..4 {
        let p = if N == 2 { y } else { y * y };
        y += (x / p - y) / n;
    }
    y
}

pub(crate) fn sqrt(x: f32) -> f32 {
    root::<2>(x, 0x1FBD_1DF5)
}

/// `x^(4/3)` of a value above the table.
pub(crate) fn pow43(x: u32) -> f32 {
    let x = x as f32;
    x * root::<3>(x, 0x2A51_37A0)
}

/// `2^(e/4)`, `e` within ±400.
pub(crate) fn exp4(e: i32) -> f32 {
    let q = crate::tables::QUARTERS[(e & 3) as usize];
    q * f32::from_bits((((e >> 2) + 127).clamp(0, 254) as u32) << 23)
}

/// `s[t] = sin(π/2 · t / 2048)`, 2049 values.
pub(crate) fn fill_sine(s: &mut [f32]) {
    for (t, v) in s.iter_mut().enumerate() {
        let x = t as f32 * (core::f32::consts::FRAC_PI_2 / QUARTER as f32);
        let x2 = x * x;
        let (mut term, mut k) = (x, 1.0f32);
        *v = x;
        for _ in 0..7 {
            term *= -x2 / ((k + 1.0) * (k + 2.0));
            *v += term;
            k += 2.0;
        }
    }
}

/// The rising half of the Kaiser–Bessel-derived window of parameter
/// `alpha` (ISO 14496-3 §4.6.11.3.2): the root of the normalised running
/// sum of a Kaiser window one longer than `w`.
pub(crate) fn fill_kbd(w: &mut [f32], alpha: f32) {
    let half = (w.len() / 2) as f32;
    let a = core::f32::consts::PI * alpha / 2.0;
    // I0(2·sqrt(y)) = Σ y^k / k!², y = (πα/2)²·(1 − t²).
    let kaiser = |i: usize| {
        let t = i as f32 / half - 1.0;
        let y = a * a * (1.0 - t * t);
        let (mut sum, mut term, mut k) = (1.0f32, 1.0f32, 1.0f32);
        while term > sum * 1e-9 {
            term *= y / (k * k);
            sum += term;
            k += 1.0;
        }
        sum
    };
    // The window is symmetric, so the whole sum is twice the first half's
    // plus the middle; the second half follows from w² + w'² = 1.
    let n = w.len();
    let (lo, hi) = w.split_at_mut(n / 2);
    let mut sum = 0.0f32;
    for (i, v) in lo.iter_mut().enumerate() {
        sum += kaiser(i);
        *v = sum;
    }
    let total = 2.0 * sum + kaiser(n / 2);
    for (v, m) in lo.iter_mut().zip(hi.iter_mut().rev()) {
        let p = *v / total;
        *v = sqrt(p);
        *m = sqrt(1.0 - p);
    }
}

/// In-place forward complex FFT of `z` (`re, im` alternating, 64 or 512
/// points) with the sine table `s`.
fn fft(z: &mut [f32], s: &[f32]) {
    let n = z.len() / 2;
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            z.swap(2 * i, 2 * j);
            z.swap(2 * i + 1, 2 * j + 1);
        }
    }
    // The first two stages need no multiplication.
    for q in z.chunks_exact_mut(8) {
        let (a, b, c, d) = ([q[0], q[1]], [q[2], q[3]], [q[4], q[5]], [q[6], q[7]]);
        let (e, f) = ([a[0] + b[0], a[1] + b[1]], [a[0] - b[0], a[1] - b[1]]);
        let (g, h) = ([c[0] + d[0], c[1] + d[1]], [c[0] - d[0], c[1] - d[1]]);
        q.copy_from_slice(&[
            e[0] + g[0],
            e[1] + g[1],
            f[0] + h[1],
            f[1] - h[0],
            e[0] - g[0],
            e[1] - g[1],
            f[0] - h[1],
            f[1] + h[0],
        ]);
    }
    // `len` floats per half: pairs of butterflies a quarter turn apart.
    let mut len = 8;
    while len < z.len() {
        let step = 2 * QUARTER / len * 2;
        for block in z.chunks_exact_mut(2 * len) {
            let (a, b) = block.split_at_mut(len);
            let (a0, a1) = a.split_at_mut(len / 2);
            let (b0, b1) = b.split_at_mut(len / 2);
            let it = a0.chunks_exact_mut(2).zip(a1.chunks_exact_mut(2));
            let it = it.zip(b0.chunks_exact_mut(2).zip(b1.chunks_exact_mut(2)));
            for (j, ((a0, a1), (b0, b1))) in it.enumerate() {
                let (sn, c) = (s[j * step], s[QUARTER - j * step]);
                let (r, i) = (b0[0] * c + b0[1] * sn, b0[1] * c - b0[0] * sn);
                (b0[0], b0[1]) = (a0[0] - r, a0[1] - i);
                (a0[0], a0[1]) = (a0[0] + r, a0[1] + i);
                // The same angle and a quarter: times −i.
                let (r, i) = (b1[1] * c - b1[0] * sn, -(b1[0] * c + b1[1] * sn));
                (b1[0], b1[1]) = (a1[0] - r, a1[1] - i);
                (a1[0], a1[1]) = (a1[0] + r, a1[1] + i);
            }
        }
        len *= 2;
    }
}

/// `x[k] ← gain · Σ x[j]·cos(π/M·(j+½)·(k+½))`, M = 128 or 1024, in place.
pub(crate) fn dct4(x: &mut [f32], s: &[f32], gain: f32) {
    let m = x.len();
    let step = 1024 / m;
    // Cosine and sine of πt/4M: (2j+½)(2k+½)/M = 4jk/M + (4j+1)/4M + 4k/4M.
    let cs = |t: usize| (s[QUARTER - t * step], s[t * step]);
    // Points n and M/2−1−n take the same four places.
    for n in 0..m / 4 {
        let k = m / 2 - 1 - n;
        let (p, q) = (2 * n, 2 * k);
        let (a, b) = ([x[p], x[q + 1]], [x[q], x[p + 1]]);
        let (c, sn) = cs(4 * n + 1);
        x[p] = gain * (a[0] * c + a[1] * sn);
        x[p + 1] = gain * (a[1] * c - a[0] * sn);
        let (c, sn) = cs(4 * k + 1);
        x[q] = gain * (b[0] * c + b[1] * sn);
        x[q + 1] = gain * (b[1] * c - b[0] * sn);
    }
    fft(x, s);
    for n in 0..m / 4 {
        let k = m / 2 - 1 - n;
        let (p, q) = (2 * n, 2 * k);
        let (a, b) = ([x[p], x[p + 1]], [x[q], x[q + 1]]);
        let (c, sn) = cs(4 * n);
        x[p] = a[0] * c + a[1] * sn;
        x[q + 1] = a[0] * sn - a[1] * c;
        let (c, sn) = cs(4 * k);
        x[q] = b[0] * c + b[1] * sn;
        x[p + 1] = b[0] * sn - b[1] * c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn sine() -> Vec<f32> {
        let mut s = std::vec![0.0; QUARTER + 1];
        fill_sine(&mut s);
        s
    }

    #[test]
    fn transform_matches_definition() {
        let s = sine();
        for m in [128usize, 1024] {
            let x: Vec<f32> = (0..m).map(|i| ((i * 7919) % 97) as f32 / 97.0 - 0.5).collect();
            let mut y = x.clone();
            dct4(&mut y, &s, 2.0);
            for (k, &got) in y.iter().enumerate() {
                let w = core::f64::consts::PI / m as f64 * (k as f64 + 0.5);
                let want: f64 =
                    x.iter().enumerate().map(|(j, &v)| f64::from(v) * (w * (j as f64 + 0.5)).cos()).sum();
                assert!((f64::from(got) - 2.0 * want).abs() < 2e-4, "{m} {k}: {got} {want}");
            }
        }
    }

    #[test]
    fn roots_and_powers() {
        for x in [1u32, 16, 17, 100, 8191] {
            let want = f64::from(x).powf(4.0 / 3.0);
            assert!((f64::from(pow43(x)) / want - 1.0).abs() < 3e-7, "{x}");
        }
        for x in [1e-12f32, 0.3, 1.0, 5e8] {
            assert!((f64::from(sqrt(x)) / f64::from(x).sqrt() - 1.0).abs() < 2e-7, "{x}");
        }
        for e in [-300, -100, -1, 0, 1, 155] {
            assert!((f64::from(exp4(e)) / (f64::from(e) / 4.0).exp2() - 1.0).abs() < 1e-6);
        }
        for (t, &v) in sine().iter().enumerate() {
            let want = (core::f64::consts::FRAC_PI_2 * t as f64 / 2048.0).sin();
            assert!((f64::from(v) - want).abs() < 2e-7);
        }
    }

    #[test]
    fn kbd_matches_definition() {
        for (n, alpha) in [(1024usize, 4.0f64), (128, 6.0)] {
            let mut w = std::vec![0.0f32; n];
            fill_kbd(&mut w, alpha as f32);
            let k: Vec<f64> = (0..=n)
                .map(|i| {
                    let t = 2.0 * i as f64 / n as f64 - 1.0;
                    let y = (core::f64::consts::PI * alpha / 2.0).powi(2) * (1.0 - t * t);
                    let mut term = 1.0;
                    (1..60).fold(1.0, |s, j| {
                        term *= y / f64::from(j * j);
                        s + term
                    })
                })
                .collect();
            let total: f64 = k.iter().sum();
            let mut sum = 0.0;
            for (i, &got) in w.iter().enumerate() {
                sum += k[i];
                assert!((f64::from(got) - (sum / total).sqrt()).abs() < 1e-6, "{n} {i}");
            }
        }
    }
}
