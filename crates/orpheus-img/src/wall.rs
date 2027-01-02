//! The wallpaper's file (AU-14b, 05 §7.6): one 128 × 128 RGB565 picture,
//! kept in `/.orpheus` (not in the cache: the photo it was made from may be
//! gone, and Clear caches must not take it).
//!
//! ## Format (`YWP1`, little-endian)
//!
//! Two slots of 33,280 bytes: a 512-byte header sector, then the pixels, rows
//! top first. Header: magic `YWP1`, a number that grows with every picture
//! stored (u32), width and height (u16 each), CRC-32 of these 12 bytes; the
//! rest of the sector is not looked at.
//!
//! The slot with the higher number is the wallpaper. A new picture goes into
//! the other slot ([`begin`]) and its header is written after the pixels are
//! on the card ([`commit`], with a flush before and after): a power cut at any
//! point leaves the old wallpaper or the new one.

use crate::thumb::{CacheFile, crc32};

/// Its place on the card.
pub const PATH: &str = "/.orpheus/wallpaper.ywp";
pub const SIDE: usize = 128;

const HEAD: u32 = 512;
const SLOT: u32 = HEAD + 2 * (SIDE * SIDE) as u32;
/// Size of the file with both slots written.
pub const FILE_LEN: u32 = 2 * SLOT;

/// A slot with a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    index: u8,
    seq: u32,
}

/// Pixels written, the header not yet ([`commit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct Pending(Slot);

fn header(seq: u32) -> [u8; 16] {
    let mut h = [0u8; 16];
    h[..4].copy_from_slice(b"YWP1");
    h[4..8].copy_from_slice(&seq.to_le_bytes());
    h[8..10].copy_from_slice(&(SIDE as u16).to_le_bytes());
    h[10..12].copy_from_slice(&(SIDE as u16).to_le_bytes());
    let c = crc32(0, &h[..12]);
    h[12..].copy_from_slice(&c.to_le_bytes());
    h
}

/// The wallpaper, if the file holds one.
pub fn current<F: CacheFile>(f: &mut F) -> Result<Option<Slot>, F::Error> {
    let mut best: Option<Slot> = None;
    for index in 0..2u8 {
        let mut h = [0u8; 16];
        if f.read_at(u32::from(index) * SLOT, &mut h)? < h.len() {
            continue;
        }
        let seq = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
        // Numbers wrap round: the later of two is less than half way ahead.
        if h == header(seq) && best.is_none_or(|b| seq.wrapping_sub(b.seq) < 1 << 31) {
            best = Some(Slot { index, seq });
        }
    }
    Ok(best)
}

/// Copy the wallpaper's columns `x..x + w` and rows `y..y + h` into `out`
/// (rows of `stride` pixels), each pixel through `map` (the theme's dimming).
/// False if the box does not lie in the picture or the file ends early.
#[allow(clippy::too_many_arguments)]
pub fn show<F: CacheFile>(
    f: &mut F,
    s: Slot,
    (x, y, w, h): (usize, usize, usize, usize),
    out: &mut [u16],
    stride: usize,
    map: impl Fn(u16) -> u16,
) -> Result<bool, F::Error> {
    if x + w > SIDE || y + h > SIDE || w == 0 || h == 0 || stride < w || out.len() < (h - 1) * stride + w {
        return Ok(false);
    }
    let mut buf = [0u8; 2 * SIDE];
    for row in 0..h {
        let at = u32::from(s.index) * SLOT + HEAD + 2 * ((y + row) * SIDE + x) as u32;
        let b = &mut buf[..2 * w];
        if f.read_at(at, b)? < b.len() {
            return Ok(false);
        }
        let line = &mut out[row * stride..row * stride + w];
        for (p, c) in line.iter_mut().zip(b.chunks_exact(2)) {
            *p = map(u16::from_le_bytes([c[0], c[1]]));
        }
    }
    Ok(true)
}

/// Write `px` (128 × 128) into the slot that is not the wallpaper's. Then
/// flush, [`commit`], flush. `None`: `px` has another size.
pub fn begin<F: CacheFile>(f: &mut F, px: &[u16]) -> Result<Option<Pending>, F::Error> {
    if px.len() != SIDE * SIDE {
        return Ok(None);
    }
    let (p, mut at) = (start(f)?, 0);
    while !fill(f, p, px, &mut at)? {}
    Ok(Some(p))
}

/// [`begin`] in pieces, for the card task, which cannot rest inside a call
/// (REST-1): the slot, then [`fill`] until it says that all is written.
pub fn start<F: CacheFile>(f: &mut F) -> Result<Pending, F::Error> {
    let cur = current(f)?;
    let (index, seq) = cur.map_or((0, 1), |c| (1 - c.index, c.seq.wrapping_add(1)));
    let base = u32::from(index) * SLOT;
    // Nothing in this slot from here on (it also makes the file long enough
    // for a write after it).
    f.write_at(base, &[0; 16])?;
    let mut at = base + 16;
    for _ in 0..(HEAD as usize - 16) / 16 {
        f.write_at(at, &[0; 16])?;
        at += 16;
    }
    Ok(Pending(Slot { index, seq }))
}

/// The next [`thumb::STEP`](crate::thumb::STEP) bytes of `px` into `p`'s
/// slot, from pixel `from`, which moves on; true once all are written.
pub fn fill<F: CacheFile>(f: &mut F, p: Pending, px: &[u16], from: &mut usize) -> Result<bool, F::Error> {
    let to = px.len().min(*from + crate::thumb::STEP / 2);
    let mut at = u32::from(p.0.index) * SLOT + HEAD + 2 * *from as u32;
    let mut buf = [0u8; 256];
    for c in px.get(*from..to).unwrap_or_default().chunks(buf.len() / 2) {
        for (d, p) in buf.chunks_exact_mut(2).zip(c) {
            d.copy_from_slice(&p.to_le_bytes());
        }
        f.write_at(at, &buf[..2 * c.len()])?;
        at += 2 * c.len() as u32;
    }
    *from = to;
    Ok(to >= px.len())
}

/// The pixels are on the card: they are the wallpaper now.
pub fn commit<F: CacheFile>(f: &mut F, p: Pending) -> Result<(), F::Error> {
    f.write_at(u32::from(p.0.index) * SLOT, &header(p.0.seq))
}
