//! Speex wideband encoder for voice recordings (WP AU-13c): 16 kHz mono in
//! frames of 320 samples (20 ms), three constant bit rates.
//!
//! The method is the one the format is made for (code-excited linear
//! prediction, analysis by synthesis), written for this project from the
//! bit stream the decoder in this crate reads; the codebooks, the gain
//! tables, the interpolation of the line spectral frequencies and the
//! construction of the excitation *are* the decoder's own functions, so
//! that both ends compute the same numbers. No code of libspeex's encoder
//! was used. Per frame:
//!
//! 1. The quadrature mirror filter splits the input into two bands of
//!    160 samples (the high one with its spectrum reversed, as the
//!    decoder's synthesis expects).
//! 2. Each band: linear prediction over a 25 ms window (5 ms ahead of the
//!    frame), line spectral frequencies, multi-stage codebook search.
//! 3. The low band's four 5 ms sub-frames: the target is the weighted
//!    input less what the filters still ring; the best of
//!    [`CANDIDATES`] pitch lags with their three-tap gains; the gain of
//!    what is left; the shape codebook, one sub-vector after the other.
//! 4. The high band's sub-frames: at the lowest rate only the gain with
//!    which the decoder folds the low band's innovation up, else a gain and
//!    the shape codebook.
//!
//! What it leaves out of a full encoder: variable rate, silence frames,
//! several survivors in the codebook search, the vocoder modes. The work
//! per frame is the same for any input, but for the search of the line
//! spectral frequencies (bounded, see [`lpc_to_lsp`]).
//!
//! Memory: [`State`] (the caller's; no large locals).

use bytemuck::{Pod, Zeroable};

use crate::dsp;
use crate::math;
use crate::modes::{LspKind, NB_SUBMODES, SplitCb, ThreeTap, WB_SUBMODES};
use crate::nb;
use crate::sb;
use crate::tables;

/// Samples per frame (20 ms at 16 kHz).
pub const FRAME: usize = 320;
/// Largest packet (one frame at [`Rate::High`]).
pub const MAX_PACKET: usize = 70;
/// Delay of encoder and decoder together, in samples: what a granule
/// position leaves out at the start.
pub const LOOKAHEAD: u32 = 143;

/// Samples of a band per frame and per sub-frame.
const N: usize = 160;
const SUB: usize = 40;
const SUBS: usize = 4;
/// The analysis window: a frame and the sub-frame after it.
const WIN: usize = N + SUB;
/// Excitation history: the longest lag and its outer taps.
const HIST: usize = nb::PITCH_END as usize + 2;
/// Pitch lags looked at closely.
const CANDIDATES: usize = 2;
/// History of the 64-tap mirror filter.
const QMF_HIST: usize = 62;

/// Bit rates.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Rate {
    /// 12.8 kbit/s.
    Low,
    /// 20.6 kbit/s.
    #[default]
    Mid,
    /// 27.8 kbit/s.
    High,
}

impl Rate {
    /// The sub-modes of the low and the high band.
    const fn modes(self) -> (u8, u8) {
        match self {
            Rate::Low => (4, 1),
            Rate::Mid => (5, 2),
            Rate::High => (6, 3),
        }
    }

    /// Bytes per packet (one frame).
    #[must_use]
    pub const fn packet(self) -> usize {
        match self {
            Rate::Low => 32,
            Rate::Mid => 52,
            Rate::High => 70,
        }
    }

    /// Bits per second (the header's field).
    #[must_use]
    pub const fn bits_per_second(self) -> u32 {
        match self {
            Rate::Low => 12_800,
            Rate::Mid => 20_600,
            Rate::High => 27_800,
        }
    }
}

/// Multiply-accumulates, counted in tests only.
#[cfg(test)]
pub(crate) mod ops {
    std::thread_local!(pub static MACS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) });
    pub fn add(n: usize) {
        MACS.with(|m| m.set(m.get() + n as u64));
    }
}
#[cfg(not(test))]
mod ops {
    #[inline(always)]
    pub fn add(_: usize) {}
}

/// What a band keeps between frames; `O` is its prediction order.
#[derive(Clone, Copy, Zeroable, Pod)]
#[repr(C)]
struct Band {
    /// The window: a sub-frame of the last frame, then this frame's input.
    s: [f32; WIN],
    old_qlsp: [f32; 10],
    /// The last line spectral frequencies found (kept when none are).
    lsp: [f32; 10],
    /// Memory of the decoder's synthesis filter, and of the weighting
    /// filter run over the coding error.
    syn: [f32; 10],
    err: [f32; 10],
    /// Memory of the prediction error filter.
    res: [f32; 10],
}

