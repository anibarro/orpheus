//! AU-14b: a part of a JPEG at full size (the 100 % view) without the rest
//! in memory, and the row marks that let the next part start near its first
//! row. The part must be the same pixels a decode of the whole picture
//! gives.

#![cfg(feature = "region")]

mod common;

use common::*;
use orpheus_img::marks::RowMarks;
use orpheus_img::{
    ByteSource, Decoder, Error, Fit, Options, Orient, Placement, Rgb, RowSink, Scaler, SliceSource, Step,
    Target,
};

/// Arena of the firmware's decode: 64 KiB less the scaler and the marks.
const FW_ARENA: usize = 56 * 1024;

/// Passes rows on but not the window: the decoder delivers everything.
struct Whole<'s, 'b, 'f>(&'s mut Scaler<'b, 'f>);

impl RowSink for Whole<'_, '_, '_> {
    fn wanted(&self, w: u32, h: u32, o: Orient) -> (u32, u32) {
        self.0.wanted(w, h, o)
    }
    fn begin(&mut self, f: &orpheus_img::Frame) {
        assert_eq!(f.first_col, 0);
        self.0.begin(f);
    }
    fn row(&mut self, y: u32, px: &[Rgb]) -> orpheus_img::Flow {
        self.0.row(y, px)
    }
}

struct Out {
    fb: Vec<u16>,
    result: Result<(), Error>,
    used: usize,
    /// Bytes the decoder went through (not skipped by a seek).
    read: u64,
}

fn show(
    data: &[u8],
    (x, y): (u32, u32),
    rotate: Orient,
    whole: bool,
    arena: usize,
    marks: Option<&mut RowMarks>,
) -> Out {
    let p = Placement { fit: Fit::Actual { x, y }, rotate, ..Placement::fit(128, 128) };
    let mut fb = vec![0u16; 128 * 128];
    let mut work = vec![0u32; Scaler::need_words(128)];
    let mut mem = vec![0u8; arena];
    let (result, used, read);
    {
        let t = Target { buf: &mut fb, stride: 128, x: 0, y: 0 };
        let mut sc = Scaler::new(&mut work, p, t).unwrap();
        let mut dec = Decoder::new(&mut mem, Options::default());
        if let Some(m) = marks {
            dec.set_marks(m);
        }
        let mut src = SliceSource::new(data);
        let mut skipped = 0;
        result = loop {
            if let Some(to) = dec.seek_to() {
                let n = to.saturating_sub(src.position());
                src.consume(n as usize);
                skipped += n;
            }
            let r = if whole { dec.step(&mut src, &mut Whole(&mut sc)) } else { dec.step(&mut src, &mut sc) };
            match r {
                Ok(Step::Done) => break Ok(()),
                Ok(Step::Progress) => {}
                Ok(Step::NeedData(_)) => panic!("all data was there"),
                Err(e) => break Err(e),
            }
        };
        used = dec.arena_used();
        read = src.position() - skipped;
    }
    Out { fb, result, used, read }
}

fn baseline() -> Vec<Case> {
    cases()
        .into_iter()
        .filter(|c| c.is(".jpg") && !c.name.contains("prog") && !c.name.contains("noninterleaved"))
        .collect()
}

#[test]
fn a_part_is_the_same_pixels_as_the_whole() {
    let cs = baseline();
    assert!(cs.len() >= 10);
    for c in cs {
        let far = (c.w.max(c.h), c.w.max(c.h));
        for at in [(0, 0), (1, 0), (c.w / 3, c.h / 2), (c.w / 2 + 7, c.h / 3 + 5), far] {
            for turns in 0..4 {
                let rot = Orient::quarter_turns(turns);
                let whole = show(&c.data, at, rot, true, 64 << 20, None);
                let part = show(&c.data, at, rot, false, FW_ARENA, None);
                assert_eq!(whole.result, Ok(()), "{}", c.name);
                assert_eq!(part.result, Ok(()), "{}", c.name);
                assert!(whole.fb == part.fb, "{} at {at:?} turned {turns}: other pixels", c.name);
                assert!(part.used < 24 * 1024, "{}: {} B", c.name, part.used);
            }
        }
    }
}

