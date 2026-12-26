//! Writes valid AAC-LC streams that use everything the syntax offers:
//! random spectra, sections, window sequences and shapes, groupings, TNS
//! filters, pulses, mid/side and intensity bands, noise bands, fill and
//! data elements. No encoder at hand produces most of these. Another
//! decoder (ffmpeg, as a black box) says what they should sound like.

use orpheus_audio::probe::AAC_RATES;
use orpheus_codecs::aac_tables::{Book, MAX_CODE, P11, PAIRS, QUADS, SF, TNS_BANDS, bands};

use crate::rng::Rng;

/// What a stream may use.
#[derive(Debug, Clone, Copy)]
pub struct Tools {
    pub rate_index: u8,
    pub channels: u8,
    /// Noise bands (whose samples no two decoders agree on).
    pub noise: bool,
    /// Only long windows.
    pub long_only: bool,
}

#[derive(Default)]
pub struct Bits {
    bytes: Vec<u8>,
    n: usize,
}

impl Bits {
    pub fn put(&mut self, v: u32, bits: u32) {
        for i in (0..bits).rev() {
            if self.n.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if v >> i & 1 != 0 {
                self.bytes[self.n / 8] |= 0x80 >> (self.n % 8);
            }
            self.n += 1;
        }
    }

    /// The code of `sym`.
    pub fn code<S: Copy + PartialEq>(&mut self, book: &Book<S>, sym: S) {
        let at = book.symbols.iter().position(|&s| s == sym).expect("symbol") as u32;
        for (len, &e) in (book.min..).zip(book.lengths) {
            let end = e & 0xFFF;
            if at < end {
                let last = ((e >> 12) >> (MAX_CODE - len)) - 1;
                self.put(last - (end - 1 - at), len);
                return;
            }
        }
        unreachable!();
    }

    /// The bytes, the last one filled with zeros.
    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }

    pub fn align(&mut self) {
        while !self.n.is_multiple_of(8) {
            self.put(0, 1);
        }
    }
}

#[derive(Clone, Default)]
struct Win {
    sequence: u32,
    kbd: bool,
    max_sfb: usize,
    /// Grouping bits.
    group: u32,
    groups: Vec<usize>,
}

struct Gen<'a> {
    b: Bits,
    rng: &'a mut Rng,
    t: Tools,
}

