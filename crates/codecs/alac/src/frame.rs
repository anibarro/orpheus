//! The entropy coder and the predictor of an ALAC channel, each able to
//! stop after any sample and go on later (a frame may be larger than the
//! stream ring). After `ag_dec.c` and `dp_dec.c` of Apple's reference.

use orpheus_audio::bits::BitReader;

/// Fixed-point one of the adaptive mean (`QB`).
const ONE: u32 = 1 << 9;
/// Prefixes of this many ones escape to a plain number.
const ESCAPE: u32 = 9;

/// Coder parameters of the stream (from the configuration).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Rice {
    /// Initial mean, mean weight, largest code length.
    pub mb: u32,
    pub pb: u32,
    pub kb: u32,
}

/// The entropy decoder's state in one channel of one frame.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Residual {
    rice: Rice,
    mean: u32,
    /// Zeros still to hand out.
    zeros: u32,
    /// The sample after a run of zeros is not zero itself: its code is one
    /// less.
    after_run: bool,
}

/// One adaptive Golomb code: a unary quotient, then `k` bits of which the
/// last is there only when the others say so.
#[inline]
fn code(r: &mut BitReader<'_>, m: u32, k: u32, escape_bits: u32) -> u32 {
    let ones = (!r.peek(ESCAPE) << (32 - ESCAPE)).leading_zeros().min(ESCAPE);
    if ones == ESCAPE {
        r.drop(ESCAPE);
        return r.read(escape_bits);
    }
    r.drop(ones + 1);
    let v = r.peek(k);
    if v >= 2 {
        r.drop(k);
        ones * m + v - 1
    } else {
        r.drop(k - 1);
        ones * m
    }
}

impl Residual {
    pub(crate) fn new(rice: Rice) -> Self {
        Self { rice, mean: rice.mb, zeros: 0, after_run: false }
    }

    /// The next `out.len()` residuals, each put above the `low` bits of
    /// its place (which keep what they hold). `left`: samples of the frame
    /// from the first of `out` on. False: the data is damaged.
    pub(crate) fn decode(
        &mut self,
        r: &mut BitReader<'_>,
        out: &mut [i32],
        left: u32,
        bits: u32,
        low: u32,
    ) -> bool {
        let keep = (1i32 << low) - 1;
        let Rice { pb, kb, .. } = self.rice;
        let mut left = left;
        for o in out {
            left = left.saturating_sub(1);
            if self.zeros > 0 {
                self.zeros -= 1;
                *o &= keep;
                continue;
            }
            // The mean's logarithm sets the code length.
            let k = (31 - ((self.mean >> 9) + 3).leading_zeros()).min(kb);
            let n = code(r, (1 << k) - 1, k, bits);
            // The sign is the lowest bit.
            let u = n.wrapping_add(u32::from(self.after_run));
            let v = ((u.wrapping_add(1) >> 1) as i32).wrapping_mul(1 - 2 * (u & 1) as i32);
            *o = (v << low) | (*o & keep);
            self.mean = if n > 0xFFFF {
                0xFFFF
            } else {
                pb.wrapping_mul(u).wrapping_add(self.mean).wrapping_sub(pb.wrapping_mul(self.mean) >> 9)
            };
            self.after_run = false;
            if self.mean << 2 < ONE && left > 0 {
                // A small mean: a run of zeros follows (possibly empty).
                let k = self.mean.leading_zeros() - 24 + ((self.mean + 16) >> 6);
                let m = ((1 << k) - 1) & ((1 << kb) - 1);
                let n = code(r, m, k, 16);
                if n > left {
                    return false;
                }
                self.zeros = n;
                self.after_run = n < 65_535;
                self.mean = 0;
            }
        }
        true
    }
}

/// Orders with a loop of their own (what encoders use).
const FULL: usize = 31;

/// The adaptive predictor of one channel of one frame.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Predictor {
    /// Coefficients, the oldest sample's first.
    coefs: [i16; 32],
    order: usize,
    /// Right shift of the prediction.
    den: u32,
    /// A first-order pass comes before (never written by known encoders).
    twice: bool,
    /// The last sample of that pass; the last sample.
    prev: [i32; 2],
}

