//! FLAC encoder (RFC 9639), 16-bit, one or two channels, a fixed block
//! size of [`BLOCK`] frames, fixed predictors and Rice coding: lossless at
//! a fraction of the CPU of LPC.
//!
//! Levels (the encoder's own, close in spirit to `flac -0…-2`):
//!
//! | Level | Stereo decorrelation | Rice partition order |
//! |---|---|---|
//! | 0 | none (left, right) | ≤ 3 |
//! | 1 | best of L/R, L/S, S/R, M/S by estimate | ≤ 4 |
//! | 2 | as 1 | ≤ 5 |
//!
//! Each subframe is the cheapest of CONSTANT, FIXED order 0–4 (order by
//! the sum of absolute residuals, Rice parameters per partition by an
//! estimate that is never below the size) and VERBATIM, so a frame is
//! never larger than [`max_frame_bytes`].
//!
//! The encoder runs in the player's card task while it records, so its
//! time counts (REC-FIX, 2026-12-26: stereo needed more than the clock
//! gives). Three passes over a block: the stereo mode from the residuals
//! of order 2, then for each of the two channels one that sums all five
//! orders' residuals per partition, and one that writes.
//!
//! The stream header ([`HEADER_LEN`] bytes: `fLaC` and STREAMINFO) is
//! written first with the counts so far and rewritten in place as the file
//! grows; the MD5 field stays zero ("not computed", allowed by the RFC).

use crate::bits::{BitWriter, crc8, crc16};

/// Frames per FLAC block.
pub const BLOCK: usize = 1152;
/// `fLaC` + STREAMINFO block.
pub const HEADER_LEN: usize = 42;
/// Highest level.
pub const MAX_LEVEL: u8 = 2;

const MAX_PORDER: [u32; 3] = [3, 4, 5];
/// Partitions at the highest order.
const PARTS: usize = 1 << MAX_PORDER[2];
/// Samples taken out of the block at a time.
const RUN: usize = 72;
const MAX_K: u32 = 14;
const BPS: u32 = 16;

/// Largest encoded frame for `channels` (verbatim subframes, the side
/// channel one bit wider, the longest header and the footer).
#[must_use]
pub const fn max_frame_bytes(channels: u8) -> usize {
    let ch = channels as usize;
    16 + ch * (1 + (BLOCK * 17).div_ceil(8)) + 2
}

/// Where a subframe's samples come from: `(left · a + right · b) >> shift`
/// (one path for all of them).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Chan {
    a: i32,
    b: i32,
    shift: u32,
    bps: u32,
}

const LEFT: Chan = Chan { a: 1, b: 0, shift: 0, bps: BPS };
const RIGHT: Chan = Chan { a: 0, b: 1, shift: 0, bps: BPS };
const MID: Chan = Chan { a: 1, b: 1, shift: 1, bps: BPS };
const SIDE: Chan = Chan { a: 1, b: -1, shift: 0, bps: BPS + 1 };

/// Channel `c` of `pcm` (whole frames of `ch` samples) into `out`; the
/// samples taken.
#[inline(never)]
fn take<'a>(pcm: &[i16], ch: usize, c: Chan, out: &'a mut [i32; RUN]) -> &'a mut [i32] {
    let n = if ch == 1 {
        for (d, &s) in out.iter_mut().zip(pcm) {
            *d = i32::from(s);
        }
        pcm.len()
    } else {
        let (frames, _) = pcm.as_chunks::<2>();
        for (d, &[l, r]) in out.iter_mut().zip(frames) {
            *d = (i32::from(l) * c.a + i32::from(r) * c.b) >> c.shift;
        }
        frames.len()
    };
    &mut out[..n.min(RUN)]
}

/// How one subframe will be coded.
#[derive(Clone, Copy, Debug)]
enum Plan {
    Constant(i32),
    Verbatim,
    Fixed { order: u32, porder: u32, ks: [u8; PARTS] },
}