impl Gen<'_> {
    fn one_in(&mut self, n: u64) -> bool {
        self.rng.below(n) == 0
    }

    fn windows(&mut self, sequence: u32) -> Win {
        let short = sequence == 2;
        let n = bands(short, self.t.rate_index).len() - 1;
        let max_sfb = if self.one_in(6) { self.rng.below(n as u64 + 1) as usize } else { n };
        let group = if short { self.rng.below(128) as u32 } else { 0 };
        let mut groups = vec![1];
        if short {
            for i in (0..7).rev() {
                if group >> i & 1 != 0 {
                    *groups.last_mut().unwrap() += 1;
                } else {
                    groups.push(1);
                }
            }
        }
        Win { sequence, kbd: self.one_in(2), max_sfb, group, groups }
    }

    fn put_windows(&mut self, w: &Win) {
        self.b.put(0, 1);
        self.b.put(w.sequence, 2);
        self.b.put(u32::from(w.kbd), 1);
        if w.sequence == 2 {
            self.b.put(w.max_sfb as u32, 4);
            self.b.put(w.group, 7);
        } else {
            self.b.put(w.max_sfb as u32, 6);
            self.b.put(0, 1);
        }
    }

    /// A code book per band: runs, as encoders write them.
    fn books(&mut self, w: &Win, right: bool) -> Vec<u32> {
        let mut v: Vec<u32> = Vec::new();
        while v.len() < w.max_sfb * w.groups.len() {
            let book = loop {
                let b = self.rng.below(16) as u32;
                match b {
                    12 => {}
                    13 if !self.t.noise => {}
                    14 | 15 if !right => {}
                    _ => break b,
                }
            };
            for _ in 0..=self.rng.below(6) {
                v.push(book);
            }
        }
        v.truncate(w.max_sfb * w.groups.len());
        v
    }

    fn channel(&mut self, w: &Win, own: bool, right: bool) {
        let short = w.sequence == 2;
        let edges = bands(short, self.t.rate_index);
        let books = self.books(w, right);
        // Loudness per band, as scale factors the books' values fit.
        let mut scale = 0i32;
        let mut last = [None::<i32>; 3];
        let mut factors = Vec::new();
        let level = 28 + self.rng.below(16) as i32;
        for &book in &books {
            let wish = match book {
                0 => {
                    factors.push(0);
                    continue;
                }
                13 => 4 * level / 3 + self.rng.below(9) as i32,
                14 | 15 => self.rng.below(24) as i32 - 4,
                b => {
                    let size = [0, 0, 0, 2, 2, 5, 5, 8, 8, 13, 13, 24][b as usize];
                    100 + level - size + self.rng.below(9) as i32
                }
            };
            let kind = match book {
                13 => 1,
                14 | 15 => 2,
                _ => 0,
            };
            let from = last[kind].unwrap_or(if kind == 2 { 0 } else { wish });
            let v = wish.clamp(from - 60, from + 60);
            if kind == 0 && last[0].is_none() {
                scale = v;
            }
            last[kind] = Some(v);
            factors.push(v);
        }
        let gain = scale.clamp(0, 255);
        self.b.put(gain as u32, 8);
        if own {
            self.put_windows(w);
        }
        self.sections(w, &books, short);
        let (mut s, mut p, mut n) = (gain, 0, gain - 90);
        let mut first = true;
        for (&book, &v) in books.iter().zip(&factors) {
            let from = match book {
                0 => continue,
                13 if first => {
                    first = false;
                    self.b.put((v - n + 256) as u32, 9);
                    n = v;
                    continue;
                }
                13 => &mut n,
                14 | 15 => &mut p,
                _ => &mut s,
            };
            self.b.code(&SF, (v - *from + 60) as u8);
            *from = v;
        }
        self.pulses(w, &books, edges, short);
        self.filters(w, short);
        self.b.put(0, 1);
        let mut i = 0;
        for &n in &w.groups {
            for e in edges.windows(2).take(w.max_sfb) {
                for _ in 0..n * usize::from(e[1] - e[0]) {
                    self.quarter(books[i]);
                }
                i += 1;
            }
        }
    }

    fn sections(&mut self, w: &Win, books: &[u32], short: bool) {
        let bits = if short { 3 } else { 5 };
        let all = (1usize << bits) - 1;
        if w.max_sfb == 0 {
            return;
        }
        for g in books.chunks(w.max_sfb) {
            for run in g.chunk_by(|a, b| a == b) {
                self.b.put(run[0], 4);
                let mut n = run.len();
                while n >= all {
                    self.b.put(all as u32, bits);
                    n -= all;
                }
                self.b.put(n as u32, bits);
            }
        }
    }

    fn pulses(&mut self, w: &Win, books: &[u32], edges: &[u16], short: bool) {
        // Only onto coded bands: on others decoders differ.
        let at =
            |l: usize| edges.windows(2).position(|e| l >= 4 * usize::from(e[0]) && l < 4 * usize::from(e[1]));
        if short || w.max_sfb == 0 || !self.one_in(4) {
            self.b.put(0, 1);
            return;
        }
        let start = self.rng.below(w.max_sfb as u64) as usize;
        let mut line = 4 * usize::from(edges[start]);
        let mut v = Vec::new();
        for _ in 0..=self.rng.below(4) {
            let d = self.rng.below(32) as usize;
            line += d;
            match at(line).and_then(|b| books.get(b)) {
                Some(1..=11) => v.push((d as u32, self.rng.below(16) as u32)),
                _ => break,
            }
        }
        if v.is_empty() {
            self.b.put(0, 1);
            return;
        }
        self.b.put(1, 1);
        self.b.put(v.len() as u32 - 1, 2);
        self.b.put(start as u32, 6);
        for (d, a) in v {
            self.b.put(d, 5);
            self.b.put(a, 4);
        }
    }

    fn filters(&mut self, w: &Win, short: bool) {
        let all = bands(short, self.t.rate_index).len() - 1;
        let reach = usize::from(TNS_BANDS[usize::from(short)][usize::from(self.t.rate_index)]).min(w.max_sfb);
        if reach == 0 || !self.one_in(3) {
            self.b.put(0, 1);
            return;
        }
        self.b.put(1, 1);
        for _ in 0..if short { 8 } else { 1 } {
            let n = self.rng.below(if short { 2 } else { 4 }) as u32;
            self.b.put(n, if short { 1 } else { 2 });
            if n == 0 {
                continue;
            }
            let res = self.rng.below(2) as u32;
            self.b.put(res, 1);
            for _ in 0..n {
                self.b.put(self.rng.below(all as u64 / 2 + 2) as u32, if short { 4 } else { 6 });
                let order = self.rng.below(if short { 8 } else { 13 }) as u32;
                self.b.put(order, if short { 3 } else { 5 });
                if order == 0 {
                    continue;
                }
                self.b.put(self.rng.below(2) as u32, 1);
                let compress = self.rng.below(2) as u32;
                self.b.put(compress, 1);
                let bits = 3 + res - compress;
                for k in 0..order {
                    // Strong first, weak later: all poles inside the circle
                    // anyway, but not near it.
                    let span = if k < 2 { 1 << (bits - 1) } else { 1 << (bits - 2) } * 3 / 4;
                    let c = self.rng.below(2 * span + 1) as i32 - span as i32;
                    self.b.put(c as u32 & ((1 << bits) - 1), bits);
                }
            }
        }
    }

    /// Four lines.
    fn quarter(&mut self, book: u32) {
        // Mostly small values.
        let mut value = |max: u64| {
            let m = if self.rng.below(3) == 0 { max } else { max.min(2) };
            self.rng.below(m + 1) as i32
        };
        match book {
            1..=4 => {
                let v: [i32; 4] = core::array::from_fn(|_| value(2));
                let s = v.iter().fold(0, |a, &x| a << 2 | x as u8);
                self.b.code(&QUADS[book as usize - 1], s);
                if book > 2 {
                    self.signs(&v);
                }
            }
            5..=10 => {
                let max = [8, 8, 7, 7, 12, 12][book as usize - 5];
                for _ in 0..2 {
                    let v = [0; 2].map(|_: i32| {
                        let v = self.rng.below(max + 1) as i32;
                        if self.rng.below(2) == 0 { v } else { v.min(max as i32 / 2) }
                    });
                    self.b.code(&PAIRS[book as usize - 5], (v[0] << 4 | v[1]) as u8);
                    if book > 6 {
                        self.signs(&v);
                    }
                }
            }
            11 => {
                for _ in 0..2 {
                    let v = [0; 2].map(|_: i32| {
                        let bits = self.rng.below(7);
                        let bits = if self.rng.below(50) == 0 { 2 * bits } else { bits };
                        self.rng.below(2 << bits) as i32
                    });
                    self.b.code(&P11, (v[0].min(16) << 8 | v[1].min(16)) as u16);
                    self.signs(&v);
                    for q in v.into_iter().filter(|&q| q > 15) {
                        let n = q.ilog2() - 4;
                        self.b.put((1 << (n + 1)) - 2, n + 1);
                        self.b.put(q as u32 - (16 << n), n + 4);
                    }
                }
            }
            _ => {}
        }
    }

    fn signs(&mut self, v: &[i32]) {
        for _ in v.iter().filter(|&&x| x != 0) {
            let s = self.rng.below(2) as u32;
            self.b.put(s, 1);
        }
    }
}