/// The encoder's memory: state and work space (about 6 KB).
#[derive(Clone, Copy, Zeroable, Pod)]
#[repr(C)]
pub struct State {
    input: [i16; QMF_HIST + FRAME],
    low: Band,
    high: Band,
    hp: [f32; 2],
    /// Excitation: history, then the frame.
    exc: [f32; HIST + N],
    first: u32,
    // Work space from here.
    /// Energy of each filtered codebook vector; also the windowed input.
    energy: [f32; 256],
    h: [f32; SUB],
    target: [f32; SUB],
    back: [f32; SUB],
    taps: [[f32; SUB]; 3],
    ltp: [f32; SUB],
    innov: [f32; SUB],
    tmp: [f32; SUB],
}

/// MSB-first bit writer.
struct Writer<'a> {
    out: &'a mut [u8],
    pos: usize,
}

impl Writer<'_> {
    fn put(&mut self, v: usize, n: u32) {
        for k in (0..n).rev() {
            if let Some(b) = self.out.get_mut(self.pos >> 3)
                && v >> k & 1 != 0
            {
                *b |= 0x80 >> (self.pos & 7);
            }
            self.pos += 1;
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    ops::add(a.len().min(b.len()));
    let mut s = 0.0;
    for (x, y) in a.iter().zip(b) {
        s += x * y;
    }
    s
}

/// The all-pole filter `1/A(z)`.
fn all_pole(y: &mut [f32], a: &[f32], mem: &mut [f32]) {
    ops::add(y.len() * a.len());
    dsp::iir_mem16(y, a, mem);
}

/// The all-zero filter `A(z)`, in place.
fn all_zero(y: &mut [f32], a: &[f32], mem: &mut [f32]) {
    ops::add(y.len() * a.len());
    let ord = a.len().min(mem.len());
    for v in y {
        let x = *v;
        *v = x + mem[0];
        for j in 0..ord - 1 {
            mem[j] = mem[j + 1] + a[j] * x;
        }
        mem[ord - 1] = a[ord - 1] * x;
    }
}

/// `Num(z)/Den(z)`, in place.
fn pole_zero(y: &mut [f32], num: &[f32], den: &[f32], mem: &mut [f32]) {
    ops::add(2 * y.len() * num.len());
    let ord = num.len().min(den.len()).min(mem.len());
    for v in y {
        let x = *v;
        let o = x + mem[0];
        for j in 0..ord - 1 {
            mem[j] = mem[j + 1] + num[j] * x - den[j] * o;
        }
        mem[ord - 1] = num[ord - 1] * x - den[ord - 1] * o;
        *v = o;
    }
}

/// `y = x * h` (the first samples of the convolution).
fn convolve(x: &[f32], h: &[f32], y: &mut [f32]) {
    let n = y.len();
    ops::add(n * (n + 1) / 2);
    y.fill(0.0);
    for (i, &v) in x.iter().enumerate().take(n) {
        for (o, &c) in y[i..].iter_mut().zip(h) {
            *o += v * c;
        }
    }
}

/// The transpose of [`convolve`]: `b[i] = Σ t[k]·h[k−i]`.
fn correlate(t: &[f32], h: &[f32], b: &mut [f32]) {
    for (i, o) in b.iter_mut().enumerate() {
        *o = t.get(i..).map_or(0.0, |t| dot(t, h));
    }
}

/// Both bands of a frame: `low[..160]`, `high[..160]` from 62 samples of
/// history and the frame.
fn split_bands(x: &[i16; QMF_HIST + FRAME], low: &mut [f32], high: &mut [f32]) {
    ops::add(64 * N);
    for ((w, l), h) in x.windows(64).step_by(2).zip(low).zip(high) {
        let (mut even, mut odd) = (0.0f32, 0.0f32);
        for (c, v) in dsp::H0.chunks_exact(2).zip(w.chunks_exact(2)) {
            even += c[0] * f32::from(v[0]);
            odd += c[1] * f32::from(v[1]);
        }
        *l = even + odd;
        *h = odd - even;
    }
}

/// Linear prediction of the windowed band: `a[k]` of `A(z) = 1 + Σ
/// a[k]·z^−(k+1)`. `w` is work space of [`WIN`] values.
fn predict(s: &[f32; WIN], w: &mut [f32], a: &mut [f32]) {
    // The window rises over the frame (half a Hamming window) and falls
    // over the 5 ms after it; the cosines by recurrence.
    const COS_RISE: f32 = 0.999_807_2; // cos(π/160)
    const COS_FALL: f32 = 0.996_917_3; // cos(π/40)
    // Gaussian lag window (40 Hz at 8 kHz) and −40 dB of white noise.
    const LAG: [f32; 11] = [
        1.000_1,
        0.999_506_6,
        0.998_028,
        0.995_568_5,
        0.992_135_4,
        0.987_738_8,
        0.982_391_6,
        0.976_109_5,
        0.968_910_8,
        0.960_816_4,
        0.951_849_8,
    ];
    let order = a.len();
    ops::add(3 * WIN);
    let (mut c0, mut c1, mut k2) = (1.0f32, COS_RISE, 2.0 * COS_RISE);
    let mut half = 0.46f32;
    for (i, (o, &v)) in w.iter_mut().zip(s).enumerate() {
        if i == N {
            (c0, c1, k2, half) = (1.0, COS_FALL, 2.0 * COS_FALL, -0.46);
        }
        *o = v * (0.54 - half * c0);
        let c2 = k2 * c1 - c0;
        c0 = c1;
        c1 = c2;
    }
    let w = &w[..WIN];
    let mut r = [0.0f32; 11];
    for (k, (r, l)) in r.iter_mut().zip(LAG).enumerate().take(order + 1) {
        *r = l * dot(&w[k..], w);
    }
    // Levinson and Durbin's recursion.
    a.fill(0.0);
    let mut e = r[0] + 1.0;
    for i in 0..order {
        let mut acc = r[i + 1];
        for j in 0..i {
            acc += a[j] * r[i - j];
        }
        let k = -acc / e;
        for j in 0..i.div_ceil(2) {
            let (x, y) = (a[j], a[i - 1 - j]);
            a[j] = x + k * y;
            a[i - 1 - j] = y + k * x;
        }
        a[i] = k;
        e *= 1.0 - k * k;
        if e <= 0.0 {
            break;
        }
    }
}

/// `c[0]·cos(mω) + … + c[m−1]·cos(ω) + c[m]/2` at `x = cos ω`.
fn chebyshev(c: &[f32], x: f32) -> f32 {
    ops::add(c.len());
    let (mut b1, mut b2) = (0.0f32, 0.0f32);
    let m = c.len() - 1;
    for &v in &c[..m] {
        let b0 = v + 2.0 * x * b1 - b2;
        b2 = b1;
        b1 = b0;
    }
    0.5 * c[m] + x * b1 - b2
}

/// Steps over `[0, π]` when looking for line spectral frequencies.
const GRID: u32 = 160;

/// The line spectral frequencies (radians, rising) of `a`; false if not
/// all were found (two within one step). At most [`GRID`] evaluations and
/// six more per frequency.
fn lpc_to_lsp(a: &[f32], lsp: &mut [f32]) -> bool {
    let order = a.len();
    let m = order / 2;
    // The sum and difference polynomials without their roots at z = ∓1.
    let (mut p, mut q) = ([0.0f32; 6], [0.0f32; 6]);
    p[0] = 1.0;
    q[0] = 1.0;
    for i in 0..m {
        p[i + 1] = a[i] + a[order - 1 - i] - p[i];
        q[i + 1] = a[i] - a[order - 1 - i] + q[i];
    }
    const STEP: f32 = core::f32::consts::PI / GRID as f32;
    let mut found = 0;
    let poly = |i: usize| if i.is_multiple_of(2) { &p[..=m] } else { &q[..=m] };
    let (mut w0, mut f0) = (0.0f32, chebyshev(poly(0), 1.0));
    let mut k = 1;
    while k <= GRID && found < order {
        let w1 = k as f32 * STEP;
        let f1 = chebyshev(poly(found), math::spx_cos(w1.min(core::f32::consts::PI)));
        if (f0 <= 0.0) == (f1 <= 0.0) {
            (w0, f0) = (w1, f1);
            k += 1;
            continue;
        }
        let (mut lo, mut hi, mut flo, mut fhi) = (w0, w1, f0, f1);
        for _ in 0..5 {
            let mid = 0.5 * (lo + hi);
            let f = chebyshev(poly(found), math::spx_cos(mid));
            if (f <= 0.0) == (flo <= 0.0) {
                (lo, flo) = (mid, f);
            } else {
                (hi, fhi) = (mid, f);
            }
        }
        let d = flo - fhi;
        let root = if d.abs() > 0.0 { lo + (hi - lo) * (flo / d).clamp(0.0, 1.0) } else { lo };
        lsp[found] = root;
        found += 1;
        // The next frequency is the other polynomial's, from here on.
        w0 = root;
        f0 = if found < order { chebyshev(poly(found), math::spx_cos(root)) } else { 0.0 };
    }
    found == order
}

/// One stage of the frequencies' codebook: the entry closest to `x`
/// (weighted), subtracted from it.
fn stage(x: &mut [f32], w: &[f32], cb: &[i8], scale: f32) -> usize {
    ops::add(2 * cb.len());
    let n = x.len();
    let (mut best, mut at) = (f32::MAX, 0);
    for (i, c) in cb.chunks_exact(n).enumerate() {
        let mut d = 0.0;
        for ((x, w), &c) in x.iter().zip(w).zip(c) {
            let e = x - scale * f32::from(c);
            d += w * e * e;
        }
        if d < best {
            (best, at) = (d, i);
        }
    }
    for (x, &c) in x.iter_mut().zip(&cb[at * n..]) {
        *x -= scale * f32::from(c);
    }
    at
}

/// Quantise the frequencies: the indices go to `out`, the values the
/// decoder will have to `q` (read back with its own function).
fn quantise_lsp(kind: LspKind, lsp: &[f32], q: &mut [f32], out: &mut Writer<'_>) {
    const DIV_256: f32 = 0.003_906_2;
    const DIV_512: f32 = 0.001_953_1;
    const DIV_1024: f32 = 0.000_976_56;
    let n = lsp.len();
    // Frequencies close to a neighbour shape a formant: they weigh more.
    let mut w = [0.0f32; 10];
    let mut x = [0.0f32; 10];
    for i in 0..n {
        let below = if i == 0 { lsp[0] } else { lsp[i] - lsp[i - 1] };
        let above = if i + 1 == n { core::f32::consts::PI - lsp[i] } else { lsp[i + 1] - lsp[i] };
        w[i] = 1.0 / (0.04 + below.min(above).max(0.0));
        x[i] = lsp[i]
            - match kind {
                LspKind::High => 0.3125 * i as f32 + 0.75,
                _ => 0.25 * i as f32 + 0.25,
            };
    }
    let (x, w) = (&mut x[..n], &w[..n]);
    let mut idx = [0usize; 5];
    let stages = match kind {
        LspKind::Nb => {
            idx[0] = stage(x, w, &tables::CDBK_NB, DIV_256);
            idx[1] = stage(&mut x[..5], &w[..5], &tables::CDBK_NB_LOW1, DIV_512);
            idx[2] = stage(&mut x[..5], &w[..5], &tables::CDBK_NB_LOW2, DIV_1024);
            idx[3] = stage(&mut x[5..], &w[5..], &tables::CDBK_NB_HIGH1, DIV_512);
            idx[4] = stage(&mut x[5..], &w[5..], &tables::CDBK_NB_HIGH2, DIV_1024);
            5
        }
        LspKind::Lbr => {
            idx[0] = stage(x, w, &tables::CDBK_NB, DIV_256);
            idx[1] = stage(&mut x[..5], &w[..5], &tables::CDBK_NB_LOW1, DIV_512);
            idx[2] = stage(&mut x[5..], &w[5..], &tables::CDBK_NB_HIGH1, DIV_512);
            3
        }
        LspKind::High => {
            idx[0] = stage(x, w, &tables::HIGH_LSP_CDBK, DIV_256);
            idx[1] = stage(x, w, &tables::HIGH_LSP_CDBK2, DIV_512);
            2
        }
    };
    let mut b = [0u8; 4];
    let mut pack = Writer { out: &mut b, pos: 0 };
    for &i in &idx[..stages] {
        pack.put(i, 6);
        out.put(i, 6);
    }
    dsp::lsp_unquant(kind, q, &b, &mut crate::bits::Bits::new(4));
}

/// The entry of `table` whose ratio to `v` is nearest to one.
fn nearest(table: &[f32], v: f32) -> usize {
    let (mut best, mut at) = (f32::MAX, 0);
    for (i, &t) in table.iter().enumerate() {
        let d = (t - v) * (t - v) / (t * v.max(1e-9));
        if d < best {
            (best, at) = (d, i);
        }
    }
    at
}

/// A sub-frame's quantised filter and its weighting filter `A(z/γ₁) /
/// A(z/γ₂)`.
#[derive(Clone, Copy, Default)]
struct Filters {
    a: [f32; 10],
    num: [f32; 10],
    den: [f32; 10],
}

impl Filters {
    fn new(q: &[f32]) -> Filters {
        let mut f = Filters::default();
        let n = q.len();
        dsp::lsp_to_lpc(q, &mut f.a[..n]);
        dsp::bw_lpc(0.9, &f.a[..n], &mut f.num[..n]);
        dsp::bw_lpc(0.6, &f.a[..n], &mut f.den[..n]);
        f
    }
}

/// The response of synthesis and weighting to a pulse.
fn impulse(f: &Filters, n: usize, h: &mut [f32]) {
    h.fill(0.0);
    h[0] = 1.0;
    all_pole(h, &f.a[..n], &mut [0.0; 10][..n]);
    pole_zero(h, &f.num[..n], &f.den[..n], &mut [0.0; 10][..n]);
}

/// The weighted input less what the filters ring with no excitation.
fn target(b: &Band, s: usize, f: &Filters, n: usize, t: &mut [f32]) {
    let (mut syn, mut err) = (b.syn, b.err);
    t.fill(0.0);
    all_pole(t, &f.a[..n], &mut syn[..n]);
    for (t, s) in t.iter_mut().zip(&b.s[s..]) {
        *t = s - *t;
    }
    pole_zero(t, &f.num[..n], &f.den[..n], &mut err[..n]);
}

/// The decoder's synthesis of `exc` (overwritten), and the error's way
/// through the weighting filter.
fn synthesise(b: &mut Band, s: usize, f: &Filters, n: usize, exc: &mut [f32]) {
    all_pole(exc, &f.a[..n], &mut b.syn[..n]);
    for (e, s) in exc.iter_mut().zip(&b.s[s..]) {
        *e = s - *e;
    }
    pole_zero(exc, &f.num[..n], &f.den[..n], &mut b.err[..n]);
    // The input is finite and the filters are stable; a filter that rings
    // near its limit must not leave the memory with an infinity.
    dsp::sanitize(&mut b.syn, -1e6, 1e6);
    dsp::sanitize(&mut b.err, -1e6, 1e6);
}

/// The excitation whose weighted synthesis is `t` (in place), and its RMS.
fn excitation_rms(t: &mut [f32], f: &Filters, n: usize) -> f32 {
    pole_zero(t, &f.den[..n], &f.num[..n], &mut [0.0; 10][..n]);
    all_zero(t, &f.a[..n], &mut [0.0; 10][..n]);
    rms(t)
}

fn rms(x: &[f32]) -> f32 {
    ops::add(x.len());
    dsp::compute_rms(x)
}

/// The shape codebook: for each sub-vector the vector (and sign) whose
/// response is closest to the target, whose rest the next ones then see.
/// `target` is normalised to the gain.
fn search_shapes(
    p: &SplitCb,
    h: &[f32; SUB],
    target: &mut [f32; SUB],
    energy: &mut [f32; 256],
    ind: &mut [usize; 10],
    signs: &mut [bool; 10],
) {
    const Q5: f32 = 0.03125;
    let n = p.subvect_size;
    for (c, e) in p.shape_cb.chunks_exact(n).zip(energy.iter_mut()) {
        ops::add(n * (n + 1) / 2 + n);
        *e = 0.0;
        for i in 0..n {
            let mut y = 0.0f32;
            for (&c, h) in c[..=i].iter().zip(h[..=i].iter().rev()) {
                y += f32::from(c) * h;
            }
            *e += y * y;
        }
        *e *= Q5 * Q5;
    }
    for v in 0..p.nb_subvect {
        let at = v * n;
        let mut b = [0.0f32; 20];
        correlate(&target[at..at + n], h, &mut b[..n]);
        ops::add(p.shape_cb.len());
        let (mut best, mut k, mut neg) = (f32::MIN, 0, false);
        for (i, (c, e)) in p.shape_cb.chunks_exact(n).zip(energy.iter()).enumerate() {
            let mut y = 0.0f32;
            for (&c, b) in c.iter().zip(&b) {
                y += f32::from(c) * b;
            }
            y *= Q5;
            let s = p.have_sign && y < 0.0;
            let score = if s { -2.0 * y } else { 2.0 * y } - e;
            if score > best {
                (best, k, neg) = (score, i, s);
            }
        }
        ind[v] = k;
        signs[v] = neg;
        let g = if neg { Q5 } else { -Q5 };
        for (j, &c) in p.shape_cb[k * n..(k + 1) * n].iter().enumerate() {
            let c = g * f32::from(c);
            ops::add(SUB - at - j);
            for (t, h) in target[at + j..].iter_mut().zip(h) {
                *t += c * h;
            }
        }
    }
}

fn put_shapes(p: &SplitCb, ind: &[usize; 10], signs: &[bool; 10], out: &mut Writer<'_>) {
    for (i, s) in ind.iter().zip(signs).take(p.nb_subvect) {
        if p.have_sign {
            out.put(usize::from(*s), 1);
        }
        out.put(*i, p.shape_bits);
    }
}

/// The excitation `lag` samples back, for lags shorter than a sub-frame
/// repeated as the decoder repeats it.
fn lagged(exc: &[f32], at: usize, lag: usize, pitch: usize, out: &mut [f32]) {
    for (j, o) in out.iter_mut().enumerate() {
        *o = if j < lag {
            exc[at + j - lag]
        } else if j < lag + pitch {
            exc[at + j - lag - pitch]
        } else {
            0.0
        };
    }
}

/// The [`CANDIDATES`] lags whose past excitation is most like `d`:
/// `(lag, squared normalised correlation)`, the best first.
fn pitch_candidates(exc: &[f32], at: usize, d: &[f32], tmp: &mut [f32]) -> [(usize, f32); CANDIDATES] {
    let mut best = [(nb::PITCH_START as usize, 0.0f32); CANDIDATES];
    for lag in nb::PITCH_START as usize..=nb::PITCH_END as usize {
        let x: &[f32] = if lag >= SUB {
            &exc[at - lag..at - lag + SUB]
        } else {
            lagged(exc, at, lag, lag, tmp);
            tmp
        };
        let c = dot(d, x);
        if c <= 0.0 {
            continue;
        }
        let score = c * c / (dot(x, x) + 1.0);
        // Neighbours share the outer taps: one of them is enough.
        if let Some(near) = best.iter_mut().find(|b| b.0 + 1 == lag && b.1 > 0.0) {
            if score > near.1 {
                *near = (lag, score);
            }
        } else if score > best[CANDIDATES - 1].1 {
            best[CANDIDATES - 1] = (lag, score);
        }
        if best[1].1 > best[0].1 {
            best.swap(0, 1);
        }
    }
    best
}

/// The low band's sub-frame gain table, by the sub-mode.
fn gain_table(kind: u8) -> &'static [f32] {
    if kind == 3 { &nb::EXC_GAIN_SCAL3 } else { &nb::EXC_GAIN_SCAL1 }
}

