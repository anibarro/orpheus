//! The entropy decoder: WavPack's adaptive Golomb variant (`read_words.c`,
//! `entropy_utils.c` of the WavPack library).
//!
//! Samples are divided by three running medians; the quotient is coded in
//! unary (shared between neighbouring samples through the two `holding`
//! flags), the remainder in almost `log2` bits, runs of silence as counts.
//! In hybrid files the remainder is only narrowed down to an error limit
//! that follows the level of the signal.

use bytemuck::{Pod, Zeroable};
use orpheus_audio::View;

/// A block's flag bits (`wavpack.h`).
pub(crate) mod flag {
    pub const BYTES_STORED: u32 = 3;
    pub const MONO: u32 = 4;
    pub const HYBRID: u32 = 8;
    pub const JOINT_STEREO: u32 = 0x10;
    pub const FLOAT: u32 = 0x80;
    pub const INT32: u32 = 0x100;
    pub const HYBRID_BITRATE: u32 = 0x200;
    pub const HYBRID_BALANCE: u32 = 0x400;
    pub const INITIAL: u32 = 0x800;
    pub const FINAL: u32 = 0x1000;
    pub const FALSE_STEREO: u32 = 0x4000_0000;
    pub const DSD: u32 = 0x8000_0000;
    /// One channel of data in the block.
    pub const MONO_DATA: u32 = MONO | FALSE_STEREO;
}

/// Unary codes this long continue with an Elias gamma count.
const LIMIT_ONES: u32 = 16;

/// Bits (least significant first) from a peeked range.
pub(crate) struct Bits<'a> {
    cur: &'a [u8],
    next: &'a [u8],
    /// Bit buffer and the bits in it (25–32 after [`Bits::fill`]). Above
    /// them lies nothing or what comes next in the data.
    pub sr: u32,
    pub bc: u32,
    /// Filler bits put in after the end.
    filler: u32,
}

impl<'a> Bits<'a> {
    pub fn new(v: View<'a>, sr: u32, bc: u32) -> Self {
        Self { cur: v.a, next: v.b, sr, bc, filler: 0 }
    }

    /// Bytes not taken into the buffer yet.
    pub fn left(&self) -> usize {
        self.cur.len() + self.next.len()
    }

    /// Whether bits after the end were used.
    pub fn past_end(&self) -> bool {
        self.filler > self.bc
    }

    /// At least 25 bits in the buffer; ones follow the end of the data (an
    /// endless unary code, which ends the block as corrupt).
    #[inline]
    fn fill(&mut self) {
        if self.bc > 24 {
            return;
        }
        if let Some(w) = self.cur.first_chunk::<4>() {
            // As many whole bytes as fit; the bits of the next one that come
            // along are the same when it is taken.
            self.sr |= u32::from_le_bytes(*w) << self.bc;
            let n = (32 - self.bc) / 8;
            self.cur = self.cur.get(n as usize..).unwrap_or(&[]);
            self.bc += 8 * n;
            return;
        }
        self.fill_slowly();
    }

    /// [`Bits::fill`] at the end of a range.
    #[cold]
    #[inline(never)]
    fn fill_slowly(&mut self) {
        while self.bc <= 24 {
            if self.cur.is_empty() {
                self.cur = core::mem::take(&mut self.next);
            }
            let b = match self.cur.split_first() {
                Some((&b, r)) => {
                    self.cur = r;
                    b
                }
                None => {
                    self.filler += 8;
                    0xFF
                }
            };
            self.sr |= u32::from(b) << self.bc;
            self.bc += 8;
        }
    }

