//! Identification and setup headers (Vorbis I §4.2, §3, §6–§8), parsed in
//! two passes over the same packet: the first only counts (so the arena
//! need is known exactly), the second fills arena-resident tables.
//!
//! Codebooks keep a binary decode tree (`[u16; 2]` per internal node, leaf
//! = `0x8000 | entry`) and the VQ multiplicands unexpanded: no per-entry
//! value vectors, so a set-up of ~40 books costs ~15–20 KiB.

use bytemuck::{Pod, Zeroable};

use crate::bits::{Bits, ilog};

pub(crate) const MAX_CHANNELS: usize = 8;
pub(crate) const MAX_X: usize = 65;
const LEAF: u16 = 0x8000;
/// Partitions one classification word may stand for (encoders: 8 at most).
const MAX_WORD: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupError {
    Invalid,
    /// Valid but outside what this decoder supports (floor 0, huge books).
    Unsupported,
}

pub(crate) type R<T> = Result<T, SetupError>;

fn check(c: bool) -> R<()> {
    if c { Ok(()) } else { Err(SetupError::Invalid) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ident {
    pub channels: u8,
    pub rate: u32,
    pub bitrate: u32,
    /// log2 of the short and long block sizes.
    pub bs: [u32; 2],
}

pub(crate) fn ident(b: &mut Bits<'_>) -> R<Ident> {
    check(b.read(8) == 1)?;
    for &c in b"vorbis" {
        check(b.read(8) == u32::from(c))?;
    }
    check(b.read(32) == 0)?;
    let channels = b.read(8) as u8;
    let rate = b.read(32);
    let _max = b.read(32);
    let nominal = b.read(32);
    let _min = b.read(32);
    let bs0 = b.read(4);
    let bs1 = b.read(4);
    check(b.bit() && !b.eop)?;
    check(channels > 0 && rate > 0 && (6..=13).contains(&bs0) && (6..=13).contains(&bs1) && bs0 <= bs1)?;
    if usize::from(channels) > MAX_CHANNELS {
        return Err(SetupError::Unsupported);
    }
    Ok(Ident { channels, rate, bitrate: if (nominal as i32) > 0 { nominal } else { 0 }, bs: [bs0, bs1] })
}

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Book {
    pub entries: u32,
    pub nodes: u32,
    pub nnodes: u32,
    /// The only used entry of a one-entry book, else `u32::MAX`.
    pub single: u32,
    pub vals: u32,
    pub nvals: u32,
    pub min: f32,
    pub delta: f32,
    pub dims: u16,
    pub lookup: u8,
    pub seq_p: u8,
}

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Floor1 {
    pub subbooks: [[i16; 8]; 16],
    pub x: [u16; MAX_X],
    pub values: u8,
    pub partitions: u8,
    pub class: [u8; 32],
    pub dims: [u8; 16],
    pub subs: [u8; 16],
    pub master: [u8; 16],
    pub sorted: [u8; MAX_X],
    pub low: [u8; MAX_X],
    pub high: [u8; MAX_X],
    pub multiplier: u8,
    pub _pad: [u8; 2],
}

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Residue {
    pub books: [[i16; 8]; 64],
    pub begin: u32,
    pub end: u32,
    pub psize: u32,
    pub kind: u8,
    pub classes: u8,
    pub classbook: u8,
    pub _pad: u8,
}

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Mapping {
    pub mag: [u8; 16],
    pub ang: [u8; 16],
    pub mux: [u8; MAX_CHANNELS],
    pub floor: [u8; 16],
    pub residue: [u8; 16],
    pub submaps: u8,
    pub steps: u8,
    pub _pad: [u8; 2],
}

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Mode {
    pub long: u8,
    pub mapping: u8,
}

/// What the set-up needs (pass 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sizes {
    /// Used entries per codebook.
    pub used: [u16; 256],
    pub books: usize,
    pub nodes: usize,
    pub vals: usize,
    pub floors: usize,
    pub residues: usize,
    pub mappings: usize,
    pub modes: usize,
    /// Residue classification scratch bytes.
    pub classes: usize,
}

/// The tables (pass 2).
pub(crate) struct Setup<'a> {
    pub books: &'a mut [Book],
    pub nodes: &'a mut [[u16; 2]],
    pub vals: &'a mut [u16],
    pub floors: &'a mut [Floor1],
    pub residues: &'a mut [Residue],
    pub mappings: &'a mut [Mapping],
    pub modes: &'a mut [Mode],
}