impl State {
    /// A fresh encoder.
    pub fn init(&mut self) {
        *self = Self::zeroed();
        self.first = 1;
        for (i, l) in self.low.lsp.iter_mut().enumerate() {
            *l = 0.25 * i as f32 + 0.25;
        }
        for (i, l) in self.high.lsp.iter_mut().enumerate() {
            *l = 0.3125 * i as f32 + 0.75;
        }
    }

    /// Encode one frame ([`FRAME`] samples; fewer are filled up with
    /// silence) into `out`; returns [`Rate::packet`], or 0 if `out` is
    /// shorter.
    pub fn encode(&mut self, rate: Rate, pcm: &[i16], out: &mut [u8]) -> usize {
        let Some(out) = out.get_mut(..rate.packet()) else { return 0 };
        out.fill(0);
        let mut wide = [0u8; 24];
        let (lm, hm) = rate.modes();
        let mut lo = Writer { out, pos: 0 };
        let mut hi = Writer { out: &mut wide, pos: 0 };

        // The bands.
        self.input.copy_within(FRAME.., 0);
        let new = &mut self.input[QMF_HIST..];
        let n = pcm.len().min(FRAME);
        new[..n].copy_from_slice(&pcm[..n]);
        new[n..].fill(0);
        self.low.s.copy_within(N.., 0);
        self.high.s.copy_within(N.., 0);
        split_bands(&self.input, &mut self.low.s[SUB..], &mut self.high.s[SUB..]);
        dsp::highpass(&mut self.low.s[SUB..], 2, &mut self.hp);
        self.exc.copy_within(N.., 0);

        // The filters.
        lo.put(usize::from(lm), 5);
        hi.put(8 | usize::from(hm), 4);
        let (Some(low), Some(high)) = (NB_SUBMODES[usize::from(lm)], WB_SUBMODES[usize::from(hm)]) else {
            return 0;
        };
        let (mut ql, mut qh) = ([0.0f32; 10], [0.0f32; 8]);
        self.spectrum(false, low.lsp, &mut ql, &mut lo);
        self.spectrum(true, high.lsp, &mut qh, &mut hi);
        if self.first != 0 {
            self.first = 0;
            self.low.old_qlsp = ql;
            self.high.old_qlsp[..8].copy_from_slice(&qh);
        }
        let gains = gain_table(low.have_subframe_gain);
        let ol = self.frame_gain(&ql, gains);
        lo.put(ol, 5);

        for sub in 0..SUBS {
            let mut q = [0.0f32; 10];
            dsp::lsp_interpolate(&self.low.old_qlsp, &ql, &mut q, sub, SUBS, nb::LSP_MARGIN, nb::LSP_TOP);
            let f = Filters::new(&q);
            self.low_band(sub, &f, low.ltp, low.innov, gains, tables::OL_GAIN[ol], &mut lo);
            // The filters' ratio where the bands meet (4 kHz).
            let mut rl = 1.0f32;
            for a in f.a.chunks_exact(2) {
                rl += a[1] - a[0];
            }
            let mut q = [0.0f32; 8];
            dsp::lsp_interpolate(
                &self.high.old_qlsp[..8],
                &qh,
                &mut q,
                sub,
                SUBS,
                sb::LSP_MARGIN,
                sb::LSP_TOP,
            );
            let f = Filters::new(&q);
            let mut rh = 1.0f32;
            for a in f.a[..8].chunks_exact(2) {
                rh += a[1] - a[0];
            }
            self.high_band(sub, &f, high.innov, (rl + 0.01) / (rh + 0.01), &mut hi);
        }
        self.low.old_qlsp = ql;
        self.high.old_qlsp[..8].copy_from_slice(&qh);

        // The high band's layer follows the low band's.
        let bits = hi.pos;
        for i in 0..bits {
            lo.put(usize::from(wide[i >> 3] >> (7 - (i & 7)) & 1), 1);
        }
        // What is left of the last byte: the terminator, then ones.
        if lo.pos % 8 != 0 {
            lo.put(0, 1);
            while lo.pos % 8 != 0 {
                lo.put(1, 1);
            }
        }
        rate.packet()
    }

