//! 2× and 4× decimation for 88.2–192 kHz sources (04 §3.2) with half-band
//! FIR filters.
//!
//! # Coefficients
//!
//! Both filters are Kaiser-windowed half-band low-passes,
//! `h[n] = ½·sinc(n/2)·w_kaiser(n; β)` for `n = −(N−1)/2 … (N−1)/2`, so every
//! even tap except the centre (½) is zero. The tables hold the odd taps
//! `h[2k+1]` (symmetric) in Q2.30, rounded; `tests/decimate.rs` recomputes
//! them from this definition and checks the tables, and measures the
//! response of the quantised filters.
//!
//! | Filter | N | β | Pass band (of input rate) | Ripple | Stop band | Attenuation | Products per output |
//! |---|---|---|---|---|---|---|---|
//! | [`HB81`] | 81 | 9.4 | 0 … 0.2125 | ±0.0002 dB | 0.2875 … 0.5 | ≥ 93.9 dB | 20 + centre |
//! | [`HB27`] | 27 | 10.0 | 0 … 0.1125 | ±0.0001 dB | 0.3875 … 0.5 | ≥ 100 dB | 7 + centre |
//!
//! 2× (88.2/96 kHz → 44.1/48 kHz) uses HB81: flat to 0.425 × the output
//! rate (18.7 kHz at 44.1 kHz, 20.4 kHz at 48 kHz) and alias-free to 94 dB
//! there; only the band 0.425–0.5 × output rate receives aliases (from the
//! transition band, above 18.7 kHz). 94 dB is below the 16-bit dither floor
//! relative to the ultrasonic content of real hi-res recordings (≤ −40 dBFS).
//! The length is a cost decision: the 129-tap design for 0.45 × output rate
//! and 100 dB needed 32 products per output (≈ 60 % more). 4× (176.4/192
//! kHz) runs HB27 first (to 88.2/96 kHz; its narrow pass band suffices
//! because HB81 removes everything above 0.2125 of its rate afterwards),
//! then HB81.
//!
//! Delay: 39 input samples for HB81 (0.41 ms at 96 kHz); HB27 adds 13.
//!
//! The filters have unity gain at DC (sum of taps 1 − 3.5·10⁻⁶) but
//! overshoot on full-scale steps (Gibbs, ≈ 9 %): the chain counts the stage
//! as one that may boost, so the limiter engages.

/// Odd taps `h[2k+1]`, k = 0 … 19, of the 81-tap half-band, Q2.30.
pub const HB81: [i32; 20] = [
    340_834_836,
    -111_112_206,
    63_756_194,
    -42_572_979,
    30_244_268,
    -22_067_787,
    16_243_792,
    -11_932_130,
    8_681_270,
    -6_218_921,
    4_363_555,
    -2_983_419,
    1_976_472,
    -1_260_285,
    766_890,
    -440_101,
    234_003,
    -111_901,
    45_384,
    -13_331,
];

/// Odd taps `h[2k+1]`, k = 0 … 6, of the 27-tap half-band, Q2.30.
pub const HB27: [i32; 7] = [332_310_768, -88_209_806, 33_006_381, -11_056_462, 2_777_812, -403_919, 9_337];

/// Kaiser β and tap counts of the two filters (for the design check).
pub const HB81_DESIGN: (usize, f32) = (81, 9.4);
pub const HB27_DESIGN: (usize, f32) = (27, 10.0);

/// The taps as the kernel wants them, Q0.32 (all are below ½): the upper
/// word of a product has the scale of the sample.
const fn q32<const P: usize>(t: &[i32; P]) -> [i32; P] {
    let mut r = *t;
    let mut k = 0;
    while k < P {
        assert!(t[k].unsigned_abs() < 1 << 29);
        r[k] = t[k] * 4;
        k += 1;
    }
    r
}
static HB81_Q32: [i32; 20] = q32(&HB81);
static HB27_Q32: [i32; 7] = q32(&HB27);

/// `acc + (h·x)/2³²` rounded down: `smmla` on the player (one cycle, one
/// register, where the 64-bit sum of `smlal` takes two).
#[inline(always)]
fn mac(acc: i32, h: i32, x: i32) -> i32 {
    acc.wrapping_add(((i64::from(h) * i64::from(x)) >> 32) as i32)
}

/// Move `run[from..from + n]` to the front, in pieces that do not overlap
/// (`memcpy` moves four words where `memmove` moves one or two).
#[inline(always)]
fn keep(run: &mut [i32], from: usize, n: usize) {
    let mut at = 0;
    while from != 0 && at < n {
        let k = from.min(n - at);
        let (to, rest) = run.split_at_mut(at + from);
        to[at..][..k].copy_from_slice(&rest[..k]);
        at += k;
    }
}

