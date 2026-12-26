//! The small picture a camera puts into a photo's EXIF block (AU-14b, 05
//! §7.6): about 160 × 120 pixels near the start of the file, so a thumbnail
//! costs a few KB of reading instead of the whole photo.
//!
//! It is used only when it matches the photo ([`find`]): the same shape
//! (cameras put a 3:2 photo into a 4:3 thumbnail with black bars, and an
//! editor that crops a photo may keep the old one), the size the EXIF block
//! gives for the photo is the photo's, and at least as large as the cell it
//! is for. Written from the EXIF 2.3 and TIFF 6.0 specifications.
//!
//! Everything is read through [`CacheFile::read_at`] in small pieces with
//! every offset checked against the block it lies in; the number of reads is
//! bounded.

use crate::Orient;
use crate::thumb::CacheFile;

/// A JPEG inside the photo's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thumb {
    pub off: u32,
    pub len: u32,
    /// Its own size (stored, before `orient`).
    pub width: u16,
    pub height: u16,
    /// The photo's size and orientation; the thumbnail is stored the same
    /// way round and carries no orientation of its own.
    pub full_width: u16,
    pub full_height: u16,
    pub orient: Orient,
}

/// Segments looked at before giving up.
const SEGMENTS: usize = 48;
/// Entries read of one directory.
const ENTRIES: u32 = 96;

/// What a walk over a JPEG's segments found.
#[derive(Default)]
struct Walk {
    /// Start and end of the TIFF structure in the first EXIF block.
    tiff: Option<(u32, u32)>,
    /// Width and height.
    size: Option<(u16, u16)>,
}

fn walk<F: CacheFile>(f: &mut F, start: u32, end: u32) -> Result<Walk, F::Error> {
    let mut w = Walk::default();
    let mut b = [0u8; 10];
    if f.read_at(start, &mut b[..2])? < 2 || b[..2] != [0xFF, 0xD8] {
        return Ok(w);
    }
    let mut at = start.saturating_add(2);
    for _ in 0..SEGMENTS {
        if at >= end || f.read_at(at, &mut b)? < b.len() || b[0] != 0xFF {
            break;
        }
        if b[1] == 0xFF {
            // A fill byte.
            at += 1;
            continue;
        }
        let len = u32::from(u16::from_be_bytes([b[2], b[3]]));
        let next = at.saturating_add(2 + len);
        match b[1] {
            0xC0..=0xCF if !matches!(b[1], 0xC4 | 0xC8 | 0xCC) => {
                w.size = Some((u16::from_be_bytes([b[7], b[8]]), u16::from_be_bytes([b[5], b[6]])));
                break;
            }
            0xE1 if w.tiff.is_none() && &b[4..10] == b"Exif\0\0" => {
                w.tiff = Some((at + 10, next.min(end)));
            }
            // The picture's data begins, or no segment at all.
            0xD8..=0xDA | 0x00 => break,
            _ if len < 2 => break,
            _ => {}
        }
        at = next;
    }
    Ok(w)
}

/// A TIFF structure in the file.
struct Tiff<'a, F> {
    f: &'a mut F,
    start: u32,
    end: u32,
    le: bool,
}