fn lookup1_values(entries: u32, dims: u32) -> u32 {
    if dims == 0 {
        return 0;
    }
    // Largest r with r^dims <= entries.
    let mut r = 1u32;
    loop {
        let mut p: u64 = 1;
        for _ in 0..dims {
            p = p.saturating_mul(u64::from(r + 1));
            if p > u64::from(entries) {
                break;
            }
        }
        if p > u64::from(entries) {
            return r;
        }
        r += 1;
    }
}

/// Insert codeword `cw` (MSB first, `len` bits) for `entry` into `tree`.
fn insert(tree: &mut [[u16; 2]], used: &mut usize, cw: u32, len: u32, entry: u32) -> R<()> {
    let mut node = 0usize;
    for i in (0..len).rev() {
        let bit = ((cw >> i) & 1) as usize;
        // (No codeword begins with another: `Assign`.)
        let slot = tree[node][bit];
        if i == 0 {
            tree[node][bit] = LEAF | entry as u16;
            return Ok(());
        }
        if slot == 0 {
            // A tree with holes needs more nodes than one without.
            check(*used < tree.len())?;
            let new = *used;
            *used += 1;
            tree[node][bit] = new as u16;
            node = new;
        } else {
            node = usize::from(slot);
        }
    }
    Ok(())
}

/// Codeword assignment (Vorbis I §3.2.1): each used entry takes the
/// lowest free codeword of its length.
struct Assign {
    avail: [u32; 33],
    first: bool,
}

impl Assign {
    fn new() -> Self {
        Self { avail: [0; 33], first: true }
    }

    /// The next codeword (left-aligned in 32 bits) for length `len`.
    fn next(&mut self, len: u32) -> R<u32> {
        let len = len as usize;
        if self.first {
            self.first = false;
            for i in 1..=len {
                self.avail[i] = if i == 32 { 1 } else { 1u32 << (32 - i) };
            }
            return Ok(0);
        }
        let mut z = len;
        while z > 0 && self.avail[z] == 0 {
            z -= 1;
        }
        check(z > 0)?;
        let res = self.avail[z];
        self.avail[z] = 0;
        let mut y = len;
        while y > z {
            self.avail[y] = res.wrapping_add(if y == 32 { 1 } else { 1u32 << (32 - y) });
            y -= 1;
        }
        Ok(res)
    }
}

impl Default for Sizes {
    fn default() -> Self {
        Self {
            used: [0; 256],
            books: 0,
            nodes: 0,
            vals: 0,
            floors: 0,
            residues: 0,
            mappings: 0,
            modes: 0,
            classes: 0,
        }
    }
}

/// Nodes of a book's tree for `used` entries.
fn tree_nodes(used: u16) -> usize {
    usize::from(used.max(2)) - 1
}

#[inline(never)]
fn floor_order(f: &mut Floor1, n: usize) -> R<()> {
    // Sort at most 65 positions directly in the table. Insertion sort
    // keeps the setup frame small enough for the playback task's stack.
    for (i, &x) in f.x[..n].iter().enumerate() {
        let mut at = i;
        while at > 0 {
            let prev = f.sorted[at - 1];
            let px = f.x[usize::from(prev)];
            check(px != x)?;
            if px < x {
                break;
            }
            f.sorted[at] = prev;
            at -= 1;
        }
        f.sorted[at] = i as u8;
    }

    // Neighbours among the positions already decoded by the floor.
    for i in 2..n {
        let xi = f.x[i];
        let (mut lo, mut hi) = (0usize, 1usize);
        let (mut lx, mut hx) = (0u16, u16::MAX);
        for j in 0..i {
            let xj = f.x[j];
            if xj < xi && xj >= lx {
                lx = xj;
                lo = j;
            }
            if xj > xi && xj <= hx {
                hx = xj;
                hi = j;
            }
        }
        f.low[i] = lo as u8;
        f.high[i] = hi as u8;
    }
    Ok(())
}

