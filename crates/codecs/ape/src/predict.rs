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
        self.other[4] = self.other[3];
        if let Some(h) = self.other.first_chunk_mut() {
            shift_in(h, x);
        }
        let p = if sums.sure && sums.mode == Mode::Narrow {
            let dot = |v: &[i32], w: &[i32]| {
                v.iter().zip(w).fold(0i32, |s, (&v, &w)| s.wrapping_add(v.wrapping_mul(w)))
            };
            let a = dot(&self.own, &self.own_weights);
            let b = dot(&self.other, &self.other_weights);
            a.wrapping_add(b >> 1) >> 10
        } else {
            self.wide(r, sums)
        };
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

    /// The prediction from 64-bit sums if the stream uses them, else from
    /// 32-bit ones, which are their low words.
    #[inline(never)]
    fn wide(&mut self, r: i32, sums: &mut Sums) -> i32 {
        let dot = |v: &[i32], w: &[i32]| {
            v.iter().zip(w).fold(0i64, |s, (&v, &w)| s.wrapping_add(i64::from(v) * i64::from(w)))
        };
        let a = dot(&self.own, &self.own_weights);
        let b = dot(&self.other, &self.other_weights);
        let wide = ((a + (b >> 1)) >> 10) as i32;
        let narrow = (a as i32).wrapping_add(b as i32 >> 1) >> 10;
        if wide != narrow {
            sums.seen = true;
            if !sums.sure {
                sums.mode = self.which(r, wide, narrow, sums.mode);
            }
        }
        if sums.mode == Mode::Wide { wide } else { narrow }
    }

    /// How the encoder added up, from a residual where it matters.
    fn which(&self, r: i32, wide: i32, narrow: i32, now: Mode) -> Mode {
        // Only one of the two gives a sample (a difference of two at most).
        let fits = |p: i32| {
            let out = i64::from(r) + i64::from(p) + ((i64::from(self.out) * 31) >> 5);
            out.unsigned_abs() <= 1 << 24
        };
        match (fits(wide), fits(narrow)) {
            (true, false) => Mode::Wide,
            (false, true) => Mode::Narrow,
            // The residual's size tells nothing: the encoder's weights adapt
            // to the wrapped sums too (AU-11).
            _ => now,
        }
    }
}

/// Put a new value and its difference from the last one in front. One by
/// one: `copy_within` was a call of `memmove`, a tenth of the decoding.
#[inline(always)]
fn shift_in(h: &mut [i32; 4], v: i32) {
    let [a, b, c, d] = h;
    (*d, *c, *b, *a) = (*c, *b, v.wrapping_sub(*a), v);
}

/// How the encoder added its predictions up. Versions 5.01 to 8.51 used
/// 64-bit sums for 24-bit files, all others 32-bit ones that wrap; those
/// files do not say which. It matters where the treble is loud only. The
/// SDK decodes a frame again when its checksum fails. That is not possible
/// here (the frame has been played): 32 bits are taken until a value or a
/// checksum says otherwise, so the first frame where it matters of a file
/// with 64-bit sums is lost, and nothing of any other file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sums {
    pub mode: Mode,
    /// The two ways differed in this frame.
    seen: bool,
    /// A checksum confirmed the mode.
    sure: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Not known: taken as `Narrow`.
    Open,
    Narrow,
    Wide,
}

impl Sums {
    pub fn new(open: bool) -> Self {
        Self { mode: if open { Mode::Open } else { Mode::Narrow }, seen: false, sure: !open }
    }

    /// A frame ended, with the right checksum or not.
    pub fn frame(&mut self, good: bool) {
        if self.seen && !self.sure {
            self.mode = match (self.mode, good) {
                (Mode::Wide, true) | (Mode::Open | Mode::Narrow, false) => Mode::Wide,
                // Open: a damaged frame proves nothing against `Narrow`.
                (Mode::Wide, false) => Mode::Open,
                (Mode::Open | Mode::Narrow, true) => Mode::Narrow,
            };
            self.sure = good;
        }
        self.seen = false;
    }
}