impl<F: CacheFile> Tiff<'_, F> {
    fn bytes<const N: usize>(&mut self, off: u32) -> Result<Option<[u8; N]>, F::Error> {
        let mut b = [0u8; N];
        let Some(at) = self.start.checked_add(off) else { return Ok(None) };
        if at.checked_add(N as u32).is_none_or(|e| e > self.end) || self.f.read_at(at, &mut b)? < N {
            return Ok(None);
        }
        Ok(Some(b))
    }

    fn u16(&self, b: &[u8]) -> u32 {
        let b = [b[0], b[1]];
        u32::from(if self.le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }

    fn u32(&self, b: &[u8]) -> u32 {
        let b = [b[0], b[1], b[2], b[3]];
        if self.le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
    }

    /// Each entry's tag and value (a SHORT or a LONG) of the directory at
    /// `off`; answers the next directory's offset (0: none).
    fn dir(&mut self, off: u32, mut each: impl FnMut(u32, u32)) -> Result<u32, F::Error> {
        let Some(n) = self.bytes::<2>(off)? else { return Ok(0) };
        let n = self.u16(&n);
        for i in 0..n.min(ENTRIES) {
            let Some(e) = off.checked_add(2 + 12 * i) else { return Ok(0) };
            let Some(e) = self.bytes::<12>(e)? else { return Ok(0) };
            let v = if self.u16(&e[2..]) == 3 { self.u16(&e[8..]) } else { self.u32(&e[8..]) };
            each(self.u16(&e), v);
        }
        let Some(next) = off.checked_add(2 + 12 * n) else { return Ok(0) };
        Ok(self.bytes::<4>(next)?.map_or(0, |b| self.u32(&b)))
    }
}

/// Whether a `w` × `h` picture has the shape of a `fw` × `fh` one, within
/// the rounding of the smaller one's sides.
fn same_shape(w: u32, h: u32, fw: u32, fh: u32) -> bool {
    // |w/h - fw/fh| within one and a half pixels of either side.
    let (a, b) = (u64::from(w) * u64::from(fh), u64::from(h) * u64::from(fw));
    2 * a.abs_diff(b) <= 3 * u64::from(fw.max(fh))
}

/// The thumbnail in the photo `f` of `size` bytes, if it has one that
/// matches and is at least `min` pixels (shown, after the orientation).
pub fn find<F: CacheFile>(f: &mut F, size: u32, min: (u16, u16)) -> Result<Option<Thumb>, F::Error> {
    let w = walk(f, 0, size)?;
    let (Some((start, end)), Some((fw, fh))) = (w.tiff, w.size) else { return Ok(None) };
    let mut t = Tiff { f, start, end, le: true };
    let Some(head) = t.bytes::<8>(0)? else { return Ok(None) };
    t.le = match &head[..4] {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return Ok(None),
    };
    let (mut orient, mut exif) = (1, 0);
    let first = t.u32(&head[4..]);
    let next = t.dir(first, |tag, v| match tag {
        0x0112 => orient = v,
        0x8769 => exif = v,
        _ => {}
    })?;
    if next == 0 || next == first {
        return Ok(None);
    }
    // The photo's size as the camera wrote it: another one after an edit.
    let (mut ew, mut eh) = (0, 0);
    if exif != 0 {
        t.dir(exif, |tag, v| match tag {
            0xA002 => ew = v,
            0xA003 => eh = v,
            _ => {}
        })?;
    }
    if ew != 0 && eh != 0 && (ew, eh) != (u32::from(fw), u32::from(fh)) {
        return Ok(None);
    }
    let (mut kind, mut off, mut len) = (6, 0, 0);
    t.dir(next, |tag, v| match tag {
        0x0103 => kind = v,
        0x0201 => off = v,
        0x0202 => len = v,
        _ => {}
    })?;
    let Some(at) = start.checked_add(off) else { return Ok(None) };
    let Some(last) = at.checked_add(len) else { return Ok(None) };
    if kind != 6 || off < 8 || len < 4 || last > end {
        return Ok(None);
    }
    let Some((tw, th)) = walk(f, at, last)?.size else { return Ok(None) };
    let orient = Orient::from_exif(u16::try_from(orient).unwrap_or(1));
    let (sw, sh) = orient.size(u32::from(tw), u32::from(th));
    if tw == 0
        || th == 0
        || fw == 0
        || fh == 0
        || sw < u32::from(min.0)
        || sh < u32::from(min.1)
        || !same_shape(u32::from(tw), u32::from(th), u32::from(fw), u32::from(fh))
    {
        return Ok(None);
    }
    Ok(Some(Thumb { off: at, len, width: tw, height: th, full_width: fw, full_height: fh, orient }))
}