/// What [`setup`] reads the header for.
pub(crate) enum Pass<'s, 'a> {
    /// The sizes, and whether the codebooks' lengths make codes (the
    /// inspection).
    Judge,
    /// The sizes only: a `Build` follows, which finds bad lengths itself.
    Count,
    /// The tables, over the same bytes and with the `Sizes` of a pass
    /// before.
    Build(&'s mut Setup<'a>),
}

/// Parse the setup header: `sz` is filled in, or the tables are ([`Pass`]).
///
/// Each table is read by a function with a frame of its own, `sz` is the
/// caller's, and a residue (1 KiB) is written where it stays: this runs at
/// the bottom of the player's deepest path (RAM-1; one frame held it all,
/// 2.5 KiB, below three copies of `Sizes`).
pub(crate) fn setup(b: &mut Bits<'_>, id: &Ident, sz: &mut Sizes, pass: Pass<'_, '_>) -> R<()> {
    let ch = usize::from(id.channels);
    let (mut out, judge) = match pass {
        Pass::Judge => (None, true),
        Pass::Count => (None, false),
        Pass::Build(s) => (Some(s), true),
    };
    check(b.read(8) == 5)?;
    for &c in b"vorbis" {
        check(b.read(8) == u32::from(c))?;
    }
    let out = &mut out;
    sz.books = b.read(8) as usize + 1;
    // Nodes and multiplicands so far.
    let mut at = (0usize, 0usize);
    for bi in 0..sz.books {
        book(b, bi, sz, out, &mut at, judge)?;
    }
    (sz.nodes, sz.vals) = at;
    // Time-domain transforms: placeholders, all zero.
    let n = b.read(6) + 1;
    for _ in 0..n {
        check(b.read(16) == 0)?;
    }
    sz.floors = b.read(6) as usize + 1;
    for fi in 0..sz.floors {
        floor(b, fi, sz.books, out)?;
    }
    sz.residues = b.read(6) as usize + 1;
    for ri in 0..sz.residues {
        residue(b, id, ri, sz, out)?;
    }
    sz.mappings = b.read(6) as usize + 1;
    for mi in 0..sz.mappings {
        let m = mapping(b, ch, sz)?;
        if let Some(o) = out.as_mut() {
            o.mappings[mi] = m;
        }
    }
    sz.modes = b.read(6) as usize + 1;
    for mo in 0..sz.modes {
        let long = b.read(1) as u8;
        check(b.read(16) == 0 && b.read(16) == 0)?;
        let mapping = b.read(8) as u8;
        check(usize::from(mapping) < sz.mappings)?;
        if let Some(o) = out.as_mut() {
            o.modes[mo] = Mode { long, mapping };
        }
    }
    check(b.bit() && !b.eop)
}

/// `i` is one of the `books` codebooks, with a value table if `need_vq`
/// (known in pass 2 only).
fn book_ok(books: usize, out: &Option<&mut Setup<'_>>, i: u32, need_vq: bool) -> R<()> {
    check((i as usize) < books)?;
    if need_vq && let Some(o) = out.as_ref() {
        check(o.books[i as usize].lookup != 0)?;
    }
    Ok(())
}

