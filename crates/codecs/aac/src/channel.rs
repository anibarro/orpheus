//! One channel's part of a frame (ISO 14496-3 §4.4.2.7): window sequence,
//! sections, scale factors, pulses, noise shaping filters, spectrum.

use crate::math::{exp4, pow43, sqrt};
use crate::tables::{self, Book, MAX_CODE, PAIRS, POW43, QUADS};
use orpheus_audio::bits::BitReader;

/// Lines of a frame.
pub(crate) const LINES: usize = 1024;
/// Scale factor bands of all window groups: 8 × 15.
pub(crate) const MAX_BANDS: usize = 120;
/// Filters of all windows, [`FILTER`] bytes each.
pub(crate) const MAX_FILTERS: usize = 8;
/// First line/4, last line/4 (within the frame, both 0–255), order,
/// direction and resolution, coefficients.
pub(crate) const FILTER: usize = 16;

/// Code books above the spectral ones.
pub(crate) const NOISE: i16 = 13;
const OUT_OF_PHASE: i16 = 14;
const IN_PHASE: i16 = 15;

/// A scale factor band: code book, scale factor (or intensity position, or
/// noise energy).
pub(crate) type Band = [i16; 2];

/// Window sequences.
pub(crate) const START: u8 = 1;
pub(crate) const SHORT: u8 = 2;
pub(crate) const STOP: u8 = 3;

/// The window information both channels of a pair may share.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Windows {
    pub sequence: u8,
    /// Kaiser–Bessel-derived (else sine) falling half.
    pub kbd: bool,
    pub max_sfb: u8,
    pub groups: u8,
    /// Windows per group.
    pub group_len: [u8; 8],
    pub rate_index: u8,
}

impl Windows {
    pub(crate) fn parse(r: &mut BitReader<'_>, rate_index: u8) -> Option<Self> {
        if r.bit() {
            return None;
        }
        let mut w = Self { sequence: r.read(2) as u8, kbd: r.bit(), rate_index, ..Self::default() };
        if w.short() {
            w.max_sfb = r.read(4) as u8;
            w.groups = 1;
            w.group_len[0] = 1;
            for _ in 1..8 {
                if !r.bit() {
                    w.groups += 1;
                }
                *w.group_len.get_mut(usize::from(w.groups) - 1)? += 1;
            }
        } else {
            w.max_sfb = r.read(6) as u8;
            w.groups = 1;
            w.group_len[0] = 1;
            // Prediction is not in the low complexity profile.
            if r.bit() {
                return None;
            }
        }
        (usize::from(w.max_sfb) < w.bands().len()).then_some(w)
    }

    pub(crate) fn short(&self) -> bool {
        self.sequence == SHORT
    }

    /// Band offsets in units of four lines.
    pub(crate) fn bands(&self) -> &'static [u16] {
        tables::bands(self.short(), self.rate_index)
    }

    /// Every band of every window: `f(index of the band, its lines)`.
    pub(crate) fn each_band(&self, mut f: impl FnMut(usize, core::ops::Range<usize>)) {
        let bands = self.bands();
        let mut window = 0;
        let mut i = 0;
        for &n in self.group_len.iter().take(usize::from(self.groups)) {
            for e in bands.windows(2).take(usize::from(self.max_sfb)) {
                for w in window..window + usize::from(n) {
                    f(i, 128 * w + 4 * usize::from(e[0])..128 * w + 4 * usize::from(e[1]));
                }
                i += 1;
            }
            window += usize::from(n);
        }
    }

    fn count(&self) -> usize {
        usize::from(self.groups) * usize::from(self.max_sfb)
    }
}

/// The next symbol of `book`.
#[inline(always)]
fn symbol<S: Copy + Default>(r: &mut BitReader<'_>, book: &Book<S>) -> S {
    let code = r.peek(MAX_CODE);
    for (len, &e) in (book.min..).zip(book.lengths) {
        let limit = e >> 12;
        if code < limit {
            r.drop(len);
            let back = (limit - 1 - code) >> (MAX_CODE - len);
            let at = ((e & 0xFFF) - 1).wrapping_sub(back);
            return book.symbols.get(at as usize).copied().unwrap_or_default();
        }
    }
    S::default()
}

/// Pseudo-random numbers for noise bands.
fn random(state: &mut u32) -> f32 {
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *state as i32 as f32
}

