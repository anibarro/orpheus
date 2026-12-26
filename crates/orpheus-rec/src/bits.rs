//! MSB-first bit writer over a caller's buffer, and the FLAC CRCs.

/// Writes bits most-significant first, a word at a time. Writing past the
/// end sets [`BitWriter::overflowed`] and drops the bits (callers size the
/// buffer for the worst case, so this only guards against a mistake).
pub struct BitWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
    /// The bits not written yet, the last one lowest; above them rubbish.
    acc: u32,
    /// Bits until `acc` is full (1–32).
    room: u32,
    overflow: bool,
}

impl<'a> BitWriter<'a> {
    #[must_use]
    pub fn new(buf: &'a mut [u8]) -> Self {
        BitWriter { buf, pos: 0, acc: 0, room: 32, overflow: false }
    }

    /// Write the whole bytes that wait.
    fn drain(&mut self) {
        while self.room <= 24 {
            let b = (self.acc >> (24 - self.room)) as u8;
            match self.buf.get_mut(self.pos) {
                Some(s) => *s = b,
                None => self.overflow = true,
            }
            self.pos += 1;
            self.room += 8;
        }
    }

    /// The low `bits` (1–31) bits of `v`; the bits above them are 0.
    #[inline(always)]
    fn put_clean(&mut self, v: u32, bits: u32) {
        if bits < self.room {
            self.acc = self.acc << bits | v;
            self.room -= bits;
            return;
        }
        // (`room` ≤ `bits` ≤ 31.)
        let over = bits - self.room;
        let w = self.acc << self.room | v >> over;
        match self.buf.get_mut(self.pos..).and_then(<[u8]>::first_chunk_mut) {
            Some(d) => *d = w.to_be_bytes(),
            None => self.last_word(w),
        }
        self.pos += 4;
        self.acc = v;
        self.room = 32 - over;
    }

    /// A word that the buffer does not hold whole.
    #[cold]
    #[inline(never)]
    fn last_word(&mut self, w: u32) {
        self.overflow = true;
        let rest = self.buf.get_mut(self.pos..).unwrap_or(&mut []);
        for (d, b) in rest.iter_mut().zip(w.to_be_bytes()) {
            *d = b;
        }
    }

    /// The low `bits` bits of `v` (`bits` ≤ 32).
    #[inline(never)]
    pub fn put(&mut self, v: u32, bits: u32) {
        let (mut v, mut bits) = (v, bits);
        if bits > 16 {
            self.put_short(v >> 16, bits - 16);
            (v, bits) = (v & 0xFFFF, 16);
        }
        self.put_short(v, bits);
    }

    /// `bits` ≤ 16.
    fn put_short(&mut self, v: u32, bits: u32) {
        if bits > 0 {
            self.put_clean(v & ((1 << bits) - 1), bits);
        }
    }

    /// A signed value in two's complement, `bits` wide.
    #[inline]
    pub fn put_signed(&mut self, v: i32, bits: u32) {
        self.put(v as u32, bits);
    }

    /// `zeros` zero bits and a one.
    pub fn unary(&mut self, zeros: u32) {
        self.long(zeros, 1, 1);
    }

    /// One Rice-coded residual with parameter `k` (at most 16).
    #[inline(always)]
    pub fn rice(&mut self, v: i32, k: u32) {
        let u = zigzag(v);
        let zeros = u >> k;
        // Zeros, the one, the low bits: nearly always one piece.
        let low = 1 << k | u & ((1 << k) - 1);
        if zeros + k < 31 {
            self.put_clean(low, zeros + k + 1);
        } else {
            self.long(zeros, low, k + 1);
        }
    }

    /// `zeros` zero bits, then `bits` bits of `low`.
    #[inline(never)]
    fn long(&mut self, mut zeros: u32, low: u32, bits: u32) {
        while zeros > 0 {
            let n = zeros.min(31);
            self.put_clean(0, n);
            zeros -= n;
        }
        self.put_clean(low, bits);
    }

    /// Zero bits up to the next byte boundary.
    pub fn align(&mut self) {
        // (`room` counts down from a multiple of 8.)
        self.put(0, self.room % 8);
        self.drain();
    }

    /// Whole bytes written so far (after [`Self::align`]: all of them).
    #[must_use]
    pub fn bytes(&mut self) -> usize {
        self.drain();
        self.pos
    }

    /// Bits written so far.
    #[must_use]
    pub fn bit_len(&self) -> u64 {
        self.pos as u64 * 8 + u64::from(32 - self.room)
    }

    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.overflow
    }
}

/// Signed to unsigned interleaving (0, −1, 1, −2, … → 0, 1, 2, 3, …).
#[inline]
#[must_use]
pub const fn zigzag(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// CRC-8, polynomial `x⁸ + x² + x + 1` (FLAC frame header).
#[must_use]
pub fn crc8(data: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in data {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 };
        }
    }
    c
}

