//! Ogg Opus (RFC 7845) around the packets (VER-2): headers that say what the
//! decoder does not play, joined streams, packets that cannot be decoded,
//! seeks before anything was read and behind the end, and granule positions
//! at the end of their range.

use orpheus_audio::{Format, OggCodec, OpenError, Unsupported};
use orpheus_codec_conformance::drive::{self, Cfg, Decoded, Fail};
use orpheus_codec_conformance::ogggen;
use orpheus_codec_conformance::rng::Rng;

const SKIP: u64 = 312;
const CFG: Cfg =
    Cfg { ring: 32 * 1024, chunk: 4096, arena: 1 << 20, force: Some(Format::Ogg(OggCodec::Opus)) };

/// `OpusHead`: channels, mapping family and what follows it.
fn head(channels: u8, family: u8, map: &[u8]) -> Vec<u8> {
    let mut h = b"OpusHead\x01".to_vec();
    h.push(channels);
    h.extend((SKIP as u16).to_le_bytes());
    h.extend(48_000u32.to_le_bytes());
    h.extend([0, 0, family]);
    h.extend(map);
    h
}

/// 20 ms each: CELT, the whole band, stereo, any bits.
fn sound(n: usize, seed: u64) -> Vec<Vec<u8>> {
    let mut rng = Rng::new(seed);
    let mut packet = || {
        let len = 40 + rng.below(100) as usize;
        [0xFC].into_iter().chain((0..len).map(|_| rng.next_u64() as u8)).collect()
    };
    (0..n).map(|_| packet()).collect()
}

/// A file of these packets of 20 ms, four to a page.
fn file(serial: u32, head: Vec<u8>, sound: &[Vec<u8>], first: u64, cut: u64) -> Vec<u8> {
    let mut p = vec![(head, 0), (b"OpusTags\0\0\0\0\0\0\0\0".to_vec(), 0)];
    let end = first.wrapping_add(960 * sound.len() as u64) - cut;
    p.extend(sound.iter().enumerate().map(|(i, s)| (s.clone(), (first + 960 * (i as u64 + 1)).min(end))));
    ogggen::stream(serial, &p, 2, 4)
}

fn plain(sound: &[Vec<u8>]) -> Vec<u8> {
    file(5, head(2, 0, &[]), sound, 0, 0)
}

fn play(f: &[u8]) -> Decoded {
    drive::decode_file(f, &CFG, None).unwrap()
}

#[test]
fn heads() {
    let s = sound(12, 1);
    let want = play(&plain(&s));
    assert_eq!(want.pcm.len() as u64, 2 * (12 * 960 - SKIP));
    assert!(want.pcm.iter().any(|&x| x != 0));
    // One stream for both channels, said the long way.
    assert_eq!(play(&file(5, head(2, 1, &[1, 1, 0, 1]), &s, 0, 0)).pcm, want.pcm);
    let of = |h: Vec<u8>| match drive::decode_file(&file(5, h, &s, 0, 0), &CFG, None) {
        Err(Fail::Open(OpenError::Unsupported(u))) => u,
        r => panic!("{:?}", r.map(|d| d.pcm.len())),
    };
    let channels = Unsupported::Channels;
    assert_eq!(of(head(0, 0, &[])), channels(0));
    assert_eq!(of(head(3, 0, &[])), channels(3));
    assert_eq!(of(head(6, 1, &[4, 2, 0, 4, 1, 2, 3, 5])), channels(6));
    assert_eq!(of(head(2, 255, &[2, 0, 0, 1])), channels(2));
    // Two streams, two mono ones, the channels swapped, a table cut short.
    assert_eq!(of(head(2, 1, &[2, 0, 0, 1])), channels(2));
    assert_eq!(of(head(2, 1, &[1, 0, 0, 1])), channels(2));
    assert_eq!(of(head(2, 1, &[1, 1, 1, 0])), channels(2));
    assert_eq!(of(head(2, 1, &[1, 1, 0])), Unsupported::BadHeader);
    let mut h = head(2, 0, &[]);
    h[8] = 0x10;
    assert_eq!(of(h.clone()), Unsupported::Encoding, "version 1.0");
    h.truncate(18);
    assert_eq!(of(h), Unsupported::BadHeader);
    assert_eq!(of(b"OpusHeat".to_vec()), Unsupported::NotThisFormat);
    // Not the first page; damaged; cut anywhere.
    let mut f = plain(&s);
    let first = 27 + 1 + 19;
    let open = |f: &[u8]| drive::decode_file(f, &CFG, None).map(|_| ()).unwrap_err();
    let bad = Fail::Open(OpenError::Unsupported(Unsupported::BadHeader));
    for n in 4..first {
        assert_eq!(open(&f[..n]), bad, "{n} bytes");
    }
    f[5] = 0;
    assert_eq!(open(&f), bad);
    ogggen::seal(&mut f[..first]);
    assert_eq!(open(&f), bad);
}

