//! Thumbnail cache files: small fixed-size RGB565 pictures kept on the card
//! so lists of pictures and album art draw without decoding (04 §4.4, §7;
//! 05 §7.6).
//!
//! Thumbnails are grouped into bucket files so the card does not fill with
//! tiny files (each FAT file costs a whole cluster). A key picks its bucket
//! by hash; a bucket holds a fixed number of slots and replaces the oldest
//! slot (round robin) when full. Everything is disposable: a bucket that
//! does not parse is rewritten from scratch.
//!
//! ## Bucket file format (`YTC1`, little-endian)
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 4 | magic `YTC1` |
//! | 4 | 1, 1 | thumbnail width, height |
//! | 6 | 2 | slots `N` |
//! | 8 | 2 | next slot to replace |
//! | 10 | 18 | reserved (0) |
//! | 28 | 4 | CRC-32 of bytes 0–27 |
//! | 32 | `48 × N` | index entries |
//! | `32 + 48N` | `2wh × N` | pixel slots, RGB565 little-endian, rows top first |
//!
//! Index entry (48 bytes): the 36-byte [`ThumbKey`], original width and
//! height (u16 each, saturated), flags (bit 7 used, bit 6 set with a width
//! of 0: there is no picture, bit 0 approximate decode), 3 reserved bytes, CRC-32 of the slot's pixel bytes. A slot is
//! written before its entry, so a write cut short leaves a CRC mismatch,
//! which reads as a miss.
//!
//! The key is the file's locator (04 §6.3, 16 bytes), its size and
//! modification time (a changed file misses), the part of the file (byte
//! offset of an embedded picture, 0 for a picture file), the thumbnail
//! size and the user rotation.

use crate::scale::Layout;
use crate::{Fit, Flow, Frame, Orient, Placement, RowSink, Scaler, Target};

/// One cache kind: where its buckets live and the thumbnail geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheKind {
    /// Directory on the card (inside `/.orpheus/`).
    pub dir: &'static str,
    /// File name prefix letter.
    pub prefix: u8,
    pub w: u8,
    pub h: u8,
    pub buckets: u16,
    pub slots: u16,
}

/// Picture browser cells (05 §7.6: 3 × 3 grid of 40 × 30 cells).
pub const THUMBS: CacheKind =
    CacheKind { dir: "/.orpheus/cache/thumbs", prefix: b'T', w: 40, h: 30, buckets: 64, slots: 64 };
/// Album art in Now Playing's Standard view (05 §7.1; the UI draws it at
/// 52 × 52, `orpheus_apps::services::ArtSize::Small`).
pub const ART: CacheKind =
    CacheKind { dir: "/.orpheus/cache/art", prefix: b'A', w: 52, h: 52, buckets: 64, slots: 32 };
/// Album art for Now Playing's Big art view (full screen, 128 × 128):
/// at most 256 KiB per bucket file.
pub const ART_BIG: CacheKind =
    CacheKind { dir: "/.orpheus/cache/art", prefix: b'B', w: 128, h: 128, buckets: 32, slots: 8 };
/// What the viewer showed of a whole picture (05 §7.6), for a slideshow
/// while music has the decoder's memory. At most 64 files of 262,560 bytes;
/// the oldest of a full file is forgotten.
pub const VIEWS: CacheKind =
    CacheKind { dir: "/.orpheus/cache/thumbs", prefix: b'V', w: 128, h: 128, buckets: 64, slots: 8 };
/// The rotation chosen for a picture in the viewer (05 §7.6): one "pixel",
/// the quarter turns, under the picture's key with `rotation` 1. At most
/// 16 files of 3,232 bytes; the oldest of a full file is forgotten.
pub const TURNS: CacheKind =
    CacheKind { dir: "/.orpheus/cache/thumbs", prefix: b'R', w: 1, h: 1, buckets: 16, slots: 64 };

const MAGIC: &[u8; 4] = b"YTC1";
const HEADER: u32 = 32;
const ENTRY: u32 = 48;
const KEY_LEN: usize = 36;
const USED: u8 = 0x80;
/// The entry records that there is no picture (0 × 0), found out since
/// 2026-12-26. Without it such an entry counts as not there: before, good
/// pictures were given up (their file was not read from its start).
const NONE: u8 = 0x40;

/// A key's slot and index entry if present, and the first free slot.
type Found = (Option<(u16, [u8; ENTRY as usize])>, Option<u16>);

/// What identifies a thumbnail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThumbKey {
    /// File locator (volume serial, parent cluster, entry position, name
    /// hash).
    pub locator: [u8; 16],
    pub file_size: u64,
    /// FAT/exFAT modification timestamp.
    pub mtime: u32,
    /// Offset of an embedded picture in the file, 0 for a picture file.
    pub part: u32,
    pub w: u8,
    pub h: u8,
    /// User rotation as an EXIF orientation value (1 = none).
    pub rotation: u8,
    pub reserved: u8,
}