/// Best Rice parameter for `count` values summing to `sum`, and the bits
/// they take at most (`Σ (u >> k) ≤ (Σ u) >> k`).
fn best_k(sum: u32, count: u32) -> (u32, u32) {
    let mut k = 0;
    // One more costs `count` bits and halves the rest.
    while k < MAX_K && (sum >> k) - (sum >> (k + 1)) > count {
        k += 1;
    }
    (k, count * (k + 1) + (sum >> k))
}

/// The absolute residuals of the five orders, summed per partition; at
/// most 16 · 65,535 each, so a block's sum fits (and its double).
struct Sums {
    parts: [[u32; 5]; PARTS],
    /// Of the first four samples, which not every order predicts.
    warm: [u32; 5],
    /// Every sample is the first.
    constant: bool,
}

/// One pass over channel `c`: `1 << pmax` partitions, each longer than 4.
fn sums(pcm: &[i16], ch: usize, c: Chan, len: usize) -> Sums {
    let mut s = Sums { parts: [[0; 5]; PARTS], warm: [0; 5], constant: true };
    let mut buf = [0i32; RUN];
    // The last sample and its differences.
    let mut d = [0i32; 4];
    let mut first = 0;
    for (q, (part, sum)) in pcm.chunks(len * ch).zip(&mut s.parts).enumerate() {
        for (j, run) in part.chunks(RUN * ch).enumerate() {
            let mut xs = &*take(run, ch, c, &mut buf);
            if q == 0 && j == 0 {
                let (head, rest) = xs.split_at(xs.len().min(4));
                xs = rest;
                first = head.first().copied().unwrap_or(0);
                for (i, &x) in head.iter().enumerate() {
                    s.constant &= x == first;
                    let e1 = x - d[0];
                    let e2 = e1 - d[1];
                    let e3 = e2 - d[2];
                    d = [x, e1, e2, e3];
                    for (w, v) in s.warm.iter_mut().zip(d).take(i + 1) {
                        *w += v.unsigned_abs();
                    }
                }
            }
            add(xs, &mut d, sum);
        }
    }
    s.constant &= d[0] == first && s.parts.iter().all(|p| p[1] == 0);
    s
}

/// The five orders' absolute residuals of `xs` added to `sum`.
#[inline(never)]
fn add(xs: &[i32], d: &mut [i32; 4], sum: &mut [u32; 5]) {
    let [mut p0, mut p1, mut p2, mut p3] = *d;
    let [mut s0, mut s1, mut s2, mut s3, mut s4] = *sum;
    for &x in xs {
        let e1 = x - p0;
        let e2 = e1 - p1;
        let e3 = e2 - p2;
        let e4 = e3 - p3;
        (p0, p1, p2, p3) = (x, e1, e2, e3);
        s0 += x.unsigned_abs();
        s1 += e1.unsigned_abs();
        s2 += e2.unsigned_abs();
        s3 += e3.unsigned_abs();
        s4 += e4.unsigned_abs();
    }
    *d = [p0, p1, p2, p3];
    *sum = [s0, s1, s2, s3, s4];
}

