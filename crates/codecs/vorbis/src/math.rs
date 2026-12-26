//! Single-precision maths without `libm`: `ldexp`, sine for table set-up,
//! a quarter-wave cosine table, radix-2 FFT, the DCT-IV (via a half-size
//! complex FFT with pre- and post-twiddle) and the Vorbis window slope.

use core::cell::Cell;
use core::f32::consts::FRAC_PI_2;

/// `x · 2^e`.
pub(crate) fn ldexp(mut x: f32, mut e: i32) -> f32 {
    const UP: f32 = 1.267_650_6e30; // 2^100
    const DOWN: f32 = 7.888_609e-31; // 2^-100
    while e > 100 {
        x *= UP;
        e -= 100;
    }
    while e < -100 {
        x *= DOWN;
        e += 100;
    }
    x * f32::from_bits(((e + 127) as u32) << 23)
}

/// sin(x) for x in [0, π/2] (Taylor series to x^15: error < 1e-9 there).
pub(crate) fn sin_q(x: f32) -> f32 {
    let x2 = x * x;
    let mut t = x;
    let mut s = x;
    let mut k = 1.0f32;
    for _ in 0..7 {
        t *= -x2 / ((k + 1.0) * (k + 2.0));
        s += t;
        k += 2.0;
    }
    s
}

/// The window slope of length `l` (Vorbis I §1.3.2):
/// `sin(π/2 · sin²((i + ½)/l · π/2))`.
pub(crate) fn window(out: &mut [f32]) {
    let l = out.len() as f32;
    for (i, w) in out.iter_mut().enumerate() {
        let s = sin_q((i as f32 + 0.5) / l * FRAC_PI_2);
        *w = sin_q(FRAC_PI_2 * s * s);
    }
}

/// Quarter-wave cosine table: `q[t] = cos(π t / (4 m))` for t in 0..=2m,
/// where `m` is half the long block size. Angles elsewhere are in units of
/// π/(4m) and reduced by symmetry.
pub(crate) fn fill_quarter(q: &mut [f32]) {
    let two_m = (q.len() - 1) as f32;
    let n = q.len() - 1;
    for (t, c) in q.iter_mut().enumerate() {
        // cos(θ) = sin(π/2 − θ), θ = π/2 · t / 2m.
        *c = sin_q(FRAC_PI_2 * ((n - t) as f32) / two_m);
    }
}

/// (cos, sin) of angle `a` (at most a quarter turn) in units of π/(4m),
/// from the quarter table.
#[inline(always)]
fn cs(q: &[f32], a: usize) -> (f32, f32) {
    (q[a], q[q.len() - 1 - a])
}

type C = [f32; 2];

#[inline(always)]
fn add(a: C, b: C) -> C {
    [a[0] + b[0], a[1] + b[1]]
}

#[inline(always)]
fn sub(a: C, b: C) -> C {
    [a[0] - b[0], a[1] - b[1]]
}

/// `(c − i·s)·b`.
#[inline(always)]
fn turn((c, s): (f32, f32), b: C) -> C {
    [b[0] * c + b[1] * s, b[1] * c - b[0] * s]
}