    /// A band's filter: prediction, frequencies, their quantisation.
    fn spectrum(&mut self, high: bool, kind: LspKind, q: &mut [f32], out: &mut Writer<'_>) {
        let n = q.len();
        let b = if high { &mut self.high } else { &mut self.low };
        let mut a = [0.0f32; 10];
        predict(&b.s, &mut self.energy, &mut a[..n]);
        let mut lsp = [0.0f32; 10];
        for _ in 0..3 {
            if lpc_to_lsp(&a[..n], &mut lsp[..n]) {
                b.lsp = lsp;
                break;
            }
            // Two frequencies too close: a slightly wider formant.
            let sharp = a;
            dsp::bw_lpc(0.98, &sharp, &mut a);
        }
        let lsp = b.lsp;
        quantise_lsp(kind, &lsp[..n], q, out);
    }

    /// The frame's excitation gain (index): from the prediction error of
    /// each sub-frame less what the pitch predicts of it.
    fn frame_gain(&mut self, ql: &[f32; 10], gains: &[f32]) -> usize {
        let mut a = [0.0f32; 10];
        dsp::lsp_to_lpc(ql, &mut a);
        self.exc[HIST..].copy_from_slice(&self.low.s[..N]);
        all_zero(&mut self.exc[HIST..], &a, &mut self.low.res);
        let (mut top, mut product) = (0.0f32, 1.0f32);
        for sub in 0..SUBS {
            let at = HIST + sub * SUB;
            self.back.copy_from_slice(&self.exc[at..at + SUB]);
            let [(_, predicted), _] = pitch_candidates(&self.exc, at, &self.back, &mut self.tmp);
            let e = dot(&self.back, &self.back);
            // The codebooks predict less well than one tap at the best lag
            // of the clean signal: keep a tenth of it.
            let left = math::sqrt((e - 0.9 * predicted).max(0.0) / SUB as f32 + 0.1);
            top = top.max(left);
            product *= left;
        }
        let want = if gains.len() > 2 {
            // Eight steps below the frame's gain: the loudest sub-frame
            // takes the second highest.
            top / gains[6]
        } else {
            math::sqrt(math::sqrt(product)) / 0.86
        };
        nearest(&tables::OL_GAIN, want)
    }