    /// `n` ≤ 25 bits that `fill` made available.
    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        let v = self.sr & ((1 << n) - 1);
        self.sr >>= n;
        self.bc -= n;
        v
    }

    #[inline]
    fn bit(&mut self) -> u32 {
        if self.bc == 0 {
            self.fill();
        }
        self.take(1)
    }

    /// Up to 32 bits.
    fn bits(&mut self, n: u32) -> u32 {
        self.fill();
        if n <= 25 {
            return self.take(n);
        }
        let lo = self.take(16);
        self.fill();
        lo | self.take(n - 16) << 16
    }

    /// Ones up to the next zero (which is taken too), at most `max`; `None`
    /// for `max` ones.
    #[inline]
    fn ones(&mut self, max: u32) -> Option<u32> {
        let mut n = 0;
        loop {
            self.fill();
            let k = self.sr.trailing_ones().min(self.bc);
            if n + k >= max {
                return None;
            }
            if k < self.bc {
                // `k` can be 31: two steps.
                self.sr = (self.sr >> k) >> 1;
                self.bc -= k + 1;
                return Some(n + k);
            }
            self.sr = 0;
            self.bc = 0;
            n += k;
        }
    }

    /// An Elias gamma count; `None` at the end of the data.
    fn gamma(&mut self) -> Option<u32> {
        let n = self.ones(33)?;
        Some(if n < 2 { n } else { self.bits(n - 1) | 1 << (n - 1) })
    }

    /// A value from 0 to `max`, in as few bits as that needs.
    #[inline]
    fn code(&mut self, max: u32) -> u32 {
        if max < 2 {
            return if max == 0 { 0 } else { self.bit() };
        }
        let n = 32 - max.leading_zeros();
        let extras = (((1u64 << n) - 1) as u32) - max;
        let c = self.bits(n - 1);
        if c >= extras { ((c << 1) - extras) + self.bit() } else { c }
    }
}

/// One channel's medians and level.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Chan {
    pub median: [u32; 3],
    pub slow_level: u32,
    error_limit: u32,
}

impl Chan {
    /// The quotient's zone: its first value and width − 1, adapting the
    /// medians.
    #[inline]
    fn zone(&mut self, q: u32) -> (u32, u32) {
        let med = |m: u32| (m >> 4) + 1;
        let up = |m: &mut u32, d: u32| *m = m.wrapping_add((m.wrapping_add(d) / d).wrapping_mul(5));
        let down = |m: &mut u32, d: u32| *m = m.wrapping_sub((m.wrapping_add(d - 2) / d) * 2);
        let [m0, m1, m2] = &mut self.median;
        let (w0, w1, w2) = (med(*m0), med(*m1), med(*m2));
        if q == 0 {
            down(m0, 128);
            return (0, w0 - 1);
        }
        up(m0, 128);
        if q == 1 {
            down(m1, 64);
            return (w0, w1 - 1);
        }
        up(m1, 64);
        let low = w0.wrapping_add(w1);
        if q == 2 {
            down(m2, 32);
            return (low, w2 - 1);
        }
        up(m2, 32);
        (low.wrapping_add((q - 2).wrapping_mul(w2)), w2 - 1)
    }

    fn decay(&mut self) {
        self.slow_level = self.slow_level.wrapping_sub(self.slow_level.wrapping_add(128) >> 8);
    }
}

/// The entropy decoder's state in a block.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Words {
    pub c: [Chan; 2],
    pub bitrate_acc: [u32; 2],
    pub bitrate_delta: [u32; 2],
    holding_one: u32,
    holding_zero: u32,
    zeros: u32,
}

impl Words {
    /// The medians block.
    pub fn read_medians(&mut self, p: &View<'_>, ch: usize) -> Option<()> {
        if p.len() != 6 * ch {
            return None;
        }
        for (i, m) in self.c[..ch].iter_mut().flat_map(|c| &mut c.median).enumerate() {
            *m = exp2(i32::from(p.u16_le(2 * i).unwrap_or(0))) as u32;
        }
        Some(())
    }

    /// The hybrid profile: levels (if the rate follows them), rates, and
    /// maybe the rates' slopes.
    pub fn read_profile(&mut self, p: &View<'_>, ch: usize, levels: bool) -> Option<()> {
        let mut at = 0;
        let mut next = || {
            let v = p.u16_le(at);
            at += 2;
            v
        };
        if levels {
            for c in &mut self.c[..ch] {
                c.slow_level = exp2(i32::from(next()?)) as u32;
            }
        }
        for a in &mut self.bitrate_acc[..ch] {
            *a = u32::from(next()?) << 16;
        }
        self.bitrate_delta = [0; 2];
        if p.len() > 2 * ch * if levels { 2 } else { 1 } {
            for d in &mut self.bitrate_delta[..ch] {
                *d = exp2(i32::from(next()? as i16)) as u32;
            }
        }
        (at == p.len()).then_some(())
    }

