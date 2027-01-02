//! The length of an Ogg file, which only its end says (`orpheus_ogg::
//! length`, `Ahead::frames`): against what the decoders put out, and with
//! damaged, cut, chained and hostile files.

use std::path::Path;

use orpheus_audio::{Format, View};
use orpheus_codec_conformance::drive::{Cfg, Fail, decode_file};
use orpheus_codec_conformance::join::prepared;
use orpheus_codec_conformance::ogggen::{page, seal, stream};
use orpheus_codecs::ahead::Ahead;
use orpheus_meta::window::{Budget, ReadAt, read_budgeted};
use orpheus_meta::{Opts, Tags};
use orpheus_ogg::length::{Found, Length, WINDOW};

fn vorbis_head(rate: u32) -> Vec<u8> {
    let mut p = b"\x01vorbis\0\0\0\0\x02".to_vec();
    p.extend(rate.to_le_bytes());
    p.extend([0; 12]);
    // Blocks of 256 and 2,048.
    p.extend([0xB8, 1]);
    p
}

fn opus_head(pre_skip: u16) -> Vec<u8> {
    let mut p = b"OpusHead\x01\x02".to_vec();
    p.extend(pre_skip.to_le_bytes());
    p.extend(48_000u32.to_le_bytes());
    p.extend([0; 3]);
    p
}

fn speex_head(rate: u32, mode: u32, packed: u32) -> Vec<u8> {
    let mut p = b"Speex   ".to_vec();
    p.resize(80, 0);
    for (at, v) in [(28, 1), (32, 80), (36, rate), (40, mode), (44, 4), (48, 1), (64, packed)] {
        p[at..at + 4].copy_from_slice(&u32::to_le_bytes(v));
    }
    p
}

/// `n` packets of `bytes` bytes and `samples` samples after the headers,
/// the first ending at `first`, `per_page` to a page.
fn file(heads: &[Vec<u8>], n: u64, bytes: usize, samples: u64, first: i64, per_page: usize) -> Vec<u8> {
    let mut p: Vec<_> = heads.iter().map(|h| (h.clone(), 0)).collect();
    p.extend((0..n).map(|i| (vec![0x55; bytes], (first + (i * samples) as i64) as u64)));
    stream(7, &p, heads.len(), per_page)
}

fn frames_in(f: &[u8], window: usize) -> Option<u64> {
    let len = f.len() as u64;
    let mut l = Length::new(View::new(&f[..f.len().min(window)], &[]), len, window)?;
    for reads in 1.. {
        assert!(reads <= 66_000 / (window - 512) + 3, "{reads} reads");
        let at = l.at() as usize;
        if let Found::Frames(n) = l.window(&f[at..f.len().min(at + window)], len) {
            return n;
        }
    }
    None
}

/// As the player looks: before the file plays, beside the one before it.
fn frames(f: &[u8]) -> Option<u64> {
    let mut a = Ahead::new();
    a.begin_length();
    while let Some(at) = a.next_read() {
        let at = (at as usize).min(f.len());
        a.window(&f[at..f.len().min(at + WINDOW)], f.len() as u64, None);
    }
    assert!(a.ready().is_none());
    let n = a.frames();
    a.clear();
    assert_eq!(a.frames(), n, "the file plays now");
    a.begin();
    assert_eq!(a.frames(), None, "another file");
    assert_eq!(n, frames_in(f, WINDOW));
    n
}

struct Mem<'a>(&'a [u8], u32);
impl ReadAt for Mem<'_> {
    type Error = ();
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, ()> {
        let o = (offset as usize).min(self.0.len());
        let n = buf.len().min(self.0.len() - o);
        buf[..n].copy_from_slice(&self.0[o..o + n]);
        self.1 += 1;
        Ok(n)
    }
}

/// As the library's scan looks.
fn listed_ms(f: &[u8], budget: Budget) -> (Option<u32>, bool) {
    let format = match prepared(f, None).ready() {
        Some(p) => p.format,
        None => Format::Ogg(orpheus_audio::OggCodec::Vorbis),
    };
    let (mut tags, mut win) = (Tags::default(), vec![0u8; 6 * 1024]);
    let mut m = Mem(f, 0);
    let i =
        read_budgeted(&mut m, f.len() as u64, format, Opts::default(), &mut win, budget, &mut tags).unwrap();
    assert!(m.1 <= 2 * u32::from(budget.reads));
    (i.duration_ms, i.truncated)
}