/// Codebook `bi`; its tree starts at node `at.0`, its values at `at.1`.
#[inline(never)]
fn book(
    b: &mut Bits<'_>,
    bi: usize,
    sz: &mut Sizes,
    out: &mut Option<&mut Setup<'_>>,
    at: &mut (usize, usize),
    judge: bool,
) -> R<()> {
    check(b.read(24) == 0x56_4342)?;
    let dims = b.read(16);
    let entries = b.read(24);
    check(!b.eop)?;
    if entries > 0x7FFF {
        // Leaf indices are 15 bits.
        return Err(SetupError::Unsupported);
    }
    let ordered = b.bit();
    let mut assign = Assign::new();
    let mut used = 0usize;
    let mut single = u32::MAX;
    // (Pass 2 reads the same bytes: what pass 1 found holds.)
    let known = out.as_ref().map(|_| sz.used[bi]);
    let mut tree_used = 1usize;
    let mut emit = |e: u32, len: u32, out: &mut Option<&mut Setup<'_>>| -> R<()> {
        used += 1;
        single = if used == 1 { e } else { u32::MAX };
        if !judge {
            return Ok(());
        }
        let cw = assign.next(len)?;
        if let (Some(o), Some(k)) = (out.as_mut(), known)
            && k > 1
        {
            let tree = &mut o.nodes[at.0..at.0 + tree_nodes(k)];
            insert(tree, &mut tree_used, if len == 32 { cw } else { cw >> (32 - len) }, len, e)?;
        }
        Ok(())
    };
    if ordered {
        let mut len = b.read(5) + 1;
        let mut e = 0u32;
        while e < entries {
            let n = b.read(ilog(entries - e));
            check(e + n <= entries && len <= 32 && !b.eop)?;
            for k in 0..n {
                emit(e + k, len, out)?;
            }
            e += n;
            len += 1;
        }
    } else {
        let sparse = b.bit();
        for e in 0..entries {
            if !sparse || b.bit() {
                let len = b.read(5) + 1;
                emit(e, len, out)?;
            }
            check(!b.eop)?;
        }
    }
    let lookup = b.read(4);
    sz.used[bi] = used as u16;
    let mut book = Book {
        entries,
        nodes: at.0 as u32,
        nnodes: tree_nodes(used as u16) as u32,
        single: if used == 1 { single } else { u32::MAX },
        vals: at.1 as u32,
        nvals: 0,
        min: 0.0,
        delta: 0.0,
        dims: dims as u16,
        lookup: lookup as u8,
        seq_p: 0,
    };
    match lookup {
        0 => {}
        1 | 2 => {
            book.min = b.float32();
            book.delta = b.float32();
            let bits = b.read(4) + 1;
            book.seq_p = u8::from(b.bit());
            let n = if lookup == 1 { lookup1_values(entries, dims) } else { entries.saturating_mul(dims) };
            check(dims > 0 && n <= 1 << 16)?;
            book.nvals = n;
            for i in 0..n as usize {
                let v = b.read(bits);
                if let Some(o) = out.as_mut() {
                    o.vals[at.1 + i] = v as u16;
                }
            }
            check(!b.eop && bits <= 16)?;
            at.1 += n as usize;
        }
        _ => return Err(SetupError::Invalid),
    }
    if let Some(o) = out.as_mut() {
        o.books[bi] = book;
    }
    at.0 += book.nnodes as usize;
    Ok(())
}

/// Floor `fi`.
#[inline(never)]
fn floor(b: &mut Bits<'_>, fi: usize, books: usize, out: &mut Option<&mut Setup<'_>>) -> R<()> {
    match b.read(16) {
        1 => {}
        0 => return Err(SetupError::Unsupported),
        _ => return Err(SetupError::Invalid),
    }
    let mut f = Floor1::zeroed();
    f.partitions = b.read(5) as u8;
    let mut max_class: i32 = -1;
    for i in 0..usize::from(f.partitions) {
        f.class[i] = b.read(4) as u8;
        max_class = max_class.max(i32::from(f.class[i]));
    }
    for c in 0..(max_class + 1) as usize {
        f.dims[c] = b.read(3) as u8 + 1;
        f.subs[c] = b.read(2) as u8;
        if f.subs[c] != 0 {
            f.master[c] = b.read(8) as u8;
            book_ok(books, out, u32::from(f.master[c]), false)?;
        }
        for j in 0..(1usize << f.subs[c]) {
            let v = b.read(8) as i16 - 1;
            if v >= 0 {
                book_ok(books, out, v as u32, false)?;
            }
            f.subbooks[c][j] = v;
        }
    }
    f.multiplier = b.read(2) as u8 + 1;
    let rbits = b.read(4);
    f.x[0] = 0;
    f.x[1] = (1u32 << rbits) as u16;
    let mut n = 2usize;
    for i in 0..usize::from(f.partitions) {
        let c = usize::from(f.class[i]);
        for _ in 0..f.dims[c] {
            check(n < MAX_X)?;
            f.x[n] = b.read(rbits) as u16;
            n += 1;
        }
    }
    check(!b.eop)?;
    f.values = n as u8;
    floor_order(&mut f, n)?;
    if let Some(o) = out.as_mut() {
        o.floors[fi] = f;
    }
    Ok(())
}