    #[allow(clippy::too_many_arguments)]
    fn low_band(
        &mut self,
        sub: usize,
        f: &Filters,
        ltp: Option<ThreeTap>,
        innov: Option<SplitCb>,
        gains: &[f32],
        ol_gain: f32,
        out: &mut Writer<'_>,
    ) {
        const O: usize = 10;
        let s = sub * SUB;
        let at = HIST + s;
        impulse(f, O, &mut self.h);
        target(&self.low, s, f, O, &mut self.target);

        // The pitch: a few lags by correlation, then each with all gains.
        let Some((cdbk, gain_bits, pitch_bits)) = ltp else { return };
        correlate(&self.target, &self.h, &mut self.back);
        let near = pitch_candidates(&self.exc, at, &self.back, &mut self.tmp);
        let (mut best, mut lag, mut gi) = (f32::MIN, near[0].0, 0);
        for (cand, _) in near {
            for (k, y) in self.taps.iter_mut().enumerate() {
                lagged(&self.exc, at, cand + k - 1, cand, &mut self.tmp);
                convolve(&self.tmp, &self.h, y);
            }
            let [y0, y1, y2] = &self.taps;
            let c = [dot(&self.target, y0), dot(&self.target, y1), dot(&self.target, y2)];
            let e = [dot(y0, y0), dot(y1, y1), dot(y2, y2)];
            let x = [dot(y0, y1), dot(y1, y2), dot(y0, y2)];
            ops::add(cdbk.len() / 4 * 12);
            for (i, g) in cdbk.chunks_exact(4).enumerate() {
                let g = [tap(g[0]), tap(g[1]), tap(g[2])];
                let score = 2.0 * (g[0] * c[0] + g[1] * c[1] + g[2] * c[2])
                    - (g[0] * g[0] * e[0] + g[1] * g[1] * e[1] + g[2] * g[2] * e[2])
                    - 2.0 * (g[0] * g[1] * x[0] + g[1] * g[2] * x[1] + g[0] * g[2] * x[2]);
                if score > best {
                    (best, lag, gi) = (score, cand, i);
                }
            }
        }
        out.put(lag - nb::PITCH_START as usize, pitch_bits);
        out.put(gi, gain_bits);
        let g = [tap(cdbk[4 * gi]), tap(cdbk[4 * gi + 1]), tap(cdbk[4 * gi + 2])];
        self.exc[at..at + SUB].fill(0.0);
        dsp::pitch_3tap(&self.exc, at, &mut self.ltp, lag as i32, g);
        dsp::sanitize(&mut self.ltp, -32000.0, 32000.0);
        convolve(&self.ltp, &self.h, &mut self.tmp);
        for (t, y) in self.target.iter_mut().zip(&self.tmp) {
            *t -= y;
        }

        // The innovation: its gain, then its shape.
        self.tmp = self.target;
        let left = excitation_rms(&mut self.tmp, f, O);
        let k = nearest(gains, left / ol_gain);
        out.put(k, if gains.len() > 2 { 3 } else { 1 });
        let ener = gains[k] * ol_gain;
        self.innov.fill(0.0);
        if let Some(p) = innov {
            self.shapes(&p, ener, out);
        }
        for ((e, l), i) in self.exc[at..].iter_mut().zip(&self.ltp).zip(&self.innov) {
            *e = l + i;
        }
        self.tmp.copy_from_slice(&self.exc[at..at + SUB]);
        synthesise(&mut self.low, s, f, O, &mut self.tmp);
    }