    /// Residuals for the frames of `out`, as long as more than `spare`
    /// bytes remain; returns the frames, or `None` on an impossible code.
    pub fn frames(
        &mut self,
        b: &mut Bits<'_>,
        out: &mut [i32],
        ch: usize,
        flags: u32,
        spare: usize,
    ) -> Option<usize> {
        let mut n = 0;
        for f in out.chunks_exact_mut(ch) {
            if b.left() < spare {
                break;
            }
            for (c, s) in f.iter_mut().enumerate() {
                *s = self.next(b, c, flags)?;
            }
            n += 1;
        }
        Some(n)
    }

    /// The next residual of channel `ch`; `None` when the data ended.
    #[inline]
    pub fn next(&mut self, b: &mut Bits<'_>, ch: usize, flags: u32) -> Option<i32> {
        let hybrid = flags & flag::HYBRID != 0;
        let q = if self.holding_zero != 0 {
            self.holding_zero = 0;
            0
        } else {
            if self.holding_one == 0 && self.c[0].median[0] < 2 && self.c[1].median[0] < 2 {
                // Silence: a run length.
                let run = self.zeros != 0;
                self.zeros = if run { self.zeros - 1 } else { b.gamma()? };
                if self.zeros != 0 {
                    if !run {
                        self.c[0].median = [0; 3];
                        self.c[1].median = [0; 3];
                    }
                    if hybrid {
                        self.c[ch].decay();
                    }
                    return Some(0);
                }
            }
            let ones = b.ones(LIMIT_ONES + 1)?;
            let ones = if ones == LIMIT_ONES { b.gamma()?.wrapping_add(LIMIT_ONES) } else { ones };
            let q = (ones >> 1) + self.holding_one;
            self.holding_one = ones & 1;
            self.holding_zero = !ones & 1;
            q
        };
        if hybrid && ch == 0 {
            self.limits(flags);
        }
        let c = &mut self.c[ch];
        let (low, width) = c.zone(q);
        let low = low & 0x7FFF_FFFF;
        let v = if c.error_limit == 0 {
            low.wrapping_add(b.code(width))
        } else {
            let mut low = low;
            let mut high = (low.wrapping_add(width) & 0x7FFF_FFFF).max(low);
            let mut mid = (high + low + 1) >> 1;
            while high - low > c.error_limit {
                if b.bit() != 0 {
                    low = mid;
                } else {
                    high = mid - 1;
                }
                mid = (high + low + 1) >> 1;
            }
            mid
        };
        let sign = b.bit();
        if flags & flag::HYBRID_BITRATE != 0 {
            c.decay();
            c.slow_level = c.slow_level.wrapping_add(log2(v));
        }
        Some(if sign != 0 { !v as i32 } else { v as i32 })
    }

    /// Hybrid: the error each channel may have now.
    fn limits(&mut self, flags: u32) {
        let mono = flags & flag::MONO_DATA != 0;
        let mut rate = [0i32; 2];
        for (i, r) in rate.iter_mut().enumerate().take(if mono { 1 } else { 2 }) {
            self.bitrate_acc[i] = self.bitrate_acc[i].wrapping_add(self.bitrate_delta[i]);
            *r = (self.bitrate_acc[i] >> 16) as i32;
        }
        if flags & flag::HYBRID_BITRATE == 0 {
            self.c[0].error_limit = exp2(rate[0]) as u32;
            if !mono {
                self.c[1].error_limit = exp2(rate[1]) as u32;
            }
            return;
        }
        let level = |c: &Chan| (c.slow_level.wrapping_add(128) >> 8) as i32;
        let l = [level(&self.c[0]), level(&self.c[1])];
        if !mono && flags & flag::HYBRID_BALANCE != 0 {
            let balance = (l[1] - l[0] + rate[1] + 1) >> 1;
            rate = if balance > rate[0] {
                [0, rate[0] * 2]
            } else if -balance > rate[0] {
                [rate[0] * 2, 0]
            } else {
                [rate[0] - balance, rate[0] + balance]
            };
        }
        for i in 0..if mono { 1 } else { 2 } {
            let d = l[i] - rate[i] + 0x100;
            self.c[i].error_limit = if d > 0 { exp2(d) as u32 } else { 0 };
        }
    }
}