impl ThumbKey {
    #[must_use]
    pub fn to_bytes(&self) -> [u8; KEY_LEN] {
        let mut b = [0u8; KEY_LEN];
        b[..16].copy_from_slice(&self.locator);
        b[16..24].copy_from_slice(&self.file_size.to_le_bytes());
        b[24..28].copy_from_slice(&self.mtime.to_le_bytes());
        b[28..32].copy_from_slice(&self.part.to_le_bytes());
        b[32] = self.w;
        b[33] = self.h;
        b[34] = self.rotation;
        b[35] = self.reserved;
        b
    }
}

/// The thumbnail (`w` × `h`, cropped to fill it) of a picture that is on the
/// screen: at `at` in `view`, whole and turned as it is to be seen. `None`
/// when it is smaller there than the thumbnail, or `work`
/// ([`Scaler::need_words`]) is too short. For pictures that take long to
/// decode a second time.
pub fn from_view<'p>(
    view: &[u16],
    stride: usize,
    at: &Layout,
    work: &mut [u32],
    px: &'p mut [u16],
    (w, h): (u16, u16),
) -> Option<&'p [u16]> {
    let (vw, vh) = (at.ow as usize, at.oh as usize);
    let mut row = [[0u8; 3]; 128];
    if vw < usize::from(w) || vh < usize::from(h) || vw > row.len() {
        return None;
    }
    let p = Placement { fit: Fit::Cover, ..Placement::fit(w, h) };
    let t = Target { buf: &mut *px, stride: usize::from(w), x: 0, y: 0 };
    let mut s = Scaler::new(work, p, t).ok()?;
    s.begin(&Frame {
        first_col: 0,
        width: at.ow,
        height: at.oh,
        full_width: at.ow,
        full_height: at.oh,
        orient: Orient::NORMAL,
        bottom_up: false,
        approximate: false,
    });
    for y in 0..vh {
        let from = (at.dy as usize + y) * stride + at.dx as usize;
        for (c, &v) in row.iter_mut().zip(view.get(from..from + vw)?) {
            let (r, g, b) = ((v >> 11) as u8, (v >> 5 & 63) as u8, (v & 31) as u8);
            *c = [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2];
        }
        if s.row(y as u32, &row[..vw]) == Flow::Stop {
            break;
        }
    }
    s.complete().then_some(px)
}

/// What is stored with a thumbnail besides its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThumbMeta {
    /// Size of the original picture (saturated to 65535).
    pub orig_w: u16,
    pub orig_h: u16,
    /// Decoded at reduced detail (progressive DC only and the like).
    pub approximate: bool,
}

impl ThumbMeta {
    /// No thumbnail because it would take too long, not because the picture
    /// is damaged.
    pub const SLOW: ThumbMeta = ThumbMeta { orig_w: 0, orig_h: 0, approximate: true };
}

/// A bucket file, opened (and created if missing) by the caller.
pub trait CacheFile {
    type Error;
    /// Read at `off`; returns the bytes read (fewer at the end of the file).
    fn read_at(&mut self, off: u32, buf: &mut [u8]) -> Result<usize, Self::Error>;
    /// Write at `off`, extending the file as needed.
    fn write_at(&mut self, off: u32, data: &[u8]) -> Result<(), Self::Error>;
}

/// A thumbnail found and being read in parts ([`CacheKind::begin`],
/// [`CacheKind::read_part`]): kept between the parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    slot: u16,
    /// Pixels read so far.
    px: u16,
    crc: u32,
    /// The stored CRC of all of them.
    want: u32,
    meta: ThumbMeta,
}

/// What [`CacheKind::read_part`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Pixels are left.
    More,
    /// All read and right.
    Done(ThumbMeta),
    /// Torn or damaged: a miss (the box holds some of its bytes).
    Bad,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheError<E> {
    Io(E),
    /// The pixel buffer does not have `w × h` pixels.
    Size,
}

/// CRC-32 (IEEE, reflected), nibble table.
#[must_use]
pub fn crc32(mut crc: u32, data: &[u8]) -> u32 {
    const T: [u32; 16] = [
        0x0000_0000,
        0x1DB7_1064,
        0x3B6E_20C8,
        0x26D9_30AC,
        0x76DC_4190,
        0x6B6B_51F4,
        0x4DB2_6158,
        0x5005_713C,
        0xEDB8_8320,
        0xF00F_9344,
        0xD6D6_A3E8,
        0xCB61_B38C,
        0x9B64_C2B0,
        0x86D3_D2D4,
        0xA00A_E278,
        0xBDBD_F21C,
    ];
    crc = !crc;
    for &b in data {
        crc = (crc >> 4) ^ T[((crc ^ u32::from(b)) & 15) as usize];
        crc = (crc >> 4) ^ T[((crc ^ (u32::from(b) >> 4)) & 15) as usize];
    }
    !crc
}

fn meta_of(e: &[u8; ENTRY as usize]) -> ThumbMeta {
    ThumbMeta {
        orig_w: u16::from_le_bytes([e[36], e[37]]),
        orig_h: u16::from_le_bytes([e[38], e[39]]),
        approximate: e[40] & 1 != 0,
    }
}

impl CacheKind {
    fn slot_bytes(&self) -> u32 {
        2 * u32::from(self.w) * u32::from(self.h)
    }

