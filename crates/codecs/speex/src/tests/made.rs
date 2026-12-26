//! Streams put together here from the packets of the real ones, or bit by
//! bit: long ones for the seek, every sub-mode, what is between the frames,
//! what is refused.

use std::vec::Vec;

use orpheus_codec_conformance::card::Card;
use orpheus_codec_conformance::ogggen;
use orpheus_codec_conformance::rng::Rng;

use super::*;

/// The packets of a stream.
fn packets(file: &[u8]) -> Vec<Vec<u8>> {
    let mut src = SliceSource::new(file);
    let mut r = PacketReader::new();
    r.select(u32::from_le_bytes(file[14..18].try_into().unwrap()));
    let mut buf = [0u8; 2048];
    let mut out = Vec::new();
    while let Next::Packet(p) = r.next_packet(&mut src, &mut buf) {
        out.push(buf[..p.len].to_vec());
    }
    out
}

/// The two headers of `like`, then `audio` with `samples` each, `per_page`
/// on a page; granule positions count from `-skew`.
fn stream(like: &[u8], audio: &[Vec<u8>], samples: u64, skew: u64, per_page: usize) -> Vec<u8> {
    let head = packets(like).into_iter().take(2).map(|p| (p, 0));
    let audio = audio.iter().zip(1..).map(|(p, n)| (p.clone(), (n * samples).wrapping_sub(skew)));
    ogggen::stream(77, &head.chain(audio).collect::<Vec<_>>(), 2, per_page)
}

/// Decode everything, whatever is damaged: samples, errors.
fn play(file: &[u8]) -> (Vec<i16>, usize) {
    let mut src = SliceSource::new(file);
    let mut arena = std::vec![0u8; ARENA_MIN * 4];
    let (mut d, _) = SpeexDecoder::open(&mut src, &mut arena, &ContainerInfo::default()).unwrap();
    let (mut out, mut bad) = (Vec::new(), 0);
    loop {
        match d.decode(&mut src) {
            Ok(Step::Pcm(PcmBlock::I16(s))) => out.extend_from_slice(s),
            Ok(Step::EndOfStream) => break,
            Err(DecodeError::Corrupt) => bad += 1,
            s => panic!("{s:?}"),
        }
    }
    // It stays there.
    assert!(matches!(d.decode(&mut src), Ok(Step::EndOfStream)));
    (out, bad)
}

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn put(&mut self, v: u32, n: u32) -> &mut Self {
        self.0.extend((0..n).rev().map(|i| v >> i & 1 != 0));
        self
    }

    fn noise(&mut self, rng: &mut Rng, n: u32) -> &mut Self {
        (0..n).for_each(|_| self.0.push(rng.below(2) == 1));
        self
    }

    fn bytes(&self) -> Vec<u8> {
        // Filled up with a terminator (as far as there is room for one).
        let mut b = self.0.clone();
        while b.len() % 8 != 0 {
            b.push(b.len() > self.0.len());
        }
        b.chunks(8).map(|c| c.iter().fold(0, |a, &b| a << 1 | u8::from(b))).collect()
    }
}

/// Seeks far into streams that are searched by granule position: the same
/// sound as playing up to there (as near as the predictors converge).
#[test]
fn seeks_in_long_streams() {
    for (like, samples, skew) in [(NB, 160, 40), (WB2, 320, 0), (UWB, 1920, 129)] {
        let all = packets(like);
        // (The last packet may have fewer frames.)
        let audio: Vec<_> =
            all[2..all.len() - 1].iter().cycle().take(96_000 / samples as usize).cloned().collect();
        for per_page in [1, 7, 50] {
            let mut file = stream(like, &audio, samples, skew, per_page);
            let (info, whole, _) = decode_all(&file, 0, 0);
            let ch = usize::from(info.channels);
            let total = (whole.len() / ch) as u64;
            assert_eq!(total, audio.len() as u64 * samples);
            let targets =
                [total / 2, 0, total - 1, 30_000, 30_001, 41_000, total / 5 * 4, 25_000, total, 200_000];
            for (chained, bisect) in [(false, true), (false, false), (true, true), (true, false)] {
                if chained && bisect {
                    // Another stream behind it, which is not played.
                    file.extend(ogggen::stream(78, &[(all[0].clone(), 0), (all[1].clone(), 0)], 2, 1));
                }
                for ((landed, pcm), t) in seek_then(&file, &targets, 1000, bisect).iter().zip(targets) {
                    assert_eq!(*landed, t);
                    let s = (t.min(total) as usize) * ch;
                    let want = &whole[s..(s + 1000 * ch).min(whole.len())];
                    assert_eq!(pcm.len(), want.len(), "{t} of {total}, {per_page} per page");
                    let db = rms_db(pcm, want);
                    assert!(pcm.is_empty() || db < -57.0, "{t} of {total}, {per_page} per page: {db:.1} dB");
                }
            }
        }
    }
}