/// The last page's granule position cuts the end; a stream joined to the
/// first is not played.
#[test]
fn ends() {
    let s = sound(12, 2);
    let want = play(&plain(&s)).pcm;
    let cut = play(&file(5, head(2, 0, &[]), &s, 0, 700)).pcm;
    assert_eq!(cut, want[..want.len() - 2 * 700]);
    let joined = [plain(&s), file(6, head(2, 0, &[]), &sound(8, 3), 0, 0)].concat();
    assert_eq!(play(&joined).pcm, want);
    // Headers only, and not even those.
    let none = plain(&[]);
    for f in [&none[..], &none[..27 + 1 + 19]] {
        assert_eq!(play(f).pcm, []);
        let r = drive::seek_and_decode(f, &CFG, None, &[5000, 0], 100).unwrap();
        assert!(r.iter().all(|(_, pcm)| pcm.is_empty()));
    }
}

/// What cannot be decoded is as long as it says, or 20 ms: the sound behind
/// it stays where it was.
#[test]
fn packets_that_are_none() {
    let s = sound(60, 4);
    let want = play(&plain(&s)).pcm;
    let huge = [vec![0xFC], vec![0x55; 5000]].concat();
    for (what, p) in [
        ("larger than any", huge),
        ("no frames", vec![0xFF, 0]),
        ("two of an odd length", vec![0xF5, 1, 2, 3]),
        ("empty", vec![]),
    ] {
        let mut s = s.clone();
        s[8] = p;
        let got = play(&plain(&s)).pcm;
        assert_eq!(got.len(), want.len(), "{what}");
        let at = 2 * (8 * 960 - SKIP as usize);
        assert_eq!(got[..at], want[..at], "{what}");
        // The decoder has found back 40 packets on.
        close(&got[2 * 48 * 960..], &want[2 * 48 * 960..], what);
    }
}

fn close(got: &[i32], want: &[i32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    let far = got.iter().zip(want).map(|(a, b)| (a - b).abs()).max().unwrap_or(0);
    assert!(far <= 4, "{what}: {far} off");
}

/// Seeks before anything was decoded, forwards, back, and behind the end.
#[test]
fn seeks() {
    let s = sound(300, 5);
    let f = plain(&s);
    let want = play(&f).pcm;
    let len = want.len() as u64 / 2;
    for first in [0, 40_000, 200_000, len - 10] {
        let targets = [first, 100_000, len + 5, 30_000, u64::MAX, 7];
        let r = drive::seek_and_decode(&f, &CFG, None, &targets, 3000).unwrap();
        for (&t, (at, pcm)) in targets.iter().zip(&r) {
            if t >= len {
                assert_eq!(pcm, &[], "{t}");
                continue;
            }
            assert_eq!(*at, t);
            let from = 2 * t as usize;
            close(pcm, &want[from..from + pcm.len()], &format!("{t}"));
            assert!(pcm.len() as u64 >= 2 * 3000.min(len - t), "{t}");
        }
    }
}

/// Positions up to the last one there is: the same sound, and an end.
#[test]
fn positions_at_the_end_of_their_range() {
    let s = sound(40, 6);
    let want = play(&plain(&s)).pcm;
    for room in [0, 1, 5000, 30_000] {
        let first = u64::MAX - 1 - 960 * 40 - room;
        let f = file(5, head(2, 0, &[]), &s, first, 0);
        assert_eq!(play(&f).pcm, want, "{room}");
        let r = drive::seek_and_decode(&f, &CFG, None, &[u64::MAX, first + 20_000, 0], 500).unwrap();
        assert!(r[2].1.len() >= 1000 && r[2].1[..] == want[..r[2].1.len()], "{room}");
    }
}