/// Bug found on the player, 2026-12-30: Now Playing showed `-0:00` and an
/// empty bar for a Vorbis song of 26 s, and so for every Ogg file: neither
/// decoder knows its length, and nobody looked at the file's end. The files
/// here are played through: that many samples, and what the player and the
/// library say.
#[test]
fn regress_ogg_files_had_no_length() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests");
    let mut seen = [0; 3];
    for sub in ["suite/joins", "corpus/vorbis", "corpus/opus", "corpus/speex", "corpus/gapless"] {
        let Ok(d) = std::fs::read_dir(dir.join(sub)) else { continue };
        for p in d.map(|e| e.unwrap().path()) {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_owned();
            let Some(kind) = ["ogg", "opus", "spx"].iter().position(|&e| e == ext) else { continue };
            let f = std::fs::read(&p).unwrap();
            let d = match decode_file(&f, &Cfg::device(128 * 1024), Some(&ext)) {
                // (Six channels.)
                Err(Fail::Open(_)) => continue,
                d => d.unwrap(),
            };
            let played = (d.pcm.len() / usize::from(d.info.channels)) as u64;
            let n = frames(&f).unwrap_or_else(|| panic!("{}: no length", p.display()));
            // (Speex plays its last packet whole, and its positions are off
            // by the encoder's look-ahead in some files: 20 ms at most.)
            let (over, under) = if kind == 2 { (d.info.rate / 50, d.info.rate / 5) } else { (0, 0) };
            let (over, under) = (u64::from(over), u64::from(under));
            assert!(n <= played + over && played <= n + under, "{}: {n}, played {played}", p.display());
            let a = prepared(&f, Some(&ext));
            assert!(a.ready().is_some());
            assert_eq!(a.frames(), Some(n), "{}", p.display());
            let ms = (n * 1000 / u64::from(d.info.rate)) as u32;
            assert_eq!(listed_ms(&f, Budget::default()), (Some(ms), false), "{}", p.display());
            seen[kind] += 1;
        }
    }
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
}

/// Bug found on the player, 2026-12-31: after a join an Opus song had no
/// length (`-0:00`, an empty bar), after a fresh start it had. Beside its
/// decoder only a small buffer is left for the file read ahead; the search
/// began as far before the end as the largest one is long, read a piece of
/// that, and never saw the last page.
#[test]
fn regress_opus_had_no_length_after_a_join() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/suite/joins");
    for (name, ext) in [("join.opus", "opus"), ("join.ogg", "ogg")] {
        let f = std::fs::read(dir.join(name)).unwrap();
        for w in [2048, 3000, 4096, 6144, 8192] {
            let mut a = orpheus_codecs::ahead::Ahead::new();
            a.begin();
            while let Some(at) = a.next_read() {
                let at = at as usize;
                a.window(&f[at..f.len().min(at + w)], f.len() as u64, Some(ext.as_bytes()));
            }
            // (A Vorbis file's setup header is longer than the small ones.)
            if a.ready().is_some() {
                assert_eq!(a.frames(), frames(&f), "{name}, {w}");
            }
            assert!(a.ready().is_some() || ext == "ogg" && w < 8192, "{name}, {w}");
        }
    }
}

/// Known lengths, for files with small and large pages.
#[test]
fn known_lengths() {
    for per_page in [1, 10, 50, 200] {
        for bytes in [40, 300, 1200] {
            let c = format!("{per_page} packets of {bytes} bytes to a page");
            let v = file(&[vorbis_head(48_000), vec![3; 60], vec![5; 900]], 1000, bytes, 1024, 0, per_page);
            assert_eq!(frames(&v), Some(999 * 1024), "{c}");
            let o = file(&[opus_head(312), b"OpusTags".to_vec()], 1000, bytes, 960, 960, per_page);
            assert_eq!(frames(&o), Some(960_000 - 312), "{c}");
            // The encoder's look-ahead is played too.
            let s = file(&[speex_head(16_000, 1, 1), vec![1; 30]], 1000, bytes, 320, 320 - 143, per_page);
            assert_eq!(frames(&s), Some(320_000), "{c}");
            for w in [1024, 4096, 6144] {
                assert_eq!(frames_in(&v, w), Some(999 * 1024), "{c}, {w}");
                assert_eq!(frames_in(&o, w), Some(960_000 - 312), "{c}, {w}");
            }
        }
    }
    // The largest page there is: nine reads back.
    let big = file(&[opus_head(0), b"OpusTags".to_vec()], 1, 255 * 255 - 1, 960, 960, 1);
    assert_eq!(frames(&big), Some(960));
    // Behind a cover of 200 KB the first audio page is not seen.
    let art = |g0| file(&[opus_head(312), vec![9; 200_000]], 1000, 300, 960, g0, 50);
    assert_eq!(frames(&art(960)), Some(960_000 - 312));
    assert_eq!(frames(&art(48_000 * 3600)), None, "0.7 kbit/s");
}

