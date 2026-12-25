use std::vec::Vec;

use md5::{Digest, Md5};

use super::*;
use orpheus_audio::{Format, MAX_PEEK, SliceSource, Unsupported};

/// 9.5 s of a faint sine, 8 kHz mono 16-bit, `mac -c1000`: two frames.
const FAST: &[u8] = include_bytes!("../tests/data/fast_8000_1.ape");
/// 0.15 s of a sine and pink noise, 44.1 kHz stereo 16-bit, `mac -c2000`.
const NORMAL: &[u8] = include_bytes!("../tests/data/normal_44100_2.ape");
/// 0.1 s of a sine, 48 kHz mono 24-bit, `mac -c3000`.
const HIGH: &[u8] = include_bytes!("../tests/data/high_48000_1_24.ape");
/// Sample frames in an APE frame of [`FAST`].
const FRAME: usize = 73_728;

const HINT: ContainerInfo = ContainerInfo { format: Format::Ape, gapless: None, stream_len: None };

fn decode(file: &[u8], ring: usize, chunk: usize) -> (StreamInfo, Vec<i32>, u32) {
    let mut src = if ring == 0 { SliceSource::new(file) } else { SliceSource::ring(file, ring) };
    let plan = ApeDecoder::inspect(&src, &HINT).unwrap();
    let mut arena = std::vec![0u8; plan.arena];
    let (mut d, info) = ApeDecoder::open(&mut src, &mut arena, &HINT).unwrap();
    assert_eq!(info, plan.info);
    let (mut out, mut corrupt) = (Vec::new(), 0);
    for _ in 0..1_000_000 {
        match d.decode(&mut src) {
            Ok(Step::Pcm(PcmBlock::I16(s))) => out.extend(s.iter().map(|&x| i32::from(x))),
            Ok(Step::Pcm(PcmBlock::I32(s))) => out.extend_from_slice(s),
            Ok(Step::NeedData(n)) => {
                assert!(n > src.available() && !src.at_end() && n <= MAX_PEEK);
                src.trickle(chunk);
            }
            Ok(Step::EndOfStream) => return (info, out, corrupt),
            Err(_) => corrupt += 1,
        }
    }
    panic!("no end");
}

/// The file's own MD5 (descriptor): of the original header, the frames, the
/// original's end, and the APE header and seek table last.
fn file_md5_ok(f: &[u8]) -> bool {
    let v = View::new(f, &[]);
    let d = |i: usize| v.u32_le(8 + 4 * i).unwrap() as usize;
    let (own, params, table, wav, data, tail) = (d(0), d(1), d(2), d(3), d(4), d(6));
    let body = own + params + table;
    let mut h = Md5::new();
    h.update(&f[body..body + wav + data + tail]);
    h.update(&f[own..body]);
    h.finalize()[..] == f[36..52]
}

fn md5_of(pcm: &[i32], shift: u32, bytes: usize) -> u128 {
    let mut h = Md5::new();
    for &s in pcm {
        h.update(&(s >> shift).to_le_bytes()[..bytes]);
    }
    u128::from_be_bytes(h.finalize().into())
}

#[test]
fn matches_the_reference() {
    for f in [FAST, NORMAL, HIGH] {
        assert!(file_md5_ok(f));
    }
    let (info, pcm, bad) = decode(FAST, 0, 0);
    assert_eq!((info.rate, info.channels, info.bits, info.sample), (8000, 1, 16, SampleKind::I16));
    assert_eq!((info.frames, pcm.len(), bad), (Some(76_000), 76_000, 0));
    assert_eq!(md5_of(&pcm, 0, 2), 0xf4e6a99ff53ff12f6fdf3c6f62701ec5);
    let (info, pcm, bad) = decode(NORMAL, 0, 0);
    assert_eq!((info.rate, info.channels, pcm.len(), bad), (44100, 2, 13_230, 0));
    assert_eq!(md5_of(&pcm, 0, 2), 0x982fdf5016b3b24e20c0fdeede46153d);
    let (info, pcm, bad) = decode(HIGH, 0, 0);
    assert_eq!((info.bits, info.sample, pcm.len(), bad), (24, SampleKind::I32, 4800, 0));
    assert_eq!(md5_of(&pcm, 8, 3), 0xf2dabb10ce295fb0f9b3157db29f8cd9);
}

#[test]
fn same_output_through_small_rings() {
    for f in [FAST, NORMAL, HIGH] {
        let (_, whole, _) = decode(f, 0, 0);
        for (ring, chunk) in [(16 * 1024, 4096), (4099, 1000), (4096, 13)] {
            assert_eq!(decode(f, ring, chunk).1, whole, "ring {ring} chunk {chunk}");
        }
    }
}