/// CRC-16, polynomial `P = x¹⁶ + x¹⁵ + x² + 1` (FLAC frame footer), four
/// bytes at a time and without a table: `P = (x + 1) · Q` with
/// `Q = x¹⁵ + x + 1`. The remainder by `x + 1` is the message's parity,
/// thus of all its words' sum; the one by `Q` folds with two shifts, for
/// `x¹⁵ = x + 1`, and so `x³² = x⁴ + x²`. The two make the one by `P`.
#[must_use]
pub fn crc16(data: &[u8]) -> u16 {
    /// The same by `Q`: 32 bits to 18, 18 to 15.
    #[inline(always)]
    const fn fold(r: u32) -> u32 {
        let h = r >> 15;
        r & 0x7FFF ^ h ^ h << 1
    }
    let (mut r, mut sum) = (0u32, 0u32);
    let (words, rest) = data.as_chunks::<4>();
    for w in words {
        let w = u32::from_be_bytes(*w);
        sum ^= w;
        r = fold(r);
        r = w ^ r << 4 ^ r << 2;
    }
    for &b in rest {
        sum ^= u32::from(b);
        r = fold(fold(r)) << 8 ^ u32::from(b);
    }
    // The message times x¹⁶ = x² + x.
    r = fold(fold(r));
    r = fold(r << 2 ^ r << 1);
    // `Q`'s own parity is 1: added where the parities differ.
    let odd = (r ^ sum).count_ones() & 1;
    (r ^ (odd * 0x8003)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_msb_first_and_aligns() {
        let mut b = [0u8; 8];
        let mut w = BitWriter::new(&mut b);
        w.put(0b101, 3);
        w.put(0x1F, 5);
        w.put(0xABCD, 16);
        w.unary(3);
        w.align();
        let n = w.bytes();
        assert!(!w.overflowed());
        assert_eq!(&b[..n], &[0b1011_1111, 0xAB, 0xCD, 0b0001_0000]);
    }

    #[test]
    fn rice_and_zigzag() {
        assert_eq!([zigzag(0), zigzag(-1), zigzag(1), zigzag(-2)], [0, 1, 2, 3]);
        let mut b = [0u8; 4];
        let mut w = BitWriter::new(&mut b);
        // −3 → 5 = 0b101, k = 1: unary(2) "001", then "1".
        w.rice(-3, 1);
        w.align();
        let n = w.bytes();
        assert_eq!(&b[..n], &[0b0011_0000]);
    }

    #[test]
    fn overflow_is_flagged() {
        let mut b = [0u8; 1];
        let mut w = BitWriter::new(&mut b);
        w.put(0xFFFF, 16);
        w.align();
        let _ = w.bytes();
        assert!(w.overflowed());
    }

    /// The definition, bit by bit.
    fn crc16_by_bits(data: &[u8]) -> u16 {
        let mut c = 0u16;
        for &b in data {
            c ^= u16::from(b) << 8;
            for _ in 0..8 {
                c = if c & 0x8000 != 0 { (c << 1) ^ 0x8005 } else { c << 1 };
            }
        }
        c
    }

    fn random(x: &mut u32, n: u32) -> u32 {
        *x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*x >> 8) % n
    }

    #[test]
    fn crc16_is_the_definitions_at_every_length() {
        let mut x = 1u32;
        let data: [u8; 300] = core::array::from_fn(|_| random(&mut x, 256) as u8);
        for n in 0..=data.len() {
            assert_eq!(crc16(&data[..n]), crc16_by_bits(&data[..n]), "{n}");
        }
        for n in 0..40 {
            assert_eq!(crc16(&[0xFF; 40][..n]), crc16_by_bits(&[0xFF; 40][..n]), "{n} of FF");
        }
    }

    /// Any mix of widths, against a list of bits.
    #[test]
    fn every_width_at_every_position() {
        let mut x = 7u32;
        for _ in 0..400 {
            let mut b = [0u8; 800];
            let mut w = BitWriter::new(&mut b);
            let mut want = std::vec::Vec::new();
            for _ in 0..60 {
                let v = random(&mut x, 1 << 24) << 8 | random(&mut x, 256);
                match random(&mut x, 4) {
                    0 => {
                        let n = random(&mut x, 33);
                        w.put(v, n);
                        want.extend((0..n).rev().map(|i| v >> i & 1));
                    }
                    1 => {
                        let n = random(&mut x, 80);
                        w.unary(n);
                        want.resize(want.len() + n as usize, 0);
                        want.push(1);
                    }
                    2 => {
                        w.align();
                        want.resize(want.len().next_multiple_of(8), 0);
                    }
                    _ => {
                        let (k, r) = (random(&mut x, 15), v as i32 >> (18 + random(&mut x, 13)));
                        let u = zigzag(r);
                        if u >> k < 90 {
                            w.rice(r, k);
                            want.resize(want.len() + (u >> k) as usize, 0);
                            want.push(1);
                            want.extend((0..k).rev().map(|i| u >> i & 1));
                        }
                    }
                }
                assert_eq!(w.bit_len(), want.len() as u64);
            }
            w.align();
            want.resize(want.len().next_multiple_of(8), 0);
            let n = w.bytes();
            assert!(!w.overflowed());
            let got: std::vec::Vec<u32> =
                b[..n].iter().flat_map(|x| (0..8).rev().map(move |i| u32::from(x >> i & 1))).collect();
            assert_eq!(got, want);
        }
    }

    /// Past the end: what fits is written, nothing beyond, and it says so.
    #[test]
    fn a_buffer_too_short_overflows() {
        for len in 0..9 {
            let mut b = [0u8; 9];
            let mut w = BitWriter::new(&mut b[..len]);
            for _ in 0..3 {
                w.put(u32::MAX, 24);
            }
            w.align();
            assert_eq!((w.bytes(), w.overflowed()), (9, true));
            assert!(b[..len].iter().all(|&x| x == 0xFF) && b[len..].iter().all(|&x| x == 0), "{b:?}");
        }
    }
    #[test]
    fn crcs_match_known_values() {
        // "123456789": CRC-8/SMBUS 0xF4, CRC-16/UMTS (BUYPASS) 0xFEE8.
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
    }
}