    fn slot_off(&self, i: u16) -> u32 {
        HEADER + ENTRY * u32::from(self.slots) + u32::from(i) * self.slot_bytes()
    }

    /// The bucket a key lives in.
    #[must_use]
    pub fn bucket(&self, key: &ThumbKey) -> u16 {
        // FNV-1a.
        let mut h: u32 = 0x811C_9DC5;
        for b in key.to_bytes() {
            h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
        }
        (h % u32::from(self.buckets.max(1))) as u16
    }

    /// The bucket's file name (8.3: `T03F.YTC`), inside [`CacheKind::dir`].
    #[must_use]
    pub fn file_name(&self, bucket: u16) -> [u8; 8] {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut n = *b"X000.YTC";
        n[0] = self.prefix;
        n[1] = HEX[usize::from((bucket >> 8) & 15)];
        n[2] = HEX[usize::from((bucket >> 4) & 15)];
        n[3] = HEX[usize::from(bucket & 15)];
        n
    }

    fn header(&self, next: u16) -> [u8; HEADER as usize] {
        let mut h = [0u8; HEADER as usize];
        h[..4].copy_from_slice(MAGIC);
        h[4] = self.w;
        h[5] = self.h;
        h[6..8].copy_from_slice(&self.slots.to_le_bytes());
        h[8..10].copy_from_slice(&next.to_le_bytes());
        let c = crc32(0, &h[..28]);
        h[28..].copy_from_slice(&c.to_le_bytes());
        h
    }

    /// The header's replacement cursor if the file is a valid bucket of
    /// this kind.
    fn read_header<F: CacheFile>(&self, f: &mut F) -> Result<Option<u16>, CacheError<F::Error>> {
        let mut h = [0u8; HEADER as usize];
        let n = f.read_at(0, &mut h).map_err(CacheError::Io)?;
        if n < h.len() || &h[..4] != MAGIC || h[4] != self.w || h[5] != self.h {
            return Ok(None);
        }
        if u16::from_le_bytes([h[6], h[7]]) != self.slots
            || crc32(0, &h[..28]) != u32::from_le_bytes([h[28], h[29], h[30], h[31]])
        {
            return Ok(None);
        }
        Ok(Some(u16::from_le_bytes([h[8], h[9]]) % self.slots.max(1)))
    }

    /// Find `key`: its slot and entry, and the first free slot.
    fn find<F: CacheFile>(&self, f: &mut F, key: &[u8; KEY_LEN]) -> Result<Found, CacheError<F::Error>> {
        let mut buf = [0u8; ENTRY as usize * 8];
        let mut free = None;
        let mut i = 0u16;
        while i < self.slots {
            let k = (self.slots - i).min(8);
            let len = usize::from(k) * ENTRY as usize;
            let off = HEADER + ENTRY * u32::from(i);
            let n = f.read_at(off, &mut buf[..len]).map_err(CacheError::Io)?;
            for j in 0..k {
                let e = &buf[usize::from(j) * ENTRY as usize..(usize::from(j) + 1) * ENTRY as usize];
                let whole = n >= (usize::from(j) + 1) * ENTRY as usize;
                if whole && e[40] & USED != 0 && e[..KEY_LEN] == key[..] {
                    let mut out = [0u8; ENTRY as usize];
                    out.copy_from_slice(e);
                    return Ok((Some((i + j, out)), free));
                }
                if free.is_none() && (!whole || e[40] & USED == 0) {
                    free = Some(i + j);
                }
            }
            i += k;
        }
        Ok((None, free))
    }

    /// Whether an entry counts: not a "no picture" from before [`NONE`].
    /// A rotation ([`TURNS`]) has no size and always counts.
    fn holds(&self, e: &[u8; ENTRY as usize]) -> bool {
        meta_of(e).orig_w != 0 || e[40] & NONE != 0 || self.w == TURNS.w
    }

    /// Look `key` up in a bucket file; on a hit `out` (`w × h` pixels)
    /// holds the thumbnail.
    pub fn lookup<F: CacheFile>(
        &self,
        f: &mut F,
        key: &ThumbKey,
        out: &mut [u16],
    ) -> Result<Option<ThumbMeta>, CacheError<F::Error>> {
        if out.len() != usize::from(self.w) * usize::from(self.h) {
            return Err(CacheError::Size);
        }
        self.lookup_into(f, key, out, usize::from(self.w))
    }

    /// [`CacheKind::lookup`] into a box of a larger picture: row `y` of the
    /// thumbnail goes to `out[y * stride..][..w]` (a frame-buffer region).
    /// On a miss or a CRC mismatch the box may hold some of the bytes read.
    pub fn lookup_into<F: CacheFile>(
        &self,
        f: &mut F,
        key: &ThumbKey,
        out: &mut [u16],
        stride: usize,
    ) -> Result<Option<ThumbMeta>, CacheError<F::Error>> {
        self.fits(out, stride)?;
        let Some(mut r) = self.begin(f, key)? else { return Ok(None) };
        loop {
            match self.read_part(f, &mut r, out, stride)? {
                Part::More => {}
                Part::Done(m) => return Ok(Some(m)),
                Part::Bad => return Ok(None),
            }
        }
    }

