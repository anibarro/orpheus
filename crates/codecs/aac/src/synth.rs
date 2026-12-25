//! The filter bank (ISO 14496-3 §4.6.11): inverse transform, windows,
//! overlap.
//!
//! The transform of N lines is a DCT-IV `u` of N lines; the 2N samples of
//! the inverse MDCT are `u`'s second half, its mirror image, and the
//! mirror image of its first half. So a frame leaves only half a frame of
//! numbers behind for the next one.

use crate::channel::{LINES, SHORT, START, STOP, Windows};
use crate::math::{QUARTER, dct4};

/// Lines of a short transform.
const N: usize = 128;
/// Where the short slopes begin in a long half.
const FLAT: usize = (LINES - N) / 2;
const HALF: usize = LINES / 2;

/// Tables of the filter bank.
pub(crate) struct Tables<'a> {
    pub sine: &'a [f32],
    pub kbd: &'a [f32],
    pub kbd_short: &'a [f32],
}

/// A rising window half over one of the tables.
#[derive(Clone, Copy)]
struct Slope<'a> {
    table: &'a [f32],
    at: usize,
    step: usize,
}

impl Slope<'_> {
    #[inline(always)]
    fn at(&self, i: usize) -> f32 {
        self.table.get(self.at + i * self.step).copied().unwrap_or(0.0)
    }

    /// A long half that rises along this short slope in its middle.
    #[inline(always)]
    fn bent(&self, i: usize) -> f32 {
        match i.checked_sub(FLAT) {
            None => 0.0,
            Some(i) if i < N => self.at(i),
            Some(_) => 1.0,
        }
    }
}

impl<'a> Tables<'a> {
    fn long(&self, kbd: bool) -> Slope<'a> {
        if kbd {
            Slope { table: self.kbd, at: 0, step: 1 }
        } else {
            // sin(π(i + ½)/2N)
            Slope { table: self.sine, at: 1, step: 2 }
        }
    }

    fn short(&self, kbd: bool) -> Slope<'a> {
        if kbd {
            Slope { table: self.kbd_short, at: 0, step: 1 }
        } else {
            Slope { table: self.sine, at: QUARTER / N / 2, step: QUARTER / N }
        }
    }
}

/// What the previous frame left in `tail`, by its window sequence:
/// * long, stop: the first half of `u`, to fall along a long slope;
/// * start: the same, to fall along a short slope;
/// * short: finished samples up to the last short slope, then the first
///   half of the last short transform's `u`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Before {
    sequence: u8,
    kbd: bool,
}

/// Turn the spectrum `x` into the frame's samples, in `x`. `out` is
/// working space of the same size.
pub(crate) fn frame(
    x: &mut [f32],
    tail: &mut [f32],
    out: &mut [f32],
    before: &mut Before,
    w: &Windows,
    t: &Tables<'_>,
) {
    let (Some(x), Some(tail), Some(out)) =
        (x.first_chunk_mut::<LINES>(), tail.first_chunk_mut::<HALF>(), out.first_chunk_mut::<LINES>())
    else {
        return;
    };
    let short = t.short(before.kbd);
    // The previous frame's falling half.
    match before.sequence {
        SHORT => {
            out[..FLAT].copy_from_slice(&tail[..FLAT]);
            for i in 0..N / 2 {
                let v = -tail[HALF - 1 - i];
                out[FLAT + i] = v * short.at(N - 1 - i);
                out[FLAT + N - 1 - i] = v * short.at(i);
            }
            out[FLAT + N..].fill(0.0);
        }
        s => {
            let long = t.long(before.kbd);
            let slope = |i| if s == START { short.bent(i) } else { long.at(i) };
            for i in 0..HALF {
                let v = -tail[HALF - 1 - i];
                out[i] = v * slope(LINES - 1 - i);
                out[LINES - 1 - i] = v * slope(i);
            }
        }
    }
    // This frame's rising half, along the previous frame's shape.
    if w.short() {
        for u in x.chunks_exact_mut(N) {
            dct4(u, t.sine, 1.0 / N as f32);
        }
        let falling = t.short(w.kbd);
        tail.fill(0.0);
        // Two halves of N samples per transform, `FLAT + N·k` on.
        let mut add = |at: usize, v: f32| match at.checked_sub(LINES) {
            None => out[at] += v,
            Some(at) => tail[at] += v,
        };
        for (k, u) in x.chunks_exact(N).enumerate() {
            let rising = if k == 0 { short } else { falling };
            let at = FLAT + N * k;
            for i in 0..N / 2 {
                let v = u[N / 2 + i];
                add(at + i, v * rising.at(i));
                add(at + N - 1 - i, -v * rising.at(N - 1 - i));
                if k < 7 {
                    let v = -u[N / 2 - 1 - i];
                    add(at + N + i, v * falling.at(N - 1 - i));
                    add(at + 2 * N - 1 - i, v * falling.at(i));
                }
            }
        }
        tail[FLAT..].copy_from_slice(&x[7 * N..7 * N + N / 2]);
        x.copy_from_slice(out);
    } else {
        dct4(x, t.sine, 1.0 / LINES as f32);
        tail.copy_from_slice(&x[..HALF]);
        let long = t.long(before.kbd);
        let stop = w.sequence == STOP;
        let slope = |i| if stop { short.bent(i) } else { long.at(i) };
        // Upwards, `x[i]` is no longer needed when it is written.
        for i in 0..HALF {
            let v = x[HALF + i];
            x[i] = out[i] + v * slope(i);
            out[LINES - 1 - i] -= v * slope(LINES - 1 - i);
        }
        x[HALF..].copy_from_slice(&out[HALF..]);
    }
    *before = Before { sequence: w.sequence, kbd: w.kbd };
}