    /// Search the shape codebook for `target` at gain `ener`; the scaled
    /// innovation goes to `innov`.
    fn shapes(&mut self, p: &SplitCb, ener: f32, out: &mut Writer<'_>) {
        let inv = 1.0 / ener;
        for t in &mut self.target {
            *t *= inv;
        }
        let (mut ind, mut signs) = ([0usize; 10], [false; 10]);
        search_shapes(p, &self.h, &mut self.target, &mut self.energy, &mut ind, &mut signs);
        put_shapes(p, &ind, &signs, out);
        dsp::split_cb_add(&mut self.innov, p, &ind, &signs);
        for v in &mut self.innov {
            *v *= ener;
        }
    }

    fn high_band(
        &mut self,
        sub: usize,
        f: &Filters,
        innov: Option<SplitCb>,
        ratio: f32,
        out: &mut Writer<'_>,
    ) {
        const O: usize = 8;
        let s = sub * SUB;
        target(&self.high, s, f, O, &mut self.target);
        self.tmp = self.target;
        let want = excitation_rms(&mut self.tmp, f, O) * ratio;
        if let Some(p) = innov {
            let at = HIST + s;
            let el = rms(&self.exc[at..at + SUB]);
            let k = nearest(&sb::GC_QUANT, want / el);
            out.put(k, 4);
            let ener = sb::GC_QUANT[k] * el / ratio;
            impulse(f, O, &mut self.h);
            self.innov.fill(0.0);
            self.shapes(&p, ener, out);
        } else {
            // Folding: the low band's innovation with every other sign.
            const FOLD: f32 = 0.9;
            let k = nearest(&tables::FOLD_GAIN, want / (FOLD * rms(&self.innov)));
            out.put(k, 5);
            let g = tables::FOLD_GAIN[k] / ratio;
            for v in self.innov.chunks_exact_mut(2) {
                v[0] = FOLD * v[0] * g;
                v[1] = -(FOLD * v[1] * g);
            }
        }
        self.tmp = self.innov;
        synthesise(&mut self.high, s, f, O, &mut self.tmp);
    }
}

/// A gain of the three-tap codebook.
fn tap(v: i8) -> f32 {
    0.015625 * f32::from(v) + 0.5
}

/// The 80-byte Speex header packet of such a stream.
#[must_use]
pub fn header(rate: Rate) -> [u8; 80] {
    let mut h = [0u8; 80];
    h[..8].copy_from_slice(b"Speex   ");
    h[8..15].copy_from_slice(b"orpheus");
    let fields: [u32; 13] = [
        1,      // version of the header
        80,     // its length
        16_000, // sampling rate
        1,      // wideband
        4,      // bit stream version
        1,      // channels
        rate.bits_per_second(),
        FRAME as u32,
        0, // constant rate
        1, // frames per packet
        0, // extra headers
        0,
        0,
    ];
    for (d, v) in h[28..].chunks_exact_mut(4).zip(fields) {
        d.copy_from_slice(&v.to_le_bytes());
    }
    h
}

#[cfg(test)]
#[path = "enc_tests.rs"]
mod tests;
