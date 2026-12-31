mod made;

use std::vec::Vec;

use md5::{Digest, Md5};

use super::*;
use orpheus_audio::{MAX_PEEK, SliceSource, Unsupported};

/// 0.3 s of two sines, `wavpack -m --blocksize=4096`.
const S16: &[u8] = include_bytes!("../tests/data/sine_44100_2.wv");
/// 0.1 s of a sine, 48 kHz mono 24-bit, `wavpack -m`.
const S24: &[u8] = include_bytes!("../tests/data/sine_48000_1_24.wv");
/// 0.15 s of a sine and pink noise, `wavpack -b3` (lossy).
const HYBRID: &[u8] = include_bytes!("../tests/data/hybrid_44100_2.wv");
/// MD5 of what `wvunpack -r` (5.8.1) makes of [`HYBRID`].
const HYBRID_MD5: [u8; 16] = 0xed546da3c9762642ae5cfbe2043f7c92u128.to_be_bytes();

const HINT: ContainerInfo = ContainerInfo {
    format: orpheus_audio::Format::WavPack,
    gapless: None,
    stream_len: None,
    mp4: None,
    mp4_start: None,
};

fn decode(file: &[u8], ring: usize, chunk: usize) -> (StreamInfo, Vec<i32>, u32) {
    let mut src = if ring == 0 { SliceSource::new(file) } else { SliceSource::ring(file, ring) };
    let plan = WavPackDecoder::inspect(&src, &HINT).unwrap();
    let mut arena = std::vec![0u8; plan.arena];
    let (mut d, info) = WavPackDecoder::open(&mut src, &mut arena, &HINT).unwrap();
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
            Ok(Step::Goto(_)) => unreachable!("not an MP4 file"),
            Err(_) => corrupt += 1,
        }
    }
    panic!("no end");
}

fn md5_of(pcm: &[i32], shift: u32, bytes: usize) -> [u8; 16] {
    let mut h = Md5::new();
    for &s in pcm {
        h.update(&(s >> shift).to_le_bytes()[..bytes]);
    }
    h.finalize().into()
}

/// The MD5 the encoder stored (`-m`), in the last block.
fn stored_md5(file: &[u8]) -> [u8; 16] {
    let at = file.windows(2).rposition(|w| w == [0x26, 8]).unwrap();
    file[at + 2..at + 18].try_into().unwrap()
}

#[test]
fn matches_the_reference() {
    let (info, pcm, bad) = decode(S16, 0, 0);
    assert_eq!((info.rate, info.channels, info.bits, info.sample), (44100, 2, 16, SampleKind::I16));
    assert_eq!((info.frames, pcm.len(), bad), (Some(13_230), 26_460, 0));
    assert_eq!(md5_of(&pcm, 0, 2), stored_md5(S16));
    let (info, pcm, bad) = decode(S24, 0, 0);
    assert_eq!((info.rate, info.channels, info.bits, info.sample), (48000, 1, 24, SampleKind::I32));
    assert_eq!((pcm.len(), bad), (4800, 0));
    assert_eq!(md5_of(&pcm, 8, 3), stored_md5(S24));
    let (_, pcm, bad) = decode(HYBRID, 0, 0);
    assert_eq!((pcm.len(), bad), (13_230, 0));
    assert_eq!(md5_of(&pcm, 0, 2), HYBRID_MD5);
}

#[test]
fn same_output_through_small_rings() {
    for f in [S16, S24, HYBRID] {
        let (_, whole, _) = decode(f, 0, 0);
        for (ring, chunk) in [(16 * 1024, 4096), (4099, 1000), (4096, 13)] {
            assert_eq!(decode(f, ring, chunk).1, whole, "ring {ring} chunk {chunk}");
        }
    }
}

#[test]
fn seeks_are_exact() {
    for f in [S16, S24, HYBRID] {
        let (info, whole, _) = decode(f, 0, 0);
        let (ch, total) = (usize::from(info.channels), info.frames.unwrap());
        let mut src = SliceSource::ring(f, 16 * 1024);
        let mut arena = std::vec![0u8; ARENA];
        let (mut d, _) = WavPackDecoder::open(&mut src, &mut arena, &HINT).unwrap();
        for target in [total - 1, 0, 1, 4095, 4096, total / 2, total, total + 9, 700] {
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
                    Step::Goto(_) => unreachable!("not an MP4 file"),
                }
            }
            let want = &whole[landed as usize * ch..];
            let n = want.len().min(3000);
            assert!(got.len() >= n);
            assert_eq!(&got[..n], &want[..n], "target {target}");
        }
    }
}