/// Residue `ri`, written into its table as it is read.
#[inline(never)]
fn residue(
    b: &mut Bits<'_>,
    id: &Ident,
    ri: usize,
    sz: &mut Sizes,
    out: &mut Option<&mut Setup<'_>>,
) -> R<()> {
    let books = sz.books;
    let kind = b.read(16);
    check(kind <= 2)?;
    let (begin, end, psize) = (b.read(24), b.read(24), b.read(24) + 1);
    let classes = b.read(6) as u8 + 1;
    let classbook = b.read(8) as u8;
    book_ok(books, out, u32::from(classbook), false)?;
    let mut cascade = [0u8; 64];
    for c in cascade.iter_mut().take(usize::from(classes)) {
        let low = b.read(3) as u8;
        let high = if b.bit() { b.read(5) as u8 } else { 0 };
        *c = (high << 3) | low;
    }
    if let Some(o) = out.as_mut() {
        let r = &mut o.residues[ri];
        bytemuck::bytes_of_mut(r).fill(0);
        (r.begin, r.end, r.psize) = (begin, end, psize);
        (r.kind, r.classes, r.classbook) = (kind as u8, classes, classbook);
    }
    for (c, &cas) in cascade.iter().enumerate().take(usize::from(classes)) {
        for j in 0..8 {
            let v = if cas & (1 << j) != 0 {
                let v = b.read(8);
                book_ok(books, out, v, true)?;
                v as i16
            } else {
                -1
            };
            if let Some(o) = out.as_mut() {
                o.residues[ri].books[c][j] = v;
            }
        }
    }
    check(!b.eop)?;
    // Classification scratch: one entry per partition per vector.
    let ch = usize::from(id.channels);
    let half_long = 1usize << (id.bs[1] - 1);
    let vec_len = if kind == 2 { half_long * ch } else { half_long };
    let end = (end as usize).min(vec_len);
    let begin = (begin as usize).min(end);
    let parts = (end - begin) / psize as usize + MAX_WORD;
    let vectors = if kind == 2 { 1 } else { ch };
    sz.classes = sz.classes.max(parts * vectors);
    if let Some(o) = out.as_mut() {
        check((1..=MAX_WORD).contains(&usize::from(o.books[usize::from(classbook)].dims)))?;
    }
    Ok(())
}

/// One mapping.
#[inline(never)]
fn mapping(b: &mut Bits<'_>, ch: usize, sz: &Sizes) -> R<Mapping> {
    check(b.read(16) == 0)?;
    let mut m = Mapping::zeroed();
    m.submaps = if b.bit() { b.read(4) as u8 + 1 } else { 1 };
    if b.bit() {
        let steps = b.read(8) as usize + 1;
        if steps > m.mag.len() {
            return Err(SetupError::Unsupported);
        }
        m.steps = steps as u8;
        let bits = ilog(ch as u32 - 1);
        for s in 0..steps {
            m.mag[s] = b.read(bits) as u8;
            m.ang[s] = b.read(bits) as u8;
            check(m.mag[s] != m.ang[s] && usize::from(m.mag[s]) < ch && usize::from(m.ang[s]) < ch)?;
        }
    }
    check(b.read(2) == 0)?;
    if m.submaps > 1 {
        for c in 0..ch {
            m.mux[c] = b.read(4) as u8;
            check(m.mux[c] < m.submaps)?;
        }
    }
    for s in 0..usize::from(m.submaps) {
        let _time = b.read(8);
        m.floor[s] = b.read(8) as u8;
        m.residue[s] = b.read(8) as u8;
        check(usize::from(m.floor[s]) < sz.floors && usize::from(m.residue[s]) < sz.residues)?;
    }
    Ok(m)
}

