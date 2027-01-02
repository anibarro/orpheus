//! Streams made here, of everything a set-up header can hold: written by a
//! small encoder of the format's own order of codes (Vorbis I §3, §4, §8),
//! checked against a decode by the formulas in double precision.

use core::f64::consts::PI;
use std::vec;

use orpheus_audio::SourceError;
use orpheus_codec_conformance::card::Card;
use orpheus_codec_conformance::ogggen;
use orpheus_codec_conformance::rng::Rng;

use super::*;

/// Bits, lowest first.
#[derive(Debug, Clone, Default)]
struct Put(Vec<bool>);

impl Put {
    fn n(&mut self, v: u32, n: u32) -> &mut Self {
        self.0.extend((0..n).map(|i| v >> i & 1 != 0));
        self
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.chunks(8).map(|c| c.iter().rev().fold(0, |v, &b| v << 1 | u8::from(b))).collect()
    }
}

/// `float32_pack` for whole numbers and such with few digits.
fn float(x: f32) -> u32 {
    if x == 0.0 {
        return 0;
    }
    let mut e = 788;
    let mut m = x.abs();
    while m.fract() != 0.0 {
        m *= 2.0;
        e -= 1;
    }
    while m > 2_000_000.0 {
        m /= 2.0;
        e += 1;
    }
    u32::from(x < 0.0) << 31 | e << 21 | m as u32
}

#[derive(Debug, Clone)]
struct Values {
    kind: u32,
    min: f32,
    delta: f32,
    bits: u32,
    seq: bool,
    v: Vec<u32>,
}

#[derive(Debug, Clone)]
struct CodeBook {
    dims: u32,
    /// Code lengths; 0: not used.
    lens: Vec<u32>,
    ordered: bool,
    values: Option<Values>,
}

impl CodeBook {
    /// `n` codes of one length (a power of two of them).
    fn flat(dims: u32, n: u32) -> Self {
        Self { dims, lens: vec![n.ilog2().max(1); n as usize], ordered: false, values: None }
    }

    fn with(mut self, kind: u32, min: f32, delta: f32, seq: bool, rng: &mut Rng) -> Self {
        let entries = self.lens.len() as u32;
        let n = match kind {
            1 => {
                (1..).take_while(|r: &u32| u64::from(*r).pow(self.dims) <= u64::from(entries)).last().unwrap()
            }
            _ => entries * self.dims,
        };
        let v = (0..n).map(|_| rng.below(16) as u32).collect();
        self.values = Some(Values { kind, min, delta, bits: 4, seq, v });
        self
    }

    /// The codeword of `e`, first bit first: each entry takes the lowest one
    /// not taken.
    fn codes(&self) -> Vec<Vec<bool>> {
        let mut taken: Vec<(u64, u64)> = Vec::new();
        let mut out = Vec::new();
        for &len in &self.lens {
            let size = 1u64 << (32 - len);
            let mut at = 0;
            while len > 0
                && let Some(t) = taken.iter().find(|t| at < t.1 && t.0 < at + size)
            {
                at = t.1.next_multiple_of(size);
            }
            if len > 0 {
                taken.push((at, at + size));
            }
            out.push((0..len).map(|i| at >> (31 - i) & 1 != 0).collect());
        }
        out
    }

    fn vector(&self, e: u32) -> Vec<f64> {
        let v = self.values.as_ref().unwrap();
        let mut last = 0.0;
        let n = v.v.len() as u32;
        (0..self.dims)
            .map(|j| {
                let i = if v.kind == 1 { e / n.pow(j) % n } else { e * self.dims + j };
                let x = f64::from(v.v[i as usize]) * f64::from(v.delta) + f64::from(v.min) + last;
                if v.seq {
                    last = x;
                }
                x
            })
            .collect()
    }