/// Read a channel. Its spectrum goes, scaled, into `lines` (noise bands
/// filled, intensity bands empty). `common`: the pair's windows. `None`:
/// damaged, or not low complexity.
pub(crate) fn read(
    r: &mut BitReader<'_>,
    common: Option<Windows>,
    rate_index: u8,
    bands: &mut [Band],
    filters: &mut [[u8; FILTER]],
    lines: &mut [f32],
    seed: &mut u32,
) -> Option<Windows> {
    let gain = r.read(8) as i16;
    let w = match common {
        Some(w) => w,
        None => Windows::parse(r, rate_index)?,
    };
    let bands = bands.get_mut(..w.count())?;
    sections(r, &w, bands)?;
    factors(r, bands, gain)?;
    let pulses = if r.bit() { Some(Pulses::parse(r, &w)?) } else { None };
    for f in filters.iter_mut() {
        f[2] = 0;
    }
    if r.bit() {
        read_filters(r, &w, filters)?;
    }
    // Gain control is not in the low complexity profile.
    if r.bit() || r.overrun() {
        return None;
    }
    lines.fill(0.0);
    let mut good = true;
    w.each_band(|i, at| {
        let (Some(&[book, factor]), Some(out)) = (bands.get(i), lines.get_mut(at.clone())) else { return };
        match book {
            1..=11 => {
                let scale = exp4(i32::from(factor) - 100);
                match &pulses {
                    Some(p) if p.touches(&at) => {
                        good &= spectrum(r, book, 1.0, out);
                        p.apply(at.start, out);
                        for v in out {
                            *v *= scale;
                        }
                    }
                    _ => good &= spectrum(r, book, scale, out),
                }
            }
            NOISE => {
                let mut energy = 0.0;
                for v in &mut *out {
                    *v = random(seed);
                    energy += *v * *v;
                }
                let k = exp4(i32::from(factor)) / sqrt(energy);
                for v in out {
                    *v *= k;
                }
            }
            _ => {}
        }
    });
    good.then_some(w)
}

/// Which code book each band uses.
fn sections(r: &mut BitReader<'_>, w: &Windows, bands: &mut [Band]) -> Option<()> {
    let bits = if w.short() { 3 } else { 5 };
    let all = (1 << bits) - 1;
    if w.max_sfb == 0 {
        return Some(());
    }
    for group in bands.chunks_exact_mut(usize::from(w.max_sfb)) {
        let mut rest = group;
        while !rest.is_empty() {
            let book = r.read(4) as i16;
            let mut len = 0;
            loop {
                let n = r.read(bits);
                len += n as usize;
                if n != all {
                    break;
                }
                if len > rest.len() {
                    return None;
                }
            }
            // 12 is reserved; an empty section would never end.
            if book == 12 || len == 0 && r.exhausted() {
                return None;
            }
            let (now, later) = rest.split_at_mut_checked(len)?;
            now.fill([book, 0]);
            rest = later;
        }
    }
    Some(())
}

/// Scale factors, intensity positions and noise energies: each a running
/// sum of its own.
fn factors(r: &mut BitReader<'_>, bands: &mut [Band], gain: i16) -> Option<()> {
    let mut scale = gain;
    let mut position = 0i16;
    // The first noise energy is a plain number.
    let mut noise = gain - 90;
    let mut first_noise = true;
    for [book, value] in bands {
        if *book == 0 {
            continue;
        }
        if *book == NOISE && first_noise {
            first_noise = false;
            noise += r.read(9) as i16 - 256;
            *value = noise;
            continue;
        }
        let d = i16::from(symbol(r, &tables::SF)) - 60;
        let sum = match *book {
            NOISE => &mut noise,
            OUT_OF_PHASE | IN_PHASE => &mut position,
            _ => &mut scale,
        };
        *sum += d;
        if !(-400..=400).contains(sum) {
            return None;
        }
        *value = *sum;
    }
    (0..=255).contains(&scale).then_some(())
}

/// Up to four lines raised after coding.
struct Pulses {
    n: usize,
    at: [(u16, u8); 4],
}

impl Pulses {
    fn parse(r: &mut BitReader<'_>, w: &Windows) -> Option<Self> {
        if w.short() {
            return None;
        }
        let n = r.read(2) as usize + 1;
        let mut line = 4 * *w.bands().get(r.read(6) as usize)?;
        let mut p = Self { n, at: [(0, 0); 4] };
        for a in p.at.iter_mut().take(n) {
            line += r.read(5) as u16;
            *a = (line, r.read(4) as u8);
        }
        (usize::from(line) < LINES).then_some(p)
    }

    fn touches(&self, r: &core::ops::Range<usize>) -> bool {
        self.at.iter().take(self.n).any(|&(l, _)| r.contains(&usize::from(l)))
    }

