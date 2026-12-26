//! MP4 tags, over files from the conformance crate's writer.

#![cfg(feature = "mp4")]

use orpheus_audio::{Format, Gapless, SliceSource};
use orpheus_codec_conformance::mp4gen::Mp4;
use orpheus_meta::window::{Budget, ReadAt, read_budgeted};
use orpheus_meta::{LyricsKind, MetaStep, Mime, Opts, TagReader, Tags, read_all};

fn text(kind: &[u8; 4], s: &str) -> ([u8; 4], u32, Vec<u8>) {
    (*kind, 1, s.as_bytes().to_vec())
}

fn song(moov_first: bool, art: usize) -> (Vec<u8>, Vec<u8>) {
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
    jpeg.resize(art, 0x55);
    let m = Mp4 {
        samples: vec![vec![1; 300]; 431],
        moov_first,
        items: vec![
            text(b"\xA9nam", "Größe"),
            text(b"\xA9ART", "Artist"),
            (*b"covr", 13, jpeg.clone()),
            text(b"aART", "Various"),
            text(b"\xA9alb", "Album"),
            text(b"\xA9day", "2003-05-01T07:00:00Z"),
            (*b"gnre", 0, vec![0, 18]),
            (*b"trkn", 0, vec![0, 0, 0, 3, 0, 12, 0, 0]),
            (*b"disk", 0, vec![0, 0, 0, 1, 0, 2]),
            text(b"\xA9lyr", "La la la"),
            text(b"\xA9too", "Lavf"),
        ],
        smpb: Some((2112, 960, 438_272)),
        ..Mp4::default()
    };
    (m.write(), jpeg)
}

fn check(t: &Tags, file: &[u8], jpeg: &[u8]) {
    assert_eq!(t.title.as_str(), "Größe");
    assert_eq!(t.artist.as_str(), "Artist");
    assert_eq!(t.album_artist.as_str(), "Various");
    assert_eq!(t.album.as_str(), "Album");
    assert_eq!(t.genre.as_str(), "Rock");
    assert_eq!((t.year, t.track, t.tracks, t.disc, t.discs), (2003, 3, 12, 1, 2));
    assert_eq!(t.gapless, Some(Gapless { delay: 2112, padding: 960 }));
    let p = t.picture.unwrap();
    assert_eq!((p.mime, p.kind), (Mime::Jpeg, 3));
    assert_eq!(&file[p.at.offset as usize..][..p.at.len as usize], jpeg);
    let l = t.lyrics.unwrap();
    assert_eq!(l.kind, LyricsKind::Utf8);
    assert_eq!(&file[l.at.offset as usize..][..l.at.len as usize], b"La la la");
}

struct Mem<'a>(&'a [u8]);
impl ReadAt for Mem<'_> {
    type Error = ();
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, ()> {
        let o = (offset as usize).min(self.0.len());
        let n = buf.len().min(self.0.len() - o);
        buf[..n].copy_from_slice(&self.0[o..o + n]);
        Ok(n)
    }
}

#[test]
fn items_wherever_they_are() {
    for moov_first in [true, false] {
        for art in [40, 60_000] {
            let (file, jpeg) = song(moov_first, art);
            let t = read_all(&mut SliceSource::new(&file), Format::Mp4, Opts::default());
            check(&t, &file, &jpeg);
            // As the library scanner reads: a window and a budget.
            let mut t = Tags::default();
            let mut w = [0u8; 4608];
            let len = file.len() as u64;
            let info = read_budgeted(
                &mut Mem(&file),
                len,
                Format::Mp4,
                Opts::default(),
                &mut w,
                Budget::default(),
                &mut t,
            )
            .unwrap();
            check(&t, &file, &jpeg);
            assert!(!info.truncated && info.reads <= 7, "moov first {moov_first}, art {art}: {info:?}");
        }
    }
}

