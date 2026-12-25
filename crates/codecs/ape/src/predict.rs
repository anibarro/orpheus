//! The predictors (`NewPredictor.cpp`, `NNFilter*.cpp`,
//! `ScaledFirstOrderFilter.h`, `Interim.cpp` of the Monkey's Audio SDK),
//! undone in the reverse order of the encoder: a sign-sign-LMS filter of 16
//! or 64 taps on each channel (Normal, High), then a small predictor from
//! the channel's own past and the other channel, then a fixed first-order
//! one.

use bytemuck::{Pod, Zeroable};

use crate::FRAMES;

/// Taps of the longest filter supported (High).
const TAPS: usize = 64;

/// One channel's long filter. The histories are followed by room for one
/// part's samples.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Long {
    /// Running average of the output's magnitude.
    level: i32,
    weights: [i16; TAPS],
    /// Outputs, clipped to 16 bits.
    past: [i16; TAPS + FRAMES],
    /// How much each output moves its weight (from its sign and magnitude).
    moves: [i16; TAPS + FRAMES],
}

impl Long {
    /// Undo the filter on every `stride`-th of the residuals in `buf`
    /// (at most [`FRAMES`] of them).
    pub fn run(&mut self, buf: &mut [i32], stride: usize, taps: usize, wide: bool) {
        let Self { level, weights, past, moves } = self;
        let taps = taps.min(TAPS);
        let weights = &mut weights[..taps];
        let mut n = 0;
        for (i, s) in buf.iter_mut().step_by(stride).take(FRAMES).enumerate() {
            let at = i + TAPS;
            let r = *s;
            let way = r.signum();
            let mut sum = 0i32;
            for ((w, &p), &m) in weights.iter_mut().zip(&past[at - taps..at]).zip(&moves[at - taps..at]) {
                sum = sum.wrapping_add(i32::from(*w) * i32::from(p));
                *w = (i32::from(*w) - i32::from(m) * way) as i16;
            }
            let v = r.wrapping_add(if wide {
                ((i64::from(sum) + 1024) >> 11) as i32
            } else {
                sum.wrapping_add(1024) >> 11
            });
            *s = v;
            past[at] = v.clamp(-0x8000, 0x7FFF) as i16;
            // Louder than usual moves the weights more.
            let mag = v.wrapping_abs();
            let step = if mag > level.wrapping_mul(3) {
                32
            } else if mag > level.wrapping_mul(4) / 3 {
                16
            } else if mag > 0 {
                8
            } else {
                0
            };
            moves[at] = if v < 0 { step } else { -step };
            *level = level.wrapping_add(mag.wrapping_sub(*level) / 16);
            for back in [1, 2, 8] {
                moves[at - back] >>= 1;
            }
            n = i + 1;
        }
        past.copy_within(n..n + TAPS, 0);
        moves.copy_within(n..n + TAPS, 0);
    }
}

/// One channel's short predictor.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Short {
    /// Own last value and its last three differences, newest first.
    own: [i32; 4],
    own_weights: [i32; 4],
    /// The same of the other channel (filtered), four differences.
    other: [i32; 5],
    other_weights: [i32; 5],
    other_in: i32,
    /// The value before the first-order filter, and after it.
    last: i32,
    pub out: i32,
}

impl Short {
    pub fn start(&mut self) {
        *self = Self { own_weights: [360, 317, -109, 98], ..Self::zeroed() };
    }

    /// The sample for residual `r`; `other` is the other channel's newest
    /// sample. `sums` tells how the encoder added the prediction up.
    #[inline(always)]
    pub fn next(&mut self, r: i32, other: i32, sums: &mut Sums) -> i32 {
        shift_in(&mut self.own, self.last);
        let x = other.wrapping_sub(self.other_in.wrapping_mul(31) >> 5);
        self.other_in = other;
        shift_in(&mut self.other, x);
        let dot = |v: &[i32], w: &[i32]| {
            v.iter().zip(w).fold(0i32, |s, (&v, &w)| s.wrapping_add(v.wrapping_mul(w)))
        };
        let a = dot(&self.own, &self.own_weights);
        let b = dot(&self.other, &self.other_weights);
        let mut p = a.wrapping_add(b >> 1) >> 10;
        if *sums != Sums::Narrow {
            p = self.wide(r, p, sums);
        }
        let way = r.signum();
        for (v, w) in self.own.iter().zip(&mut self.own_weights) {
            *w = w.wrapping_add(v.signum() * way);
        }
        for (v, w) in self.other.iter().zip(&mut self.other_weights) {
            *w = w.wrapping_add(v.signum() * way);
        }
        self.last = r.wrapping_add(p);
        self.out = self.last.wrapping_add(self.out.wrapping_mul(31) >> 5);
        self.out
    }

    /// The prediction from 64-bit sums, if the stream uses them; `narrow` is
    /// the one from 32-bit sums.
    #[cold]
    #[inline(never)]
    fn wide(&self, r: i32, narrow: i32, sums: &mut Sums) -> i32 {
        let dot = |v: &[i32], w: &[i32]| {
            v.iter().zip(w).fold(0i64, |s, (&v, &w)| s.wrapping_add(i64::from(v) * i64::from(w)))
        };
        let a = dot(&self.own, &self.own_weights);
        let b = dot(&self.other, &self.other_weights);
        let wide = ((a + (b >> 1)) >> 10) as i32;
        if *sums == Sums::Unknown && wide != narrow {
            // A wrapped sum is off by a multiple of 2^22, which the encoder
            // then had to put into the residual.
            *sums = if r.unsigned_abs() > 1 << 21 { Sums::Narrow } else { Sums::Wide };
        }
        if *sums == Sums::Narrow { narrow } else { wide }
    }
}

/// Put a new value and its difference from the last one in front.
#[inline(always)]
fn shift_in<const N: usize>(h: &mut [i32; N], v: i32) {
    let d = v.wrapping_sub(h[0]);
    h.copy_within(1..N - 1, 2);
    (h[0], h[1]) = (v, d);
}

/// How the encoder computed its predictions. Versions 5.01 to 8.51 used
/// 64-bit sums for 24-bit files, all others 32-bit ones that wrap; the files
/// do not say. It matters for loud samples only, and the first one tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sums {
    Unknown,
    Narrow,
    Wide,
}
