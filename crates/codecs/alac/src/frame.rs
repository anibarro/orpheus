//! The entropy coder and the predictor of an ALAC channel, each able to
//! stop after any sample and go on later (a frame may be larger than the
//! stream ring). After `ag_dec.c` and `dp_dec.c` of Apple's reference.

use orpheus_audio::bits::{BitReader, Words};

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

/// One adaptive Golomb code from a single word: all but the escapes and
/// the ones at a half's end (`None`, nothing is used). `k` is 1 to 16: with
/// the longest prefix no more than the bits a word has for sure.
#[inline(always)]
fn short(r: &mut Words<'_>, m: u32, k: u32) -> Option<u32> {
    const { assert!(ESCAPE + 16 <= Words::SURE) };
    let w = r.word()?;
    let ones = (!w).leading_zeros();
    if ones >= ESCAPE {
        return None;
    }
    let v = (w << (ones + 1)) >> (32 - k);
    let last = u32::from(v >= 2);
    r.skip(ones + k + last);
    Some(ones * m + if last != 0 { v - 1 } else { 0 })
}

/// One adaptive Golomb code: a unary quotient, then `k` bits of which the
/// last is there only when the others say so.
#[inline(never)]
fn code(r: &mut BitReader<'_>, m: u32, k: u32, escape_bits: u32) -> u32 {
    let ones = (!r.peek(ESCAPE) << (32 - ESCAPE)).leading_zeros().min(ESCAPE);
    if ones == ESCAPE {
        r.drop(ESCAPE);
        return r.field(escape_bits);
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
    pub(crate) fn decode<'a>(
        &mut self,
        r: &mut BitReader<'a>,
        out: &mut [i32],
        left: u32,
        bits: u32,
        low: u32,
    ) -> bool {
        let keep = (1i32 << low) - 1;
        let Rice { pb, kb, .. } = self.rice;
        // Samples of the frame behind the last of `out`.
        let behind = left.saturating_sub(out.len() as u32);
        let Self { mut mean, mut zeros, mut after_run, .. } = *self;
        let mut words = r.words();
        // A code of any length, at any place.
        let mut any = |words: &mut Words<'a>, m, k, escape_bits| {
            r.resume(words);
            let n = code(r, m, k, escape_bits);
            *words = r.words();
            n
        };
        // The sign is the lowest bit.
        let put = |o: &mut i32, u: u32| {
            let v = (u.wrapping_add(1) >> 1) as i32;
            let sign = -((u & 1) as i32);
            *o = ((v ^ sign).wrapping_sub(sign) << low) | (*o & keep);
        };
        let adapt = |mean: u32, n: u32, u: u32| {
            if n > 0xFFFF {
                0xFFFF
            } else {
                pb.wrapping_mul(u).wrapping_add(mean).wrapping_sub(pb.wrapping_mul(mean) >> 9)
            }
        };
        // The mean's logarithm sets the code length.
        let length = |mean: u32| (31 - ((mean >> 9) + 3).leading_zeros()).min(kb);
        let mut out = out.iter_mut();
        loop {
            for o in out.by_ref().take(zeros as usize) {
                zeros -= 1;
                *o &= keep;
            }
            let mut rare = None;
            // The last sample left a small mean.
            let mut small = false;
            if after_run {
                rare = out.next();
            } else {
                // Nearly all samples are read here.
                for o in out.by_ref() {
                    let k = length(mean);
                    let Some(n) = short(&mut words, (1 << k) - 1, k) else {
                        rare = Some(o);
                        break;
                    };
                    put(o, n);
                    mean = adapt(mean, n, n);
                    if mean << 2 < ONE {
                        small = true;
                        break;
                    }
                }
            }
            if let Some(o) = rare {
                let k = length(mean);
                let n = any(&mut words, (1 << k) - 1, k, bits);
                let u = n.wrapping_add(u32::from(after_run));
                put(o, u);
                mean = adapt(mean, n, u);
                after_run = false;
                small = mean << 2 < ONE;
            }
            let left = behind + out.len() as u32;
            if small && left > 0 {
                // A run of zeros follows (possibly empty).
                let k = mean.leading_zeros() - 24 + ((mean + 16) >> 6);
                let m = ((1 << k) - 1) & ((1 << kb) - 1);
                let n = any(&mut words, m, k, 16);
                if n > left {
                    return false;
                }
                zeros = n;
                after_run = n < 65_535;
                mean = 0;
            }
            if out.len() == 0 {
                break;
            }
        }
        r.resume(&words);
        (self.mean, self.zeros, self.after_run) = (mean, zeros, after_run);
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
            p.coefs[i] = r.field(16) as u16 as i16;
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
        match (self.order, low) {
            (4, _) => self.adapt::<4, 0>(p, warm, cut, low),
            // ffmpeg's largest at its default level, 24-bit.
            (6, 8) => self.adapt::<6, 8>(p, warm, cut, 8),
            // iTunes.
            (8, 8) => self.adapt::<8, 8>(p, warm, cut, 8),
            (8, _) => self.adapt::<8, 0>(p, warm, cut, low),
            _ => self.adapt::<0, 0>(p, warm, cut, low),
        }
    }

    /// The sign-LMS predictor of order `N` (0: `self.order`), with `LOW`
    /// low bits (0: `low`; 24-bit files have 8, and a constant shift costs
    /// nothing).
    #[inline(never)]
    fn adapt<const N: usize, const LOW: u32>(&mut self, p: &mut [i32], from: usize, cut: u32, low: u32) {
        let n = if N == 0 { self.order } else { N };
        let low = if LOW == 0 { low } else { LOW };
        let keep = (1i32 << low) - 1;
        let den = self.den;
        let den1 = 1i32 << den;
        let half = den1 >> 1;
        let Some(coefs) = self.coefs.get_mut(..n) else { return };
        for j in from..p.len() {
            // The samples before this one, the oldest first; the one before
            // them is the base all are taken relative to.
            let Some((base, rest)) = p.get_mut(j - n - 1..=j).and_then(<[i32]>::split_first_mut) else {
                return;
            };
            let Some((now, hist)) = rest.split_last_mut() else { return };
            let base = *base >> low;
            let below = |h: i32| base.wrapping_sub(h >> low);
            let mut sum = half;
            macro_rules! taps {
                ($($k:literal)*) => { $(if $k < N {
                    sum = sum.wrapping_sub(i32::from(coefs[$k]).wrapping_mul(below(hist[$k])));
                })* };
            }
            if N == 0 {
                for (&c, &h) in coefs.iter().zip(&*hist) {
                    sum = sum.wrapping_sub(i32::from(c).wrapping_mul(below(h)));
                }
            } else {
                taps!(0 1 2 3 4 5 6 7);
            }
            // Summed before the coefficients change: no copies of them.
            let sum = core::hint::black_box(sum);
            let err = *now >> low;
            let v = wrap(err.wrapping_add(base).wrapping_add(sum >> den), cut);
            *now = (v << low) | (*now & keep);
            // Adapt from the oldest coefficient on until the error is used
            // up, in magnitudes; the steps of a negative error are rounded
            // away from zero, as the reference's shift does.
            let taps = coefs.iter_mut().zip(&*hist);
            if err > 0 {
                let mut rest = err;
                for ((c, &h), i) in taps.zip(1..) {
                    let d = below(h);
                    *c = c.wrapping_sub(d.signum() as i16);
                    rest = rest.wrapping_sub((d.wrapping_abs() >> den).wrapping_mul(i));
                    if rest <= 0 {
                        break;
                    }
                }
            } else if err < 0 {
                let mut rest = err;
                for ((c, &h), i) in taps.zip(1..) {
                    let d = below(h);
                    *c = c.wrapping_add(d.signum() as i16);
                    rest = rest.wrapping_sub((d.wrapping_abs().wrapping_neg() >> den).wrapping_mul(i));
                    if rest >= 0 {
                        break;
                    }
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_audio::source::View;
    use std::vec::Vec;

    fn rng(s: &mut u32) -> u32 {
        *s ^= *s << 13;
        *s ^= *s >> 17;
        *s ^= *s << 5;
        *s
    }

    /// The entropy decoder value by value from the bit reader, and the
    /// predictor tap by tap: what the unrolled and word-wise ones above
    /// must give.
    fn plain_residuals(
        d: &mut Residual,
        r: &mut BitReader<'_>,
        out: &mut [i32],
        mut left: u32,
        bits: u32,
        low: u32,
    ) -> bool {
        let keep = (1i32 << low) - 1;
        let Rice { pb, kb, .. } = d.rice;
        for o in out {
            left -= 1;
            if d.zeros > 0 {
                d.zeros -= 1;
                *o &= keep;
                continue;
            }
            let k = (31 - ((d.mean >> 9) + 3).leading_zeros()).min(kb);
            let n = code(r, (1 << k) - 1, k, bits);
            let u = n.wrapping_add(u32::from(d.after_run));
            let v = ((u.wrapping_add(1) >> 1) as i32).wrapping_mul(1 - 2 * (u & 1) as i32);
            *o = (v << low) | (*o & keep);
            d.mean = if n > 0xFFFF {
                0xFFFF
            } else {
                pb.wrapping_mul(u).wrapping_add(d.mean).wrapping_sub(pb.wrapping_mul(d.mean) >> 9)
            };
            d.after_run = false;
            if d.mean << 2 < ONE && left > 0 {
                let k = d.mean.leading_zeros() - 24 + ((d.mean + 16) >> 6);
                let n = code(r, ((1 << k) - 1) & ((1 << kb) - 1), k, 16);
                if n > left {
                    return false;
                }
                d.zeros = n;
                d.after_run = n < 65_535;
                d.mean = 0;
            }
        }
        true
    }

    fn plain_adapt(q: &mut Predictor, p: &mut [i32], from: usize, cut: u32, low: u32) {
        let (n, den) = (q.order, q.den);
        for j in from..p.len() {
            let base = p[j - n - 1] >> low;
            let mut sum = (1i32 << den) >> 1;
            for i in 0..n {
                let d = (p[j - n + i] >> low).wrapping_sub(base);
                sum = sum.wrapping_add(i32::from(q.coefs[i]).wrapping_mul(d));
            }
            let mut err = p[j] >> low;
            let v = wrap(err.wrapping_add(base).wrapping_add(sum >> den), cut);
            let up = err > 0;
            for i in 0..n {
                if err == 0 || up != (err > 0) {
                    break;
                }
                let d = base.wrapping_sub(p[j - n + i] >> low);
                let s = if up { d.signum() } else { -d.signum() };
                q.coefs[i] = q.coefs[i].wrapping_sub(s as i16);
                err = err.wrapping_sub((i as i32 + 1).wrapping_mul(s.wrapping_mul(d) >> den));
            }
            p[j] = (v << low) | (p[j] & ((1 << low) - 1));
        }
    }

    #[test]
    fn residuals_are_those_of_the_plain_decoder() {
        let (mut s, mut runs, mut refused, mut ends) = (3, 0, 0, 0);
        for round in 0..20_000 {
            let mut data = [0u8; 300];
            let quiet = round % 5;
            for b in &mut data {
                // From noise to long runs of zeros.
                *b = (0..quiet).fold(rng(&mut s) as u8, |b, _| b & rng(&mut s) as u8);
            }
            let (a, b) = data.split_at(rng(&mut s) as usize % 301);
            let rice = Rice { mb: rng(&mut s) % 256, pb: rng(&mut s) % 448, kb: 1 + rng(&mut s) % 16 };
            let (bits, low) = (1 + rng(&mut s) % 25, 8 * (rng(&mut s) % 3));
            let mut one = Residual::new(rice);
            let mut two = one;
            let mut r1 = BitReader::new(View::new(a, b));
            r1.read(rng(&mut s) % 8);
            let mut r2 = r1.clone();
            let mut left = 1 + rng(&mut s) % 400;
            while left > 0 {
                let n = (1 + rng(&mut s) % 130).min(left) as usize;
                let mut x: Vec<i32> = (0..n).map(|_| rng(&mut s) as i32 & ((1 << low) - 1)).collect();
                let mut y = x.clone();
                let ok = plain_residuals(&mut one, &mut r1, &mut x, left, bits, low);
                let same = two.decode(&mut r2, &mut y, left, bits, low);
                assert_eq!(r1.overrun(), r2.overrun(), "round {round}");
                if r1.overrun() {
                    ends += 1;
                    break;
                }
                assert_eq!(ok, same, "round {round}");
                if !ok {
                    refused += 1;
                    break;
                }
                assert_eq!(x, y, "round {round}, {left} left");
                assert_eq!(r1.bit_pos(), r2.bit_pos());
                assert_eq!((one.mean, one.zeros, one.after_run), (two.mean, two.zeros, two.after_run));
                runs += u32::from(one.zeros > 0);
                left -= n as u32;
            }
        }
        assert!(runs > 100 && refused > 100 && ends > 50, "{runs} {refused} {ends}");
    }

    #[test]
    fn predictions_are_those_of_the_plain_predictor() {
        let mut s = 5;
        for round in 0..3000 {
            let order = 1 + rng(&mut s) % 30;
            let order = if round % 2 == 0 { [4, 6, 8][round / 2 % 3] } else { order as usize };
            let low = 8 * (rng(&mut s) % 3);
            let bits = 32 - low - rng(&mut s) % 9;
            let mut one = Predictor { order, den: rng(&mut s) % 16, ..Predictor::default() };
            for c in &mut one.coefs[..order] {
                *c = (rng(&mut s) as i16) >> (rng(&mut s) % 12);
            }
            let mut two = one;
            let size = rng(&mut s) % 32;
            let mut x: Vec<i32> = (0..300).map(|_| (rng(&mut s) as i32) >> size).collect();
            let mut y = x.clone();
            let from = order + 1;
            plain_adapt(&mut one, &mut x[..], from, 32 - bits, low);
            // `run` from a frame's start: the first samples add up; here
            // they are samples already.
            two.run(&mut y, from, 170, bits, low);
            two.run(&mut y, 170, 300, bits, low);
            assert_eq!(x, y, "round {round}, order {order}, low {low}");
            assert_eq!(one.coefs, two.coefs);
        }
    }
}