/// ReplayGain in free-form items, as foobar2000 and others write it.
#[test]
fn free_form() {
    let (file, _) = song(true, 10);
    // Turn the iTunSMPB item into a gain of the same length.
    let at = file.windows(8).position(|w| w == b"iTunSMPB").unwrap();
    let mut f = file[..at - 12].to_vec();
    let mut name = b"\0\0\0\0replaygain_track_gain".to_vec();
    name.splice(0..0, [0, 0, 0, name.len() as u8 + 8, b'n', b'a', b'm', b'e']);
    let value = b"-6.48 dB";
    let mut data = vec![0, 0, 0, 24, b'd', b'a', b't', b'a', 0, 0, 0, 1, 0, 0, 0, 0];
    data.extend(value);
    f.extend(name);
    f.extend(data);
    // The boxes around it now end elsewhere: the walk only needs sizes that
    // are not too small.
    let t = {
        let grow = f.len() - at;
        f.extend(vec![0; grow + 200]);
        read_all(&mut SliceSource::new(&f), Format::Mp4, Opts::default())
    };
    assert_eq!(t.gains.track_gain, Some(-648));
}

/// Raw AAC looked up by its extension: ID3v1 at the end still counts.
#[test]
fn not_an_mp4() {
    let mut f = vec![0x11u8; 5000];
    let mut tag = b"TAGRaw title".to_vec();
    tag.resize(128, 0);
    f.extend(tag);
    let t = read_all(&mut SliceSource::new(&f), Format::Mp4, Opts::default());
    assert_eq!(t.title.as_str(), "Raw title");
}

/// Every byte of `moov` at hostile values, every cut: an end, in bounds.
#[test]
fn damaged() {
    let (file, _) = song(false, 40);
    let moov = file.windows(4).position(|w| w == b"moov").unwrap() - 4;
    let run = |f: &[u8]| {
        let mut r = TagReader::new(Format::Mp4, Opts::default());
        let mut t = Tags::default();
        let mut src = SliceSource::ring(f, 1024);
        for _ in 0..100_000 {
            match r.step(&mut src, &mut t) {
                MetaStep::NeedData(n) => {
                    assert!(n > orpheus_audio::ByteSource::available(&src));
                    src.refill();
                }
                MetaStep::Continue => {}
                MetaStep::Done => return,
            }
        }
        panic!("no end");
    };
    for i in moov..file.len() {
        run(&file[..i]);
        for v in [0, 1, 7, 8, 0x7F, 0xFF] {
            let mut f = file.clone();
            f[i] = v;
            run(&f);
        }
    }
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
}

fn data(code: u32, value: &[u8]) -> Vec<u8> {
    bx(b"data", &[&code.to_be_bytes()[..], &[0; 4], value].concat())
}

/// A file with this `mvhd` and these items, `meta` with or without its
/// version field.
fn file(mvhd: &[u8], plain: bool, items: &[Vec<u8>]) -> Vec<u8> {
    let version: &[u8] = if plain { &[] } else { &[0; 4] };
    let meta = [version, &bx(b"hdlr", &[0; 25]), &bx(b"ilst", &items.concat())].concat();
    let moov = [bx(b"mvhd", mvhd), bx(b"udta", &bx(b"meta", &meta))].concat();
    [bx(b"ftyp", b"M4A \0\0\0\0"), bx(b"free", &[0; 9]), bx(b"moov", &moov), bx(b"mdat", &[0; 50])].concat()
}

fn tags_of(f: &[u8]) -> (Tags, Option<u32>) {
    let mut r = TagReader::new(Format::Mp4, Opts::default());
    let mut t = Tags::default();
    let mut src = SliceSource::new(f);
    while r.step(&mut src, &mut t) == MetaStep::Continue {}
    (t, r.duration_ms())
}