/// Two outputs of [`HalfBand`] for one channel, from the samples the odd
/// taps touch, oldest first, and those of the centre tap.
///
/// Pair `k` is `w[P−1−k] + w[P+k]` for the first and `w[P−k] + w[P+1+k]`
/// for the second: the two share a tap and, with the pair before, two
/// samples, so three loads serve two products (one output at a time takes
/// six). Unrolled: constant offsets from one address for each run, so no
/// index is computed or checked.
///
/// `black_box` costs a store and a load of both sums every two pairs. Without
/// it LLVM computes the first output whole and then the second, with every
/// sample and tap kept on the stack in between, or not, as the code around it
/// happens to be (measured as compiled for the player, cycles per input
/// frame, stereo: 122 with it; 175 without, 161 one output at a time).
trait Fir {
    fn two(&self, w: &[i32], centre: [i32; 2]) -> [i32; 2];
}

macro_rules! unrolled {
    ($p:literal: $([$($k:literal)*])*) => {
        impl Fir for [i32; $p] {
            #[inline(always)]
            fn two(&self, w: &[i32], centre: [i32; 2]) -> [i32; 2] {
                // Once for all the constant places below.
                let Some(w) = w.first_chunk::<{ 2 * $p + 1 }>() else { return [0; 2] };
                // Rounded: each product is cut off (−½ on average), so is
                // the half of the centre (−¼).
                let mut a = (centre[0] >> 1) + $p / 2;
                let mut b = (centre[1] >> 1) + $p / 2;
                let (mut l1, mut r0) = (w[$p], w[$p]);
                $(
                    $(let (h, l0, r1) = (self[$k], w[$p - 1 - $k], w[$p + 1 + $k]);
                    a = mac(a, h, l0.wrapping_add(r0));
                    b = mac(b, h, l1.wrapping_add(r1));
                    (l1, r0) = (l0, r1);)*
                    [a, b] = core::hint::black_box([a, b]);
                )*
                let _ = (l1, r0);
                [a, b]
            }
        }
    };
}
unrolled!(20: [0 1] [2 3] [4 5] [6 7] [8 9] [10 11] [12 13] [14 15] [16 17] [18 19]);
unrolled!(7: [0 1] [2 3] [4 5] [6]);

/// One half-band decimating stage with `P` pairs of odd taps (an
/// `N = 4P + 1`-tap design whose outermost taps are even and therefore
/// zero, or an `N = 4P − 1`-tap one).
///
/// An output frame is formed after every second input frame. The odd taps
/// touch only samples of that one's parity, the last `2P`; the centre tap
/// one sample of the other, the one `P − 1` pairs back. So each channel has
/// a run of either parity, in which pair `k` is `w[P−1−k] + w[P+k]`.
///
/// Block-wise: new samples go behind those the next outputs need, and these
/// move to the front once a block, not once a sample. A block is `B` pairs:
/// `E = 2P − 1 + B`, `O = P − 1 + B`.
#[derive(Debug, Clone)]
struct HalfBand<const P: usize, const E: usize, const O: usize> {
    taps: &'static [i32; P],
    even: [[i32; E]; 2],
    odd: [[i32; O]; 2],
    /// Frames of the block taken in.
    new: usize,
}

