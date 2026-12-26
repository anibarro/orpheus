//! What a decoder does after something went wrong (VER-2, 04 §2.1), for
//! every codec over the committed seed files:
//!
//! * a source seek that fails (a card error) is reported, and the next seek
//!   lands and plays exactly as one on an undisturbed stream, also to
//!   another place;
//! * after damaged data was decoded through to the end, a seek back plays
//!   the undamaged part exactly;
//! * an arena of any size below the plan is refused, not overrun.

use orpheus_audio::{
    ByteSource, ContainerInfo, DecodeError, Format, MAX_PEEK, OggCodec, OpenError, PcmBlock, SeekSource,
    SeekStep, SourceError, Step, Unsupported,
};
use orpheus_codec_conformance::card::Card;
use orpheus_codec_conformance::drive::{self, Cfg};
use orpheus_codecs::AnyDecoder;

const CODECS: [(&str, Format); 10] = [
    ("wav", Format::Wav),
    ("mp3", Format::Mpeg),
    ("flac", Format::Flac),
    ("vorbis", Format::Ogg(OggCodec::Vorbis)),
    ("opus", Format::Ogg(OggCodec::Opus)),
    ("speex", Format::Ogg(OggCodec::Speex)),
    ("aac", Format::Adts),
    ("mp4", Format::Mp4),
    ("wavpack", Format::WavPack),
    ("ape", Format::Ape),
];

/// The device ring, refilled in card-read bursts.
const CFG: Cfg = Cfg { ring: 32 * 1024, chunk: 4096, arena: 1 << 20, force: None };

/// The seed files of a target, without the fuzz bodies' 3-byte prefix.
fn seeds(target: &str) -> Vec<(String, Vec<u8>)> {
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fuzz-corpus").join(target);
    let mut v: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("seed-"))
        .map(|e| {
            (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()[3..].to_vec())
        })
        .collect();
    v.sort();
    assert!(!v.is_empty(), "no seeds for {target}");
    v
}

/// `seek` to its end: where it landed.
fn seek(d: &mut AnyDecoder<'_>, src: &mut Card<'_>, target: u64) -> Result<u64, DecodeError> {
    for _ in 0..200_000 {
        match d.seek(src, target)? {
            SeekStep::Done(f) => return Ok(f),
            SeekStep::NeedData(n) => {
                assert!(n > src.available() && n <= MAX_PEEK && !src.at_end(), "seek NeedData({n})");
                src.s.trickle(CFG.chunk);
            }
        }
    }
    panic!("the seek does not end");
}

/// Up to `samples` samples from here, and how often data was damaged. A
/// refusal ends the track, as on the player.
fn play(d: &mut AnyDecoder<'_>, src: &mut Card<'_>, samples: usize) -> (Vec<i32>, u32) {
    let (mut out, mut corrupt) = (Vec::new(), 0);
    for _ in 0..1_000_000 {
        if out.len() >= samples {
            out.truncate(samples);
            return (out, corrupt);
        }
        match d.decode(src) {
            Ok(Step::Pcm(PcmBlock::I16(s))) => out.extend(s.iter().map(|&x| i32::from(x))),
            Ok(Step::Pcm(PcmBlock::I32(s))) => out.extend_from_slice(s),
            Ok(Step::NeedData(n)) => {
                assert!(n > src.available() && !src.at_end(), "NeedData({n})");
                src.s.trickle(CFG.chunk);
            }
            Ok(Step::Goto(p)) => {
                src.s.seek(p).unwrap();
                src.s.trickle(CFG.chunk);
            }
            // (Vorbis: the seed is cut inside its set-up header.)
            Ok(Step::EndOfStream) | Err(DecodeError::Unsupported(_)) => return (out, corrupt),
            Err(DecodeError::Corrupt) => corrupt += 1,
            Err(e) => panic!("{e:?}"),
        }
    }
    panic!("no end");
}

/// `f` with `file` opened, unless its decoder refuses it.
fn opened(file: &[u8], format: Format, f: &mut dyn FnMut(&mut AnyDecoder<'_>, &mut Card<'_>, usize)) {
    let cfg = Cfg { force: Some(format), ..CFG };
    let mut s = drive::source(file, &cfg);
    let Ok((format, mp4)) = drive::probe(&mut s, &cfg, None) else { return };
    let hint = ContainerInfo { format, mp4: mp4.as_ref(), ..ContainerInfo::default() };
    let mut arena = vec![0u8; cfg.arena];
    let Ok((mut d, info, _)) = drive::open(&mut s, &cfg, format, &hint, &mut arena) else { return };
    let mut src = Card { s, seeks: 0, fail: None };
    f(&mut d, &mut src, usize::from(info.channels));
}

