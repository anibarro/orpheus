//! Fuzz-target bodies of `orpheus-img` (07 §3.4), shared by the cargo-fuzz
//! targets in `fuzz_targets/` (nightly) and the stable replay of the
//! committed corpus (`tests/fuzz_corpus.rs`, every `cargo test`; VER-4).

#![forbid(unsafe_code)]

use orpheus_img::marks::RowMarks;
use orpheus_img::thumb::{CacheFile, THUMBS, TURNS, ThumbKey, ThumbMeta};
use orpheus_img::{
    ByteSource, Decoder, Error, Fit, Flow, Frame, Options, Orient, Placement, Rgb, RowSink, Scaler,
    SliceSource, Step, Target, exif, wall,
};

/// A cache bucket file in memory.
pub struct Mem(pub Vec<u8>);

impl CacheFile for Mem {
    type Error = ();
    fn read_at(&mut self, off: u32, buf: &mut [u8]) -> Result<usize, ()> {
        let off = (off as usize).min(self.0.len());
        let n = buf.len().min(self.0.len() - off);
        buf[..n].copy_from_slice(&self.0[off..off + n]);
        Ok(n)
    }
    fn write_at(&mut self, off: u32, data: &[u8]) -> Result<(), ()> {
        let end = off as usize + data.len();
        if end > 1 << 22 {
            return Err(());
        }
        if self.0.len() < end {
            self.0.resize(end, 0);
        }
        self.0[off as usize..end].copy_from_slice(data);
        Ok(())
    }
}

/// Any bytes through the format probe, a decoder and the scaler.
///
/// The first byte picks the feeding (whole buffer, or a simulated ring
/// refilled in steps), the arena size and the placement; the rest is the
/// picture. Seeds: the pictures from `cargo test -p orpheus-img` in
/// `target/tmp/orpheus-img/data-*/` (prefix each with one byte, or not: any
/// byte is a valid selector).
pub fn decode(data: &[u8]) {
    let Some((&sel, pic)) = data.split_first() else { return };
    let arena_size = [104 * 1024, 40 * 1024, 12 * 1024, 3 * 1024][usize::from(sel & 3)];
    let mut mem = vec![0u8; arena_size];
    let fit = match (sel >> 2) & 3 {
        0 => Fit::Contain,
        1 => Fit::Cover,
        _ => Fit::Actual { x: 7, y: 3 },
    };
    let rotate = Orient::from_exif(u16::from((sel >> 4) & 7) + 1);
    let p = Placement { fit, rotate, ..Placement::fit(40, 30) };
    let mut fb = [0u16; 40 * 30];
    let mut work = [0u32; Scaler::need_words(40)];
    let Ok(mut sc) = Scaler::new(&mut work, p, Target { buf: &mut fb, stride: 40, x: 0, y: 0 }) else {
        return;
    };
    let mut dec = Decoder::new(&mut mem, Options::default());
    let ring = sel & 0x80 != 0;
    let mut src = if ring { SliceSource::ring(pic, 9000) } else { SliceSource::new(pic) };
    for _ in 0..10_000_000 {
        match dec.step(&mut src, &mut sc) {
            Ok(Step::Done) | Err(_) => break,
            Ok(Step::Progress) => {}
            Ok(Step::NeedData(n)) => {
                assert!(n <= orpheus_img::MAX_PEEK);
                if !ring {
                    panic!("NeedData with everything buffered");
                }
                src.trickle(1 + n % 3000);
            }
        }
    }
    assert!(dec.arena_used() <= arena_size);
}

/// Thumbnail cache lookups and stores on arbitrary bucket-file contents
/// never panic, and a store followed by a lookup finds the thumbnail.
pub fn thumb(data: &[u8]) {
    let kind = THUMBS;
    let mut f = Mem(data.to_vec());
    let key = ThumbKey { file_size: data.len() as u64, w: kind.w, h: kind.h, ..Default::default() };
    let mut out = vec![0u16; usize::from(kind.w) * usize::from(kind.h)];
    let _ = kind.lookup(&mut f, &key, &mut out);
    let px: Vec<u16> = (0..out.len()).map(|i| i as u16).collect();
    let meta = ThumbMeta { orig_w: 1, orig_h: 2, approximate: false };
    if kind.store(&mut f, &key, &meta, &px).is_ok() {
        assert_eq!(kind.lookup(&mut f, &key, &mut out), Ok(Some(meta)));
        assert_eq!(out, px);
    }
    // The remembered rotations: the same file format, one pixel.
    let mut f = Mem(data.to_vec());
    let key = ThumbKey { w: 1, h: 1, ..key };
    let mut turns = [0u16];
    let _ = TURNS.lookup(&mut f, &key, &mut turns);
    if TURNS.store(&mut f, &key, &ThumbMeta::default(), &[3]).is_ok() {
        assert!(matches!(TURNS.lookup(&mut f, &key, &mut turns), Ok(Some(_))));
        assert_eq!(turns, [3]);
        assert_eq!(TURNS.forget(&mut f, &key), Ok(true));
        assert_eq!(TURNS.lookup(&mut f, &key, &mut turns), Ok(None));
    }
}

/// The EXIF thumbnail finder on any bytes: what it finds lies in the file.
pub fn exif_thumb(data: &[u8]) {
    let mut f = Mem(data.to_vec());
    if let Ok(Some(t)) = exif::find(&mut f, data.len() as u32, (40, 30)) {
        assert!(t.off as usize + t.len as usize <= data.len());
        assert!(t.width > 0 && t.height > 0);
    }
}

