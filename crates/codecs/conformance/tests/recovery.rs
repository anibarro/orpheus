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
    SeekStep, SliceSource, SourceError, Step, Unsupported,
};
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
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fuzz-corpus").join(target);
    let mut v: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("seed-"))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()[3..].to_vec()))
        .collect();
    v.sort();
    assert!(!v.is_empty(), "no seeds for {target}");
    v
}

/// A source whose seek number `fail` (from 0) fails as a card does.
struct Card<'d> {
    s: SliceSource<'d>,
    seeks: u32,
    fail: Option<u32>,
}

impl ByteSource for Card<'_> {
    fn peek(&self, n: usize) -> Option<(&[u8], &[u8])> {
        self.s.peek(n)
    }
    fn available(&self) -> usize {
        self.s.available()
    }
    fn consume(&mut self, n: usize) {
        self.s.consume(n);
    }
    fn position(&self) -> u64 {
        self.s.position()
    }
    fn len(&self) -> Option<u64> {
        self.s.len()
    }
    fn at_end(&self) -> bool {
        self.s.at_end()
    }
}

impl SeekSource for Card<'_> {
    fn seek(&mut self, pos: u64) -> Result<(), SourceError> {
        self.seeks += 1;
        if self.fail == Some(self.seeks - 1) {
            return Err(SourceError::Io);
        }
        self.s.seek(pos)
    }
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

/// Up to `samples` samples from here, and how often data was damaged.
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
            Ok(Step::EndOfStream) => return (out, corrupt),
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

/// Samples compared after a seek.
const PLAY: usize = 6000;

#[test]
fn a_failed_seek_is_reported_and_the_next_one_is_exact() {
    for (target, format) in CODECS {
        let mut failed = 0;
        for (name, file) in seeds(target) {
            let mut frames = 0;
            opened(&file, format, &mut |d, src, ch| frames = play(d, src, usize::MAX).0.len() / ch);
            if frames < 64 {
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
            for fail in 0..64 {
                let mut reached = false;
                for (again, want) in [(first, &want[0]), (second, &want[1])] {
                    opened(&file, format, &mut |d, src, _| {
                        play(d, src, 1);
                        src.fail = Some(src.seeks + fail);
                        match seek(d, src, first) {
                            Ok(_) => return,
                            Err(e) => assert_eq!(e, DecodeError::Source(SourceError::Io), "{name}"),
                        }
                        reached = true;
                        assert_eq!(seek(d, src, again), Ok(again), "{name}: after failed seek {fail}");
                        let got = play(d, src, PLAY).0;
                        assert!(got == *want, "{name}: other sound after failed seek {fail}, to {again}");
                    });
                }
                if !reached {
                    break;
                }
                failed += 1;
            }
        }
        assert!(failed > 0, "{target}: no seek failed");
    }
}

#[test]
fn after_damage_a_seek_back_is_exact() {
    for (target, format) in CODECS {
        let mut seen = 0;
        for (name, file) in seeds(target) {
            let mut frames = 0;
            opened(&file, format, &mut |d, src, ch| frames = play(d, src, usize::MAX).0.len() / ch);
            let to = frames as u64 / 6;
            let mut want = Vec::new();
            opened(&file, format, &mut |d, src, _| {
                assert_eq!(seek(d, src, to), Ok(to), "{name}");
                want = play(d, src, 1000).0;
            });
            if want.len() < 1000 {
                continue;
            }
            for (at, fill) in [(3, 0x00u8), (3, 0xFF), (4, 0x5A)] {
                let mut bad = file.clone();
                let o = file.len() * at / 5;
                for (k, b) in bad[o..].iter_mut().take(400).enumerate() {
                    *b = fill ^ (k as u8).wrapping_mul(if fill == 0x5A { 37 } else { 0 });
                }
                opened(&bad, format, &mut |d, src, _| {
                    let (pcm, corrupt) = play(d, src, usize::MAX);
                    seen += u32::from(corrupt > 0 || !pcm.is_empty());
                    assert_eq!(seek(d, src, to), Ok(to), "{name}: {fill:#x} at {o}");
                    let got = play(d, src, 1000).0;
                    assert!(got == want, "{name}: other sound after damage {fill:#x} at {o}");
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
