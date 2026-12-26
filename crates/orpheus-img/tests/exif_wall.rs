//! AU-14b: the EXIF thumbnail finder and the wallpaper's file.

mod common;

use common::*;
use orpheus_img::exif::{self, Thumb};
use orpheus_img::thumb::CacheFile;
use orpheus_img::{Orient, wall};
use proptest::prelude::*;

#[derive(Default, Clone)]
struct Mem {
    d: Vec<u8>,
    reads: usize,
    /// Every write in order (place, bytes).
    log: Vec<(u32, Vec<u8>)>,
}

impl CacheFile for Mem {
    type Error = ();
    fn read_at(&mut self, off: u32, buf: &mut [u8]) -> Result<usize, ()> {
        self.reads += 1;
        let off = (off as usize).min(self.d.len());
        let n = buf.len().min(self.d.len() - off);
        buf[..n].copy_from_slice(&self.d[off..off + n]);
        Ok(n)
    }
    fn write_at(&mut self, off: u32, data: &[u8]) -> Result<(), ()> {
        self.log.push((off, data.to_vec()));
        let end = off as usize + data.len();
        assert!(off as usize <= self.d.len(), "a gap in the file");
        self.d.resize(self.d.len().max(end), 0);
        self.d[off as usize..end].copy_from_slice(data);
        Ok(())
    }
}

fn case(name: &str) -> Case {
    cases().into_iter().find(|c| c.name == name).unwrap_or_else(|| panic!("{name}"))
}

fn find(d: &[u8]) -> Option<Thumb> {
    let mut f = Mem { d: d.to_vec(), ..Mem::default() };
    let r = exif::find(&mut f, d.len() as u32, (40, 30)).unwrap();
    assert!(f.reads < 500, "{} reads", f.reads);
    r
}

#[test]
fn the_cameras_thumbnail_is_found() {
    // 640 × 480 with a 160 × 120 thumbnail.
    let (photo, small) = (case("j_444_q90.jpg"), case("j_rgb.jpg"));
    assert_eq!((small.w, small.h), (160, 120));
    for le in [true, false] {
        for orient in 1..=8 {
            for gap in [0, 40_000] {
                let d =
                    with_thumb(&photo.data, &small.data, Exif { le, orient, gap, dims: Some((640, 480)) });
                let t = find(&d).expect("the thumbnail");
                assert_eq!(&d[t.off as usize..(t.off + t.len) as usize], &small.data[..]);
                assert_eq!((t.width, t.height, t.full_width, t.full_height), (160, 120, 640, 480));
                assert_eq!(t.orient, Orient::from_exif(orient));
            }
        }
    }
    // An unknown orientation is none.
    assert_eq!(
        find(&with_thumb(&photo.data, &small.data, Exif { orient: 99, ..PLAIN })).unwrap().orient,
        Orient::NORMAL
    );
}

#[test]
fn a_thumbnail_that_does_not_match_is_not_used() {
    let small = case("j_rgb.jpg");
    // Another shape: 333 × 221 (3:2) with a 4:3 thumbnail (black bars).
    assert_eq!(find(&with_thumb(&case("j_odd_420.jpg").data, &small.data, PLAIN)), None);
    // The photo was made smaller after the camera wrote the block.
    let photo = case("j_444_q90.jpg");
    let cut = Exif { dims: Some((4000, 3000)), ..PLAIN };
    assert_eq!(find(&with_thumb(&photo.data, &small.data, cut)), None);
    // Too small for the cell.
    assert_eq!(find(&with_thumb(&photo.data, &case("j_tiny.jpg").data, PLAIN)), None);
    // Not a JPEG; nothing; no EXIF; the photo with only an orientation.
    assert_eq!(find(&with_thumb(&photo.data, &[0x55; 900], PLAIN)), None);
    assert_eq!(find(&with_thumb(&photo.data, &[], PLAIN)), None);
    assert_eq!(find(&photo.data), None);
    assert_eq!(find(&case("j_exif6.jpg").data), None);
    assert_eq!(find(&[]), None);
}

/// The shapes cameras write: rounding of the small side is no mismatch.
#[test]
fn shapes() {
    let small = case("j_rgb.jpg").data;
    let sized = |d: &[u8], w: u16, h: u16| {
        let mut d = d.to_vec();
        let i = d.windows(2).position(|x| x == [0xFF, 0xC0]).unwrap();
        d[i + 5..i + 7].copy_from_slice(&h.to_be_bytes());
        d[i + 7..i + 9].copy_from_slice(&w.to_be_bytes());
        d
    };
    let photo = case("j_444_q90.jpg").data;
    for (fw, fh, tw, th, ok) in [
        (6000, 4000, 160, 107, true),
        (6000, 4000, 160, 106, true),
        (6000, 4000, 160, 120, false),
        (4032, 3024, 160, 120, true),
        (3024, 4032, 120, 160, true),
        (3024, 4032, 160, 120, false),
        (4608, 2592, 160, 90, true),
        (4608, 2592, 160, 88, false),
        (65500, 40, 160, 120, false),
    ] {
        let d = with_thumb(&sized(&photo, fw, fh), &sized(&small, tw, th), PLAIN);
        assert_eq!(find(&d).is_some(), ok, "{fw}x{fh} with {tw}x{th}");
    }
}