/// `n` raw data blocks.
#[must_use]
pub fn blocks(t: Tools, n: usize, rng: &mut Rng) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut before = [0u32; 2];
    for _ in 0..n {
        let mut g = Gen { b: Bits::default(), rng, t };
        if g.one_in(8) {
            // Data, aligned.
            g.b.put(4, 3);
            g.b.put(1, 5);
            let n = g.rng.below(20) as u32;
            g.b.put(n, 8);
            g.b.align();
            (0..n).for_each(|_| g.b.put(0xA5, 8));
        }
        // Long, start, short, stop: what may follow what.
        let follow = |g: &mut Gen<'_>, before: u32| {
            if t.long_only {
                return 0;
            }
            match before {
                1 | 2 => 2 + g.rng.below(2) as u32,
                _ => g.rng.below(2) as u32,
            }
        };
        if t.channels == 1 {
            let s = follow(&mut g, before[0]);
            before[0] = s;
            g.b.put(0, 7);
            let w = g.windows(s);
            g.channel(&w, true, false);
        } else {
            g.b.put(1, 3);
            g.b.put(0, 4);
            let s = [follow(&mut g, before[0]), follow(&mut g, before[1])];
            // A shared window needs the same past.
            let common = before[0] == before[1] && !g.one_in(4);
            g.b.put(u32::from(common), 1);
            if common {
                before = [s[0]; 2];
                let w = g.windows(s[0]);
                g.put_windows(&w);
                let mask = g.rng.below(3) as u32;
                g.b.put(mask, 2);
                if mask == 1 {
                    for _ in 0..w.max_sfb * w.groups.len() {
                        let m = g.rng.below(2) as u32;
                        g.b.put(m, 1);
                    }
                }
                g.channel(&w, false, false);
                g.channel(&w, false, true);
            } else {
                before = s;
                for s in s {
                    let w = g.windows(s);
                    g.channel(&w, true, false);
                }
            }
        }
        if g.one_in(8) {
            // Fill.
            let n = g.rng.below(40) as u32;
            g.b.put(6, 3);
            if n < 15 {
                g.b.put(n, 4);
            } else {
                g.b.put(15, 4);
                g.b.put(n - 14, 8);
            }
            (0..n).for_each(|_| g.b.put(0, 8));
        }
        g.b.put(7, 3);
        g.b.align();
        out.push(g.b.bytes);
    }
    out
}

