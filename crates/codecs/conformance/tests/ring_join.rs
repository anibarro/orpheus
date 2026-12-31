//! The firmware's gapless hand-over (`join::decode_gapless`: one stream
//! ring read ahead into the next file, the next decoder opened on the bytes
//! already there, in the same arena) against each part decoded alone: no
//! sample inserted, lost or changed at any join (AU-5, 04 §2.2).

use orpheus_codec_conformance::aacgen::{self, Tools};
use orpheus_codec_conformance::drive::{Cfg, decode_file};
use orpheus_codec_conformance::join::{self, DEVICE_RING, decode_gapless, decode_gapless_counted};
use orpheus_codec_conformance::mp4gen::Mp4;
use orpheus_codec_conformance::rng::Rng;
use orpheus_codecs::ahead::Ahead;

const ARENA: usize = 64 * 1024;
const FLAC: &[u8] = include_bytes!("../../flac/tests/data/sine_44100_2.flac");
const FLAC24: &[u8] = include_bytes!("../../flac/tests/data/sine_48000_1_24.flac");
const MP3: &[u8] = include_bytes!("../../mp3/tests/data/sine1k_44100_1.mp3");

const WAVPACK: &[u8] = include_bytes!("../../wavpack/tests/data/sine_44100_2.wv");
const APE: &[u8] = include_bytes!("../../ape/tests/data/normal_44100_2.ape");

