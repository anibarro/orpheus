//! The entropy decoder (`UnBitArray.cpp` of the Monkey's Audio SDK): a
//! 32-bit range coder over bytes. A residual is a quotient from a fixed
//! 64-symbol model and a remainder below a pivot that follows the level of
//! the residuals.

use bytemuck::{Pod, Zeroable};
use orpheus_audio::View;

/// The compressed data's byte order: 32-bit little-endian words, read from
/// their top byte down. Frames start at any byte.
#[derive(Clone, Copy, Default)]
pub(crate) struct Word {
    /// Bytes not used yet, at the top.
    pub cur: u32,
    /// How many.
    pub left: u32,
    /// The word as it was read.
    pub all: u32,
}

impl Word {
    /// `all` without its first `odd` bytes.
    pub fn from(all: u32, odd: u32) -> Self {
        Self { cur: all << (8 * odd), left: 4 - odd, all }
    }
}

/// Bytes of a peeked range, in coding order.
pub(crate) struct Bytes<'a> {
    a: &'a [u8],
    b: &'a [u8],
    pub w: Word,
    /// Words made up after the end of the data.
    pub filler: u32,
}

impl<'a> Bytes<'a> {
    pub fn new(v: View<'a>, w: Word) -> Self {
        Self { a: v.a, b: v.b, w, filler: 0 }
    }

    /// Bytes of the view not taken yet.
    pub fn left(&self) -> usize {
        self.a.len() + self.b.len()
    }

    #[inline]
    pub fn next(&mut self) -> u32 {
        if self.w.left == 0 {
            self.w = Word::from(self.word(), 0);
        }
        let v = self.w.cur >> 24;
        self.w.cur <<= 8;
        self.w.left -= 1;
        v
    }

    #[inline]
    fn word(&mut self) -> u32 {
        if let Some((w, r)) = self.a.split_first_chunk::<4>() {
            self.a = r;
            return u32::from_le_bytes(*w);
        }
        self.odd_word()
    }

    /// A word across the ring's wrap or after the end.
    #[cold]
    #[inline(never)]
    fn odd_word(&mut self) -> u32 {
        if self.left() == 0 {
            self.filler += 1;
        }
        let mut w = [0; 4];
        for x in &mut w {
            if self.a.is_empty() {
                self.a = core::mem::take(&mut self.b);
            }
            if let Some((&v, r)) = self.a.split_first() {
                (*x, self.a) = (v, r);
            }
        }
        u32::from_le_bytes(w)
    }

    /// A 32-bit number.
    pub fn u32(&mut self) -> u32 {
        (0..4).fold(0, |v, _| v << 8 | self.next())
    }
}

/// Where each quotient's share of the range starts, of 65536 (the last
/// one's end is implied).
#[rustfmt::skip]
pub(crate) static STARTS: [u16; 64] = [
    0, 19578, 36160, 48417, 56323, 60899, 63265, 64435, 64971, 65232, 65351, 65416, 65447, 65466, 65476,
    65482, 65485, 65488, 65490, 65491, 65492, 65493, 65494, 65495, 65496, 65497, 65498, 65499, 65500, 65501,
    65502, 65503, 65504, 65505, 65506, 65507, 65508, 65509, 65510, 65511, 65512, 65513, 65514, 65515, 65516,
    65517, 65518, 65519, 65520, 65521, 65522, 65523, 65524, 65525, 65526, 65527, 65528, 65529, 65530, 65531,
    65532, 65533, 65534, 65535,
];

/// The coder is renormalised when its range falls to this.
const BOTTOM: u32 = 1 << 23;

/// The range coder's registers and each channel's level.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Coder {
    low: u32,
    /// Never 0 while a frame is decoded: at least `BOTTOM` before a
    /// division, and no divisor exceeds 65537.
    range: u32,
    buffer: u32,
    level: [u32; 2],
}

impl Coder {
    /// At a frame's start.
    pub fn start(b: &mut Bytes<'_>) -> Self {
        // The encoder's first byte carries nothing.
        b.next();
        let buffer = b.next();
        Self { low: buffer >> 1, range: 1 << 7, buffer, level: [(1 << 10) * 16; 2] }
    }

    /// At a frame's end: the bytes the encoder flushed.
    pub fn finish(&mut self, b: &mut Bytes<'_>) {
        while self.range <= BOTTOM {
            b.next();
            self.range <<= 8;
        }
    }

    #[inline(always)]
    fn renormalise(&mut self, b: &mut Bytes<'_>) {
        while self.range <= BOTTOM {
            self.buffer = self.buffer << 8 | b.next();
            self.low = self.low << 8 | self.buffer >> 1 & 0xFF;
            self.range <<= 8;
        }
    }

    /// A number below `n` ≤ 65537, all equally likely.
    #[inline(always)]
    fn below(&mut self, b: &mut Bytes<'_>, n: u32) -> u32 {
        self.renormalise(b);
        self.range /= n;
        let v = self.low / self.range;
        self.low -= v * self.range;
        v
    }

    /// A quotient; `None` if the data is damaged.
    #[inline(always)]
    fn quotient(&mut self, b: &mut Bytes<'_>) -> Option<u32> {
        self.renormalise(b);
        self.range >>= 16;
        let at = self.low / self.range;
        if at > 0xFFFF {
            return None;
        }
        let mut q = 0;
        while q < 63 && at >= u32::from(STARTS[q + 1]) {
            q += 1;
        }
        let start = u32::from(STARTS[q]);
        let end = STARTS.get(q + 1).map_or(1 << 16, |&e| u32::from(e));
        self.low -= self.range * start;
        self.range *= end - start;
        Some(q as u32)
    }

    /// The next residual of channel `ch`; `None` if the data is damaged.
    #[inline]
    pub fn residual(&mut self, b: &mut Bytes<'_>, ch: usize) -> Option<i32> {
        let level = self.level[ch];
        let mut pivot = (level / 32).max(1);
        let mut q = self.quotient(b)?;
        if q == 63 {
            q = self.escape(b);
            if q == 1 {
                // A sudden loud sample: a large pivot for this one.
                pivot = 1 << 15;
                q = self.quotient(b)?;
                if q == 63 {
                    q = self.escape(b);
                }
            }
        }
        let rest = if pivot < 1 << 16 {
            self.below(b, pivot)
        } else {
            // In two steps: the coder's precision is 16 bits.
            let shift = 16 - pivot.leading_zeros();
            let high = self.below(b, (pivot >> shift) + 1);
            high.wrapping_shl(shift).wrapping_add(self.below(b, 1 << shift))
        };
        let v = u64::from(rest) + u64::from(q) * u64::from(pivot);
        self.level[ch] = level.wrapping_add(v.div_ceil(2) as u32).wrapping_sub(level.wrapping_add(16) >> 5);
        let half = (v >> 1) as i32;
        Some(if v & 1 != 0 { half.wrapping_add(1) } else { half.wrapping_neg() })
    }

    /// A quotient too large for the model.
    #[cold]
    #[inline(never)]
    fn escape(&mut self, b: &mut Bytes<'_>) -> u32 {
        let high = self.below(b, 1 << 16);
        high << 16 | self.below(b, 1 << 16)
    }
}