#[test]
fn damaged_exif_blocks() {
    let (photo, small) = (case("j_444_q90.jpg"), case("j_rgb.jpg"));
    let good = with_thumb(&photo.data, &small.data, Exif { dims: Some((640, 480)), ..PLAIN });
    let head = 12 + 8 + 30 + 30 + 42;
    for i in 0..head {
        for v in [0, 1, 0x7F, 0x80, 0xFF, good[i] ^ 1] {
            let mut d = good.clone();
            d[i] = v;
            if let Some(t) = find(&d) {
                assert!((t.off + t.len) as usize <= d.len());
            }
        }
        let _ = find(&good[..i]);
    }
}

proptest! {
    #[test]
    fn any_bytes(mut d in proptest::collection::vec(any::<u8>(), 0..600), le in any::<bool>()) {
        let _ = find(&d);
        // The same behind a proper start.
        let mut e = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x20, 0x00];
        e.extend(b"Exif\0\0");
        e.extend(if le { b"II*\0\x08\0\0\0" } else { b"MM\0*\0\0\0\x08" });
        e.append(&mut d);
        let _ = find(&e);
    }
}

// ------------------------------------------------------------ wallpaper

fn picture(n: u16) -> Vec<u16> {
    (0..128 * 128u32).map(|i| (i as u16).wrapping_mul(31).wrapping_add(n)).collect()
}

fn set(f: &mut Mem, px: &[u16]) {
    let p = wall::begin(f, px).unwrap().unwrap();
    wall::commit(f, p).unwrap();
}

fn get(f: &mut Mem) -> Option<Vec<u16>> {
    let s = wall::current(f).unwrap()?;
    let mut out = vec![0; 128 * 128];
    assert!(wall::show(f, s, (0, 0, 128, 128), &mut out, 128, |p| p).unwrap());
    Some(out)
}

#[test]
fn the_last_picture_stored_is_the_wallpaper() {
    let mut f = Mem::default();
    assert_eq!(get(&mut f), None);
    for n in 1..6 {
        set(&mut f, &picture(n));
        assert!(get(&mut f) == Some(picture(n)));
        assert!(f.d.len() <= wall::FILE_LEN as usize);
    }
    assert_eq!(f.d.len(), wall::FILE_LEN as usize);
    assert_eq!(wall::begin(&mut f, &[0; 100]), Ok(None));
    // A box of it, through a map; boxes outside it are refused.
    let s = wall::current(&mut f).unwrap().unwrap();
    let mut out = vec![7u16; 200 * 40];
    assert_eq!(wall::show(&mut f, s, (96, 64, 32, 32), &mut out, 200, |p| p >> 1), Ok(true));
    assert_eq!(out[200 * 31 + 31], picture(5)[(64 + 31) * 128 + 96 + 31] >> 1);
    assert_eq!(out[32], 7, "beside the box");
    for b in [(97, 0, 32, 1), (0, 128, 1, 1), (0, 0, 0, 1), (0, 0, 1, 0)] {
        assert_eq!(wall::show(&mut f, s, b, &mut out, 200, |p| p), Ok(false));
    }
}

/// A power cut after any write, and with the last one done in part, leaves
/// the old picture or the new one.
#[test]
fn a_power_cut_leaves_the_old_or_the_new_wallpaper() {
    for before in 0..4 {
        let mut f = Mem::default();
        for n in 0..before {
            set(&mut f, &picture(n));
        }
        let old = get(&mut f);
        f.log.clear();
        let start = f.d.clone();
        set(&mut f, &picture(99));
        let log = f.log.clone();
        for (cut, (_, last)) in log.iter().enumerate() {
            for part in [0, last.len() / 2, last.len()] {
                let mut g = Mem { d: start.clone(), ..Mem::default() };
                for (off, b) in &log[..cut] {
                    g.write_at(*off, b).unwrap();
                }
                g.write_at(log[cut].0, &last[..part]).unwrap();
                let now = get(&mut g);
                let done = cut + 1 == log.len() && part == last.len();
                assert!(
                    now == if done { Some(picture(99)) } else { old.clone() },
                    "{before} before, cut {cut}"
                );
            }
        }
    }
}

#[test]
fn a_damaged_header_leaves_the_other_slot() {
    let mut f = Mem::default();
    set(&mut f, &picture(1));
    set(&mut f, &picture(2));
    for i in 0..16 {
        let mut g = f.clone();
        g.d[33_280 + i] ^= 0x10;
        assert!(get(&mut g) == Some(picture(1)), "byte {i} of the newer header");
    }
}

#[test]
fn numbers_wrap_round() {
    let mut f = Mem::default();
    set(&mut f, &picture(1));
    // As if 2^32 - 1 pictures had been stored.
    f.d[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    let crc = orpheus_img::thumb::crc32(0, &f.d[..12]);
    f.d[12..16].copy_from_slice(&crc.to_le_bytes());
    assert!(get(&mut f) == Some(picture(1)));
    for n in 2..5 {
        set(&mut f, &picture(n));
        assert!(get(&mut f) == Some(picture(n)));
    }
}