/// Offsets of the blocks with samples.
fn blocks(f: &[u8]) -> Vec<usize> {
    let mut at = 0;
    let mut out = Vec::new();
    while let Some(b) = Block::parse(&View::new(f.get(at..).unwrap_or(&[]), &[])) {
        if b.samples > 0 {
            out.push(at);
        }
        at += HEADER + b.bytes as usize;
    }
    out
}

#[test]
fn a_damaged_block_is_reported_and_the_next_one_plays() {
    let (_, whole, _) = decode(S16, 0, 0);
    let at = blocks(S16);
    assert_eq!(at.len(), 4);
    // In the second block's bit stream: its frames may differ or be
    // missing, those of the others may not.
    let mut f = S16.to_vec();
    f[at[1] + 2000] ^= 0x10;
    let (_, pcm, bad) = decode(&f, 16 * 1024, 4096);
    assert_eq!(bad, 1);
    assert_eq!(pcm[..8192], whole[..8192]);
    assert_eq!(pcm[pcm.len() - 9000..], whole[whole.len() - 9000..]);
    // Its header: the block is lost.
    let mut f = S16.to_vec();
    f[at[1]] ^= 0x10;
    let (_, pcm, bad) = decode(&f, 16 * 1024, 4096);
    assert_eq!((bad, pcm.len()), (1, whole.len() - 8192));
    // The checksum alone: all samples and a report.
    let mut f = S16.to_vec();
    f[at[1] + 28] ^= 1;
    let (_, pcm, bad) = decode(&f, 0, 0);
    assert_eq!((bad, pcm == whole), (1, true));
}

#[test]
fn trailing_tags_are_no_error() {
    let mut f = S16.to_vec();
    f.extend_from_slice(b"APETAGEX wvpk and more bytes that are not a block header at all");
    assert_eq!(decode(&f, 0, 0).2, 0);
    // The length unknown (an interrupted encoder): the same.
    f[12..16].fill(0xFF);
    let (info, pcm, bad) = decode(&f, 0, 0);
    assert_eq!((info.frames, pcm.len(), bad), (None, 26_460, 0));
}

#[test]
fn refusals() {
    let ins = |f: &[u8]| WavPackDecoder::inspect(&SliceSource::new(f), &HINT).map(|p| p.info);
    let with = |at: usize, v: u8| {
        let mut f = S16.to_vec();
        f[at] = v;
        ins(&f).unwrap_err()
    };
    let no = OpenError::Unsupported;
    assert_eq!(with(0, b'x'), no(Unsupported::NotThisFormat));
    assert_eq!(with(8, 0xFF), no(Unsupported::BadHeader));
    // DSD; not the last block of its group: more channels follow.
    assert_eq!(with(27, S16[27] | 0x80), no(Unsupported::Encoding));
    assert_eq!(with(25, S16[25] & !0x10), no(Unsupported::Channels(3)));
    assert_eq!(ins(&S16[..20]), Err(no(Unsupported::BadHeader)));
    let short = SliceSource::ring(S16, 20);
    assert_eq!(WavPackDecoder::inspect(&short, &HINT), Err(OpenError::NeedData(HEADER)));
    let mut small = std::vec![0u8; 1000];
    let r = WavPackDecoder::open(&mut SliceSource::new(S16), &mut small, &HINT);
    assert!(matches!(r, Err(OpenError::Unsupported(Unsupported::ArenaTooSmall { .. }))));
}

#[test]
fn float_scaling_saturates() {
    assert_eq!((scale(1 << 23, 7), scale(1 << 24, 7), scale(-(1 << 24), 7)), (1 << 30, i32::MAX, i32::MIN));
    assert_eq!((scale(-5, 200), scale(5, -200), scale(-5, -1)), (i32::MIN, 0, -3));
}