/// In-place forward FFT (e^{-2πi jk/L}) of `z` (length L, a power of two);
/// `unit` = angle units of 2π/L in the table's units.
///
/// Radix 4 on the bit-reversed order (two radix-2 stages in one, so the
/// second and the third part change places), after one radix-2 stage when
/// L is an odd power: three complex products for four points and two
/// stages. The twiddles are fetched once for all blocks of a stage.
#[inline(never)]
fn fft(z: &mut [C], q: &[f32], unit: usize) {
    let l = z.len();
    let bits = l.trailing_zeros();
    for i in 0..l {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            z.swap(i, j);
        }
    }
    // Points a block has so far.
    let mut h = 1;
    if bits % 2 == 1 {
        for p in z.as_chunks_mut::<2>().0 {
            *p = [add(p[0], p[1]), sub(p[0], p[1])];
        }
        h = 2;
    }
    while h < l {
        // The first of every block: no products.
        for b in z.chunks_exact_mut(4 * h) {
            let (x, y) = (add(b[0], b[h]), sub(b[0], b[h]));
            let (u, v) = (add(b[2 * h], b[3 * h]), sub(b[2 * h], b[3 * h]));
            b[0] = add(x, u);
            b[2 * h] = sub(x, u);
            b[h] = [y[0] + v[1], y[1] - v[0]];
            b[3 * h] = [y[0] - v[1], y[1] + v[0]];
        }
        let a = unit * (l / (4 * h));
        for j in 1..h {
            let w1 = cs(q, j * a);
            // The angles of twice and three times it, beyond the quarter.
            let w2 = (w1.0 * w1.0 - w1.1 * w1.1, 2.0 * w1.0 * w1.1);
            let w3 = (w1.0 * w2.0 - w1.1 * w2.1, w1.0 * w2.1 + w1.1 * w2.0);
            for b in z.chunks_exact_mut(4 * h) {
                let b = &mut b[j..=j + 3 * h];
                let s = turn(w2, b[h]);
                let (x, y) = (add(b[0], s), sub(b[0], s));
                let (c, d) = (turn(w1, b[2 * h]), turn(w3, b[3 * h]));
                let (u, v) = (add(c, d), sub(c, d));
                b[0] = add(x, u);
                b[2 * h] = sub(x, u);
                b[h] = [y[0] + v[1], y[1] - v[0]];
                b[3 * h] = [y[0] - v[1], y[1] + v[0]];
            }
        }
        h *= 4;
    }
}

/// DCT-IV of `x` (length M = block/2, M ≤ m_long) in place:
/// `u[k] = Σ x[j] cos(π/M (k + ½)(j + ½))`. `scratch` holds M/2 complex.
#[inline(never)]
pub(crate) fn dct4(x: &mut [f32], scratch: &mut [[f32; 2]], q: &[f32]) {
    let m = x.len();
    let half = m / 2;
    let m_long = (q.len() - 1) / 2;
    let s = m_long / m;
    let z = &mut scratch[..half];
    // The even places from the front, the odd ones from the back.
    let x = Cell::from_mut(x).as_slice_of_cells().as_chunks::<2>().0;
    let x = x.iter().map(|p| &p[0]).zip(x.iter().rev().map(|p| &p[1]));
    // (cos, sin) of the angles `first`, `first + 4s`, …
    let angles = |first: usize| {
        let q = &q[..=2 * m_long];
        q[first..].iter().step_by(4 * s).zip(q[..=2 * m_long - first].iter().rev().step_by(4 * s))
    };
    for ((zk, (a, b)), (&c, &sn)) in z.iter_mut().zip(x.clone()).zip(angles(s)) {
        *zk = turn((c, sn), [a.get(), b.get()]);
    }
    fft(z, q, 16 * s);
    for ((zj, (a, b)), (&c, &sn)) in z.iter().zip(x).zip(angles(0)) {
        let [re, im] = turn((c, sn), *zj);
        a.set(re);
        b.set(-im);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dct4_matches_definition() {
        for m in [8usize, 16, 32, 64, 128, 256, 512, 1024] {
            let m_long = 1024;
            let mut q = std::vec![0f32; 2 * m_long + 1];
            fill_quarter(&mut q);
            let x: std::vec::Vec<f32> = (0..m).map(|i| ((i * 7919) % 97) as f32 / 97.0 - 0.5).collect();
            let mut y = x.clone();
            let mut sc = std::vec![[0f32; 2]; m / 2];
            dct4(&mut y, &mut sc, &q);
            for k in 0..m {
                let want: f64 = (0..m)
                    .map(|j| {
                        f64::from(x[j])
                            * (core::f64::consts::PI / m as f64 * (k as f64 + 0.5) * (j as f64 + 0.5)).cos()
                    })
                    .sum();
                assert!((f64::from(y[k]) - want).abs() < 2e-4 * (m as f64).sqrt(), "m {m} k {k}");
            }
        }
    }

    #[test]
    fn trig() {
        assert!((sin_q(1.0) - 0.841_470_96).abs() < 1e-7);
        assert!((sin_q(FRAC_PI_2) - 1.0).abs() < 1e-7);
        assert_eq!(ldexp(3.0, 4), 48.0);
        assert_eq!(ldexp(1.0, -130), f32::from_bits(1 << 19));
        assert_eq!(ldexp(1.0, 120), f32::from_bits((120 + 127) << 23));
        assert_eq!((ldexp(1.0, 235), ldexp(-0.0, 235)), (f32::INFINITY, 0.0));
    }
}