    /// Raise the magnitudes of the unscaled band `out` starting at `start`.
    fn apply(&self, start: usize, out: &mut [f32]) {
        for &(line, amp) in self.at.iter().take(self.n) {
            let Some(v) = usize::from(line).checked_sub(start).and_then(|i| out.get_mut(i)) else { continue };
            // The coded value again: the largest whose power is not above.
            let m = v.abs() + 0.25;
            let (mut lo, mut hi) = (0u32, 8192u32);
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if pow43(mid) <= m { lo = mid } else { hi = mid }
            }
            let q = if *v > 0.0 { lo as i32 } else { -(lo as i32) };
            let q = if q > 0 { q + i32::from(amp) } else { q - i32::from(amp) };
            let p = pow43(q.unsigned_abs());
            *v = if q > 0 { p } else { -p };
        }
    }
}

/// Lines of one band of one window, coded with `book` (1–11).
fn spectrum(r: &mut BitReader<'_>, book: i16, scale: f32, out: &mut [f32]) -> bool {
    /// The magnitude's power with the sign bit that follows non-zero values.
    #[inline(always)]
    fn signed(r: &mut BitReader<'_>, m: usize, scale: f32) -> f32 {
        if m == 0 {
            return 0.0;
        }
        let v = POW43.get(m).copied().unwrap_or(0.0) * scale;
        if r.bit() { -v } else { v }
    }
    /// A value coded with its sign: `m` − `zero`.
    #[inline(always)]
    fn offset(m: i32, zero: i32, scale: f32) -> f32 {
        let q = m - zero;
        let v = POW43.get(q.unsigned_abs() as usize).copied().unwrap_or(0.0) * scale;
        if q < 0 { -v } else { v }
    }
    let mut good = true;
    match book {
        1..=4 => {
            let Some(b) = QUADS.get(book as usize - 1) else { return false };
            for q in out.chunks_exact_mut(4) {
                let s = u32::from(symbol(r, b));
                for (v, shift) in q.iter_mut().zip([6, 4, 2, 0]) {
                    let m = (s >> shift) & 3;
                    *v = if book < 3 { offset(m as i32, 1, scale) } else { signed(r, m as usize, scale) };
                }
            }
        }
        5..=10 => {
            let Some(b) = PAIRS.get(book as usize - 5) else { return false };
            for p in out.chunks_exact_mut(2) {
                let s = symbol(r, b);
                for (v, m) in p.iter_mut().zip([s >> 4, s & 15]) {
                    *v = if book < 7 {
                        offset(i32::from(m), 4, scale)
                    } else {
                        signed(r, usize::from(m), scale)
                    };
                }
            }
        }
        _ => {
            for p in out.chunks_exact_mut(2) {
                let s = symbol(r, &tables::P11);
                let m = [s >> 8, s & 0xFF];
                for (v, &m) in p.iter_mut().zip(&m) {
                    *v = signed(r, usize::from(m), scale);
                }
                for (v, _) in p.iter_mut().zip(&m).filter(|(_, m)| **m == 16) {
                    let more = (!r.peek(9) << 23).leading_zeros();
                    if more > 8 {
                        good = false;
                        break;
                    }
                    r.drop(more + 1);
                    let q = pow43((1 << (more + 4)) + r.read(more + 4)) * scale;
                    *v = if *v < 0.0 { -q } else { q };
                }
            }
        }
    }
    good
}

/// Temporal noise shaping: where each filter runs and its coefficients, as
/// coded.
fn read_filters(r: &mut BitReader<'_>, w: &Windows, filters: &mut [[u8; FILTER]]) -> Option<()> {
    let short = w.short();
    let (count, len, order_bits, max_order) = if short { (1, 4, 3, 7) } else { (2, 6, 5, 12) };
    let bands = w.bands();
    let all = bands.len() - 1;
    let reach = *tables::TNS_BANDS.get(usize::from(short))?.get(usize::from(w.rate_index))?;
    let reach = usize::from(reach.min(w.max_sfb));
    let mut slots = filters.iter_mut();
    for window in 0..if short { 8 } else { 1 } {
        let n = r.read(count);
        if n == 0 {
            continue;
        }
        let res = r.read(1);
        let mut top = all;
        for _ in 0..n {
            let f = slots.next()?;
            let bottom = top.saturating_sub(r.read(len) as usize);
            let order = r.read(order_bits) as usize;
            if order > max_order {
                return None;
            }
            // In quarters of lines, the last one inclusive: 0–255.
            let line = |b: usize| bands.get(b.min(reach)).map_or(0, |&q| q as usize + 32 * window);
            let (from, to) = (line(bottom), line(top));
            top = bottom;
            if order == 0 {
                continue;
            }
            let down = r.read(1);
            let bits = 3 + res - r.read(1);
            if to > from {
                (f[0], f[1], f[2]) = (from as u8, (to - 1) as u8, order as u8);
            }
            f[3] = (down | res << 1) as u8;
            for c in f.iter_mut().skip(4).take(order) {
                *c = r.read_signed(bits) as u8;
            }
        }
    }
    Some(())
}