/// Plan one subframe: channel `c` of `pcm`, `n` frames.
#[inline(never)]
fn plan(pcm: &[i16], ch: usize, n: usize, c: Chan, max_porder: u32) -> Plan {
    // Partition order: n divisible by 2^p and partitions longer than any
    // order.
    let mut pmax = max_porder;
    while pmax > 0 && (n % (1 << pmax) != 0 || (n >> pmax) <= 4) {
        pmax -= 1;
    }
    let mut s = sums(pcm, ch, c, n >> pmax);
    if s.constant {
        return Plan::Constant(((i32::from(pcm[0]) * c.a) + i32::from(pcm[ch - 1]) * c.b) >> c.shift);
    }
    if n <= 4 {
        return Plan::Verbatim;
    }
    // Order by the sum over the frames every order predicts (from 4 on).
    let total = |o: usize| s.parts.iter().map(|p| p[o]).sum::<u32>();
    let order = (0..5).min_by_key(|&o| total(o)).unwrap_or(0);
    s.parts[0][order] += s.warm[order];
    // The best partition order by estimate, merging pairs going down. (A
    // zigzagged residual is at most twice the absolute one.)
    let mut best = (0, u32::MAX, [0u8; PARTS]);
    for p in (0..=pmax).rev() {
        let parts = 1usize << p;
        let mut ks = [0u8; PARTS];
        let mut bits = 0;
        for (q, (k_out, part)) in ks.iter_mut().zip(&s.parts).enumerate().take(parts) {
            let count = (n >> p) - if q == 0 { order } else { 0 };
            let (k, b) = best_k(2 * part[order], count as u32);
            *k_out = k as u8;
            bits += 4 + b;
        }
        if bits < best.1 {
            best = (p, bits, ks);
        }
        for q in 0..parts / 2 {
            s.parts[q][order] = s.parts[2 * q][order] + s.parts[2 * q + 1][order];
        }
    }
    let (porder, bits, ks) = best;
    // (Both have the byte of the type before them.)
    if order as u32 * c.bps + 2 + 4 + bits < n as u32 * c.bps {
        Plan::Fixed { order: order as u32, porder, ks }
    } else {
        Plan::Verbatim
    }
}

/// The channel assignment for a stereo block by the residuals of order 2
/// (a side channel's are the difference of the two others').
#[inline(never)]
fn stereo(pcm: &[i16]) -> (u32, [Chan; 2]) {
    let (frames, _) = pcm.as_chunks::<2>();
    let [mut l1, mut l2, mut r1, mut r2] = [0i32; 4];
    let [mut sl, mut sr, mut sm, mut ss] = [0u32; 4];
    for &[l, r] in frames {
        let (l, r) = (i32::from(l), i32::from(r));
        let (dl, dr) = (l - l1, r - r1);
        let (el, er) = (dl - l2, dr - r2);
        (l1, l2, r1, r2) = (l, dl, r, dr);
        sl += el.unsigned_abs();
        sr += er.unsigned_abs();
        sm += (el + er).unsigned_abs();
        ss += (el - er).unsigned_abs();
    }
    let n = frames.len() as u32;
    let [l, r, m, s] = [2 * sl, 2 * sr, sm, 2 * ss].map(|x| best_k(x, n).1);
    let options = [
        (l + r, 1, [LEFT, RIGHT]),
        (l + s, 8, [LEFT, SIDE]),
        (s + r, 9, [SIDE, RIGHT]),
        (m + s, 10, [MID, SIDE]),
    ];
    let (_, code, chans) = options.into_iter().min_by_key(|o| o.0).unwrap_or(options[0]);
    (code, chans)
}

fn write_subframe(w: &mut BitWriter<'_>, pcm: &[i16], ch: usize, n: usize, c: Chan, plan: &Plan) {
    let mut buf = [0i32; RUN];
    let (order, porder, ks) = match *plan {
        Plan::Constant(v) => {
            w.put(0, 8);
            w.put_signed(v, c.bps);
            return;
        }
        Plan::Verbatim => {
            w.put(0b0000_0010, 8);
            for run in pcm.chunks(RUN * ch) {
                for &mut x in take(run, ch, c, &mut buf) {
                    w.put_signed(x, c.bps);
                }
            }
            return;
        }
        Plan::Fixed { order, porder, ref ks } => (order as usize, porder, ks),
    };
    w.put((0b001000 | order as u32) << 1, 8);
    let mut d = [0i32; 4];
    for (q, (part, &k)) in pcm.chunks((n >> porder) * ch).zip(ks).enumerate() {
        for (j, run) in part.chunks(RUN * ch).enumerate() {
            let xs = take(run, ch, c, &mut buf);
            let head = if q == 0 && j == 0 { order.min(xs.len()) } else { 0 };
            for &x in xs.iter().take(head) {
                w.put_signed(x, c.bps);
            }
            if j == 0 {
                if q == 0 {
                    w.put(porder, 2 + 4);
                }
                w.put(u32::from(k), 4);
            }
            for p in d.iter_mut().take(order) {
                difference(xs, p);
            }
            for &x in xs.iter().skip(head) {
                w.rice(x, u32::from(k));
            }
        }
    }
}