/// 256 · log2(1 + i / 256) and 256 · (2^(i / 256) − 1), as the format
/// defines them (`entropy_utils.c`).
#[rustfmt::skip]
static LOG2: [u8; 256] = [
    0x00, 0x01, 0x03, 0x04, 0x06, 0x07, 0x09, 0x0a, 0x0b, 0x0d, 0x0e, 0x10, 0x11, 0x12, 0x14, 0x15,
    0x16, 0x18, 0x19, 0x1a, 0x1c, 0x1d, 0x1e, 0x20, 0x21, 0x22, 0x24, 0x25, 0x26, 0x28, 0x29, 0x2a,
    0x2c, 0x2d, 0x2e, 0x2f, 0x31, 0x32, 0x33, 0x34, 0x36, 0x37, 0x38, 0x39, 0x3b, 0x3c, 0x3d, 0x3e,
    0x3f, 0x41, 0x42, 0x43, 0x44, 0x45, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4d, 0x4e, 0x4f, 0x50, 0x51,
    0x52, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x5c, 0x5d, 0x5e, 0x5f, 0x60, 0x61, 0x62, 0x63,
    0x64, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f, 0x70, 0x71, 0x72, 0x74, 0x75,
    0x76, 0x77, 0x78, 0x79, 0x7a, 0x7b, 0x7c, 0x7d, 0x7e, 0x7f, 0x80, 0x81, 0x82, 0x83, 0x84, 0x85,
    0x86, 0x87, 0x88, 0x89, 0x8a, 0x8b, 0x8c, 0x8d, 0x8e, 0x8f, 0x90, 0x91, 0x92, 0x93, 0x94, 0x95,
    0x96, 0x97, 0x98, 0x99, 0x9a, 0x9b, 0x9b, 0x9c, 0x9d, 0x9e, 0x9f, 0xa0, 0xa1, 0xa2, 0xa3, 0xa4,
    0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf, 0xb0, 0xb1, 0xb2, 0xb2,
    0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbe, 0xbf, 0xc0, 0xc0,
    0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb, 0xcb, 0xcc, 0xcd, 0xce,
    0xcf, 0xd0, 0xd0, 0xd1, 0xd2, 0xd3, 0xd4, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd8, 0xd9, 0xda, 0xdb,
    0xdc, 0xdc, 0xdd, 0xde, 0xdf, 0xe0, 0xe0, 0xe1, 0xe2, 0xe3, 0xe4, 0xe4, 0xe5, 0xe6, 0xe7, 0xe7,
    0xe8, 0xe9, 0xea, 0xea, 0xeb, 0xec, 0xed, 0xee, 0xee, 0xef, 0xf0, 0xf1, 0xf1, 0xf2, 0xf3, 0xf4,
    0xf4, 0xf5, 0xf6, 0xf7, 0xf7, 0xf8, 0xf9, 0xf9, 0xfa, 0xfb, 0xfc, 0xfc, 0xfd, 0xfe, 0xff, 0xff,
];
#[rustfmt::skip]
static EXP2: [u8; 256] = [
    0x00, 0x01, 0x01, 0x02, 0x03, 0x03, 0x04, 0x05, 0x06, 0x06, 0x07, 0x08, 0x08, 0x09, 0x0a, 0x0b,
    0x0b, 0x0c, 0x0d, 0x0e, 0x0e, 0x0f, 0x10, 0x10, 0x11, 0x12, 0x13, 0x13, 0x14, 0x15, 0x16, 0x16,
    0x17, 0x18, 0x19, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1d, 0x1e, 0x1f, 0x20, 0x20, 0x21, 0x22, 0x23,
    0x24, 0x24, 0x25, 0x26, 0x27, 0x28, 0x28, 0x29, 0x2a, 0x2b, 0x2c, 0x2c, 0x2d, 0x2e, 0x2f, 0x30,
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x3a, 0x3b, 0x3c, 0x3d,
    0x3e, 0x3f, 0x40, 0x41, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x48, 0x49, 0x4a, 0x4b,
    0x4c, 0x4d, 0x4e, 0x4f, 0x50, 0x51, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a,
    0x5b, 0x5c, 0x5d, 0x5e, 0x5e, 0x5f, 0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f, 0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79,
    0x7a, 0x7b, 0x7c, 0x7d, 0x7e, 0x7f, 0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x87, 0x88, 0x89, 0x8a,
    0x8b, 0x8c, 0x8d, 0x8e, 0x8f, 0x90, 0x91, 0x92, 0x93, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0x9b,
    0x9c, 0x9d, 0x9f, 0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad,
    0xaf, 0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbc, 0xbd, 0xbe, 0xbf, 0xc0,
    0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc8, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf, 0xd0, 0xd2, 0xd3, 0xd4,
    0xd6, 0xd7, 0xd8, 0xd9, 0xdb, 0xdc, 0xdd, 0xde, 0xe0, 0xe1, 0xe2, 0xe4, 0xe5, 0xe6, 0xe8, 0xe9,
    0xea, 0xec, 0xed, 0xee, 0xf0, 0xf1, 0xf2, 0xf4, 0xf5, 0xf6, 0xf8, 0xf9, 0xfa, 0xfc, 0xfd, 0xff,
];