/// The blocks as ADTS frames of `per` blocks each.
#[must_use]
pub fn adts(t: Tools, blocks: &[Vec<u8>], per: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for f in blocks.chunks(per) {
        let mut b = Bits::default();
        b.put(0xFFF1, 16);
        b.put(1, 2);
        b.put(u32::from(t.rate_index), 4);
        b.put(0, 1);
        b.put(u32::from(t.channels), 3);
        b.put(0, 4);
        b.put(7 + f.iter().map(Vec::len).sum::<usize>() as u32, 13);
        b.put(0x7FF, 11);
        b.put(f.len() as u32 - 1, 2);
        out.extend(b.bytes);
        out.extend(f.concat());
    }
    out
}

/// The AudioSpecificConfig.
#[must_use]
pub fn config(t: Tools) -> Vec<u8> {
    let mut b = Bits::default();
    b.put(2, 5);
    b.put(u32::from(t.rate_index), 4);
    b.put(u32::from(t.channels), 4);
    b.put(0, 3);
    b.bytes
}

/// The generated part of the corpus: name, file, whether it has noise.
#[must_use]
pub fn corpus() -> Vec<(String, Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut rng = Rng::new(0xAAC);
    for rate_index in 0..12u8 {
        for channels in [1, 2] {
            let hz = AAC_RATES[usize::from(rate_index)];
            let t = Tools { rate_index, channels, noise: false, long_only: false };
            let b = blocks(t, 120, &mut rng);
            out.push((format!("all_{hz}_{channels}.aac"), adts(t, &b, 1), false));
        }
    }
    let t = Tools { rate_index: 4, channels: 2, noise: false, long_only: false };
    let samples = blocks(t, 300, &mut rng);
    let m = crate::mp4gen::Mp4 { config: config(t), samples, moov_first: false, ..Default::default() };
    out.push(("all_44100_2.m4a".into(), m.write(), false));
    for (rate_index, channels, long_only) in [(4, 2, false), (3, 2, true), (7, 1, false)] {
        let t = Tools { rate_index, channels, noise: true, long_only };
        let b = blocks(t, 400, &mut rng);
        out.push((
            format!("noise_{}_{channels}.aac", AAC_RATES[usize::from(rate_index)]),
            adts(t, &b, 1),
            true,
        ));
    }
    out
}