/// `v` cut to `32 - cut` bits, sign extended.
#[inline(always)]
fn wrap(v: i32, cut: u32) -> i32 {
    (v << cut) >> cut
}

impl Predictor {
    /// From an element's header: mode, denominator shift, order, then the
    /// coefficients (the newest sample's first).
    pub(crate) fn new(mode: u32, den: u32, order: u32, r: &mut BitReader<'_>) -> Self {
        let mut p = Self { order: order as usize, den, twice: mode != 0, ..Self::default() };
        for i in (0..p.order).rev() {
            p.coefs[i] = r.read(16) as u16 as i16;
        }
        p
    }

    /// Turn the residuals `p[from..to]` into samples in place; `p[..from]`
    /// are samples already. Values are `bits` wide, above `low` other bits.
    pub(crate) fn run(&mut self, p: &mut [i32], from: usize, to: usize, bits: u32, low: u32) {
        let cut = 32 - bits;
        if self.twice {
            self.prev[0] = first_order(&mut p[from..to], self.prev[0], cut, low);
        }
        match self.order {
            0 => return,
            FULL => {
                self.prev[1] = first_order(&mut p[from..to], self.prev[1], cut, low);
                return;
            }
            _ => {}
        }
        // The first samples only add up.
        let warm = (self.order + 1).clamp(from, to);
        if from < warm {
            self.prev[1] = first_order(&mut p[from..warm], self.prev[1], cut, low);
        }
        if warm == to {
            return;
        }
        let p = &mut p[..to];
        match self.order {
            4 => self.adapt::<4>(p, warm, cut, low),
            8 => self.adapt::<8>(p, warm, cut, low),
            _ => self.adapt::<0>(p, warm, cut, low),
        }
    }

    /// The sign-LMS predictor of order `N` (0: `self.order`).
    #[inline(never)]
    fn adapt<const N: usize>(&mut self, p: &mut [i32], from: usize, cut: u32, low: u32) {
        let n = if N == 0 { self.order } else { N };
        let keep = (1i32 << low) - 1;
        let den = self.den;
        let half = (1i32 << den) >> 1;
        let Some(coefs) = self.coefs.get_mut(..n) else { return };
        for j in from..p.len() {
            // The samples before this one, the oldest first; the one before
            // them is the base all are taken relative to.
            let Some((base, rest)) = p.get_mut(j - n - 1..=j).and_then(<[i32]>::split_first_mut) else {
                return;
            };
            let Some((now, hist)) = rest.split_last_mut() else { return };
            let base = *base >> low;
            let mut sum = half;
            for (&c, &h) in coefs.iter().zip(&*hist) {
                sum = sum.wrapping_add(i32::from(c).wrapping_mul((h >> low).wrapping_sub(base)));
            }
            let mut err = *now >> low;
            let v = wrap(err.wrapping_add(base).wrapping_add(sum >> den), cut);
            // Adapt from the oldest coefficient on until the error is
            // used up.
            if err != 0 {
                let up = err > 0;
                for (i, (c, &h)) in coefs.iter_mut().zip(&*hist).enumerate() {
                    let d = base.wrapping_sub(h >> low);
                    let s = d.signum();
                    let s = if up { s } else { -s };
                    *c = c.wrapping_sub(s as i16);
                    err = err.wrapping_sub((i as i32 + 1).wrapping_mul(s.wrapping_mul(d) >> den));
                    if if up { err <= 0 } else { err >= 0 } {
                        break;
                    }
                }
            }
            *now = (v << low) | (*now & keep);
        }
    }
}

/// Every sample is the sum of the residuals so far.
fn first_order(p: &mut [i32], mut prev: i32, cut: u32, low: u32) -> i32 {
    let keep = (1i32 << low) - 1;
    for o in p {
        prev = wrap((*o >> low).wrapping_add(prev), cut);
        *o = (prev << low) | (*o & keep);
    }
    prev
}