/// The same sound; for the AAC streams with noise bands only as much of it
/// (the noise goes on where it was, wherever the stream does).
fn same(name: &str, got: &[i32], want: &[i32], when: &str) {
    let first = got.iter().zip(want).position(|(a, b)| a != b);
    let noise = name.contains("aac") && ["_all_", "_noise_"].iter().any(|n| name.contains(n));
    assert!(
        got.len() == want.len() && (noise || first.is_none()),
        "{name}: other sound {when}: {} of {} samples, the first other one is {first:?}",
        got.len(),
        want.len()
    );
}

/// 24-bit APE files are decoded with one of two arithmetics; while no
/// frame's checksum has told which one, a damaged frame (here also the
/// seed's cut end) makes the decoder try the other (`predict::Sums`). These
/// seeds hold less than one frame.
fn two_ways(name: &str) -> bool {
    name.starts_with("seed-ape") && name.contains("24_")
}

/// Samples compared after a seek.
const PLAY: usize = 6000;

/// 2026-12-26: after a card error during a seek the next one landed at the
/// first one's place (MP3), or went on from where the stream was (AAC in
/// ADTS: silence to the end).
#[test]
fn regress_a_seek_after_a_failed_one_went_elsewhere() {
    for (target, format) in CODECS {
        let mut failed = 0;
        for (name, file) in seeds(target) {
            eprintln!("{target}/{name}");
            let mut frames = 0;
            opened(&file, format, &mut |d, src, ch| frames = play(d, src, usize::MAX).0.len() / ch);
            if frames < 64 || two_ways(&name) {
                continue;
            }
            let (first, second) = (frames as u64 * 2 / 3, frames as u64 / 3);
            // The same places on streams where nothing went wrong.
            let clean = |to: u64| {
                let mut r = Vec::new();
                opened(&file, format, &mut |d, src, _| {
                    play(d, src, 1);
                    assert_eq!(seek(d, src, to), Ok(to), "{name}");
                    r = play(d, src, PLAY).0;
                });
                r
            };
            let want = [clean(first), clean(second)];
            // From the start, after the first block, from the end.
            let mut tries = vec![(0, 0), (1, 0), (usize::MAX, 0)];
            while let Some((heard, fail)) = tries.pop() {
                let mut reached = false;
                for (again, want) in [(first, &want[0]), (second, &want[1])] {
                    opened(&file, format, &mut |d, src, _| {
                        play(d, src, heard);
                        src.fail = Some(src.seeks + fail);
                        match seek(d, src, first) {
                            Ok(_) => return,
                            Err(e) => assert_eq!(e, DecodeError::Source(SourceError::Io), "{name}"),
                        }
                        reached = true;
                        assert_eq!(seek(d, src, again), Ok(again), "{name}: after failed seek {fail}");
                        let got = play(d, src, PLAY).0;
                        same(&name, &got, want, &format!("after failed seek {fail}, to {again}"));
                    });
                }
                if reached {
                    failed += 1;
                    tries.push((heard, fail + 1));
                }
            }
        }
        // (In MP4 files the next `decode` goes there: `Step::Goto`.)
        assert!(failed > 0 || format == Format::Mp4, "{target}: no seek failed");
    }
}

/// A file that was cut off: a seek to where its header says there is sound
/// is no error (the player would give the track up); it ends there or at
/// what is left, and back in the part that is there all is as before.
///
/// 2026-12-26: Monkey's Audio and WavPack asked the card for a place behind
/// the end.
#[test]
fn regress_a_seek_behind_the_cut_failed() {
    for (target, format) in CODECS {
        for (name, file) in seeds(target) {
            let mut frames = 0;
            opened(&file, format, &mut |d, src, ch| frames = play(d, src, usize::MAX).0.len() / ch);
            if frames < 64 || two_ways(&name) {
                continue;
            }
            let back = frames as u64 / 8;
            let mut want = Vec::new();
            opened(&file, format, &mut |d, src, ch| {
                assert_eq!(seek(d, src, back), Ok(back), "{name}");
                want = play(d, src, 1000.min(frames / 8 * ch)).0;
            });
            for to in [frames as u64 + 1, 2 * frames as u64, 10 * frames as u64, 1 << 40, u64::MAX] {
                opened(&file, format, &mut |d, src, ch| {
                    let landed = seek(d, src, to);
                    assert!(landed.is_ok_and(|l| l <= to), "{name}, to {to} of {frames}: {landed:?}");
                    let rest = play(d, src, usize::MAX).0.len() / ch;
                    assert!(rest <= frames, "{name}, to {to}: {rest} more");
                    assert_eq!(seek(d, src, back), Ok(back), "{name}, back from {to}");
                    let got = play(d, src, want.len()).0;
                    same(&name, &got, &want, &format!("back from {to}"));
                });
            }
        }
    }
}

