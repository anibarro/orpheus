//! No format takes another's files (04 §2): the probe over the committed
//! seeds of every codec, under any file name, and the frame headers that
//! look alike. The whole corpus goes through the same check in `xtask test
//! codecs` (`checks::probes_as`).

#[path = "../../../../tests/replay.rs"]
mod replay;

use orpheus_audio::probe::{AdtsHeader, MpegHeader, Sync, find_mpeg_sync, id3v2_len};
use orpheus_audio::{Format, SliceSource, View};
use orpheus_codec_conformance::checks::{own_format, probes_as};

/// The seeds cut from corpus files, with their formats. (The first three
/// bytes steer the fuzz bodies.)
fn seeds() -> Vec<(String, Format, Vec<u8>)> {
    let mut out = Vec::new();
    for target in ["wav", "mp3", "flac", "vorbis", "opus", "speex", "aac", "mp4", "wavpack", "ape"] {
        let before = out.len();
        for p in replay::inputs(target) {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if !name.starts_with("seed-") {
                continue;
            }
            let Some(f) = own_format(&name) else { continue };
            let file = std::fs::read(&p).unwrap()[3..].to_vec();
            // One seed ends inside its tag (album art): nothing to probe.
            let tag = id3v2_len(&View::of(&SliceSource::new(&file)));
            if tag.is_none_or(|n| n < file.len() as u64) {
                out.push((name, f, file));
            }
        }
        assert!(out.len() > before, "no seeds of {target}");
    }
    out
}

#[test]
fn every_seed_probes_as_its_own_format() {
    let mut bad = Vec::new();
    for (name, format, file) in seeds() {
        if let Err(why) = probes_as(&file, format) {
            bad.push(format!("{name}: {why}"));
        }
        // Behind an ID3v2 tag of 300 bytes, which any of them may have.
        let mut tagged = b"ID3\x04\0\0\0\0\x02\x2C".to_vec();
        tagged.resize(310, 0);
        tagged.extend_from_slice(&file);
        if let Err(why) = probes_as(&tagged, format) {
            bad.push(format!("{name} behind ID3v2: {why}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// AAC's sync word is MPEG audio's with layer 0, which MPEG audio does not
/// have: no header is both.
#[test]
fn no_header_is_adts_and_mpeg() {
    let (mut adts, mut mpeg) = (0, 0);
    for b1 in 0..=255u8 {
        for b2 in 0..=255u8 {
            for b3 in 0..=255u8 {
                let a = AdtsHeader::parse([0xFF, b1, b2, b3, 0x40, 0, 0]).is_some();
                let m = MpegHeader::parse([0xFF, b1, b2, b3]).is_some();
                assert!(!(a && m), "FF {b1:02X} {b2:02X} {b3:02X}");
                adts += u32::from(a);
                mpeg += u32::from(m);
            }
        }
    }
    assert!(adts > 0 && mpeg > 0);
}

/// The coded data of the other formats holds no chain of MPEG frames, so a
/// file whose start is lost is not played as MP3 noise. (AAC cut inside a
/// frame, a WavPack block or an MP4 without its first box.)
#[test]
fn coded_data_is_not_mpeg_audio() {
    for (name, format, file) in seeds() {
        if format == Format::Mpeg {
            continue;
        }
        for cut in [1, 100, 1000] {
            let Some(rest) = file.get(cut..) else { continue };
            let src = SliceSource::new(rest);
            let s = find_mpeg_sync(&View::of(&src), false, 3);
            assert!(!matches!(s, Sync::Found(_)), "{name} from byte {cut}: {s:?}");
        }
    }
}