/// Each value less the one before it (`last` before the first).
#[inline(never)]
fn difference(xs: &mut [i32], last: &mut i32) {
    let mut p = *last;
    for v in xs {
        let x = *v;
        *v = x - p;
        p = x;
    }
    *last = p;
}

/// UTF-8-style coding of a frame number (up to 36 bits).
fn put_utf8(w: &mut BitWriter<'_>, v: u64) {
    if v < 0x80 {
        w.put(v as u32, 8);
        return;
    }
    let bytes = match v {
        0..0x800 => 2,
        0x800..0x1_0000 => 3,
        0x1_0000..0x20_0000 => 4,
        0x20_0000..0x400_0000 => 5,
        0x400_0000..0x8000_0000 => 6,
        _ => 7,
    };
    let lead_bits = 7 - bytes;
    let mut shift = 6 * (bytes - 1);
    let lead_mark = (0xFF00u32 >> bytes) & 0xFF;
    w.put(lead_mark | ((v >> shift) as u32 & ((1 << lead_bits) - 1)), 8);
    while shift > 0 {
        shift -= 6;
        w.put(0x80 | ((v >> shift) as u32 & 0x3F), 8);
    }
}

const fn rate_code(rate: u32) -> u32 {
    match rate {
        88_200 => 1,
        176_400 => 2,
        192_000 => 3,
        8_000 => 4,
        16_000 => 5,
        22_050 => 6,
        24_000 => 7,
        32_000 => 8,
        44_100 => 9,
        48_000 => 10,
        96_000 => 11,
        _ => 0,
    }
}

/// The FLAC encoder's state (no buffers: the block is the caller's).
#[derive(Clone, Debug)]
pub struct FlacEncoder {
    rate: u32,
    channels: u8,
    level: u8,
    frame: u64,
    total: u64,
    min_frame: u32,
    max_frame: u32,
}

impl FlacEncoder {
    /// `channels` 1 or 2; `level` 0–2 (higher is clamped).
    #[must_use]
    pub fn new(rate: u32, channels: u8, level: u8) -> Self {
        FlacEncoder {
            rate,
            channels: channels.clamp(1, 2),
            level: level.min(MAX_LEVEL),
            frame: 0,
            total: 0,
            min_frame: 0,
            max_frame: 0,
        }
    }

