//! MSB-first bit reader over a [`View`] (the two halves of a ring peek).
//!
//! Reads past the end return zero bits and are detected afterwards with
//! [`BitReader::overrun`]: a decoder parses a whole frame optimistically and
//! then checks whether the frame was really all there (`NeedData`) or the
//! data was corrupt. Loops that could run on zero bits (unary codes) stop
//! once the reader is well past the end, so corrupt input cannot spin.

use crate::source::View;

#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    a: &'a [u8],
    b: &'a [u8],
    len: usize,
    /// Next byte to load (may run past `len`; zeros are loaded there).
    pos: usize,
    /// Left-aligned bits; bits below the valid ones are zero.
    cache: u64,
    nbits: u32,
}

impl<'a> BitReader<'a> {
    #[must_use]
    pub fn new(v: View<'a>) -> Self {
        Self { a: v.a, b: v.b, len: v.len(), pos: 0, cache: 0, nbits: 0 }
    }

    #[inline]
    fn refill(&mut self) {
        while self.nbits <= 56 {
            let byte = if let Some(&x) = self.a.get(self.pos) {
                x
            } else {
                self.b.get(self.pos.wrapping_sub(self.a.len())).copied().unwrap_or(0)
            };
            self.cache |= u64::from(byte) << (56 - self.nbits);
            self.nbits += 8;
            self.pos += 1;
        }
    }

    /// Bits consumed so far.
    #[must_use]
    pub fn bit_pos(&self) -> usize {
        self.pos * 8 - self.nbits as usize
    }

    /// Whole bytes consumed (rounded up).
    #[must_use]
    pub fn byte_pos(&self) -> usize {
        self.bit_pos().div_ceil(8)
    }

    /// Whether more bits were consumed than the view holds.
    #[must_use]
    pub fn overrun(&self) -> bool {
        self.bit_pos() > self.len * 8
    }

    /// Far enough past the end that a loop should give up.
    #[must_use]
    #[inline]
    pub fn exhausted(&self) -> bool {
        self.pos > self.len + 8
    }

    /// Read `n` (0..=32) bits.
    #[inline]
    pub fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.nbits < n {
            self.refill();
        }
        let v = (self.cache >> (64 - n)) as u32;
        self.cache <<= n;
        self.nbits -= n;
        v
    }

    /// [`read`](Self::read) for headers: a call, not a copy of the refill.
    #[inline(never)]
    pub fn field(&mut self, n: u32) -> u32 {
        self.read(n)
    }

    /// Read `n` (1..=32) bits as a two's complement number.
    #[inline]
    pub fn read_signed(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let v = self.read(n);
        ((v << (32 - n)) as i32) >> (32 - n)
    }

    /// The next `n` (1..=32) bits, not consumed.
    #[inline]
    pub fn peek(&mut self, n: u32) -> u32 {
        if self.nbits < n {
            self.refill();
        }
        (self.cache >> (64 - n)) as u32
    }

    /// Consume `n` (0..=32) bits just [peeked](Self::peek).
    #[inline]
    pub fn drop(&mut self, n: u32) {
        let n = n.min(self.nbits);
        self.cache <<= n;
        self.nbits -= n;
    }

    #[inline]
    pub fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    pub fn skip(&mut self, mut n: usize) {
        while n > 0 {
            let k = n.min(32);
            self.read(k as u32);
            n -= k;
        }
    }

    /// Skip to the next byte boundary.
    pub fn align(&mut self) {
        let r = self.bit_pos() % 8;
        if r != 0 {
            self.read(8 - r as u32);
        }
    }

    /// Count zero bits up to and including the next one bit; returns the
    /// count of zeros. Gives up (returning what it has) past the end.
    #[inline]
    pub fn unary(&mut self) -> u32 {
        let mut count = 0u32;
        loop {
            let lz = self.cache.leading_zeros();
            if lz < self.nbits {
                // `lz + 1` is 64 when the one is the cache's last bit.
                self.cache = self.cache.checked_shl(lz + 1).unwrap_or(0);
                self.nbits -= lz + 1;
                return count + lz;
            }
            count = count.saturating_add(self.nbits);
            self.cache = 0;
            self.nbits = 0;
            if self.exhausted() {
                return count;
            }
            self.refill();
        }
    }

    /// One Rice-coded signed value with parameter `k`.
    #[inline]
    pub fn rice(&mut self, k: u32) -> i32 {
        let q = self.unary();
        let u = (q << k) | self.read(k);
        ((u >> 1) as i32) ^ -((u & 1) as i32)
    }

    /// The bits from here on as whole words (see [`Words`]). Go on with the
    /// reader through [`resume`](Self::resume).
    #[inline]
    #[must_use]
    pub fn words(&self) -> Words<'a> {
        let at = self.bit_pos();
        let skip = self.a.len() * 8;
        let (half, base) = if at < skip { (self.a, 0) } else { (self.b, skip) };
        Words { half, base, p: at - base }
    }

    /// Continue where `w` got to.
    #[inline(never)]
    pub fn resume(&mut self, w: &Words<'a>) {
        let at = w.base + w.p;
        if at != self.bit_pos() {
            self.pos = at / 8;
            (self.cache, self.nbits) = (0, 0);
            self.field((at % 8) as u32);
        }
    }

    /// [`rice`](Self::rice) for all of `out`. The residuals of a lossless
    /// stream are most of its bits: about 35 instructions a value instead of
    /// 110 on the M4.
    pub fn rice_run(&mut self, k: u32, out: &mut [i32]) {
        let k = k & 31;
        let mut out = out.iter_mut();
        loop {
            let mut words = self.words();
            let mut slow = None;
            for x in out.by_ref() {
                let Some(w) = words.word() else {
                    slow = Some(x);
                    break;
                };
                let q = w.leading_zeros();
                // The bits behind the one; `>> 1` below as `k` may be 0.
                let low = if q + 1 + k <= Words::SURE {
                    w << 1 << q
                } else if q < Words::SURE
                    && k <= Words::SURE
                    && let Some(w) = words.after(q + 1)
                {
                    w
                } else {
                    slow = Some(x);
                    break;
                };
                let u = (q << k) | (low >> 1 >> (31 - k));
                *x = ((u >> 1) as i32) ^ -((u & 1) as i32);
                words.skip(q + 1 + k);
            }
            self.resume(&words);
            // Across the ring's seam, near the end, or a long code.
            match slow {
                Some(x) => *x = self.rice(k),
                None => return,
            }
        }
    }

    /// FLAC's UTF-8-like coded number (up to 36 bits). `None` if invalid.
    pub fn utf8_u64(&mut self) -> Option<u64> {
        let first = self.field(8);
        let (mut v, extra) = match first {
            0x00..=0x7F => return Some(u64::from(first)),
            0xC0..=0xDF => (first & 0x1F, 1),
            0xE0..=0xEF => (first & 0x0F, 2),
            0xF0..=0xF7 => (first & 0x07, 3),
            0xF8..=0xFB => (first & 0x03, 4),
            0xFC..=0xFD => (first & 0x01, 5),
            0xFE => (0, 6),
            _ => return None,
        };
        let mut v64 = u64::from(v);
        for _ in 0..extra {
            let b = self.field(8);
            if b & 0xC0 != 0x80 {
                return None;
            }
            v = b & 0x3F;
            v64 = (v64 << 6) | u64::from(v);
        }
        Some(v64)
    }
}