    /// `out` holds the box.
    fn fits<E>(&self, out: &[u16], stride: usize) -> Result<(), CacheError<E>> {
        let (w, h) = (usize::from(self.w), usize::from(self.h));
        if stride < w || h == 0 || out.len() < (h - 1) * stride + w {
            return Err(CacheError::Size);
        }
        Ok(())
    }

    /// Find `key` to read its pixels in parts ([`CacheKind::read_part`]):
    /// only the header and the index are read.
    pub fn begin<F: CacheFile>(
        &self,
        f: &mut F,
        key: &ThumbKey,
    ) -> Result<Option<Reading>, CacheError<F::Error>> {
        if self.read_header(f)?.is_none() {
            return Ok(None);
        }
        let (hit, _) = self.find(f, &key.to_bytes())?;
        Ok(hit.filter(|(_, e)| self.holds(e)).map(|(slot, e)| Reading {
            slot,
            px: 0,
            crc: 0,
            want: u32::from_le_bytes([e[44], e[45], e[46], e[47]]),
            meta: meta_of(&e),
        }))
    }

    /// One read of at most 256 bytes of the pixels, into the box as
    /// [`CacheKind::lookup_into`]. An entry replaced between the parts
    /// fails its CRC ([`Part::Bad`]).
    pub fn read_part<F: CacheFile>(
        &self,
        f: &mut F,
        r: &mut Reading,
        out: &mut [u16],
        stride: usize,
    ) -> Result<Part, CacheError<F::Error>> {
        self.fits(out, stride)?;
        let w = usize::from(self.w);
        let total = w * usize::from(self.h);
        let mut buf = [0u8; 256];
        let px = usize::from(r.px);
        let k = total.saturating_sub(px).min(buf.len() / 2);
        let off = self.slot_off(r.slot) + 2 * u32::from(r.px);
        let n = f.read_at(off, &mut buf[..2 * k]).map_err(CacheError::Io)?;
        if n < 2 * k {
            return Ok(Part::Bad);
        }
        r.crc = crc32(r.crc, &buf[..2 * k]);
        for i in 0..k {
            let p = px + i;
            out[p / w * stride + p % w] = u16::from_le_bytes([buf[2 * i], buf[2 * i + 1]]);
        }
        r.px += k as u16;
        Ok(if usize::from(r.px) < total {
            Part::More
        } else if r.crc == r.want {
            Part::Done(r.meta)
        } else {
            Part::Bad
        })
    }

    /// Whether `key` is in a bucket file and what was stored with it,
    /// without reading the pixels (`lookup` checks their CRC). Album art
    /// uses it at track open; an entry with a 0 × 0 original records that
    /// there is no picture to find.
    pub fn meta<F: CacheFile>(
        &self,
        f: &mut F,
        key: &ThumbKey,
    ) -> Result<Option<ThumbMeta>, CacheError<F::Error>> {
        if self.read_header(f)?.is_none() {
            return Ok(None);
        }
        let (hit, _) = self.find(f, &key.to_bytes())?;
        Ok(hit.filter(|(_, e)| self.holds(e)).map(|(_, e)| meta_of(&e)))
    }

    /// Forget `key`'s thumbnail (its picture is to be made anew). True if
    /// there was one.
    pub fn forget<F: CacheFile>(&self, f: &mut F, key: &ThumbKey) -> Result<bool, CacheError<F::Error>> {
        if self.read_header(f)?.is_none() {
            return Ok(false);
        }
        let (hit, _) = self.find(f, &key.to_bytes())?;
        if let Some((slot, _)) = hit {
            f.write_at(HEADER + ENTRY * u32::from(slot) + 40, &[0]).map_err(CacheError::Io)?;
        }
        Ok(hit.is_some())
    }

    /// Store a thumbnail (`w × h` pixels) in a bucket file, replacing an
    /// entry with the same key, else using a free slot, else the oldest.
    pub fn store<F: CacheFile>(
        &self,
        f: &mut F,
        key: &ThumbKey,
        meta: &ThumbMeta,
        px: &[u16],
    ) -> Result<(), CacheError<F::Error>> {
        let mut st = Storing::new();
        while !self.store_step(f, key, meta, px, &mut st)? {}
        Ok(())
    }