    /// Frames encoded so far.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.total
    }

    /// `fLaC` and STREAMINFO with the counts so far.
    pub fn header(&self, out: &mut [u8; HEADER_LEN]) {
        out.fill(0);
        out[..4].copy_from_slice(b"fLaC");
        // Last metadata block, type 0 (STREAMINFO), length 34.
        out[4] = 0x80;
        out[5..8].copy_from_slice(&[0, 0, 34]);
        let mut w = BitWriter::new(&mut out[8..]);
        w.put(BLOCK as u32, 16);
        w.put(BLOCK as u32, 16);
        w.put(self.min_frame, 24);
        w.put(self.max_frame, 24);
        w.put(self.rate, 20);
        w.put(u32::from(self.channels) - 1, 3);
        w.put(BPS - 1, 5);
        w.put((self.total >> 32) as u32, 4);
        w.put(self.total as u32, 32);
        // MD5: zero (not computed).
        w.align();
    }

    /// Encode one block of `pcm.len() / channels` frames (at most
    /// [`BLOCK`]; only the last block may be shorter) into `out`, which
    /// holds at least [`max_frame_bytes`]. Returns the frame's length.
    pub fn encode(&mut self, pcm: &[i16], out: &mut [u8]) -> usize {
        let ch = usize::from(self.channels);
        let n = (pcm.len() / ch).min(BLOCK);
        if n == 0 {
            return 0;
        }
        let pmax = MAX_PORDER[usize::from(self.level)];
        let pcm = &pcm[..n * ch];
        let (assign, chans) = match (ch, self.level) {
            (1, _) => (0, [LEFT; 2]),
            (_, 0) => (1, [LEFT, RIGHT]),
            _ => stereo(pcm),
        };
        let bs_code = match n {
            192 => 1,
            576 => 2,
            1152 => 3,
            2304 => 4,
            4608 => 5,
            _ if n <= 256 => 6,
            _ => 7,
        };
        // Header (byte-aligned throughout), then its CRC-8.
        let hl = {
            let mut w = BitWriter::new(out);
            w.put(0xFFF8, 16);
            w.put(bs_code, 4);
            w.put(rate_code(self.rate), 4);
            w.put(assign, 4);
            w.put(0b100, 3);
            w.put(0, 1);
            put_utf8(&mut w, self.frame);
            match bs_code {
                6 => w.put(n as u32 - 1, 8),
                7 => w.put(n as u32 - 1, 16),
                _ => {}
            }
            w.bytes()
        };
        let crc = crc8(out.get(..hl).unwrap_or(&[]));
        let mut w = BitWriter::new(out.get_mut(hl..).unwrap_or(&mut []));
        w.put(u32::from(crc), 8);
        for &c in chans.iter().take(ch) {
            let p = plan(pcm, ch, n, c, pmax);
            write_subframe(&mut w, pcm, ch, n, c, &p);
        }
        w.align();
        let body = w.bytes();
        let end = hl + body;
        let crc = crc16(out.get(..end).unwrap_or(&[]));
        let len = end + 2;
        if let Some(f) = out.get_mut(end..len) {
            f.copy_from_slice(&crc.to_be_bytes());
        }
        self.frame += 1;
        self.total += n as u64;
        let l = len as u32;
        self.min_frame = if self.min_frame == 0 { l } else { self.min_frame.min(l) };
        self.max_frame = self.max_frame.max(l);
        len
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeAdc, Signal};
    use std::vec::Vec;

    #[test]
    fn utf8_numbers() {
        for (v, want) in [
            (0u64, &[0x00u8][..]),
            (0x7F, &[0x7F]),
            (0x80, &[0xC2, 0x80]),
            (0x7FF, &[0xDF, 0xBF]),
            (0x800, &[0xE0, 0xA0, 0x80]),
            (0x1_0000, &[0xF0, 0x90, 0x80, 0x80]),
        ] {
            let mut b = [0u8; 8];
            let mut w = BitWriter::new(&mut b);
            put_utf8(&mut w, v);
            let n = w.bytes();
            assert_eq!(&b[..n], want, "{v:#x}");
        }
    }

    #[test]
    fn frames_stay_within_the_bound() {
        for ch in [1u8, 2] {
            let mut adc = FakeAdc::new(44_100, ch, Signal::Noise(32_000), 7);
            let mut pcm = std::vec![0i16; BLOCK * usize::from(ch)];
            adc.fill(&mut pcm);
            for level in 0..=MAX_LEVEL {
                let mut e = FlacEncoder::new(44_100, ch, level);
                let mut out = std::vec![0u8; max_frame_bytes(ch)];
                let n = e.encode(&pcm, &mut out);
                assert!(n <= max_frame_bytes(ch));
            }
        }
    }

    #[test]
    fn silence_is_constant() {
        let pcm = [0i16; BLOCK * 2];
        let mut e = FlacEncoder::new(48_000, 2, 1);
        let mut out: Vec<u8> = std::vec![0; max_frame_bytes(2)];
        let n = e.encode(&pcm, &mut out);
        assert!(n < 20, "{n}");
    }
}