/// The format's 8.8 logarithm of an unsigned value.
fn log2(v: u32) -> u32 {
    let v = v.wrapping_add(v >> 9);
    let n = 32 - v.leading_zeros();
    // The eight bits below the leading one.
    let frac = if n <= 9 { v << (9 - n) } else { v >> (n - 9) };
    (n << 8) + u32::from(LOG2[(frac & 0xFF) as usize])
}

/// The value of a signed 8.8 logarithm.
pub(crate) fn exp2(log: i32) -> i32 {
    let l = log.unsigned_abs();
    let v = u32::from(EXP2[(l & 0xFF) as usize]) | 0x100;
    let e = l >> 8;
    let v = if e <= 9 { v >> (9 - e) } else { v << ((e - 9) & 31) } as i32;
    if log < 0 { v.wrapping_neg() } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logarithms() {
        assert_eq!((log2(0), log2(1), log2(2), log2(256)), (0, 0x100, 0x200, 0x900));
        assert_eq!((exp2(0), exp2(0x100), exp2(0x900), exp2(-0x900)), (0, 1, 256, -256));
        for v in (1..2_000_000u32).step_by(977) {
            let back = i64::from(exp2(log2(v) as i32));
            assert!((back - i64::from(v)).abs() * 200 <= i64::from(v) + 200, "{v} -> {back}");
        }
    }

    #[test]
    fn bits_across_the_wrap_and_past_the_end() {
        let d = [0b1010_0111u8, 0xFF, 0xFF, 0x7F, 0x12, 0x34, 0x56, 0x78];
        for cut in 0..d.len() {
            let mut b = Bits::new(View::new(&d[..cut], &d[cut..]), 0, 0);
            assert_eq!(b.ones(17), Some(3));
            assert_eq!(b.bits(4), 0b1010);
            assert_eq!(b.ones(33), Some(23));
            assert_eq!(b.bits(32), 0x7856_3412);
            assert_eq!(b.ones(33), None);
        }
        // 31 ones and a zero in one buffer.
        let d = [0xFF, 0xFF, 0xFF, 0x7F, 5];
        let mut b = Bits::new(View::new(&d, &[]), 0, 0);
        assert_eq!((b.ones(33), b.bits(8)), (Some(31), 5));
    }
}