impl Book {
    /// Decode one entry number; `None` on an invalid code or end of packet.
    #[inline]
    pub(crate) fn decode(&self, nodes: &[[u16; 2]], b: &mut Bits<'_>) -> Option<u32> {
        if self.single != u32::MAX {
            b.read(1);
            return (!b.eop).then_some(self.single);
        }
        let tree = nodes.get(self.nodes as usize..(self.nodes + self.nnodes) as usize)?;
        let mut node = 0usize;
        // No code is longer than 32 bits.
        if let Some(mut w) = b.peek32() {
            for n in 1..=32 {
                let child = tree.get(node)?[(w & 1) as usize];
                w >>= 1;
                if child == 0 || child & LEAF != 0 {
                    b.skip(n);
                }
                if child == 0 {
                    break;
                }
                if child & LEAF != 0 {
                    return Some(u32::from(child & !LEAF));
                }
                node = usize::from(child);
            }
            return None;
        }
        for _ in 0..32 {
            let child = tree.get(node)?[usize::from(b.bit())];
            if b.eop || child == 0 {
                return None;
            }
            if child & LEAF != 0 {
                return Some(u32::from(child & !LEAF));
            }
            node = usize::from(child);
        }
        None
    }

    /// [`decode`](Self::decode) and [`vq`](Self::vq) for a partition of two
    /// interleaved channels, a whole number of entries of even length: `l`
    /// and `r` hold as many samples of it. `None`: invalid code or end of
    /// packet.
    #[inline(never)]
    pub(crate) fn add_pairs(
        &self,
        nodes: &[[u16; 2]],
        vals: &[u16],
        b: &mut Bits<'_>,
        l: &mut [f32],
        r: &mut [f32],
    ) -> Option<()> {
        let v = vals.get(self.vals as usize..(self.vals + self.nvals) as usize).unwrap_or(&[]);
        let (n, dims) = (self.nvals.max(1), usize::from(self.dims).max(2));
        let (delta, min) = (self.delta, self.min);
        for (l, r) in l.chunks_exact_mut(dims / 2).zip(r.chunks_exact_mut(dims / 2)) {
            let mut e = self.decode(nodes, b)?;
            let at = e as usize * dims;
            let mut digit = || {
                let rest = e / n;
                let x = v.get((e - rest * n) as usize).copied();
                e = rest;
                x
            };
            if self.lookup == 1 {
                for (l, r) in l.iter_mut().zip(r) {
                    if let Some(x) = digit() {
                        *l += f32::from(x) * delta + min;
                    }
                    if let Some(x) = digit() {
                        *r += f32::from(x) * delta + min;
                    }
                }
            } else {
                let v = v.get(at..).unwrap_or(&[]).as_chunks::<2>().0;
                for ((l, r), x) in l.iter_mut().zip(r).zip(v) {
                    *l += f32::from(x[0]) * delta + min;
                    *r += f32::from(x[1]) * delta + min;
                }
            }
        }
        Some(())
    }

    /// Whether [`add_pairs`](Self::add_pairs) does a partition of `len`.
    #[inline]
    pub(crate) fn pairs(&self, len: usize) -> bool {
        let dims = usize::from(self.dims);
        dims >= 2 && dims.is_multiple_of(2) && len.is_multiple_of(dims) && self.seq_p == 0
    }

    /// Call `f(j, value)` for each of the `dims` components of VQ entry `e`.
    #[inline]
    pub(crate) fn vq(&self, vals: &[u16], e: u32, mut f: impl FnMut(usize, f32)) {
        let Some(v) = vals.get(self.vals as usize..(self.vals + self.nvals) as usize) else { return };
        let mut last = 0.0f32;
        if self.lookup == 1 {
            // The digits of `e` to the base `n`, the lowest first.
            let n = self.nvals.max(1);
            let mut e = e;
            for j in 0..usize::from(self.dims) {
                let rest = e / n;
                let x = f32::from(v[(e - rest * n) as usize]) * self.delta + self.min + last;
                if self.seq_p != 0 {
                    last = x;
                }
                f(j, x);
                e = rest;
            }
        } else {
            let base = e as usize * usize::from(self.dims);
            for j in 0..usize::from(self.dims) {
                let x = f32::from(v.get(base + j).copied().unwrap_or(0)) * self.delta + self.min + last;
                if self.seq_p != 0 {
                    last = x;
                }
                f(j, x);
            }
        }
    }
}