/// The granule positions start anew in the middle (files joined without
/// writing them again), and a card that does not answer: a seek into the
/// first half is right, at once or when it is tried again.
#[test]
fn seeks_with_odd_positions_and_card_errors() {
    let all = packets(NB);
    let audio: Vec<_> = all[2..].iter().cycle().take(3000).cloned().collect();
    let head = all[..2].iter().map(|p| (p.clone(), 0));
    let packets = audio.iter().enumerate().map(|(n, p)| {
        let n = n as u64 + 1;
        (p.clone(), if n <= 1500 { 1_000_000 + n * 160 } else { (n - 1500) * 160 })
    });
    let odd = ogggen::stream(77, &head.chain(packets).collect::<Vec<_>>(), 2, 4);
    let (_, whole, _) = decode_all(&odd, 0, 0);
    for (file, targets) in [(odd, [20_000, 133_000]), (stream(NB, &audio, 160, 0, 4), [50_000, 20_000])] {
        let mut reached = true;
        for fail in 0.. {
            if !reached {
                assert!(fail > 3);
                break;
            }
            let mut src = Card::new(&file, 32 * 1024);
            let mut arena = std::vec![0u8; ARENA_MIN];
            let (mut d, _) = SpeexDecoder::open(&mut src, &mut arena, &ContainerInfo::default()).unwrap();
            d.skim_limit = 0;
            src.fail = Some(fail);
            let mut to = |t, src: &mut Card<'_>| {
                loop {
                    match d.seek(src, t) {
                        Ok(SeekStep::Done(at)) => break Ok(at),
                        Ok(SeekStep::NeedData(_)) => src.s.refill(),
                        Err(e) => break Err(e),
                    }
                }
            };
            reached = to(targets[0], &mut src).is_err();
            src.fail = None;
            assert_eq!(to(targets[1], &mut src), Ok(targets[1]));
            let mut got = Vec::new();
            while got.len() < 1000 {
                match d.decode(&mut src).unwrap() {
                    Step::Pcm(PcmBlock::I16(s)) => got.extend_from_slice(s),
                    Step::NeedData(_) => src.s.refill(),
                    s => panic!("{s:?}"),
                }
            }
            let at = targets[1] as usize;
            let db = rms_db(&got[..1000], &whole[at..at + 1000]);
            assert!(db < -57.0, "seek {fail} failed: {db:.1} dB");
        }
    }
}

/// Two recordings with the same serial number joined: both play, and a seek
/// goes into the second one.
///
/// 2026-12-26: the headers of the second one were decoded as frames, a
/// burst of noise.
#[test]
fn regress_headers_in_the_middle_were_played() {
    let audio: Vec<_> = packets(NB)[2..].iter().cycle().take(300).cloned().collect();
    let one = stream(NB, &audio, 160, 0, 7);
    let file = one.repeat(2);
    let (_, one, _) = decode_all(&one, 0, 0);
    let (pcm, bad) = play(&file);
    assert_eq!((bad, pcm.len()), (0, 2 * one.len()));
    let n = one.len() + 20_000;
    let (at, got) = &seek_then(&file, &[n as u64], 800, false)[0];
    assert_eq!(*at, n as u64);
    assert!(rms_db(got, &pcm[n..n + 800]) < -57.0);
}