/// A place in one half of the ring from which 32-bit words are read at any
/// bit, without a cache to refill: what the inner loops of the lossless
/// decoders take their codes from. In the last bytes of the half there is
/// no word: the [`BitReader`] takes over there.
#[derive(Debug, Clone)]
pub struct Words<'a> {
    half: &'a [u8],
    /// Bits before the half.
    base: usize,
    /// Bits of the half used.
    p: usize,
}

impl Words<'_> {
    /// Valid bits of a word, at least.
    pub const SURE: u32 = 25;

    /// The next [`SURE`](Self::SURE) or more bits, left-aligned.
    #[inline(always)]
    #[must_use]
    pub fn word(&self) -> Option<u32> {
        self.after(0)
    }

    /// The bits after the next `n`.
    #[inline(always)]
    #[must_use]
    pub fn after(&self, n: u32) -> Option<u32> {
        let p = self.p + n as usize;
        let w = self.half.get(p / 8..)?.first_chunk::<4>()?;
        Some(u32::from_be_bytes(*w) << (p % 8))
    }

    /// `n` bits are used.
    #[inline(always)]
    pub fn skip(&mut self, n: u32) {
        self.p += n as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_across_split() {
        let a = [0b1011_0000u8, 0x12];
        let b = [0x34u8, 0x80];
        let mut r = BitReader::new(View::new(&a, &b));
        assert_eq!(r.read(4), 0b1011);
        assert_eq!(r.read(4), 0);
        assert_eq!(r.read(16), 0x1234);
        assert_eq!(r.unary(), 0);
        assert!(!r.overrun());
        assert_eq!(r.read(7), 0);
        assert!(!r.overrun());
        assert_eq!(r.peek(9), 0);
        assert!(!r.overrun());
        r.drop(1);
        assert!(r.overrun());
        let mut z = BitReader::new(View::new(&[0u8; 4], &[]));
        let c = z.unary();
        assert!(c >= 32 && z.overrun());
    }

    #[test]
    fn rice_and_signed() {
        // rice k=2: value 3 -> zigzag 6 -> q=1, r=2 -> "01" "10"
        let mut r = BitReader::new(View::new(&[0b0110_1111, 0xFF], &[]));
        assert_eq!(r.rice(2), 3);
        assert_eq!(r.read_signed(4), -1);
    }

    /// `rice_run` against `rice`, value by value and in the place it stops
    /// at: any parameter, seam and start, long codes, zeros and the end of
    /// the data.
    #[test]
    fn rice_run_reads_what_rice_reads() {
        let mut s = 1u32;
        let mut rng = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s
        };
        let mut past = 0;
        for round in 0..3000 {
            let mut data = [0u8; 200];
            for b in &mut data {
                // From one bits seldom (long codes) to noise.
                *b = (0..=round % 4).fold(0xFF, |b, _| b & rng() as u8);
            }
            let (a, b) = data.split_at(rng() as usize % 201);
            let k = rng() % 32;
            let start = rng() % 33;
            let mut one = BitReader::new(View::new(a, b));
            one.read(start);
            let mut run = one.clone();
            let mut got = [0i32; 90];
            let got = &mut got[..rng() as usize % 91];
            run.rice_run(k, got);
            for (i, &g) in got.iter().enumerate() {
                let want = one.rice(k);
                if one.overrun() {
                    break; // Zeros behind the end: any value will do.
                }
                assert_eq!(g, want, "round {round}, k {k}, value {i}");
            }
            assert_eq!(run.overrun(), one.overrun());
            if one.overrun() {
                past += 1;
            } else {
                assert_eq!(run.bit_pos(), one.bit_pos());
                assert_eq!(run.read(32), one.read(32));
            }
        }
        assert!((100..2000).contains(&past), "the end of the data is in the test");
    }
}