    fn write(&self, p: &mut Put) {
        p.n(0x56_4342, 24).n(self.dims, 16).n(self.lens.len() as u32, 24).n(self.ordered.into(), 1);
        if self.ordered {
            p.n(self.lens[0] - 1, 5);
            let (mut e, mut len) = (0, self.lens[0]);
            while e < self.lens.len() {
                let n = self.lens[e..].iter().take_while(|&&l| l == len).count();
                p.n(n as u32, (self.lens.len() - e).ilog2() + 1);
                e += n;
                len += 1;
            }
        } else {
            let sparse = self.lens.contains(&0);
            p.n(sparse.into(), 1);
            for &l in &self.lens {
                if sparse {
                    p.n((l > 0).into(), 1);
                }
                if l > 0 {
                    p.n(l - 1, 5);
                }
            }
        }
        match &self.values {
            None => {
                p.n(0, 4);
            }
            Some(v) => {
                p.n(v.kind, 4).n(float(v.min), 32).n(float(v.delta), 32).n(v.bits - 1, 4).n(v.seq.into(), 1);
                for &x in &v.v {
                    p.n(x, v.bits);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Res {
    kind: u32,
    begin: u32,
    end: u32,
    psize: u32,
    classbook: usize,
    /// Books of the eight passes, per class.
    books: Vec<[Option<usize>; 8]>,
}

#[derive(Debug, Clone)]
struct Map {
    steps: Vec<(u32, u32)>,
    mux: Vec<u32>,
    /// Residue of each submap (the floor is number 0).
    subs: Vec<u32>,
}

#[derive(Debug, Clone)]
struct Head {
    ch: u32,
    bs: [u32; 2],
    books: Vec<CodeBook>,
    /// Bits of the floor's positions, and the positions beside the ends.
    floor: (u32, Vec<u32>),
    residues: Vec<Res>,
    maps: Vec<Map>,
    modes: Vec<(bool, u32)>,
}

const FLOOR_DIMS: usize = 3;

impl Head {
    /// Book 0 is the classes', book 1 the floor's.
    fn new(ch: u32, books: Vec<CodeBook>, res: Res) -> Self {
        Self {
            ch,
            bs: [6, 8],
            books,
            floor: (9, vec![300, 400, 50]),
            residues: vec![res],
            maps: vec![Map { steps: Vec::new(), mux: vec![0; ch as usize], subs: vec![0] }],
            modes: vec![(false, 0), (true, 0)],
        }
    }

    fn ident(&self) -> Vec<u8> {
        let mut p = Put::default();
        p.n(1, 8);
        b"vorbis".iter().for_each(|&c| {
            p.n(c.into(), 8);
        });
        p.n(0, 32).n(self.ch, 8).n(44_100, 32).n(0, 32).n(0, 32).n(0, 32);
        p.n(self.bs[0], 4).n(self.bs[1], 4).n(1, 1);
        p.bytes()
    }

    fn setup(&self) -> Put {
        let mut p = Put::default();
        p.n(5, 8);
        b"vorbis".iter().for_each(|&c| {
            p.n(c.into(), 8);
        });
        p.n(self.books.len() as u32 - 1, 8);
        self.books.iter().for_each(|b| b.write(&mut p));
        p.n(0, 6).n(0, 16);
        // One floor: partitions of class 0, three values each by book 1.
        let parts = self.floor.1.len() / FLOOR_DIMS;
        p.n(0, 6).n(1, 16).n(parts as u32, 5);
        (0..parts).for_each(|_| {
            p.n(0, 4);
        });
        if parts > 0 {
            p.n(FLOOR_DIMS as u32 - 1, 3).n(0, 2).n(2, 8);
        }
        p.n(0, 2).n(self.floor.0, 4);
        self.floor.1.iter().for_each(|&x| {
            p.n(x, self.floor.0);
        });
        p.n(self.residues.len() as u32 - 1, 6);
        for r in &self.residues {
            p.n(r.kind, 16).n(r.begin, 24).n(r.end, 24).n(r.psize - 1, 24);
            p.n(r.books.len() as u32 - 1, 6).n(r.classbook as u32, 8);
            for c in &r.books {
                let bits = (0..8).fold(0, |v, j| v | u32::from(c[j].is_some()) << j);
                p.n(bits & 7, 3).n((bits > 7).into(), 1);
                if bits > 7 {
                    p.n(bits >> 3, 5);
                }
            }
            r.books.iter().flatten().flatten().for_each(|&b| {
                p.n(b as u32, 8);
            });
        }
        p.n(self.maps.len() as u32 - 1, 6);
        for m in &self.maps {
            p.n(0, 16).n((m.subs.len() > 1).into(), 1);
            if m.subs.len() > 1 {
                p.n(m.subs.len() as u32 - 1, 4);
            }
            p.n((!m.steps.is_empty()).into(), 1);
            if !m.steps.is_empty() {
                p.n(m.steps.len() as u32 - 1, 8);
                let bits = 32 - (self.ch - 1).leading_zeros();
                m.steps.iter().for_each(|&(a, b)| {
                    p.n(a, bits).n(b, bits);
                });
            }
            p.n(0, 2);
            if m.subs.len() > 1 {
                m.mux.iter().for_each(|&s| {
                    p.n(s, 4);
                });
            }
            m.subs.iter().for_each(|&r| {
                p.n(0, 8).n(0, 8).n(r, 8);
            });
        }
        p.n(self.modes.len() as u32 - 1, 6);
        self.modes.iter().for_each(|&(long, m)| {
            p.n(long.into(), 1).n(0, 32).n(m, 8);
        });
        p.n(1, 1);
        p
    }

    /// An audio packet of random codes, and the spectra it means. Of a
    /// packet cut to `cut` bytes, what was read whole counts.
    fn packet(&self, mode: usize, ends: [bool; 2], cut: usize, rng: &mut Rng) -> (Vec<u8>, Vec<Vec<f64>>) {
        let codes: Vec<_> = self.books.iter().map(CodeBook::codes).collect();
        let (ch, long) = (self.ch as usize, self.modes[mode].0);
        let half = 1usize << (self.bs[usize::from(long)] - 1);
        let map = &self.maps[self.modes[mode].1 as usize];
        let mut p = Put::default();
        p.n(0, 1).n(mode as u32, usize::BITS - (self.modes.len() - 1).leading_zeros());
        if long {
            p.n(ends[0].into(), 1).n(ends[1].into(), 1);
        }
        // Floors: 1.0 as far as it goes (a step down far behind the block's
        // end), or none.
        let used: Vec<bool> = (0..ch).map(|_| rng.below(4) > 0).collect();
        for &u in &used {
            p.n(u.into(), 1);
            if u {
                p.n(255, 8).n(255, 8);
                for i in 0..self.floor.1.len() {
                    p.0.extend(&codes[1][if i == 0 { 2 } else { 0 }]);
                }
            }
        }
        let mut some = used.clone();
        for &(m, a) in &map.steps {
            let s = some[m as usize] | some[a as usize];
            (some[m as usize], some[a as usize]) = (s, s);
        }
        let mut x = vec![vec![0f64; half]; ch];
        for (sub, &r) in map.subs.iter().enumerate() {
            let r = &self.residues[r as usize];
            let vecs: Vec<usize> = (0..ch).filter(|&c| map.mux[c] == sub as u32).collect();
            let n = if r.kind == 2 { half * vecs.len() } else { half };
            let (begin, end) = ((r.begin as usize).min(n), (r.end as usize).min(n));
            let psize = r.psize as usize;
            let parts = end.saturating_sub(begin) / psize;
            // The vectors that are coded.
            let list: Vec<usize> = if r.kind == 2 {
                vec![0; vecs.iter().any(|&c| some[c]).into()]
            } else {
                (0..vecs.len()).filter(|&j| some[vecs[j]]).collect()
            };
            let words = self.books[r.classbook].dims as usize;
            let classes: Vec<Vec<usize>> = list
                .iter()
                .map(|_| (0..parts + words).map(|_| rng.below(r.books.len() as u64) as usize).collect())
                .collect();
            for pass in 0..8 {
                for part in 0..parts {
                    if pass == 0 && part % words == 0 {
                        for c in &classes {
                            let e = c[part..part + words].iter().fold(0, |v, c| v * r.books.len() + c);
                            p.0.extend(&codes[r.classbook][e]);
                        }
                    }
                    for (c, &j) in classes.iter().zip(&list) {
                        let Some(b) = r.books[c[part]][pass] else { continue };
                        let book = &self.books[b];
                        let dims = book.dims as usize;
                        let off = begin + part * psize;
                        let step = psize / dims;
                        for i in 0..if r.kind == 0 { step } else { psize.div_ceil(dims) } {
                            let e = loop {
                                let e = rng.below(book.lens.len() as u64) as usize;
                                if book.lens[e] > 0 {
                                    break e;
                                }
                            };
                            p.0.extend(&codes[b][e]);
                            if p.0.len() > cut.saturating_mul(8) {
                                continue;
                            }
                            for (d, v) in book.vector(e as u32).into_iter().enumerate() {
                                let k = if r.kind == 0 { i + d * step } else { i * dims + d };
                                if k < psize {
                                    let k = off + k;
                                    if r.kind == 2 {
                                        x[vecs[k % vecs.len()]][k / vecs.len()] += v;
                                    } else {
                                        x[vecs[j]][k] += v;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        for &(m, a) in map.steps.iter().rev() {
            for k in 0..half {
                let (m, a) = (m as usize, a as usize);
                let (vm, va) = (x[m][k], x[a][k]);
                (x[m][k], x[a][k]) = match (vm > 0.0, va > 0.0) {
                    (true, true) => (vm, vm - va),
                    (true, false) => (vm + va, vm),
                    (false, true) => (vm, vm + va),
                    (false, false) => (vm - va, vm),
                };
            }
        }
        for (x, u) in x.iter_mut().zip(used) {
            if !u {
                x.fill(0.0);
            }
        }
        let mut bytes = p.bytes();
        bytes.truncate(cut);
        (bytes, x)
    }

    /// A stream of blocks (long or not); every packet but the first cut to
    /// `cut` bytes. The file and its samples.
    fn stream(&self, blocks: &[usize], cut: usize, rng: &mut Rng) -> (Vec<u8>, Vec<i16>) {
        let mut packets = vec![
            (self.ident(), 0),
            ([&b"\x03vorbis"[..], &[0; 8], &[1]].concat(), 0),
            (self.setup().bytes(), 0),
        ];
        let ch = self.ch as usize;
        let size = |i: usize| 1usize << self.bs[usize::from(self.modes[blocks[i]].0)];
        let long = |i: usize| self.modes[blocks[i]].0;
        let mut pcm = vec![vec![0f64; blocks.iter().map(|_| 1 << self.bs[1]).sum::<usize>() + 999]; ch];
        // Middle of the block, from the first one's.
        let mut mid = 0;
        for i in 0..blocks.len() {
            let n = size(i);
            let ends = [i == 0 || long(i - 1), i + 1 == blocks.len() || long(i + 1)];
            let (bytes, x) = self.packet(blocks[i], ends, if i == 0 { usize::MAX } else { cut }, rng);
            if i > 0 {
                mid += size(i - 1) / 4 + n / 4;
            }
            packets.push((bytes, mid as u64));
            let small = 1usize << self.bs[0];
            // Slopes as long as the shorter block's half.
            let slope = |e: bool| if long(i) && e { n / 2 } else { small / 2 };
            for (c, x) in x.iter().enumerate() {
                let m = n / 2;
                for t in 0..n {
                    let Some(at) = (mid + t).checked_sub(n / 2) else { continue };
                    let edge = |from: usize, l: usize| {
                        // Distance into the slope round the quarter point.
                        let i = (from + l / 2) as f64 - n as f64 / 4.0 + 0.5;
                        let s = (i.clamp(0.0, l as f64) / l as f64 * PI / 2.0).sin();
                        (PI / 2.0 * s * s).sin()
                    };
                    let w = if t < m { edge(t, slope(ends[0])) } else { edge(n - 1 - t, slope(ends[1])) };
                    if w > 0.0 {
                        let y: f64 = x
                            .iter()
                            .enumerate()
                            .filter(|x| *x.1 != 0.0)
                            .map(|(k, x)| {
                                let a = (t as f64 + 0.5 + m as f64 / 2.0) * (k as f64 + 0.5);
                                x * (PI / m as f64 * a).cos()
                            })
                            .sum();
                        pcm[c][at] += w * y;
                    }
                }
            }
        }
        let out = (0..mid * ch).map(|i| {
            let v = pcm[i % ch][i / ch] * 32768.0;
            v.round().clamp(-32768.0, 32767.0) as i16
        });
        (ogggen::stream(7, &packets, 3, 4), out.collect())
    }
}

/// The whole file, which has nothing wrong in it.
fn play(f: &[u8]) -> Vec<i16> {
    let mut src = SliceSource::ring(f, 32 * 1024);
    let mut arena = vec![0u8; ARENA_MAX];
    let (mut d, _) = VorbisDecoder::open(&mut src, &mut arena, &ContainerInfo::default()).unwrap();
    let mut out = Vec::new();
    loop {
        match d.decode(&mut src).unwrap() {
            Step::Pcm(PcmBlock::I16(s)) => out.extend_from_slice(s),
            Step::NeedData(_) => src.refill(),
            Step::EndOfStream => break,
            s => panic!("{s:?}"),
        }
    }
    assert!(matches!(d.decode(&mut src), Ok(Step::EndOfStream)), "it stays at its end");
    out
}

fn near(got: &[i16], want: &[i16], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    let far = got.iter().zip(want).position(|(&a, &b)| (i32::from(a) - i32::from(b)).abs() > 2);
    assert!(far.is_none(), "{what}: sample {far:?}: {:?}", far.map(|i| (got[i], want[i])));
}

/// The books most tests use: classes (four classes, two a word), floor
/// values, and one for the residue.
fn books(vq: CodeBook) -> Vec<CodeBook> {
    vec![CodeBook::flat(2, 16), CodeBook::flat(1, 4), vq]
}

fn res(kind: u32) -> Res {
    let none = [None; 8];
    let mut two = none;
    (two[0], two[6]) = (Some(2), Some(2));
    let mut one = none;
    one[1] = Some(2);
    Res { kind, begin: 0, end: 1 << 20, psize: 16, classbook: 0, books: vec![none, one, two, none] }
}

const BLOCKS: [usize; 9] = [1, 1, 0, 0, 1, 0, 1, 1, 1];
/// Quiet enough for no sample to reach full scale.
const STEP: f32 = 1.0 / 8192.0;

#[test]
fn every_kind_of_residue_and_book() {
    let mut rng = Rng::new(21);
    for kind in 0..3 {
        for ch in [1, 2, 3] {
            for (lookup, dims, seq, psize) in [
                (1, 2, false, 16),
                (1, 4, false, 32),
                (1, 1, false, 7),
                (1, 3, true, 16),
                (1, 2, true, 16),
                (2, 2, false, 16),
                (2, 8, false, 16),
                (2, 3, false, 11),
                (2, 5, true, 20),
                (2, 16, false, 8),
            ] {
                for (begin, end) in [(0, 1 << 20), (3, 101), (10, 10), (500, 600)] {
                    let vq = CodeBook::flat(dims, 64).with(lookup, -7.0 * STEP, STEP, seq, &mut rng);
                    let r = Res { begin, end, psize, ..res(kind) };
                    let h = Head::new(ch, books(vq), r);
                    let (f, want) = h.stream(&BLOCKS, usize::MAX, &mut rng);
                    let what = std::format!("{kind} {ch} {lookup} {dims} {seq} {psize} {begin}..{end}");
                    near(&play(&f), &want, &what);
                }
            }
        }
    }
}

/// Codes of every length up to 32 bits, books that are not used in full, in
/// order of length, of a single entry.
#[test]
fn every_shape_of_code() {
    let mut rng = Rng::new(22);
    let long: Vec<u32> = (1..=32).chain([32]).collect();
    let shapes = [
        (long.clone(), false),
        (long.iter().rev().copied().collect(), false),
        (long, true),
        ([32].into_iter().chain((1..=32).rev()).collect(), false),
        (vec![2, 2, 3, 3, 3, 3], true),
        (vec![0, 3, 1, 0, 3, 2, 0], false),
        (vec![0, 0, 1, 0], false),
        (vec![1], true),
    ];
    for (lens, ordered) in shapes {
        for lookup in [1, 2] {
            let what = std::format!("{lens:?} {ordered} {lookup}");
            let vq = CodeBook { dims: 2, lens: lens.clone(), ordered, values: None };
            let vq = vq.with(lookup, -7.0 * STEP, STEP, false, &mut rng);
            for kind in [1, 2] {
                let h = Head::new(2, books(vq.clone()), res(kind));
                let (f, want) = h.stream(&BLOCKS, usize::MAX, &mut rng);
                near(&play(&f), &want, &what);
            }
        }
    }
}

/// Coupling in any order, channels in submaps of their own, submaps nobody
/// is in, more modes than one block size has.
#[test]
fn mappings() {
    let mut rng = Rng::new(23);
    let vq = CodeBook::flat(2, 64).with(1, -7.0 * STEP, STEP, false, &mut rng);
    for (steps, mux, subs) in [
        (vec![(0, 1)], vec![0, 0], vec![0]),
        (vec![(1, 0)], vec![0, 0], vec![1]),
        (vec![(1, 0)], vec![1, 0], vec![0, 1]),
        (vec![(0, 1), (2, 1), (3, 0)], vec![0, 2, 0, 2], vec![0, 1, 1]),
        (vec![(4, 2), (0, 3)], vec![2, 2, 1, 2, 2, 1], vec![1, 0, 1]),
        (vec![], vec![0; 8], vec![1]),
    ] {
        let what = std::format!("{steps:?} {mux:?}");
        let mut h = Head::new(mux.len() as u32, books(vq.clone()), res(1));
        h.residues.push(res(2));
        h.maps.push(Map { steps, mux, subs });
        h.modes = vec![(false, 1), (true, 0), (true, 1)];
        let (f, want) = h.stream(&[2, 2, 1, 0, 2, 0, 0, 1], usize::MAX, &mut rng);
        near(&play(&f), &want, &what);
        // A mode there is not: that packet is lost, nothing else is.
        let mut bad = Put::default();
        bad.n(0, 1).n(3, 2).n(3, 2).n(0, 30);
        assert_eq!(h.modes.len(), 3);
        let packets = [(h.ident(), 0), (b"\x03vorbis".to_vec(), 0), (h.setup().bytes(), 0), (bad.bytes(), 0)];
        assert!(play(&ogggen::stream(7, &packets, 3, 4)).is_empty());
    }
}

/// Packets that end early (an encoder may leave out what is zero, and the
/// format says so): all codes that are whole count.
#[test]
fn packets_cut_short() {
    let mut rng = Rng::new(24);
    for kind in 0..3 {
        for (lens, dims) in [(CodeBook::flat(2, 64).lens, 2), (vec![1, 2, 3, 4, 4], 4), (vec![1], 2)] {
            let vq = CodeBook { dims, lens, ordered: false, values: None };
            let vq = vq.with(2, -7.0 * STEP, STEP, false, &mut rng);
            let h = Head::new(2, books(vq), res(kind));
            for cut in 9..90 {
                let (f, want) = h.stream(&BLOCKS, cut, &mut rng);
                near(&play(&f), &want, &std::format!("{kind} {dims} {cut}"));
            }
            // In the floors: silence, or no block at all.
            for cut in 0..9 {
                let (f, _) = h.stream(&BLOCKS, cut, &mut rng);
                play(&f);
            }
        }
    }
}

/// A book without entries: whatever uses it stops the packet there, as the
/// end of the packet does.
#[test]
fn a_book_of_nothing() {
    let mut rng = Rng::new(25);
    let vq = CodeBook::flat(2, 64).with(1, -7.0 * STEP, STEP, false, &mut rng);
    let h = Head::new(2, books(vq), res(1));
    let blocks = [1, 1, 0, 1];
    let (f, _) = h.stream(&blocks, usize::MAX, &mut rng);
    let samples = play(&f).len();
    for (which, dims) in [(0, 2), (1, 1), (2, 2)] {
        let mut h = h.clone();
        let none = CodeBook { dims, lens: vec![0; 3], ordered: false, values: None };
        h.books[which] = if which == 2 { none.with(2, 0.0, STEP, false, &mut rng) } else { none };
        let good = Head { books: h.books.clone(), ..h.clone() }.stream_heads(&f);
        let out = play(&good);
        assert_eq!(out.len(), samples, "{which}");
        assert!(out.iter().all(|&s| s == 0), "{which}");
        // Near the end of the packet as well.
        for cut in 1..9 {
            let short = h.stream_cut(&f, cut);
            assert!(play(&short).iter().all(|&s| s == 0), "{which}, {cut} bytes");
        }
    }
}

impl Head {
    /// `f` with this set-up header.
    fn stream_heads(&self, f: &[u8]) -> Vec<u8> {
        self.stream_cut(f, usize::MAX)
    }

    /// The same, its audio packets cut to `cut` bytes.
    fn stream_cut(&self, f: &[u8], cut: usize) -> Vec<u8> {
        let mut src = SliceSource::new(f);
        let mut r = Reader::new();
        let mut packets = Vec::new();
        loop {
            match r.next(&mut src) {
                Next::Packet(p) => {
                    let v = View::of(&src);
                    packets.push(((0..p.len).map(|i| p.byte(&v, i)).collect::<Vec<u8>>(), 0));
                    r.commit(&mut src, &p);
                }
                Next::End => break,
                s => panic!("{s:?}"),
            }
        }
        packets[2].0 = self.setup().bytes();
        packets.iter_mut().skip(3).for_each(|p| p.0.truncate(cut));
        // Granule positions far on: nothing is trimmed.
        packets.iter_mut().skip(3).enumerate().for_each(|(i, p)| p.1 = (i as u64 + 1) * 1000);
        ogggen::stream(7, &packets, 3, 4)
    }
}

/// Headers with one thing wrong: refused, by the reason, both where the
/// file is looked at and where it is played.
#[test]
fn refused_setups() {
    let mut rng = Rng::new(26);
    let vq = CodeBook::flat(2, 64).with(1, -7.0 * STEP, STEP, false, &mut rng);
    let good = Head::new(2, books(vq), res(1));
    let of = |ident: Vec<u8>, setup: Vec<u8>| {
        let f =
            ogggen::stream(7, &[(ident, 0), (b"\x03vorbis".to_vec(), 0), (setup, 0), (vec![0; 9], 0)], 3, 4);
        VorbisDecoder::inspect(&SliceSource::new(&f), &ContainerInfo::default()).map(|_| ())
    };
    let (bad, no) = (Unsupported::BadHeader, Unsupported::Encoding);
    assert_eq!(of(good.ident(), good.setup().bytes()), Ok(()));
    let setup = |f: &dyn Fn(&mut Head)| {
        let mut h = good.clone();
        f(&mut h);
        let r = of(good.ident(), h.setup().bytes());
        // A comment too long to look past: found when it is played.
        let big = [&b"\x03vorbis"[..], &vec![0; 40_000]].concat();
        let packets = [(good.ident(), 0), (big, 0), (h.setup().bytes(), 0), (vec![0; 9], 0)];
        let file = ogggen::stream(7, &packets, 3, 4);
        let mut src = SliceSource::ring(&file, 32 * 1024);
        let mut arena = vec![0u8; ARENA_MAX];
        let (mut d, _) = VorbisDecoder::open(&mut src, &mut arena, &ContainerInfo::default()).unwrap();
        let e = loop {
            match d.decode(&mut src) {
                Ok(Step::NeedData(_)) => src.refill(),
                Err(DecodeError::Unsupported(u)) => break Err(OpenError::Unsupported(u)),
                Ok(Step::EndOfStream) => break Ok(()),
                Ok(Step::Pcm(_)) | Err(DecodeError::Corrupt) => {}
                s => panic!("{s:?}"),
            }
        };
        if r.is_err() {
            assert_eq!(e, r);
        }
        e
    };
    let is = |what: &str, want: Unsupported, f: &dyn Fn(&mut Head)| {
        assert_eq!(setup(f), Err(OpenError::Unsupported(want)), "{what}");
    };
    assert_eq!(setup(&|_| {}), Ok(()));
    is("a code too many", bad, &|h| h.books[2].lens = vec![1, 1, 1]);
    is("a code too many, in order", bad, &|h| {
        h.books[1] = CodeBook { ordered: true, lens: vec![1, 1, 1], ..h.books[1].clone() };
    });
    is("codes of 33 bits", bad, &|h| {
        h.books[1] = CodeBook { ordered: true, lens: vec![32, 33], ..h.books[1].clone() };
    });
    is("a tree with holes", bad, &|h| h.books[1].lens = vec![2, 2, 3]);
    is("32,768 entries", no, &|h| h.books[1].lens = vec![15; 32_768]);
    is("no dimensions", bad, &|h| h.books[2].dims = 0);
    is("lookup 3", bad, &|h| h.books[2].values.as_mut().unwrap().kind = 3);
    is("too many values", bad, &|h| {
        h.books[2] = CodeBook { values: h.books[2].values.clone(), ..CodeBook::flat(9000, 8) };
        let v = h.books[2].values.as_mut().unwrap();
        (v.kind, v.bits, v.v) = (2, 1, vec![0; 72_000]);
    });
    is("a classes' book there is not", bad, &|h| h.residues[0].classbook = 3);
    is("a residue's book there is not", bad, &|h| h.residues[0].books[1][1] = Some(3));
    is("a residue's book without values", bad, &|h| h.residues[0].books[1][1] = Some(1));
    is("65 classes a word", bad, &|h| h.books[0].dims = 65);
    is("no classes a word", bad, &|h| h.books[0].dims = 0);
    is("residue 3", bad, &|h| h.residues[0].kind = 3);
    is("a position twice", bad, &|h| h.floor.1[1] = 300);
    is("66 positions", bad, &|h| h.floor.1 = (1..67).collect());
    is("a floor's book there is not", bad, &|h| {
        h.books.truncate(1);
        h.residues[0].books = vec![[None; 8]; 4];
    });
    is("17 couplings", no, &|h| h.maps[0].steps = vec![(0, 1); 17]);
    is("a channel coupled to itself", bad, &|h| h.maps[0].steps = vec![(1, 1)]);
    is("a submap there is not", bad, &|h| (h.maps[0].subs, h.maps[0].mux) = (vec![0, 0], vec![0, 2]));
    is("a residue there is not", bad, &|h| h.maps[0].subs = vec![1]);
    is("a mapping there is not", bad, &|h| h.modes[0].1 = 1);
    // Three channels take two bits: there is no fourth.
    let mut h = Head { ch: 3, ..good.clone() };
    for steps in [vec![(3, 0)], vec![(0, 3)]] {
        h.maps[0] = Map { steps, mux: vec![0; 3], subs: vec![0] };
        assert_eq!(of(h.ident(), h.setup().bytes()), Err(OpenError::Unsupported(bad)));
    }

    // Every bit of the fixed ones wrong; every length but the right one.
    let whole = good.setup();
    let flip = |at: usize| {
        let mut p = whole.clone();
        p.0[at] = !p.0[at];
        of(good.ident(), p.bytes())
    };
    for at in 0..56 {
        assert_eq!(flip(at), Err(OpenError::Unsupported(bad)), "bit {at}");
    }
    assert_eq!(flip(64), Err(OpenError::Unsupported(bad)), "the first book's mark");
    assert_eq!(flip(whole.0.len() - 1), Err(OpenError::Unsupported(bad)), "the last bit");
    // From the end: mapping (8), transform and window (32) of a mode.
    for back in [10, 40] {
        assert_eq!(flip(whole.0.len() - 1 - back), Err(OpenError::Unsupported(bad)), "bit −{back}");
    }
    let bytes = whole.bytes();
    for n in 0..bytes.len() {
        assert!(of(good.ident(), bytes[..n].to_vec()).is_err(), "{n} bytes");
    }
    // The reserved fields: found by what stands before them.
    let find = |f: &dyn Fn(&mut Head)| {
        let mut h = good.clone();
        f(&mut h);
        let (a, b) = (whole.0.clone(), h.setup().0);
        (0..a.len()).find(|&i| a[i] != b[i]).unwrap()
    };
    let floor = find(&|h| h.floor.1 = Vec::new()) - 16;
    assert_eq!(flip(floor - 14), Err(OpenError::Unsupported(bad)), "a time transform");
    assert_eq!(flip(floor), Err(OpenError::Unsupported(no)), "floor 0");
    assert_eq!(flip(floor + 2), Err(OpenError::Unsupported(bad)), "floor 5");
    // Class 0 with subclasses, chosen by a book that is not there.
    let mut p = whole.clone();
    let subs = floor + 16 + 5 + 4 * (good.floor.1.len() / FLOOR_DIMS) + 3;
    (p.0[subs], p.0[subs + 2 + 7]) = (true, true);
    assert_eq!(of(good.ident(), p.bytes()), Err(OpenError::Unsupported(bad)), "book 130");
    let map = find(&|h| (h.maps[0].subs, h.maps[0].mux) = (vec![0, 0], vec![0, 1]));
    assert_eq!(flip(map - 16), Err(OpenError::Unsupported(bad)), "mapping 1");
    assert_eq!(flip(map + 2), Err(OpenError::Unsupported(bad)), "reserved bits");
    assert_eq!(flip(map + 4 + 8), Err(OpenError::Unsupported(bad)), "floor 1 of 1");

    // A run of codes longer than the book.
    let mut h = good.clone();
    h.books[1] = CodeBook { ordered: true, lens: vec![1, 1], ..h.books[1].clone() };
    let mut p = h.setup();
    let mut b = Put::default();
    h.books[1].write(&mut b);
    let at = p.0.windows(b.0.len()).position(|w| w == b.0).unwrap() + 24 + 16 + 24 + 1 + 5;
    assert!(!p.0[at] && p.0[at + 1], "two of them");
    p.0[at] = true;
    assert_eq!(of(good.ident(), p.bytes()), Err(OpenError::Unsupported(bad)));

    // The identification.
    let ident = |at: usize, v: u8| {
        let mut b = good.ident();
        b[at] = v;
        of(b, bytes.clone())
    };
    let b = good.ident();
    assert_eq!(b.len(), 30);
    for at in 0..11 {
        assert!(ident(at, 0x55).is_err(), "{at}");
    }
    assert_eq!(ident(11, 0), Err(OpenError::Unsupported(bad)), "no channels");
    assert_eq!(ident(11, 9), Err(OpenError::Unsupported(no)), "nine channels");
    for sizes in [0x85, 0xE6, 0x67, 0x00] {
        assert_eq!(ident(28, sizes), Err(OpenError::Unsupported(bad)), "{sizes:x}");
    }
    assert_eq!(ident(29, 0), Err(OpenError::Unsupported(bad)), "the last bit");
    let mut none = b.clone();
    none[12..16].fill(0);
    assert_eq!(of(none, bytes.clone()), Err(OpenError::Unsupported(bad)), "no rate");
    for n in 0..30 {
        assert!(of(b[..n].to_vec(), bytes.clone()).is_err());
    }
}

/// Bug (2026-12-30): a gapless join parsed the setup header three times, 47 ms
/// at 144 MHz with 64 ms of sound at most to play meanwhile: `open` for sizes
/// it threw away, `load_setup` for them again and then for the tables. The
/// inspection judges the header; `open` does not look at it, and the sizes
/// are counted without making the codes.
#[test]
fn regress_open_parsed_the_setup_header_for_nothing() {
    let mut rng = Rng::new(31);
    let vq = CodeBook::flat(2, 64).with(1, -7.0 * STEP, STEP, false, &mut rng);
    let good = Head::new(2, books(vq), res(1));
    let mut bad = good.clone();
    bad.books[1].lens = vec![1, 1, 1];
    for (h, codes) in [(&good, true), (&bad, false)] {
        let packets = [(h.ident(), 0), (b"\x03vorbis".to_vec(), 0), (h.setup().bytes(), 0), (vec![0; 9], 0)];
        let f = ogggen::stream(7, &packets, 3, 4);
        let hint = ContainerInfo::default();
        assert_eq!(VorbisDecoder::inspect(&SliceSource::new(&f), &hint).is_ok(), codes);
        let mut arena = vec![0u8; ARENA_MAX];
        assert!(
            VorbisDecoder::open(&mut SliceSource::new(&f), &mut arena, &hint).is_ok(),
            "not judged again"
        );
        // The same sizes counted as judged.
        let bytes = h.setup().bytes();
        let v = View::new(&bytes, &[]);
        let mut p = Packet::default();
        (p.n, p.len) = (1, bytes.len());
        p.ranges[0] = (0, bytes.len() as u32);
        let id = VorbisDecoder::ident(&SliceSource::new(&f)).unwrap();
        let mut sizes = [Sizes::default(); 2];
        let r = [Pass::Judge, Pass::Count].into_iter().zip(&mut sizes);
        let r: Vec<bool> =
            r.map(|(pass, sz)| setup::setup(&mut Bits::new(v, &p), &id, sz, pass).is_ok()).collect();
        assert_eq!(r, [codes, true]);
        assert_eq!(codes, sizes[0] == sizes[1]);
    }
}

/// Numbers beyond what a sample can be, and beyond what a `f32` can: loud,
/// or nothing, but the blocks after it are as they should be.
#[test]
fn values_out_of_range() {
    let mut rng = Rng::new(27);
    for (min, delta) in [(0.0, 64.0), (-3e30, 2e29)] {
        let loud = CodeBook::flat(2, 64).with(2, min, delta, false, &mut rng);
        let mut h = Head::new(1, books(loud), res(1));
        h.books.push(CodeBook::flat(2, 64).with(1, -7.0 * STEP, STEP, false, &mut rng));
        let mut quiet = res(1);
        quiet.books.iter_mut().flatten().flatten().for_each(|b| *b = 3);
        h.residues.push(quiet);
        h.maps.push(Map { subs: vec![1], ..h.maps[0].clone() });
        h.modes = vec![(true, 0), (true, 1)];
        let (f, want) = h.stream(&[1, 1, 0, 0, 1, 1, 1], usize::MAX, &mut rng);
        let got = play(&f);
        assert_eq!(got.len(), want.len());
        near(&got[..64], &want[..64], "before");
        near(&got[128 * 4..], &want[128 * 4..], "after");
    }
}

/// The header read byte by byte, then seeks before anything was played, one
/// left for another half-way, and every card read failing once.
#[test]
fn seeks_from_an_empty_ring() {
    let mut rng = Rng::new(28);
    let vq = CodeBook::flat(2, 64).with(1, -7.0 * STEP, STEP, false, &mut rng);
    let h = Head::new(2, books(vq), res(1));
    let blocks: Vec<usize> = (0..2000).map(|_| rng.below(3).min(1) as usize).collect();
    let (f, want) = h.stream(&blocks, usize::MAX, &mut rng);
    assert!(f.len() > 100_000);
    let hint = ContainerInfo::default();
    let whole = play(&f);
    near(&whole, &want, "from the start");
    let mut arena = vec![0u8; ARENA_MAX];
    let start = |src: &mut Card<'_>| {
        src.s.seek(0).unwrap();
        loop {
            match VorbisDecoder::inspect(src, &hint) {
                Err(OpenError::NeedData(n)) => {
                    assert!(n > src.available() && n <= MAX_PEEK);
                    src.s.trickle(1);
                }
                r => {
                    r.unwrap();
                    break;
                }
            }
        }
    };
    let seek = |d: &mut VorbisDecoder<'_>, src: &mut Card<'_>, to: u64, steps: usize| {
        for _ in 0..steps {
            match d.seek(src, to)? {
                SeekStep::Done(at) => return Ok::<_, DecodeError>(Some(at)),
                SeekStep::NeedData(n) => {
                    assert!(n > src.available() && !src.at_end());
                    src.s.trickle(500);
                }
            }
        }
        Ok(None)
    };
    let sounds = |d: &mut VorbisDecoder<'_>, src: &mut Card<'_>, at: u64| {
        let mut out = Vec::new();
        while out.len() < 3000 {
            match d.decode(src).unwrap() {
                Step::Pcm(PcmBlock::I16(s)) => out.extend_from_slice(s),
                Step::NeedData(_) => src.s.trickle(500),
                Step::EndOfStream => break,
                s => panic!("{s:?}"),
            }
        }
        let rest = &whole[2 * at as usize..];
        assert!(out[..] == rest[..out.len()] && out.len() >= rest.len().min(3000), "at {at}");
    };
    let end = whole.len() as u64 / 2;
    let mut fail = 0;
    loop {
        let mut src = Card::new(&f, MAX_PEEK + 10);
        start(&mut src);
        let (mut d, _) = VorbisDecoder::open(&mut src, &mut arena, &hint).unwrap();
        // Given up after some steps, then another.
        assert_eq!(seek(&mut d, &mut src, end / 3, 5), Ok(None));
        assert_eq!(seek(&mut d, &mut src, end / 2, 99_999), Ok(Some(end / 2)));
        sounds(&mut d, &mut src, end / 2);
        src.fail = Some(src.seeks + fail);
        match seek(&mut d, &mut src, end / 4 * 3, 99_999) {
            Ok(at) => {
                assert_eq!(at, Some(end / 4 * 3));
                break;
            }
            Err(e) => assert_eq!(e, DecodeError::Source(SourceError::Io)),
        }
        assert_eq!(seek(&mut d, &mut src, end / 4 * 3, 99_999), Ok(Some(end / 4 * 3)));
        sounds(&mut d, &mut src, end / 4 * 3);
        assert_eq!(seek(&mut d, &mut src, 0, 99_999), Ok(Some(0)));
        sounds(&mut d, &mut src, 0);
        fail += 1;
    }
    assert!(fail > 2);
}

/// Files that end before there is sound; a last page that does not say
/// where it ends; the identification not alone on its page.
#[test]
fn odd_files() {
    let mut rng = Rng::new(29);
    let vq = CodeBook::flat(2, 64).with(1, -7.0 * STEP, STEP, false, &mut rng);
    let h = Head::new(1, books(vq), res(1));
    let heads = [(h.ident(), 0), (b"\x03vorbis".to_vec(), 0), (h.setup().bytes(), 0)];
    let hint = ContainerInfo::default();
    let mut arena = vec![0u8; ARENA_MAX];
    let f = ogggen::stream(7, &heads[..2], 2, 4);
    let mut src = SliceSource::new(&f);
    let (mut d, _) = VorbisDecoder::open(&mut src, &mut arena, &hint).unwrap();
    let e = DecodeError::Unsupported(Unsupported::BadHeader);
    assert_eq!(d.seek(&mut src, 9), Err(e));
    assert_eq!(d.decode(&mut src).err(), Some(e));
    // The arena of a smaller file.
    let f = ogggen::stream(7, &heads, 3, 4);
    let plan = VorbisDecoder::inspect(&SliceSource::new(&f), &hint).unwrap();
    for less in (1..plan.arena).step_by(3) {
        let mut arena = vec![0u8; plan.arena - less];
        let mut src = SliceSource::new(&f);
        match VorbisDecoder::open(&mut src, &mut arena, &hint) {
            Err(e) => {
                assert!(matches!(e, OpenError::Unsupported(Unsupported::ArenaTooSmall { .. })), "{e:?}");
            }
            Ok((mut d, _)) => {
                let r = d.decode(&mut src);
                assert!(
                    matches!(r, Err(DecodeError::Unsupported(Unsupported::ArenaTooSmall { .. })))
                        || less < 64 && matches!(r, Ok(Step::EndOfStream)),
                    "{less}: {r:?}"
                );
            }
        }
    }
    // Page 0 with a second packet.
    let (audio, _) = h.packet(1, [true; 2], usize::MAX, &mut rng);
    let lace = |n: usize| [vec![255; n / 255], vec![(n % 255) as u8]].concat();
    let page = |seq: u32, flags: u8, granule: u64, packets: &[&[u8]]| {
        let lacing: Vec<u8> = packets.iter().flat_map(|p| lace(p.len())).collect();
        ogggen::page(7, seq, flags, granule, &lacing, &packets.concat())
    };
    let f = [
        page(0, 2, 0, &[&heads[0].0, &heads[1].0, &heads[2].0, &audio]),
        page(2, 4, u64::MAX, &[&audio, &audio]),
    ]
    .concat();
    assert_eq!(play(&f).len(), 256);
    let mut src = SliceSource::ring(&f, MAX_PEEK + 1);
    src.seek(0).unwrap();
    src.trickle(27 + 9 + 45);
    // Enough for the headers, not for their page.
    let mut waits = 0;
    loop {
        let known = VorbisDecoder::inspect(&src, &hint).is_ok();
        match VorbisDecoder::open(&mut src, &mut arena, &hint) {
            Err(OpenError::NeedData(n)) => {
                assert!(n > src.available());
                waits += u32::from(known);
                src.trickle(1);
            }
            r => {
                assert!(r.is_ok());
                break;
            }
        }
    }
    assert!(waits > 0);
    // A first packet larger than any source shows.
    let f = page(0, 2, 0, &[&vec![1; 40_000]]);
    let mut src = SliceSource::ring(&f, MAX_PEEK + 1);
    src.seek(0).unwrap();
    src.trickle(MAX_PEEK - 100);
    let e = VorbisDecoder::inspect(&src, &hint).map(|_| ());
    assert_eq!(e, Err(OpenError::Unsupported(Unsupported::NotThisFormat)));
}