/// Damage before the first granule position, and a stream without any
/// sound: a seek finds its way or ends.
#[test]
fn seeks_in_damaged_streams() {
    let all = packets(NB);
    let audio: Vec<_> = all[2..].iter().cycle().take(500).cloned().collect();
    let good = stream(NB, &audio, 160, 0, 5);
    let (_, whole, _) = decode_all(&good, 0, 0);
    // The first page with sound: its five packets are lost.
    let third = good.windows(4).enumerate().filter(|w| w.1 == b"OggS").nth(2).unwrap().0;
    let mut bad = good.clone();
    bad[third + 60] ^= 1;
    for bisect in [true, false] {
        let (landed, pcm) = &seek_then(&bad, &[40_000], 1000, bisect)[0];
        assert_eq!((*landed, pcm.len()), (40_000, 1000));
        // Where playing would be: as much later as was lost.
        let db = rms_db(pcm, &whole[40_800..41_800]);
        assert!(db < -57.0, "{bisect}: {db}");
    }
    // Only the headers.
    let empty = stream(NB, &[], 160, 0, 5);
    assert_eq!(play(&empty), (Vec::new(), 0));
    assert_eq!(seek_then(&empty, &[0, 500], 10, true), [(0, Vec::new()), (500, Vec::new())]);
}

/// Every sub-mode of every layer with any parameters, comfort noise and
/// empty packets: each frame has its length, and stepping over them (a
/// seek) leaves the noise generators where decoding does.
#[test]
fn every_submode_decoded_and_skimmed() {
    const NB_BITS: [u32; 9] = [5, 43, 119, 160, 220, 300, 364, 492, 79];
    const HIGH_BITS: [u32; 5] = [4, 36, 112, 192, 352];
    let mut rng = Rng::new(11);
    for (like, layers, samples) in [(NB, 0, 160u64), (WB2, 1, 320), (UWB, 2, 640)] {
        let mut frames = Vec::new();
        for n in 0..400u64 {
            // Null (comfort noise), vocoder, the codebook ones; long
            // stretches of the noisy ones.
            let mode = match n / 40 % 3 {
                0 => rng.below(9) as u32,
                1 => 1,
                _ => 0,
            };
            let mut b = Bits::default();
            b.put(0, 1).put(mode, 4);
            if mode == 1 {
                // Its last field says whether nothing is sent from now on.
                b.noise(&mut rng, 18 + 7 + 4 + 5).put(if n % 4 == 0 { 15 } else { 3 }, 4);
            } else {
                b.noise(&mut rng, NB_BITS[mode as usize] - 5);
            }
            for layer in 0..layers {
                let sub = if layer == 0 { rng.below(5) as u32 } else { rng.below(2) as u32 };
                if (mode < 2 || mode == 3) && n % 3 != 0 {
                    // The packet ends here: no high band.
                    break;
                }
                b.put(1, 1).put(sub, 3).noise(&mut rng, HIGH_BITS[sub as usize] - 4);
            }
            frames.push(b.bytes());
        }
        // Packets without a frame, in the middle and at the end.
        frames.insert(170, Vec::new());
        frames.push(Vec::new());
        let file = stream(like, &frames, samples, 0, 9);
        let (pcm, bad) = play(&file);
        assert_eq!(bad, 0, "{layers} high layers");
        let ch = if layers == 1 { 2 } else { 1 };
        assert_eq!(pcm.len() as u64, 400 * samples * ch);
        assert!(pcm.iter().any(|&s| s != 0));
        // Into the middle of the noise.
        for n in [195u64, 230, 315, 390] {
            let at = n * samples;
            let (_, got) = &seek_then(&file, &[at], 320, false)[0];
            let s = (at * ch) as usize;
            let db = rms_db(got, &pcm[s..s + got.len()]);
            assert!(db < -90.0, "{layers} high layers, frame {n}: {db:.1} dB");
        }
    }
}

/// Messages between the frames, layers a narrowband decoder has no use for:
/// stepped over, the frames sound as without them.
#[test]
fn messages_and_foreign_layers_are_skipped() {
    let all = packets(NB);
    let (_, want, _) = decode_all(NB, 0, 0);
    let mut rng = Rng::new(5);
    let audio: Vec<_> = all[2..]
        .iter()
        .enumerate()
        .map(|(n, p)| {
            let mut b = Bits::default();
            // In-band messages 0 to 15 with their lengths, in turn.
            let id = n as u32 % 16;
            let len = [1, 1, 4, 4, 4, 4, 4, 4, 8, 8, 16, 16, 32, 32, 64, 64][id as usize];
            b.put(0, 1).put(14, 4).put(id, 4).noise(&mut rng, len);
            // The application's own: length in bytes.
            let bytes = n as u32 % 16;
            b.put(0, 1).put(13, 4).put(bytes, 4).noise(&mut rng, 5 + 8 * bytes);
            // One or two high layers.
            for sub in [n % 5, n / 5 % 5].into_iter().take(1 + n % 2) {
                b.put(1, 1).put(sub as u32, 3);
                b.noise(&mut rng, [0, 32, 108, 188, 348][sub]);
            }
            p.iter().for_each(|&p| {
                b.put(u32::from(p), 8);
            });
            b.bytes()
        })
        .collect();
    let (pcm, bad) = play(&stream(NB, &audio, 160, 0, 3));
    assert_eq!(bad, 0);
    assert!(pcm[..want.len().min(pcm.len())] == want[..] && pcm.len() == all[2..].len() * 160);
}