/// No length rather than a wrong one.
#[test]
fn damaged_cut_and_chained() {
    let heads = [vorbis_head(44_100), vec![3; 60], vec![5; 900]];
    let f = file(&heads, 500, 300, 1024, 0, 12);
    assert_eq!(frames(&f), Some(499 * 1024));
    let last = f.windows(4).rposition(|w| w == b"OggS").unwrap();
    // Cut anywhere in the last page, or something behind it.
    for cut in [1, 2, 100, 1000, f.len() - last - 1] {
        assert_eq!(frames(&f[..f.len() - cut]), None, "{cut}");
    }
    let mut more = f.clone();
    more.extend([0; 128]);
    assert_eq!(frames(&more), None);
    // Damaged anywhere in it.
    for at in [last, last + 4, last + 5, last + 7, last + 14, last + 26, last + 27, last + 500, f.len() - 1] {
        let mut d = f.clone();
        d[at] ^= 0x41;
        assert_eq!(frames(&d), None, "{at}");
    }
    // Another stream follows, or only its first page.
    let mut chained = f.clone();
    let mut other = stream(8, &[(heads[0].clone(), 0), (vec![1; 50], 44_100 * 60)], 1, 1);
    chained.append(&mut other);
    assert_eq!(frames(&chained), None);
    let mut bos = f.clone();
    bos.extend(page(7, 0, 2, 0, &[30], &heads[0]));
    assert_eq!(frames(&bos), None);
    assert_eq!(listed_ms(&chained, Budget::default()).0, None);
    // Positions that are none, or that hurt.
    for g in [0, u64::MAX, u64::MAX - 1, 1 << 63, (1 << 63) - 1, 1 << 62, 44_100 * 1_000_000] {
        let mut d = f.clone();
        d[last + 6..last + 14].copy_from_slice(&g.to_le_bytes());
        seal(&mut d[last..]);
        assert_eq!(frames(&d), None, "{g:x}");
        assert_eq!(listed_ms(&d, Budget::default()).0, None, "{g:x}");
    }
    // An end before Opus' first sample.
    let o = file(&[opus_head(5000), b"OpusTags".to_vec()], 4, 300, 960, 960, 50);
    assert_eq!(frames(&o), None);
    // Cut out of a broadcast: it starts an hour in.
    for heads in [&heads[..], &[opus_head(312), b"OpusTags".to_vec()]] {
        assert_eq!(frames(&file(heads, 5000, 300, 960, 48_000 * 3600, 20)), None);
    }
    // Speex says where it starts.
    let late = file(&[speex_head(8000, 0, 2), vec![1; 30]], 1000, 40, 320, 8000 * 3600, 20);
    assert_eq!(frames(&late), Some(320_000));
}

/// Hostile heads and very short files: an answer, no more.
#[test]
fn heads_that_hurt() {
    for h in [
        vorbis_head(0),
        vorbis_head(u32::MAX),
        opus_head(u16::MAX),
        speex_head(u32::MAX, 2, 64),
        speex_head(8000, 3, 1),
        speex_head(8000, 0, u32::MAX),
        b"\x01vorbis".to_vec(),
        b"Speex   ".to_vec(),
        b"OpusHead".to_vec(),
    ] {
        let f = file(&[h, vec![1; 30], vec![2; 30]], 100, 60, 960, i64::MAX - 200_000, 20);
        let _ = frames(&f);
        for n in 0..f.len().min(400) {
            let _ = frames(&f[..n]);
        }
    }
    let v = View::new(b"OggS", &[]);
    assert_eq!(Length::new(v, 4, WINDOW), None);
}

/// The library's budget: a length it does not reach is none, and no tags
/// were cut.
#[test]
fn the_library_keeps_to_its_budget() {
    let f = file(&[opus_head(312), b"OpusTags".to_vec()], 1000, 1200, 960, 960, 50);
    assert_eq!(listed_ms(&f, Budget { bytes: 4096, reads: 1, first: 4096 }), (None, false));
    let (ms, cut) = listed_ms(&f, Budget::default());
    assert_eq!((ms, cut), (Some(19_993), false));
}