#[test]
fn after_damage_a_seek_back_is_exact() {
    for (target, format) in CODECS {
        let mut seen = 0;
        for (name, file) in seeds(target) {
            eprintln!("{target}/{name}");
            let mut frames = 0;
            opened(&file, format, &mut |d, src, ch| frames = play(d, src, usize::MAX).0.len() / ch);
            if frames < 64 || two_ways(&name) {
                continue;
            }
            let to = frames as u64 / 8;
            // Up to a quarter of the sound: well before the damage.
            let mut want = Vec::new();
            opened(&file, format, &mut |d, src, ch| {
                assert_eq!(seek(d, src, to), Ok(to), "{name}");
                want = play(d, src, 1000.min(frames / 8 * ch)).0;
            });
            for (part, fill) in [(2, 0x00u8), (3, 0xFF), (3, 0x5A)] {
                let mut bad = file.clone();
                let mut o = 0;
                opened(&file, format, &mut |d, src, ch| {
                    play(d, src, frames * ch * part / 4);
                    o = src.position() as usize;
                });
                if matches!(format, Format::Ogg(_)) {
                    // A page is lost as a whole: one behind the sound
                    // compared.
                    let mut heard = 0;
                    opened(&file, format, &mut |d, src, ch| {
                        play(d, src, (to as usize + 1000 + 4096) * ch);
                        heard = src.position() as usize;
                    });
                    let next = file[heard..].windows(4).position(|w| w == b"OggS");
                    let Some(next) = next else { continue };
                    o = o.max(heard + next + 100);
                }
                for (k, b) in bad[o..].iter_mut().take(400).enumerate() {
                    *b = fill ^ (k as u8).wrapping_mul(if fill == 0x5A { 37 } else { 0 });
                }
                opened(&bad, format, &mut |d, src, _| {
                    let (pcm, corrupt) = play(d, src, usize::MAX);
                    seen += u32::from(corrupt > 0 || !pcm.is_empty());
                    assert_eq!(seek(d, src, to), Ok(to), "{name}: {fill:#x} at {o}");
                    let got = play(d, src, want.len()).0;
                    same(&name, &got, &want, &format!("after damage {fill:#x} at {o}"));
                });
            }
        }
        assert!(seen > 0, "{target}: nothing decoded");
    }
}

#[test]
fn every_smaller_arena_is_refused() {
    for (target, format) in CODECS {
        for (name, file) in seeds(target) {
            let cfg = Cfg { ring: 0, chunk: 0, arena: 1 << 20, force: Some(format) };
            let Ok(whole) = drive::decode_file(&file, &cfg, None) else { continue };
            let plan = whole.arena_plan;
            let mut open = 0;
            for size in (0..plan).step_by((plan / 97).max(1)) {
                let mut s = drive::source(&file, &cfg);
                let (format, mp4) = drive::probe(&mut s, &cfg, None).unwrap();
                let hint = ContainerInfo { format, mp4: mp4.as_ref(), ..ContainerInfo::default() };
                // Not at an even address: the arena aligns by itself.
                let mut mem = vec![0xA5u8; size + 1];
                match orpheus_codecs::open(format, &mut s, &mut mem[1..], &hint) {
                    Err(OpenError::Unsupported(Unsupported::ArenaTooSmall { .. })) => {}
                    Err(e) => panic!("{name}: {size} of {plan} bytes: {e:?}"),
                    // Vorbis learns what it needs from the set-up header.
                    Ok((mut d, _)) => {
                        open += 1;
                        let mut pcm = 0;
                        loop {
                            match d.decode(&mut s) {
                                Ok(Step::Pcm(b)) => pcm += b.len(),
                                Ok(Step::Goto(p)) => s.seek(p).unwrap(),
                                Err(DecodeError::Unsupported(Unsupported::ArenaTooSmall { .. })) => break,
                                Ok(Step::EndOfStream) => {
                                    assert_eq!(pcm, whole.pcm.len(), "{name}: {size} of {plan} bytes");
                                    break;
                                }
                                Err(DecodeError::Corrupt) => {}
                                r => panic!("{name}: {size} of {plan} bytes: {r:?}"),
                            }
                        }
                    }
                }
            }
            assert!(open < 97, "{name}: any arena will do");
        }
    }
}