/// Damaged packets are reported, and the sound comes back as it was.
#[test]
fn frames_no_encoder_writes() {
    let audio: Vec<_> = packets(NB)[2..].iter().cycle().take(200).cloned().collect();
    let (good, _) = play(&stream(NB, &audio, 160, 0, 8));
    let one = |b: &mut Bits| b.put(0x5555, 16).put(0x5555, 16).bytes();
    let bad = [
        // A high layer of a sub-mode that does not exist.
        one(Bits::default().put(1, 1).put(5, 3)),
        // Sub-modes 9 to 12.
        one(Bits::default().put(0, 1).put(9, 4)),
        one(Bits::default().put(0, 1).put(12, 4)),
        // Three high layers.
        one(Bits::default().put(0b1000, 4).put(0b1000, 4).put(0b1000, 4)),
    ];
    let mut with = audio.clone();
    for (i, b) in bad.iter().enumerate() {
        with[40 + 10 * i] = b.clone();
    }
    // Any bits at all.
    let mut rng = Rng::new(9);
    for p in &mut with[70..100] {
        p.iter_mut().for_each(|b| *b = rng.below(256) as u8);
    }
    let (got, errors) = play(&stream(NB, &with, 160, 0, 8));
    assert!(errors >= 4);
    assert_eq!(got[..40 * 160], good[..40 * 160]);
    // The last second.
    let n = 8000;
    let db = rms_db(&got[got.len() - n..], &good[good.len() - n..]);
    assert!(db < -57.0, "{db:.1} dB");

    // The high band's: sub-modes 5 to 7 (and 2 to 4 of the third layer).
    for (like, third, sub) in [(WB2, false, 5), (WB2, false, 7), (UWB, true, 2)] {
        let all = packets(like);
        let mut b = Bits::default();
        b.put(0, 5);
        if third {
            b.put(0b1000, 4);
        }
        b.put(1, 1).put(sub, 3).put(0, 32);
        let mut audio: Vec<_> = all[2..].iter().cycle().take(200).cloned().collect();
        audio.insert(3, b.bytes());
        let (_, errors) = play(&stream(like, &audio, 320, 0, 1));
        assert_eq!(errors, 1);
        // Stepped over, it counts for nothing.
        let (_, x) = &seek_then(&stream(like, &audio, 320, 0, 1), &[60_000], 100, false)[0];
        assert!(!x.is_empty());
    }
}

/// 2026-12-26: a frame of comfort noise with a high band made from the low
/// one's innovation (it has none) took the last output for it, read as
/// floating point: NaN, and from there on silence to the end of the file.
/// The same between the second and the third layer.
#[test]
fn regress_folded_comfort_noise_silenced_the_rest() {
    for (like, odd) in [(WB2, &[(0, 5), (0b1001, 4)][..]), (UWB, &[(0, 5), (0b1000, 4), (0b1001, 4)])] {
        let all = packets(like);
        let audio: Vec<_> = all[2..all.len() - 1].iter().cycle().take(120).cloned().collect();
        let (good, _) = play(&stream(like, &audio, 320, 0, 8));
        let mut b = Bits::default();
        odd.iter().for_each(|&(v, n)| {
            b.put(v, n);
        });
        b.put(0xFFFF_FFFF, 32);
        let mut with = audio.clone();
        with[10] = b.bytes();
        let (got, bad) = play(&stream(like, &with, 320, 0, 8));
        assert_eq!(bad, 0);
        let n = 16_000;
        let db = rms_db(&got[got.len() - n..], &good[good.len() - n..]);
        assert!(db < -57.0, "{db:.1} dB");
    }
}

