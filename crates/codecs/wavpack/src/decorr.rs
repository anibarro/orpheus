//! The decorrelation passes (`unpack.c`, `decorr_utils.c` of the WavPack
//! library): up to 16 one-weight sign-LMS predictors in a row, each on an
//! earlier sample of its own channel (terms 1–8), an extrapolation of the
//! last two (17, 18) or the other channel (−1, −2, −3).

use bytemuck::{Pod, Zeroable};
use orpheus_audio::View;

use crate::words::exp2;

/// Most passes in a block.
pub(crate) const MAX_PASSES: usize = 16;

/// One pass: its term, weights and history.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Pass {
    term: i32,
    delta: i32,
    w: [i32; 2],
    /// Earlier samples of each channel; terms 1–8 use it as a ring indexed
    /// by the frame number in the block.
    h: [[i32; 8]; 2],
}

/// `weight` (1.0 = 1024) times a sample, rounded.
#[inline(always)]
fn apply(w: i32, s: i32) -> i32 {
    ((i64::from(w) * i64::from(s) + 512) >> 10) as i32
}

/// Move a weight towards what would have predicted the residual `r`.
#[inline(always)]
fn update(w: &mut i32, delta: i32, s: i32, r: i32) {
    if s != 0 && r != 0 {
        let g = (s ^ r) >> 31;
        *w = w.wrapping_add((delta ^ g) - g);
    }
}

/// The same, kept within ±1.0 (cross-channel terms).
#[inline(always)]
fn update_clip(w: &mut i32, delta: i32, s: i32, r: i32) {
    if s != 0 && r != 0 {
        let g = (s ^ r) >> 31;
        *w = (((*w ^ g).wrapping_add(delta - g)).min(1024) ^ g).wrapping_sub(g);
    }
}

/// Undo one step: the sample from its residual and prediction.
#[inline(always)]
fn step(w: &mut i32, delta: i32, s: i32, r: i32) -> i32 {
    let v = apply(*w, s).wrapping_add(r);
    update(w, delta, s, r);
    v
}

#[inline(always)]
fn step_clip(w: &mut i32, delta: i32, s: i32, r: i32) -> i32 {
    let v = apply(*w, s).wrapping_add(r);
    update_clip(w, delta, s, r);
    v
}

/// Terms 17 and 18 on every `stride`-th value.
#[inline]
fn extrapolate(buf: &mut [i32], stride: usize, half: bool, w: &mut i32, delta: i32, h: &mut [i32; 8]) {
    let (mut h0, mut h1, mut wt) = (h[0], h[1], *w);
    for r in buf.iter_mut().step_by(stride) {
        let d = h0.wrapping_sub(h1);
        let s = h0.wrapping_add(if half { d >> 1 } else { d });
        h1 = h0;
        h0 = step(&mut wt, delta, s, *r);
        *r = h0;
    }
    (h[0], h[1], *w) = (h0, h1, wt);
}

/// Terms 1–8 on every `stride`-th value; `m` is the ring position.
#[inline]
fn delayed(
    buf: &mut [i32],
    stride: usize,
    term: usize,
    w: &mut i32,
    delta: i32,
    h: &mut [i32; 8],
    mut m: usize,
) {
    let mut wt = *w;
    for r in buf.iter_mut().step_by(stride) {
        let v = step(&mut wt, delta, h[m & 7], *r);
        h[(m + term) & 7] = v;
        *r = v;
        m += 1;
    }
    *w = wt;
}

impl Pass {
    /// Undo this pass on interleaved residuals of `ch` channels; `at` is the
    /// number of frames of the block decoded before these.
    pub fn run(&mut self, buf: &mut [i32], ch: usize, at: usize) {
        let Self { term, delta, w, h } = self;
        let d = *delta;
        let [wa, wb] = w;
        match *term {
            1..=18 => {
                for (c, (w, h)) in [wa, wb].into_iter().zip(h).enumerate().take(ch) {
                    let Some(b) = buf.get_mut(c..) else { return };
                    if *term > 8 {
                        extrapolate(b, ch, *term == 18, w, d, h);
                    } else {
                        delayed(b, ch, *term as usize, w, d, h, at);
                    }
                }
            }
            -1 => {
                let mut p = h[0][0];
                for f in buf.as_chunks_mut::<2>().0 {
                    f[0] = step_clip(wa, d, p, f[0]);
                    p = step_clip(wb, d, f[0], f[1]);
                    f[1] = p;
                }
                h[0][0] = p;
            }
            -2 => {
                let mut p = h[1][0];
                for f in buf.as_chunks_mut::<2>().0 {
                    f[1] = step_clip(wb, d, p, f[1]);
                    p = step_clip(wa, d, f[1], f[0]);
                    f[0] = p;
                }
                h[1][0] = p;
            }
            _ => {
                let (mut a, mut b) = (h[0][0], h[1][0]);
                for f in buf.as_chunks_mut::<2>().0 {
                    let l = step_clip(wa, d, a, f[0]);
                    let r = step_clip(wb, d, b, f[1]);
                    (a, b) = (r, l);
                    *f = [l, r];
                }
                (h[0][0], h[1][0]) = (a, b);
            }
        }
    }
}

/// The terms block: one byte per pass, the last pass first. Returns the
/// number of passes.
pub(crate) fn read_terms(v: &View<'_>, passes: &mut [Pass; MAX_PASSES], mono: bool) -> Option<usize> {
    let n = v.len();
    for (i, p) in passes.get_mut(..n)?.iter_mut().rev().enumerate() {
        let b = v.byte(i);
        let term = i32::from(b & 0x1F) - 5;
        if !matches!(term, -3..=-1 | 1..=8 | 17 | 18) || mono && term < 0 {
            return None;
        }
        *p = Pass { term, delta: i32::from(b >> 5), w: [0; 2], h: [[0; 8]; 2] };
    }
    Some(n)
}