#[test]
fn playing_time() {
    let ms = |b: &[u8]| tags_of(&file(b, false, &[])).1;
    let v0 = |scale: u32, ticks: u32| {
        ms(&[&[0u8; 12][..], &scale.to_be_bytes(), &ticks.to_be_bytes(), &[0; 80]].concat())
    };
    let v1 = |scale: u32, ticks: u64| {
        ms(&[&[1u8][..], &[0; 19], &scale.to_be_bytes(), &ticks.to_be_bytes(), &[0; 80]].concat())
    };
    assert_eq!((v0(1000, 5000), v1(44_100, 441_000)), (Some(5000), Some(10_000)));
    // Not known, no scale, longer than 49 days, a box that ends too early.
    assert_eq!((v0(1000, u32::MAX), v0(1000, 0), v0(0, 5000)), (None, None, None));
    assert_eq!((v1(1000, u64::MAX), v1(1, 1 << 40)), (None, None));
    for n in [0, 4, 13, 19] {
        assert_eq!(ms(&vec![0; n]), None, "{n}");
        assert_eq!(ms(&[&[1u8][..], &vec![0; n]].concat()), None, "{n}");
    }
}

/// VER-2, 2026-12-26: a picture was taken whose length reached up to eight
/// bytes past its item.
#[test]
fn regress_a_picture_longer_than_its_item() {
    let mut cover = data(13, &[0xFF, 0xD8, 1, 2, 3, 4]);
    for more in [1, 8, 9, 200] {
        cover[3] = 22 + more;
        let f = file(&[0; 100], false, &[bx(b"covr", &cover), bx(b"\xA9nam", &data(1, b"Name"))]);
        let (t, _) = tags_of(&f);
        assert_eq!((t.picture, t.title.as_str()), (None, "Name"), "{more}");
    }
}

#[test]
fn odd_items() {
    let jpeg = data(0, &[0xFF, 0xD8, 0xFF]);
    let cover = |d: Vec<u8>| tags_of(&file(&[0; 100], false, &[bx(b"covr", &d)])).0.picture.map(|p| p.mime);
    assert_eq!(cover(jpeg), Some(Mime::Jpeg));
    assert_eq!(cover(data(14, b"any")), Some(Mime::Png));
    assert_eq!(cover(data(0, b"\x89PNG")), Some(Mime::Png));
    assert_eq!(cover(data(0, b"BM")), Some(Mime::Other));
    assert_eq!(cover(data(13, b"")), None);
    let items = [
        bx(b"\xA9ART", &data(2, b"\0A\0b")),
        bx(b"\xA9gen", &data(1, b"Mine")),
        bx(b"gnre", &data(0, &[0, 18])),
        bx(b"\xA9lyr", &data(1, b"")),
        bx(b"\xA9lyr", &data(1, b"one")),
        bx(b"\xA9lyr", &data(1, b"two")),
        // No data box, one too short, another box, a free form without data.
        bx(b"\xA9alb", b""),
        bx(b"\xA9alb", &bx(b"data", b"\0\0\0\x01")),
        bx(b"\xA9alb", &bx(b"name", b"\0\0\0\x01\0\0\0\0Album")),
        bx(b"----", &bx(b"name", b"\0\0\0\0ALBUM")),
        bx(b"----", &[bx(b"name", b"\0\0"), data(1, b"x")].concat()),
        bx(b"----", &[bx(b"name", b"\0\0\0\0ALBUM"), bx(b"data", b"\0")].concat()),
        bx(b"\xA9nam", &data(1, b"Last")),
    ];
    for plain in [false, true] {
        let f = file(&[0; 100], plain, &items);
        let (t, _) = tags_of(&f);
        assert_eq!((t.artist.as_str(), t.genre.as_str(), t.album.as_str()), ("Ab", "Mine", ""));
        assert_eq!(t.title.as_str(), "Last", "{plain}");
        let l = t.lyrics.unwrap();
        assert_eq!(&f[l.at.offset as usize..][..l.at.len as usize], b"one");
    }
    // A genre that does not exist.
    for g in [0, 81, 200] {
        assert!(tags_of(&file(&[0; 100], false, &[bx(b"gnre", &data(0, &[0, g]))])).0.genre.is_empty());
    }
}