#[test]
fn marks_change_nothing_but_the_work() {
    for c in baseline() {
        let mut m: RowMarks = bytemuck::Zeroable::zeroed();
        let mut read = 0;
        for at in [(c.w / 3, c.h), (0, c.h / 2), (c.w, c.h / 4 * 3), (c.w / 3, c.h), (c.w / 4, 0)] {
            assert_eq!(m.open(77), read > 0, "{}", c.name);
            let plain = show(&c.data, at, Orient::NORMAL, false, FW_ARENA, None);
            let marked = show(&c.data, at, Orient::NORMAL, false, FW_ARENA, Some(&mut m));
            m.close();
            assert_eq!(marked.result, Ok(()));
            assert!(plain.fb == marked.fb, "{} at {at:?}: other pixels", c.name);
            read += 1;
            // The bottom again: from a mark near it.
            if read == 4 && c.h > 600 {
                assert!(marked.read * 3 < plain.read, "{}: {} of {}", c.name, marked.read, plain.read);
            }
        }
        // Another file's marks are not used.
        assert!(!m.open(78));
        assert!(m.is_empty());
    }
}

/// Marks of one picture under a key that says another (a hash collision):
/// other pixels, no panic, within the arena.
#[test]
fn wrong_marks_do_no_harm() {
    let cs = baseline();
    let (a, b) = (&cs[0], &cs[cs.len() - 1]);
    let mut m: RowMarks = bytemuck::Zeroable::zeroed();
    m.open(1);
    show(&a.data, (0, 9999), Orient::NORMAL, false, FW_ARENA, Some(&mut m));
    m.close();
    assert!(m.open(1));
    let _ = show(&b.data, (0, 9999), Orient::NORMAL, false, FW_ARENA, Some(&mut m));
    // Bytes of anything in the table: only the CRC keeps them out.
    m.close();
    let b = bytemuck::bytes_of_mut(&mut m);
    for i in [0, 4, 8, 12, 16, 20, 300] {
        b[i] ^= 0x40;
        let mut n: RowMarks = *bytemuck::from_bytes(b);
        assert!(!n.open(1), "byte {i} changed");
        assert!(n.is_empty());
        b[i] ^= 0x40;
    }
}

#[test]
fn every_cut_and_one_wrong_byte() {
    let c = baseline().into_iter().find(|c| c.name.contains("restart")).unwrap();
    for cut in (0..c.data.len()).step_by(c.data.len() / 211) {
        let mut m: RowMarks = bytemuck::Zeroable::zeroed();
        for _ in 0..2 {
            m.open(5);
            let r = show(&c.data[..cut], (200, 250), Orient::NORMAL, false, FW_ARENA, Some(&mut m));
            m.close();
            if let Err(e) = r.result {
                assert!(matches!(e, Error::Truncated | Error::Corrupt | Error::UnknownFormat), "{e:?}");
            }
        }
        let mut d = c.data.clone();
        d[cut] ^= 0x55;
        let whole = show(&d, (200, 250), Orient::NORMAL, true, 64 << 20, None);
        let part = show(&d, (200, 250), Orient::NORMAL, false, FW_ARENA, None);
        if whole.result.is_ok() && part.result.is_ok() {
            assert!(whole.fb == part.fb, "byte {cut} wrong: other pixels");
        }
    }
}

/// What the 100 % view cannot do, stated (05 §7.6): a progressive JPEG shows
/// at the detail its coefficients fit the memory with; a PNG whose rows do
/// not fit is refused.
#[test]
fn limits_of_the_other_formats() {
    let cs = cases();
    let big = cs.iter().find(|c| c.name == "j_big_prog.jpg").unwrap();
    let p = Placement { fit: Fit::Actual { x: 900, y: 700 }, ..Placement::fit(128, 128) };
    let (mut fb, mut work) = (vec![0u16; 128 * 128], vec![0u32; Scaler::need_words(128)]);
    let mut sc = Scaler::new(&mut work, p, Target { buf: &mut fb, stride: 128, x: 0, y: 0 }).unwrap();
    let mut mem = vec![0u8; FW_ARENA];
    let mut d = Decoder::new(&mut mem, Options::default());
    assert_eq!(d.run(&mut SliceSource::new(&big.data), &mut sc), Ok(()));
    assert!(sc.complete());
    assert!(d.info().unwrap().interlaced);
}

#[test]
fn the_table_sits_at_the_end_of_the_memory() {
    let mut mem = vec![0u32; 2048];
    let mem: &mut [u8] = bytemuck::cast_slice_mut(&mut mem);
    let all = mem.len();
    for cut in 0..8 {
        let (rest, m) = RowMarks::at_end(&mut mem[..all - cut]).unwrap();
        assert!(rest.len() + size_of::<RowMarks>() + 3 >= all - cut);
        m.open(1);
        m.close();
    }
    assert!(RowMarks::at_end(&mut mem[..100]).is_none());
    assert!(size_of::<RowMarks>() < 2700, "{}", size_of::<RowMarks>());
}