    /// A piece of [`CacheKind::store`], what lies in one sector of the file;
    /// true once all is written. A slow card takes 0.2 s for each of its
    /// sectors, and the card task cannot rest inside a call (REST-1).
    /// Between the pieces nobody else may write the file.
    pub fn store_step<F: CacheFile>(
        &self,
        f: &mut F,
        key: &ThumbKey,
        meta: &ThumbMeta,
        px: &[u16],
        st: &mut Storing,
    ) -> Result<bool, CacheError<F::Error>> {
        if px.len() != usize::from(self.w) * usize::from(self.h) {
            return Err(CacheError::Size);
        }
        if st.zero < st.zeros {
            // The rest of an empty index, a sector of it.
            let zero = [0u8; ENTRY as usize];
            loop {
                let off = HEADER + ENTRY * u32::from(st.zero);
                f.write_at(off, &zero).map_err(CacheError::Io)?;
                st.zero += 1;
                if st.zero >= st.zeros || (off + ENTRY) / SECTOR != off / SECTOR {
                    return Ok(false);
                }
            }
        }
        let Some((slot, next)) = st.place else {
            let Some(mut next) = self.read_header(f)? else {
                // New or unusable: header and an empty index.
                f.write_at(0, &self.header(0)).map_err(CacheError::Io)?;
                (st.zero, st.zeros) = (0, self.slots);
                return Ok(false);
            };
            let (hit, free) = self.find(f, &key.to_bytes())?;
            let slot = match (hit, free) {
                (Some((s, _)), _) => s,
                (None, Some(s)) => s,
                (None, None) => {
                    let s = next;
                    next = (next + 1) % self.slots.max(1);
                    s
                }
            };
            // Invalidate the entry, write the pixels, then the entry.
            f.write_at(HEADER + ENTRY * u32::from(slot) + 40, &[0]).map_err(CacheError::Io)?;
            st.place = Some((slot, next));
            return Ok(false);
        };
        let eoff = HEADER + ENTRY * u32::from(slot);
        let from = usize::from(st.at);
        if from < px.len() {
            let mut buf = [0u8; 256];
            let mut off = self.slot_off(slot) + 2 * from as u32;
            // To the end of the sector (every offset is even).
            let to = px.len().min(from + (SECTOR - off % SECTOR) as usize / 2);
            for chunk in px[from..to].chunks(buf.len() / 2) {
                for (i, p) in chunk.iter().enumerate() {
                    buf[2 * i..2 * i + 2].copy_from_slice(&p.to_le_bytes());
                }
                let b = &buf[..2 * chunk.len()];
                st.crc = crc32(st.crc, b);
                f.write_at(off, b).map_err(CacheError::Io)?;
                off += b.len() as u32;
            }
            // (At most 255 × 255 pixels.)
            st.at = to as u16;
            return Ok(false);
        }
        let mut e = [0u8; ENTRY as usize];
        e[..KEY_LEN].copy_from_slice(&key.to_bytes());
        e[36..38].copy_from_slice(&meta.orig_w.to_le_bytes());
        e[38..40].copy_from_slice(&meta.orig_h.to_le_bytes());
        e[40] = USED | u8::from(meta.approximate) | if meta.orig_w == 0 { NONE } else { 0 };
        e[44..48].copy_from_slice(&st.crc.to_le_bytes());
        f.write_at(eoff, &e).map_err(CacheError::Io)?;
        f.write_at(0, &self.header(next)).map_err(CacheError::Io)?;
        Ok(true)
    }
}

/// Bytes of pixels a step of [`CacheKind::store_step`] or of the wallpaper
/// writes at most: to the end of a sector of the file.
pub const STEP: usize = 512;
const SECTOR: u32 = STEP as u32;

/// How far [`CacheKind::store_step`] is.
#[derive(Clone, Copy, Debug, Default)]
pub struct Storing {
    /// The slot, and the header's next one to replace.
    place: Option<(u16, u16)>,
    /// Pixels written, and their CRC.
    at: u16,
    crc: u32,
    /// A new bucket's index: entries emptied so far, of how many.
    zero: u16,
    zeros: u16,
}

impl Storing {
    /// Nothing written yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { place: None, at: 0, crc: 0, zero: 0, zeros: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[derive(Default)]
    struct MemFile {
        d: Vec<u8>,
        writes: usize,
        bytes: usize,
        fail_after: Option<usize>,
    }