/// The wallpaper's file on any bytes: read, replaced, read.
pub fn wallpaper(data: &[u8]) {
    let mut f = Mem(data.to_vec());
    let mut out = vec![0u16; 128 * 128];
    let old = wall::current(&mut f).unwrap();
    if let Some(s) = old {
        let _ = wall::show(&mut f, s, (0, 0, 128, 128), &mut out, 128, |p| p);
    }
    let px: Vec<u16> = (0..128 * 128u32).map(|i| i as u16 ^ data.len() as u16).collect();
    let p = wall::begin(&mut f, &px).unwrap().unwrap();
    // Not the wallpaper before `commit`; the old one still is.
    assert_eq!(wall::current(&mut f).unwrap(), old);
    wall::commit(&mut f, p).unwrap();
    let s = wall::current(&mut f).unwrap().unwrap();
    assert_eq!(wall::show(&mut f, s, (0, 0, 128, 128), &mut out, 128, |p| p), Ok(true));
    assert_eq!(out, px);
}

/// Passes the rows on but not the window.
struct Whole<'s, 'b, 'f>(&'s mut Scaler<'b, 'f>);

impl RowSink for Whole<'_, '_, '_> {
    fn wanted(&self, w: u32, h: u32, o: Orient) -> (u32, u32) {
        self.0.wanted(w, h, o)
    }
    fn begin(&mut self, f: &Frame) {
        self.0.begin(f);
    }
    fn row(&mut self, y: u32, px: &[Rgb]) -> Flow {
        self.0.row(y, px)
    }
}

fn actual(
    pic: &[u8],
    x: u32,
    y: u32,
    whole: bool,
    marks: Option<&mut RowMarks>,
) -> (Result<(), Error>, Vec<u16>) {
    let p = Placement { fit: Fit::Actual { x, y }, ..Placement::fit(40, 30) };
    let mut fb = vec![0u16; 40 * 30];
    let mut work = [0u32; Scaler::need_words(40)];
    let mut mem = vec![0u8; if whole { 1 << 20 } else { 48 * 1024 }];
    let r = {
        let t = Target { buf: &mut fb, stride: 40, x: 0, y: 0 };
        let Ok(mut sc) = Scaler::new(&mut work, p, t) else { return (Err(Error::Corrupt), Vec::new()) };
        let mut dec = Decoder::new(&mut mem, Options::default());
        if let Some(m) = marks {
            dec.set_marks(m);
        }
        let mut src = SliceSource::new(pic);
        loop {
            if let Some(to) = dec.seek_to() {
                src.consume(to.saturating_sub(src.position()).min(pic.len() as u64) as usize);
            }
            let s = if whole { dec.step(&mut src, &mut Whole(&mut sc)) } else { dec.step(&mut src, &mut sc) };
            match s {
                Ok(Step::Done) => break Ok(()),
                Ok(Step::Progress) => {}
                Ok(Step::NeedData(_)) => break Err(Error::Truncated),
                Err(e) => break Err(e),
            }
        }
    };
    (r, fb)
}

/// A part of a picture at full size: the same pixels as from a decode of
/// all of it, and again from the row marks. The first four bytes are the
/// place.
pub fn region(data: &[u8]) {
    let Some((head, pic)) = data.split_first_chunk::<4>() else { return };
    // Pictures of more than 2 MP take the whole decode too long here.
    if pic.windows(9).any(|w| {
        w[0] == 0xFF && matches!(w[1], 0xC0..=0xC2) && {
            let d = |i: usize| u32::from(u16::from_be_bytes([w[i], w[i + 1]]));
            d(5) * d(7) > 2_000_000
        }
    }) {
        return;
    }
    let (x, y) = (u32::from(head[0]) * 8 + u32::from(head[1]), u32::from(head[2]) * 8 + u32::from(head[3]));
    let mut m: RowMarks = bytemuck::Zeroable::zeroed();
    m.open(1);
    let first = actual(pic, x, y, false, Some(&mut m));
    m.close();
    assert!(m.open(1));
    let second = actual(pic, x, y, false, Some(&mut m));
    let whole = actual(pic, x, y, true, None);
    if first.0.is_ok() && second.0.is_ok() {
        assert_eq!(first.1, second.1, "from the marks");
    }
    if first.0.is_ok() && whole.0.is_ok() && pic.starts_with(&[0xFF, 0xD8]) && baseline(pic) {
        assert_eq!(first.1, whole.1, "a part");
    }
}

/// Only a frame of one baseline scan with all its components is decoded in
/// parts; the others give less detail in the smaller arena.
fn baseline(pic: &[u8]) -> bool {
    let at = |m: u8| pic.windows(2).filter(move |w| w[0] == 0xFF && w[1] == m).count();
    let after = |m: u8, k: usize| {
        let i = pic.windows(2).position(|w| w[0] == 0xFF && w[1] == m)?;
        pic.get(i + k).copied()
    };
    // The components: byte 9 of a frame header, 4 of a scan header.
    let frame = after(0xC0, 9).or(after(0xC1, 9));
    at(0xDA) == 1 && at(0xC2) == 0 && at(0xC0) + at(0xC1) == 1 && frame == after(0xDA, 4)
}