/// A 16-bit stereo WAV of `frames`, optionally behind an ID3v2 tag of
/// `id3` bytes and followed by a `LIST` chunk (a tag the decoder never
/// reads).
fn wav(frames: &[(i16, i16)], id3: usize, list: bool) -> Vec<u8> {
    let mut v = Vec::new();
    if id3 > 0 {
        let body = id3 - 10;
        v.extend_from_slice(b"ID3\x03\x00\x00");
        // Syncsafe size.
        v.extend((0..4).map(|i| ((body >> (21 - 7 * i)) & 0x7F) as u8));
        v.extend(std::iter::repeat_n(0u8, body));
    }
    let data = frames.len() * 4;
    let extra = if list { 8 + 64 } else { 0 };
    v.extend_from_slice(b"RIFF");
    v.extend(((4 + 24 + 8 + data + extra) as u32).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(44_100u32.to_le_bytes());
    v.extend((44_100u32 * 4).to_le_bytes());
    v.extend(4u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend((data as u32).to_le_bytes());
    for &(l, r) in frames {
        v.extend(l.to_le_bytes());
        v.extend(r.to_le_bytes());
    }
    if list {
        v.extend_from_slice(b"LIST");
        v.extend(64u32.to_le_bytes());
        v.extend(std::iter::repeat_n(b'x', 64));
    }
    v
}

fn alone(file: &[u8], ext: &str) -> Vec<i32> {
    decode_file(file, &Cfg::device(ARENA), Some(ext)).unwrap().pcm
}

#[test]
fn split_wav_joins_sample_exact() {
    // A continuous signal cut at odd places, the cuts landing anywhere in
    // the ring; a tag after the first part, a tag larger than the ring
    // before the second.
    let sig: Vec<(i16, i16)> =
        (0..100_000i32).map(|i| (((i * 37) % 30_000) as i16, ((i * 91) % 25_000 - 12_000) as i16)).collect();
    for cut in [1usize, 4093, 33_333, 99_999] {
        let a = wav(&sig[..cut], 0, true);
        let b = wav(&sig[cut..], DEVICE_RING + 3000, false);
        let mut arena = vec![0u8; ARENA];
        let (out, corrupt) = decode_gapless(&[&a, &b], &[Some("wav"), Some("wav")], &mut arena).unwrap();
        assert_eq!(corrupt, 0);
        let want: Vec<i32> = sig.iter().flat_map(|&(l, r)| [i32::from(l), i32::from(r)]).collect();
        assert_eq!(out.len(), want.len(), "cut {cut}: samples inserted or lost");
        assert!(
            out == want,
            "cut {cut}: first difference at {:?}",
            out.iter().zip(&want).position(|(x, y)| x != y)
        );
    }
}

#[test]
fn codec_parts_join_as_decoded_alone() {
    let sets: [&[(&[u8], &str)]; 6] = [
        &[(FLAC, "flac"), (FLAC, "flac"), (FLAC, "flac")],
        &[(MP3, "mp3"), (MP3, "mp3"), (MP3, "mp3"), (MP3, "mp3")],
        &[(FLAC24, "flac"), (FLAC24, "flac")],
        // Different codecs one after the other in the same arena.
        &[(MP3, "mp3"), (FLAC, "flac"), (MP3, "mp3"), (FLAC24, "flac")],
        &[(WAVPACK, "wv"), (WAVPACK, "wv"), (WAVPACK, "wv")],
        &[(APE, "ape"), (APE, "ape"), (WAVPACK, "wv"), (FLAC, "flac"), (APE, "ape")],
    ];
    for set in sets {
        let files: Vec<&[u8]> = set.iter().map(|p| p.0).collect();
        let exts: Vec<Option<&str>> = set.iter().map(|p| Some(p.1)).collect();
        let mut arena = vec![0u8; ARENA];
        let (out, corrupt) = decode_gapless(&files, &exts, &mut arena).unwrap();
        assert_eq!(corrupt, 0);
        let want: Vec<i32> = set.iter().flat_map(|p| alone(p.0, p.1)).collect();
        assert_eq!(out.len(), want.len(), "{exts:?}");
        assert!(out == want, "{exts:?}");
    }
}

/// Measured on the player on 2026-12-26: at every join into an M4A the
/// sound stopped for two to three halves of the PCM ring. The file had been
/// probed ahead, but the walk over its boxes ran at the hand-over (73 ms and
/// 311 code lines from the NOR against 54 ms of buffered sound). The hand-over
/// opens nothing that the preparation could have opened: whatever the
/// layout, only the decoder is left, and the samples are the same.
#[test]
fn regress_m4a_boxes_walked_at_the_join() {
    let t = Tools { rate_index: 4, channels: 2, noise: false, long_only: false };
    let blocks = aacgen::blocks(t, 60, &mut Rng::new(12));
    let m = Mp4 { config: aacgen::config(t), samples: blocks, ..Mp4::default() };
    let cover = vec![(*b"covr", 13, vec![0xFF; 60_000])];
    let files = [
        m.write(),
        Mp4 { moov_first: false, ..m.clone() }.write(),
        Mp4 { items: cover.clone(), smpb: Some((2112, 100, 50_000)), ..m.clone() }.write(),
        Mp4 { items: cover, moov_first: false, per_chunk: vec![1], gap: 3000, ..m.clone() }.write(),
        aacgen::adts(t, &m.samples, 1),
    ];
    let exts = ["m4a", "m4a", "m4a", "m4a", "aac"].map(Some);
    let files: Vec<&[u8]> = files.iter().map(Vec::as_slice).collect();
    let mut arena = vec![0u8; ARENA];
    let (was, _, late) = decode_gapless_counted(&files, &exts, &mut arena, false).unwrap();
    assert_eq!(late, 4);
    let (now, corrupt, late) = decode_gapless_counted(&files, &exts, &mut arena, true).unwrap();
    assert_eq!((late, corrupt), (0, 0), "left to the hand-over");
    assert!(now == was);
    for f in &files[..4] {
        let a = join::prepared(f, Some("m4a"));
        assert!(a.track().is_some_and(|t| t.samples == 60));
    }
}

/// Measured on the player on 2026-12-26: walked in one piece, the boxes of a
/// file read ahead took 43 ms, more than the DAC had ahead: sound was lost,
/// and the next pieces waited until the join had come. The walk is taken in
/// pieces of a few boxes, the plan is one of its own.
#[test]
fn regress_m4a_prepared_in_one_piece() {
    let t = Tools { rate_index: 4, channels: 2, noise: false, long_only: false };
    let samples = aacgen::blocks(t, 40, &mut Rng::new(15));
    let items: Vec<_> = (0..24u8).map(|i| ([0xA9, b'a', b'a', b'a' + i], 1, vec![b'x'; 9])).collect();
    for moov_first in [true, false] {
        let m = Mp4 {
            config: aacgen::config(t),
            samples: samples.clone(),
            items: items.clone(),
            moov_first,
            ..Mp4::default()
        };
        let file = m.write();
        let mut a = Ahead::new();
        a.begin();
        let mut windows = 0;
        while let Some(at) = a.next_read() {
            let at = at as usize;
            a.window(&file[at..file.len().min(at + 8192)], file.len() as u64, Some(b"m4a"));
            windows += 1;
        }
        assert!(a.ready().is_some());
        // Format, 40 boxes and more by eights, the plan.
        assert!((7..=20).contains(&windows), "{windows} windows");
    }
}

/// Bug (suite on `ac26c5d4`, 2026-12-30): every join into an M4A had a gap
/// (3 of 3, 67 to 71 ms to open with 30 ms of sound left). The decoder went
/// to the tables at the file's end first and back to the sound, a card read
/// and the ring filled anew for each, though the preparation had been there.
/// Now the front of the tables is read ahead: the first call gives sound,
/// from what the ring holds, wherever `moov` is; ALAC is read the same way.
#[test]
fn regress_m4a_join_went_to_the_tables_first() {
    let t = Tools { rate_index: 4, channels: 2, noise: false, long_only: false };
    let samples = aacgen::blocks(t, 300, &mut Rng::new(16));
    for moov_first in [true, false] {
        let m = Mp4 { config: aacgen::config(t), samples: samples.clone(), moov_first, ..Mp4::default() };
        let file = m.write();
        let a = join::prepared(&file, Some("m4a"));
        let (p, start) = (a.ready().unwrap(), a.start().expect("the tables' front"));
        // What the ring has from the sound's start on, and nothing else.
        let at = p.start as usize;
        let head = &file[at..file.len().min(at + 16 * 1024)];
        let mut src = orpheus_audio::WindowSource::new(head, p.start, Some(file.len() as u64));
        let hint = orpheus_audio::ContainerInfo {
            format: p.format,
            mp4: a.track(),
            mp4_start: Some(start),
            ..Default::default()
        };
        let mut arena = vec![0u8; ARENA];
        let (mut d, _) = orpheus_codecs::open(p.format, &mut src, &mut arena, &hint).unwrap();
        for call in 0..8 {
            let step = d.decode(&mut src).unwrap();
            assert!(matches!(step, orpheus_audio::Step::Pcm(_)), "call {call}: {step:?}");
        }
    }
}

/// Damaged and cut files: the preparation ends, and never says that a file
/// is ready whose container the hand-over would not find.
#[test]
fn preparation_ends_on_damaged_mp4() {
    let t = Tools { rate_index: 4, channels: 2, noise: false, long_only: false };
    let samples = aacgen::blocks(t, 12, &mut Rng::new(13));
    let good = Mp4 { config: aacgen::config(t), samples, moov_first: false, ..Mp4::default() }.write();
    let mut rng = Rng::new(14);
    for i in 0..3000 {
        let mut f = good.clone();
        if i % 3 == 0 {
            f.truncate(rng.below(good.len() as u64) as usize);
        }
        for _ in 0..1 + rng.below(4) {
            let n = f.len() as u64;
            if n > 0 {
                f[rng.below(n) as usize] = rng.below(256) as u8;
            }
        }
        let a = join::prepared(&f, Some("m4a"));
        assert!(a.next_read().is_none());
    }
}

/// The corpus's album splits (`cargo xtask test codecs` makes the corpus;
/// skipped when it is absent).
#[test]
fn corpus_album_splits() {
    let dir = std::env::var_os("ORPHEUS_CORPUS").map_or_else(
        || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/corpus"),
        std::path::PathBuf::from,
    );
    for j in join::manifest(&dir) {
        join::check(&j).unwrap_or_else(|e| panic!("{}: {e}", j.name));
    }
}

/// An MP3 album's parts with tags behind their sound (ID3v1; a cover in an
/// APEv2 tag, larger than the ring): the decoder ends at the sound's end,
/// what is left of the file is dropped at the hand-over, and the joined
/// output is each part's sound, nothing more or less (VER-2).
#[test]
fn mp3_parts_with_tags_behind_them_join_exactly() {
    let tag = |size: usize| {
        let mut t = Vec::new();
        for flags in [0xA000_0000u32, 0x8000_0000] {
            t.extend(b"APETAGEX");
            for x in [2000, size as u32, 1, flags, 0, 0] {
                t.extend(x.to_le_bytes());
            }
            if t.len() == 32 {
                t.resize(size, 0xFF);
            }
        }
        t
    };
    let mut id3v1 = b"TAG".to_vec();
    id3v1.resize(128, b' ');
    let one = alone(MP3, "mp3");
    assert_eq!(one.len(), 13_230);
    let mut arena = vec![0u8; ARENA];
    for behind in [vec![], id3v1.clone(), tag(3000), tag(20_000), [tag(100_000), id3v1].concat()] {
        let part = [MP3, &behind].concat();
        let (out, corrupt) = decode_gapless(&[&part, &part, &part], &[Some("mp3"); 3], &mut arena).unwrap();
        assert_eq!((corrupt, out.len()), (0, 3 * one.len()), "{} bytes behind", behind.len());
        assert!(out.chunks(one.len()).all(|p| p == one), "{} bytes behind", behind.len());
    }
}