/// The weights block: a byte per pass and channel.
pub(crate) fn read_weights(v: &View<'_>, passes: &mut [Pass], ch: usize) -> Option<()> {
    if v.len() / ch > passes.len() {
        return None;
    }
    for (i, p) in passes.iter_mut().rev().enumerate() {
        for c in 0..ch {
            let w = i32::from(v.byte(i * ch + c) as i8) * 8;
            p.w[c] = if i >= v.len() / ch { 0 } else { w + if w > 0 { (w + 64) >> 7 } else { 0 } };
        }
    }
    Some(())
}

/// The history block: logarithms, as many as each pass's term looks back.
/// `skip` bytes precede them (noise-shaping state of old hybrid files).
pub(crate) fn read_history(v: &View<'_>, passes: &mut [Pass], ch: usize, skip: usize) -> Option<()> {
    let mut at = skip;
    for p in passes.iter_mut() {
        p.h = [[0; 8]; 2];
    }
    for p in passes.iter_mut().rev() {
        if at >= v.len() {
            break;
        }
        let mut next = || {
            let x = v.u16_le(at)?;
            at += 2;
            Some(exp2(i32::from(x as i16)))
        };
        match p.term {
            // Per channel, both samples.
            17 | 18 => {
                for c in 0..ch {
                    p.h[c][0] = next()?;
                    p.h[c][1] = next()?;
                }
            }
            1..=8 => {
                for k in 0..p.term as usize {
                    for c in 0..ch {
                        p.h[c][k & 7] = next()?;
                    }
                }
            }
            _ => {
                p.h[0][0] = next()?;
                p.h[1][0] = next()?;
            }
        }
    }
    (at == v.len()).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_audio::SliceSource;
    use std::vec::Vec;

    /// A history that ends inside a pass is refused, also in the middle of
    /// a number; one that ends between two leaves the rest at 0.
    #[test]
    fn histories_cut_short() {
        // 0x100 and 0x200: the logarithms of 1 and 2.
        let bytes = [0u8, 1, 0, 2, 0, 1, 0, 2];
        for (term, need) in [(-1i32, 4usize), (17, 8), (2, 8)] {
            for n in 0..=8 {
                let src = SliceSource::new(&bytes[..n]);
                let mut p = [Pass { term, delta: 2, w: [0; 2], h: [[9; 8]; 2] }];
                let r = read_history(&View::of(&src), &mut p, 2, 0);
                assert_eq!(r.is_some(), n == 0 || n == need, "term {term}, {n} bytes");
                if n == need {
                    // (17: both samples of a channel, then the other's.)
                    let want = if term == 17 { (1, 1) } else { (1, 2) };
                    assert_eq!((p[0].h[0][0], p[0].h[1][0]), want, "term {term}");
                }
            }
        }
    }

    /// What the encoder does (`pack.c`): the residual is what the
    /// prediction misses, and moves the weight. Every term, one and two
    /// channels, in parts of any length.
    #[test]
    fn passes_undo_the_encoder() {
        let mut seed = 7u32;
        let mut rng = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        for term in [-3, -2, -1, 1, 2, 3, 4, 5, 6, 7, 8, 17, 18] {
            for ch in [1usize, 2] {
                if ch == 1 && term < 0 {
                    continue;
                }
                let n = 700;
                let x: Vec<i32> = (0..n * ch)
                    .map(|i| ((i as f64 * 0.03).sin() * 9e3) as i32 + rng() as i32 % 999)
                    .collect();
                let at = |i: isize, c: usize| if i < 0 { 0 } else { x[i as usize * ch + c] };
                let delta = 3;
                let mut w = [600i32, -500];
                let mut res = x.clone();
                for i in 0..n as isize {
                    // The channels in the order the decoder has them.
                    for c in
                        if term == -2 { [1, 0] } else { [0, 1] }.into_iter().take(if ch == 1 { 1 } else { 2 })
                    {
                        let s = match term {
                            17 => 2 * at(i - 1, c) - at(i - 2, c),
                            18 => at(i - 1, c) + ((at(i - 1, c) - at(i - 2, c)) >> 1),
                            1..=8 => at(i - term as isize, c),
                            -1 if c == 0 => at(i - 1, 1),
                            -1 => at(i, 0),
                            -2 if c == 1 => at(i - 1, 0),
                            -2 => at(i, 1),
                            _ => at(i - 1, 1 - c),
                        };
                        let v = at(i, c);
                        let r = v - ((i64::from(w[c]) * i64::from(s) + 512) >> 10) as i32;
                        res[i as usize * ch + c] = r;
                        if s != 0 && r != 0 {
                            w[c] += if (s < 0) == (r < 0) { delta } else { -delta };
                            if term < 0 {
                                w[c] = w[c].clamp(-1024, 1024);
                            }
                        }
                    }
                }
                let mut p = Pass { term, delta, w: [600, -500], h: [[0; 8]; 2] };
                let mut done = 0;
                while done < n {
                    let k = (1 + rng() as usize % 90).min(n - done);
                    p.run(&mut res[done * ch..(done + k) * ch], ch, done);
                    done += k;
                }
                assert!(res == x, "term {term}, {ch} channels");
                assert_eq!(p.w[..ch], w[..ch], "term {term}, {ch} channels");
            }
        }
    }
}