/// Run the filters of a channel over its spectrum.
pub(crate) fn shape(filters: &[[u8; FILTER]], lines: &mut [f32]) {
    for f in filters {
        let order = usize::from(f[2]);
        if order == 0 {
            continue;
        }
        let Some(x) = lines.get_mut(4 * usize::from(f[0])..4 * usize::from(f[1]) + 4) else { continue };
        let (pos, neg) = if f[3] & 2 != 0 {
            (&tables::TNS_POS4[..], &tables::TNS_NEG4[..])
        } else {
            (&tables::TNS_POS3[..], &tables::TNS_NEG3[..])
        };
        // Reflection coefficients to a direct-form filter.
        let mut a = [0.0f32; 12];
        for (m, &c) in f.iter().skip(4).take(order.min(12)).enumerate() {
            let c = i32::from(c as i8);
            let k = if c >= 0 {
                pos.get(c as usize).copied().unwrap_or(0.0)
            } else {
                -neg.get(-(c + 1) as usize).copied().unwrap_or(0.0)
            };
            let old = a;
            for i in 0..m {
                a[i] = old[i] + k * old[m - 1 - i];
            }
            a[m] = k;
        }
        // All-pole, upwards or downwards.
        let mut past = [0.0f32; 12];
        let run = |v: &mut f32| {
            let mut y = *v;
            for (&c, &p) in a.iter().zip(&past).take(order) {
                y -= c * p;
            }
            past.copy_within(0..11, 1);
            past[0] = y;
            *v = y;
        };
        if f[3] & 1 != 0 { x.iter_mut().rev().for_each(run) } else { x.iter_mut().for_each(run) }
    }
}

/// How a pair's bands are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mask {
    None,
    /// By band, one bit each.
    Some([u32; MAX_BANDS.div_ceil(32)]),
    All,
}

impl Mask {
    pub(crate) fn parse(r: &mut BitReader<'_>, w: &Windows) -> Option<Self> {
        match r.read(2) {
            0 => Some(Self::None),
            1 => {
                let mut m = [0u32; MAX_BANDS.div_ceil(32)];
                for i in 0..w.count() {
                    *m.get_mut(i / 32)? |= r.read(1) << (i % 32);
                }
                Some(Self::Some(m))
            }
            2 => Some(Self::All),
            _ => None,
        }
    }

    fn has(&self, i: usize) -> bool {
        match self {
            Self::None => false,
            Self::Some(m) => m.get(i / 32).is_some_and(|w| w >> (i % 32) & 1 != 0),
            Self::All => true,
        }
    }
}

/// Undo mid/side and intensity coding of a pair.
pub(crate) fn stereo(w: &Windows, mask: &Mask, bands: (&[Band], &[Band]), lines: (&mut [f32], &mut [f32])) {
    let (left, right) = lines;
    w.each_band(|i, at| {
        let (Some(&[lb, ln]), Some(&[rb, rn])) = (bands.0.get(i), bands.1.get(i)) else { return };
        let (Some(l), Some(r)) = (left.get_mut(at.clone()), right.get_mut(at)) else { return };
        let ms = mask.has(i);
        match (lb, rb) {
            (_, IN_PHASE | OUT_OF_PHASE) => {
                // Mask bits turn the phase around; "all" is mid/side only.
                let turn = ms;
                let k = exp4(-i32::from(rn));
                let k = if (rb == OUT_OF_PHASE) != turn { -k } else { k };
                for (l, r) in l.iter().zip(r) {
                    *r = *l * k;
                }
            }
            // The same noise in both.
            (NOISE, NOISE) if ms => {
                let k = exp4(i32::from(rn) - i32::from(ln));
                for (l, r) in l.iter().zip(r) {
                    *r = *l * k;
                }
            }
            (0..=11, 0..=11) if ms => {
                for (l, r) in l.iter_mut().zip(r) {
                    (*l, *r) = (*l + *r, *l - *r);
                }
            }
            _ => {}
        }
    });
}