impl<const P: usize, const E: usize, const O: usize> HalfBand<P, E, O>
where
    [i32; P]: Fir,
{
    /// Pairs a block.
    const B: usize = O + 1 - P;
    const CHECK: () = assert!(P > 0 && O >= P && E == O + P);

    const fn new(taps: &'static [i32; P]) -> Self {
        let () = Self::CHECK;
        Self { taps, even: [[0; E]; 2], odd: [[0; O]; 2], new: 0 }
    }

    fn reset(&mut self) {
        self.even = [[0; E]; 2];
        self.odd = [[0; O]; 2];
        self.new = 0;
    }

    /// Take in frames of `src` (`CH` channels) until the block is full;
    /// returns how many.
    #[inline(never)]
    fn take<const CH: usize, S: Sample>(&mut self, src: &[S]) -> usize {
        let n = (src.len() / CH).min(2 * Self::B - self.new);
        let (at, begun) = (self.new / 2, self.new % 2);
        let (first, src) = src[..n * CH].split_at(begun.min(n) * CH);
        let pairs = src.chunks_exact(2 * CH);
        for c in 0..CH {
            let (odd, even) = (&mut self.odd[c][P - 1 + at..], &mut self.even[c][2 * P - 1 + at..]);
            // The second sample of a pair begun by the block before.
            if let Some(x) = first.get(c) {
                even[0] = x.load();
            }
            for ((o, e), x) in odd[begun..].iter_mut().zip(&mut even[begun..]).zip(pairs.clone()) {
                (*o, *e) = (x[c].load(), x[CH + c].load());
            }
            // The first one of a pair the next block completes.
            if let Some(x) = pairs.remainder().get(c) {
                odd[begun + pairs.len()] = x.load();
            }
        }
        self.new += n;
        n
    }

    /// One channel's outputs, to every `ch`-th place of `dst`. A function of
    /// its own: the runs' places are then small offsets from their own
    /// addresses (short instructions, loads in twos), not large ones from
    /// the chain's.
    #[inline(never)]
    fn filter(taps: &[i32; P], even: &[i32], odd: &[i32], dst: &mut [i32], ch: usize) {
        let windows = even.windows(2 * P + 1).step_by(2).zip(odd.as_chunks::<2>().0);
        for (d, (w, &centre)) in dst.chunks_mut(2 * ch).zip(windows) {
            let [a, b] = taps.two(w, centre);
            if let Some(d) = d.first_mut() {
                *d = a;
            }
            if let Some(d) = d.get_mut(ch) {
                *d = b;
            }
        }
    }

    /// The outputs of the pairs taken in, to `dst`; returns their number.
    #[inline(never)]
    fn make(&mut self, dst: &mut [i32], ch: usize) -> usize {
        let made = (self.new / 2).min(dst.len() / ch);
        self.new -= 2 * made;
        for (c, (odd, even)) in self.odd.iter_mut().zip(&mut self.even).enumerate().take(ch) {
            Self::filter(self.taps, even, odd, dst.get_mut(c..made * ch).unwrap_or_default(), ch);
            keep(even, made, 2 * P - 1);
            // With the first sample of a pair begun.
            keep(odd, made, P - 1 + self.new);
        }
        made
    }
}

/// HB81 as a stage, 32 pairs a block.
type Hb81 = HalfBand<20, 71, 51>;
/// HB27 as a stage, 16 pairs a block.
type Hb27 = HalfBand<7, 29, 22>;

/// The decimator: factor 1 (off), 2 or 4.
///
/// RAM: 976 bytes of HB81 runs + 408 bytes of HB27 runs (two channels of
/// `i32`, the past and a block).
#[derive(Debug, Clone)]
pub struct Decimator {
    factor: u8,
    a: Hb27,
    b: Hb81,
}

impl Default for Decimator {
    fn default() -> Self {
        Self::new()
    }
}

impl Decimator {
    #[must_use]
    pub const fn new() -> Self {
        Self { factor: 1, a: Hb27::new(&HB27_Q32), b: Hb81::new(&HB81_Q32) }
    }

    /// 1, 2 or 4 (anything else is treated as 1). Clears the history.
    pub fn set_factor(&mut self, factor: u8) {
        self.factor = if matches!(factor, 2 | 4) { factor } else { 1 };
        self.reset();
    }

    #[must_use]
    pub fn factor(&self) -> u8 {
        self.factor
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.factor > 1
    }

    pub fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
    }

    /// Decimate `src` (interleaved) into `dst`, Q4.27; returns the output
    /// frame count. `dst` has room for a frame for every `factor` in `src`
    /// and one more. Not inlined: the chain that calls it is resident on the
    /// player, this is paged.
    #[inline(never)]
    pub fn process<S: Sample>(&mut self, src: &[S], dst: &mut [i32], channels: usize) -> usize {
        match channels {
            1 => self.run::<1, S>(src, dst),
            _ => self.run::<2, S>(src, dst),
        }
    }

    #[inline(always)]
    fn run<const CH: usize, S: Sample>(&mut self, mut src: &[S], dst: &mut [i32]) -> usize {
        let mut out = 0;
        while src.len() >= CH {
            let n = if self.factor == 4 {
                let n = self.a.take::<CH, S>(src);
                // One of its blocks (16 frames) is half of one of `b`'s.
                let mut half = [0; 32];
                let k = self.a.make(&mut half, CH);
                self.b.take::<CH, Mid>(bytemuck::cast_slice(&half[..k * CH]));
                n
            } else {
                self.b.take::<CH, S>(src)
            };
            if n == 0 {
                break; // `dst` was too short: the blocks are full.
            }
            src = &src[n * CH..];
            out += self.b.make(dst.get_mut(out * CH..).unwrap_or_default(), CH);
        }
        out
    }
}

/// A source sample of the chain.
pub trait Sample: Copy {
    /// To Q4.27.
    fn load(self) -> i32;
}

impl Sample for i16 {
    #[inline(always)]
    fn load(self) -> i32 {
        i32::from(self) << 12
    }
}

/// Left-justified.
impl Sample for i32 {
    #[inline(always)]
    fn load(self) -> i32 {
        self >> 4
    }
}

/// Between the two stages: Q4.27 already.
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(transparent)]
struct Mid(i32);

impl Sample for Mid {
    #[inline(always)]
    fn load(self) -> i32 {
        self.0
    }
}