/// 2026-12-26: a high layer that says nothing (4 bits), where a decoder
/// steps over it, was taken for damage: the frame was lost.
#[test]
fn regress_an_empty_layer_cost_the_frame() {
    let all = packets(NB);
    let audio: Vec<_> = all[2..]
        .iter()
        .map(|p| {
            let mut b = Bits::default();
            b.put(0b1000, 4);
            p.iter().for_each(|&p| {
                b.put(u32::from(p), 8);
            });
            b.bytes()
        })
        .collect();
    let (_, want, _) = decode_all(NB, 0, 0);
    let (got, bad) = play(&stream(NB, &audio, 160, 0, 3));
    assert_eq!(bad, 0);
    assert!(got[..want.len()] == want[..]);
}

#[test]
fn headers_that_are_refused() {
    let page = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut p = NB[..28 + 80].to_vec();
        edit(&mut p);
        ogggen::seal(&mut p);
        p
    };
    let inspect = |f: &[u8]| {
        let hint = ContainerInfo::default();
        let mut src = SliceSource::new(f);
        let r = SpeexDecoder::inspect(&src, &hint).map(|p| p.info);
        let opened = SpeexDecoder::open(&mut src, &mut [0; 8192], &hint).map(|(_, i)| i);
        assert_eq!(opened, r);
        r
    };
    // Field `i` of the header (from the sample rate on: 2).
    let field =
        |i: usize, v: i32| inspect(&page(&|p| p[28 + 28 + 4 * i..][..4].copy_from_slice(&v.to_le_bytes())));
    let no = |u| Err(OpenError::Unsupported(u));
    assert_eq!(inspect(&page(&|_| ())).map(|i| i.rate), Ok(8000));
    // Not a first page; damaged; cut; not Ogg.
    assert_eq!(inspect(&page(&|p| p[5] = 0)), no(Unsupported::BadHeader));
    assert_eq!(inspect(&page(&|_| ())[..100]), no(Unsupported::BadHeader));
    let mut f = page(&|_| ());
    f[90] ^= 1;
    assert_eq!(inspect(&f), no(Unsupported::BadHeader));
    assert_eq!(inspect(&[0; 200]), no(Unsupported::NotThisFormat));
    // Another codec; too short; not all of it on the page.
    assert_eq!(inspect(&page(&|p| p[28] = b's')), no(Unsupported::NotThisFormat));
    assert_eq!(inspect(&ogggen::page(1, 0, 2, 0, &[79], &NB[28..28 + 79])), no(Unsupported::NotThisFormat));
    let long = [&NB[28..28 + 80], &[0; 175]].concat();
    assert_eq!(inspect(&ogggen::page(1, 0, 2, 0, &[255], &long)), no(Unsupported::NotThisFormat));
    // Mode, bit-stream version, rate, frames per packet, further headers.
    assert_eq!(field(3, 3), no(Unsupported::Encoding));
    assert_eq!(field(3, -1), no(Unsupported::Encoding));
    assert_eq!(field(4, 3), no(Unsupported::Encoding));
    assert_eq!(field(2, 999), no(Unsupported::Rate(999)));
    assert_eq!(field(2, -5), no(Unsupported::Rate(0)));
    assert_eq!(field(2, 96_001), no(Unsupported::Rate(96_001)));
    assert_eq!(field(9, 65), no(Unsupported::BadHeader));
    assert_eq!(field(9, -1), no(Unsupported::BadHeader));
    assert_eq!(field(10, 256), no(Unsupported::BadHeader));
    assert_eq!(field(10, -1), no(Unsupported::BadHeader));
    // A page longer than anything a source hands out.
    let lacing = [255; 255];
    let huge =
        ogggen::page(1, 0, 2, 0, &lacing, &[&NB[28..28 + 80], &std::vec![0; 255 * 255 - 80][..]].concat());
    assert_eq!(inspect(&huge), no(Unsupported::BadHeader));
    // Byte by byte.
    let mut src = SliceSource::ring(NB, 4096);
    src.seek(0).unwrap();
    while let Err(e) = SpeexDecoder::inspect(&src, &ContainerInfo::default()) {
        let OpenError::NeedData(n) = e else { panic!("{e:?}") };
        assert!(n > src.available() && n <= 108);
        src.trickle(1);
    }
    assert_eq!(src.available(), 108);
}