#[test]
fn seeks_are_exact() {
    for f in [FAST, NORMAL, HIGH] {
        let (info, whole, _) = decode(f, 0, 0);
        let (ch, total) = (usize::from(info.channels), info.frames.unwrap());
        let mut src = SliceSource::ring(f, 16 * 1024);
        let mut arena = std::vec![0u8; ApeDecoder::inspect(&src, &HINT).unwrap().arena];
        let (mut d, _) = ApeDecoder::open(&mut src, &mut arena, &HINT).unwrap();
        for target in [total - 1, 0, 1, 511, 512, total / 2, total, total + 9, 700] {
            let landed = loop {
                match d.seek(&mut src, target).unwrap() {
                    SeekStep::Done(f) => break f,
                    SeekStep::NeedData(_) => src.refill(),
                }
            };
            assert_eq!(landed, target.min(total));
            let mut got = Vec::new();
            while got.len() < 3000 {
                match d.decode(&mut src).unwrap() {
                    Step::Pcm(PcmBlock::I16(s)) => got.extend(s.iter().map(|&x| i32::from(x))),
                    Step::Pcm(PcmBlock::I32(s)) => got.extend_from_slice(s),
                    Step::NeedData(_) => src.refill(),
                    Step::EndOfStream => break,
                }
            }
            let want = &whole[landed as usize * ch..];
            let n = want.len().min(3000);
            assert!(got.len() >= n);
            assert_eq!(&got[..n], &want[..n], "target {target}");
        }
    }
}

#[test]
fn a_damaged_frame_is_reported_and_the_next_one_plays() {
    let (_, whole, _) = decode(FAST, 0, 0);
    let mut f = FAST.to_vec();
    f[3000] ^= 0x10;
    let (_, pcm, bad) = decode(&f, 16 * 1024, 4096);
    assert_eq!(bad, 1);
    let last = whole.len() - FRAME;
    assert_eq!(pcm[pcm.len() - last..], whole[FRAME..]);
    // The last frame's: nothing follows.
    let mut f = NORMAL.to_vec();
    let at = f.len() - 2000;
    f[at] ^= 0x10;
    let (_, pcm, bad) = decode(&f, 16 * 1024, 4096);
    assert_eq!(bad, 1);
    assert!(pcm.len() < 13_230);
}

#[test]
fn a_file_without_its_seek_table_plays() {
    let (_, whole, _) = decode(FAST, 0, 0);
    let mut f = FAST.to_vec();
    f[76..84].fill(0);
    assert_eq!(decode(&f, 16 * 1024, 4096).1, whole);
    f[80..84].fill(0xFF);
    let mut src = SliceSource::new(&f);
    let mut arena = std::vec![0u8; arena_for(2)];
    let (mut d, _) = ApeDecoder::open(&mut src, &mut arena, &HINT).unwrap();
    let to = FRAME as u64 + 100;
    assert_eq!(d.seek(&mut src, to).unwrap(), SeekStep::Done(to));
    let Step::Pcm(PcmBlock::I16(s)) = d.decode(&mut src).unwrap() else { panic!() };
    assert_eq!(i32::from(s[0]), whole[to as usize]);
}

#[test]
fn refusals() {
    let ins = |f: &[u8]| ApeDecoder::inspect(&SliceSource::new(f), &HINT).map(|p| p.info);
    let with = |at: usize, v: u16| {
        let mut f = NORMAL.to_vec();
        f[at..at + 2].copy_from_slice(&v.to_le_bytes());
        ins(&f).unwrap_err()
    };
    let no = OpenError::Unsupported;
    assert_eq!(with(0, 0), no(Unsupported::NotThisFormat));
    assert_eq!(with(4, 3980), no(Unsupported::Encoding));
    assert_eq!(with(4, 3950), no(Unsupported::Encoding));
    assert_eq!(with(52, 4000), no(Unsupported::Compression(4000)));
    assert_eq!(with(52, 5000), no(Unsupported::Compression(5000)));
    assert_eq!(with(52, 1500), no(Unsupported::BadHeader));
    assert_eq!(with(54, 1 << 12), no(Unsupported::Encoding));
    assert_eq!(with(68, 32), no(Unsupported::BitDepth(32)));
    assert_eq!(with(70, 6), no(Unsupported::Channels(6)));
    assert_eq!(with(10, 1), no(Unsupported::BadHeader));
    assert_eq!(ins(&NORMAL[..40]), Err(no(Unsupported::BadHeader)));
    let short = SliceSource::ring(NORMAL, 60);
    assert_eq!(ApeDecoder::inspect(&short, &HINT), Err(OpenError::NeedData(76)));
    assert!(arena_for(u32::MAX) <= 40 * 1024);
}