    impl CacheFile for MemFile {
        type Error = ();
        fn read_at(&mut self, off: u32, buf: &mut [u8]) -> Result<usize, ()> {
            let off = off as usize;
            if off >= self.d.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.d.len() - off);
            buf[..n].copy_from_slice(&self.d[off..off + n]);
            Ok(n)
        }
        fn write_at(&mut self, off: u32, data: &[u8]) -> Result<(), ()> {
            if self.fail_after.is_some_and(|n| self.writes >= n) {
                return Err(());
            }
            self.writes += 1;
            self.bytes += data.len();
            let end = off as usize + data.len();
            if self.d.len() < end {
                self.d.resize(end, 0);
            }
            self.d[off as usize..end].copy_from_slice(data);
            Ok(())
        }
    }

    fn key(i: u32) -> ThumbKey {
        let mut k = ThumbKey {
            file_size: 1000 + u64::from(i),
            mtime: 7,
            w: 40,
            h: 30,
            rotation: 1,
            ..Default::default()
        };
        k.locator[..4].copy_from_slice(&i.to_le_bytes());
        k
    }

    fn pixels(seed: u32) -> Vec<u16> {
        (0..1200u32).map(|i| (i.wrapping_mul(2_654_435_761) ^ seed) as u16).collect()
    }

    #[test]
    fn crc_known() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
    }

    /// Bug (2026-12-30, on the player): good pictures that took over 20 s got
    /// the broken sign, and were decoded in vain each time their cache was
    /// lost. A slow one is told apart, and the view leaves the thumbnail.
    #[test]
    fn regress_a_slow_picture_was_a_broken_one() {
        let mut f = MemFile::default();
        THUMBS.store(&mut f, &key(1), &ThumbMeta::SLOW, &[0; 1200]).unwrap();
        THUMBS.store(&mut f, &key(2), &ThumbMeta::default(), &[0; 1200]).unwrap();
        assert_eq!(THUMBS.meta(&mut f, &key(1)), Ok(Some(ThumbMeta::SLOW)));
        assert_ne!(THUMBS.meta(&mut f, &key(2)), Ok(Some(ThumbMeta::SLOW)));

        // Red left of blue, over grey: shown whole in a box of 128 x 100 at
        // (0, 14) of the screen, 128 x 96 with bars.
        let colour = |x: u32, y: u32| -> [u8; 3] {
            if y >= 600 {
                [128; 3]
            } else if x < 800 {
                [248, 0, 0]
            } else {
                [0, 0, 248]
            }
        };
        let mut view = std::vec![0x1234u16; 128 * 128];
        let mut work = std::vec![0u32; Scaler::need_words(128)];
        let mut s = Scaler::new(
            &mut work,
            Placement::fit(128, 100),
            Target { buf: &mut view, stride: 128, x: 0, y: 14 },
        )
        .unwrap();
        s.begin(&Frame {
            first_col: 0,
            width: 1600,
            height: 1200,
            full_width: 1600,
            full_height: 1200,
            orient: Orient::NORMAL,
            bottom_up: false,
            approximate: false,
        });
        for y in 0..1200 {
            let row: std::vec::Vec<_> = (0..1600).map(|x| colour(x, y)).collect();
            if s.row(y, &row) == Flow::Stop {
                break;
            }
        }
        let lay = s.layout();
        assert_eq!((lay.ow, lay.oh, lay.dy), (128, 96, 2));
        let mut px = [0u16; 1200];
        let t = from_view(&view[14 * 128..], 128, &lay, &mut work, &mut px, (40, 30)).unwrap();
        let (red, blue) = (t[2 * 40 + 5], t[2 * 40 + 35]);
        assert!(red >> 11 >= 29 && red & 0x7FF == 0 && (29..=31).contains(&blue), "{red:04x} {blue:04x}");
        let grey = t[27 * 40 + 20];
        assert!((15..=17).contains(&(grey >> 11)) && (15..=17).contains(&(grey & 31)), "{grey:04x}");
        // Too flat to fill the cell: not blown up.
        let flat = Layout { oh: 20, ..lay };
        assert!(from_view(&view[14 * 128..], 128, &flat, &mut work, &mut px, (40, 30)).is_none());
    }

    #[test]
    fn store_lookup_replace() {
        let kind = CacheKind { slots: 4, ..THUMBS };
        let mut f = MemFile::default();
        let mut out = std::vec![0u16; 1200];
        assert_eq!(kind.lookup(&mut f, &key(1), &mut out), Ok(None));
        let meta = ThumbMeta { orig_w: 4000, orig_h: 3000, approximate: true };
        for i in 0..6 {
            kind.store(&mut f, &key(i), &meta, &pixels(i)).unwrap();
        }
        // 4 slots: keys 0 and 1 were replaced by 4 and 5.
        assert_eq!(kind.lookup(&mut f, &key(0), &mut out), Ok(None));
        assert_eq!(kind.lookup(&mut f, &key(1), &mut out), Ok(None));
        for i in 2..6 {
            assert_eq!(kind.lookup(&mut f, &key(i), &mut out), Ok(Some(meta)));
            assert_eq!(out, pixels(i));
        }
        // Same key again: replaced in place.
        kind.store(&mut f, &key(3), &meta, &pixels(99)).unwrap();
        kind.lookup(&mut f, &key(3), &mut out).unwrap().unwrap();
        assert_eq!(out, pixels(99));
        // A changed mtime misses.
        let mut k = key(3);
        k.mtime = 8;
        assert_eq!(kind.lookup(&mut f, &k, &mut out), Ok(None));
        assert_eq!(f.d.len(), (32 + 48 * 4 + 2400 * 4) as usize);
    }

    /// Bug (2026-12-30, found reading the card task's loops after three
    /// watchdog resets): a thumbnail or a cover was stored in one go, 32 KiB
    /// and its index a sector at a time; on a card of 0.2 s a write the
    /// player had no turn for 14 s. A step writes [`STEP`] bytes of pixels
    /// at most, or the index.
    #[test]
    fn regress_a_picture_stored_in_one_go() {
        for kind in [&THUMBS, &ART, &ART_BIG, &TURNS] {
            let mut f = MemFile::default();
            let n = usize::from(kind.w) * usize::from(kind.h);
            let px: Vec<u16> = (0..n).map(|i| i as u16).collect();
            let k = ThumbKey { w: kind.w, h: kind.h, ..key(1) };
            let m = ThumbMeta { orig_w: 9, orig_h: 9, approximate: false };
            let (mut st, mut steps) = (Storing::new(), 0);
            loop {
                let (before, len) = (f.bytes, f.d.len());
                let done = kind.store_step(&mut f, &k, &m, &px, &mut st).unwrap();
                let most = if len == 0 { HEADER as usize } else { STEP + ENTRY as usize };
                assert!(f.bytes - before <= most, "{}", f.bytes - before);
                steps += 1;
                if done {
                    break;
                }
            }
            assert!(steps >= 2 * n / STEP);
            let mut out = std::vec![0u16; n];
            assert_eq!(kind.lookup(&mut f, &k, &mut out).unwrap(), Some(m));
            assert_eq!(out, px);
        }
    }

    /// Bug (2026-12-26): good pictures were given up and "no picture" kept
    /// for good in the caches of thumbnails and covers. Such an entry from
    /// before the fix counts as not there and is written over; pictures and
    /// remembered rotations from before still count, and so does a "no
    /// picture" from now on.
    #[test]
    fn regress_old_no_picture_entries_were_kept_for_good() {
        // As written before: without the mark.
        fn age(f: &mut MemFile) {
            f.d[(HEADER + 40) as usize] &= !NONE;
        }
        let some = ThumbMeta { orig_w: 640, orig_h: 480, approximate: false };
        let none = ThumbMeta::default();
        for kind in [THUMBS, ART, ART_BIG, VIEWS] {
            let px = std::vec![7u16; usize::from(kind.w) * usize::from(kind.h)];
            let mut out = px.clone();
            let mut f = MemFile::default();
            kind.store(&mut f, &key(1), &none, &px).unwrap();
            assert_eq!(kind.meta(&mut f, &key(1)), Ok(Some(none)));
            assert_eq!(kind.lookup(&mut f, &key(1), &mut out), Ok(Some(none)));
            age(&mut f);
            assert_eq!(kind.meta(&mut f, &key(1)), Ok(None));
            assert_eq!(kind.lookup(&mut f, &key(1), &mut out), Ok(None));
            // Made again: in its own place.
            let len = f.d.len();
            kind.store(&mut f, &key(1), &some, &px).unwrap();
            assert_eq!(f.d.len(), len);
            assert_eq!(kind.meta(&mut f, &key(1)), Ok(Some(some)));
            age(&mut f);
            assert_eq!(kind.lookup(&mut f, &key(1), &mut out), Ok(Some(some)));
        }
        let (mut f, mut out) = (MemFile::default(), [0u16]);
        TURNS.store(&mut f, &key(1), &none, &[3]).unwrap();
        age(&mut f);
        assert_eq!(TURNS.lookup(&mut f, &key(1), &mut out), Ok(Some(none)));
        assert_eq!(out, [3]);
    }

    #[test]
    fn torn_write_is_a_miss() {
        let kind = CacheKind { slots: 4, ..THUMBS };
        let meta = ThumbMeta::default();
        let mut f = MemFile::default();
        kind.store(&mut f, &key(1), &meta, &pixels(1)).unwrap();
        // Rewriting key 1 with new pixels fails part-way through.
        f.fail_after = Some(f.writes + 3);
        assert!(kind.store(&mut f, &key(1), &meta, &pixels(2)).is_err());
        let mut out = std::vec![0u16; 1200];
        assert_eq!(kind.lookup(&mut f, &key(1), &mut out), Ok(None));
        // A garbage file is rebuilt.
        let mut g = MemFile { d: std::vec![0xAB; 100], ..Default::default() };
        kind.store(&mut g, &key(5), &meta, &pixels(5)).unwrap();
        assert_eq!(kind.lookup(&mut g, &key(5), &mut out), Ok(Some(meta)));
    }

    /// The power goes after any write of a picture's steps (REST-1: an
    /// index is emptied a sector a step): the picture before, none, or the
    /// new one whole; another one in the bucket stays; and it can be stored
    /// again.
    #[test]
    fn a_cut_after_any_write_leaves_a_whole_picture_or_none() {
        let kind = CacheKind { slots: 24, ..THUMBS };
        let meta = ThumbMeta { orig_w: 640, orig_h: 480, approximate: false };
        let mut some = MemFile::default();
        for i in [1, 2] {
            kind.store(&mut some, &key(i), &meta, &pixels(i)).unwrap();
        }
        let mut other = MemFile { d: some.d.clone(), ..Default::default() };
        other.d[4] ^= 1; // Another size's.
        for (what, start) in [("new", Vec::new()), ("kept", some.d.clone()), ("other", other.d)] {
            for n in 0.. {
                let mut f = MemFile { d: start.clone(), fail_after: Some(n), ..Default::default() };
                let done = kind.store(&mut f, &key(1), &meta, &pixels(9)).is_ok();
                f.fail_after = None;
                let mut out = pixels(0);
                match kind.lookup(&mut f, &key(1), &mut out).unwrap() {
                    Some(_) => assert!(out == pixels(9) || out == pixels(1), "{what}, {n} writes"),
                    None => assert!(!done, "{what}, {n} writes"),
                }
                if what == "kept" {
                    assert_eq!(kind.lookup(&mut f, &key(2), &mut out), Ok(Some(meta)));
                    assert_eq!(out, pixels(2));
                }
                kind.store(&mut f, &key(1), &meta, &pixels(8)).unwrap();
                assert_eq!(kind.lookup(&mut f, &key(1), &mut out), Ok(Some(meta)));
                assert_eq!(out, pixels(8));
                if done {
                    break;
                }
            }
        }
    }

    #[test]
    fn lookup_into_a_box() {
        let kind = CacheKind { slots: 2, ..THUMBS };
        let mut f = MemFile::default();
        let meta = ThumbMeta { orig_w: 640, orig_h: 480, approximate: false };
        kind.store(&mut f, &key(3), &meta, &pixels(3)).unwrap();
        // A 40 × 30 thumbnail at (5, 2) of a 128-wide frame buffer.
        let mut fb = std::vec![0xEEEEu16; 128 * 40];
        let at = 2 * 128 + 5;
        assert_eq!(kind.lookup_into(&mut f, &key(3), &mut fb[at..], 128), Ok(Some(meta)));
        let px = pixels(3);
        for y in 0..30 {
            assert_eq!(&fb[at + y * 128..at + y * 128 + 40], &px[y * 40..y * 40 + 40]);
            assert_eq!(fb[at + y * 128 + 40], 0xEEEE);
        }
        assert_eq!(fb[at - 1], 0xEEEE);
        assert_eq!(kind.lookup_into(&mut f, &key(4), &mut fb[at..], 128), Ok(None));
        assert_eq!(kind.lookup_into(&mut f, &key(3), &mut fb[..100], 128), Err(CacheError::Size));
        assert_eq!(ART.w, 52);
        assert_eq!(&ART_BIG.file_name(31), b"B01F.YTC");
    }

    /// Regression (2026-12-24, on the player): a big cover was read in one
    /// piece, about 80 ms, more than the DAC ring holds, so it came late
    /// and with an underrun. It can be read in short parts, with the box
    /// given up between them; one replaced meanwhile is a miss.
    #[test]
    fn regress_a_cover_is_read_in_short_parts() {
        let kind = CacheKind { slots: 2, ..ART_BIG };
        let px = |s: u32| -> Vec<u16> {
            (0..128 * 128u32).map(|i| (i.wrapping_mul(2_654_435_761) ^ s) as u16).collect()
        };
        let meta = ThumbMeta { orig_w: 640, orig_h: 640, approximate: false };
        let mut f = MemFile::default();
        kind.store(&mut f, &key(1), &meta, &px(1)).unwrap();
        assert_eq!(kind.begin(&mut f, &key(2)), Ok(None));
        let mut fb = std::vec![0u16; 128 * 128];
        let mut r = kind.begin(&mut f, &key(1)).unwrap().unwrap();
        let mut parts = 1;
        while kind.read_part(&mut f, &mut r, &mut fb, 128) == Ok(Part::More) {
            parts += 1;
            // No more than 128 new pixels a part.
            assert!(fb[(parts - 1) * 128..].iter().all(|&p| p == 0));
        }
        assert_eq!((parts, r.crc == r.want), (128, true));
        assert_eq!(fb, px(1));
        // Replaced half-way.
        let mut r = kind.begin(&mut f, &key(1)).unwrap().unwrap();
        for _ in 0..64 {
            assert_eq!(kind.read_part(&mut f, &mut r, &mut fb, 128), Ok(Part::More));
        }
        kind.store(&mut f, &key(1), &meta, &px(9)).unwrap();
        let end = loop {
            match kind.read_part(&mut f, &mut r, &mut fb, 128).unwrap() {
                Part::More => {}
                p => break p,
            }
        };
        assert_eq!(end, Part::Bad);
    }

    #[test]
    fn meta_without_pixels() {
        let kind = CacheKind { slots: 4, ..THUMBS };
        let mut f = MemFile::default();
        assert_eq!(kind.meta(&mut f, &key(1)), Ok(None));
        let none = ThumbMeta { orig_w: 0, orig_h: 0, approximate: false };
        kind.store(&mut f, &key(1), &none, &[0; 40 * 30]).unwrap();
        let meta = ThumbMeta { orig_w: 500, orig_h: 500, approximate: true };
        kind.store(&mut f, &key(2), &meta, &pixels(2)).unwrap();
        assert_eq!(kind.meta(&mut f, &key(1)), Ok(Some(none)));
        assert_eq!(kind.meta(&mut f, &key(2)), Ok(Some(meta)));
        assert_eq!(kind.meta(&mut f, &key(3)), Ok(None));
        // Only the header and the index were read.
        let mut g = MemFile { d: f.d[..(HEADER + ENTRY * 4) as usize].to_vec(), ..MemFile::default() };
        assert_eq!(kind.meta(&mut g, &key(2)), Ok(Some(meta)));
    }

    #[test]
    fn names() {
        let k = key(9);
        let b = THUMBS.bucket(&k);
        assert!(b < 64);
        assert_eq!(&THUMBS.file_name(0x3F), b"T03F.YTC");
        assert_eq!(&ART.file_name(1), b"A001.YTC");
    }
}
