//! Frames put together element by element, whose samples are known: what no
//! encoder writes but the format allows, and what it does not.

use orpheus_audio::mp4::{Mp4Codec, Mp4Track};
use orpheus_audio::{ContainerInfo, Decoder, OpenError, SliceSource, Unsupported};
use orpheus_codec_alac::AlacDecoder;
use orpheus_codec_conformance::aacgen::Bits;
use orpheus_codec_conformance::alacgen::{Shape, config, residuals};
use orpheus_codec_conformance::drive::{Cfg, Decoded, Fail, decode_file};
use orpheus_codec_conformance::mp4gen::Mp4;

const STEREO: Shape = Shape { depth: 16, channels: 2, frame: 300, rate: 44_100 };
const MONO: Shape = Shape { channels: 1, ..STEREO };

fn file(s: Shape, frames: &[Vec<u8>]) -> Mp4 {
    Mp4 {
        alac: true,
        config: config(s),
        samples: frames.to_vec(),
        delta: s.frame,
        last_delta: s.frame,
        ..Mp4::default()
    }
}

fn decode(f: &[u8]) -> Result<Decoded, OpenError> {
    decode_file(f, &Cfg::device(64 * 1024), Some("m4a")).map_err(|e| match e {
        Fail::Open(e) => e,
        e => panic!("{e:?}"),
    })
}

/// The samples of channel `c` in frame `n`.
fn sound(s: Shape, n: usize, c: usize, len: u32) -> Vec<i32> {
    let max = 1i32 << (s.depth - 2);
    (0..len as i32).map(|i| ((i * 37 + n as i32 * 1001 + c as i32 * 77_777) * 53) % max).collect()
}

/// How an element's samples are written.
#[derive(Debug, Clone, Copy, PartialEq)]
enum How {
    Plain,
    /// Coded without prediction or stereo matrix, this many low bytes apart.
    Coded(u32),
}

fn element(b: &mut Bits, s: Shape, tag: u32, x: &[Vec<i32>], how: How) {
    let n = x[0].len() as u32;
    b.put(tag, 3);
    b.put(0, 16);
    b.put(u32::from(n != s.frame), 1);
    let low = if let How::Coded(l) = how { l } else { 0 };
    b.put(low, 2);
    b.put(u32::from(how == How::Plain), 1);
    if n != s.frame {
        b.put(n, 32);
    }
    if how == How::Plain {
        for i in 0..n as usize {
            x.iter().for_each(|x| b.put(x[i] as u32, s.depth));
        }
        return;
    }
    b.put(0, 16);
    for _ in x {
        // Mode 0, shift 9, factor 4 (of 4), order 0.
        b.put(0x9, 8);
        b.put(4 << 5, 8);
    }
    for i in 0..n as usize {
        x.iter().for_each(|x| b.put(x[i] as u32, 8 * low));
    }
    let n_ch = x.len() as u32;
    for x in x {
        let high: Vec<i32> = x.iter().map(|&x| x >> (8 * low)).collect();
        residuals(b, &high, 40, s.depth - 8 * low + n_ch - 1);
    }
}

fn frame(s: Shape, n: usize) -> Vec<u8> {
    let mut b = Bits::default();
    let x: Vec<_> = (0..s.channels).map(|c| sound(s, n, c, s.frame)).collect();
    element(&mut b, s, s.channels as u32 - 1, &x, How::Plain);
    b.put(7, 3);
    b.finish()
}

fn interleaved(s: Shape, x: &[Vec<i32>]) -> Vec<i32> {
    let up = if s.depth > 16 { 32 - s.depth } else { 0 };
    (0..x[0].len()).flat_map(|i| x.iter().map(move |x| x[i] << up)).collect()
}

fn pcm(s: Shape, n: usize) -> Vec<i32> {
    interleaved(s, &(0..s.channels).map(|c| sound(s, n, c, s.frame)).collect::<Vec<_>>())
}

/// Frame 1 of three is `odd`: its samples as decoded, the others checked.
fn middle(s: Shape, odd: Vec<u8>) -> (Vec<i32>, u32) {
    let d = decode(&file(s, &[frame(s, 0), odd, frame(s, 2)]).write()).unwrap();
    let n = s.frame as usize * s.channels;
    assert!(d.pcm[..n] == pcm(s, 0) && d.pcm[d.pcm.len() - n..] == pcm(s, 2), "its neighbours");
    (d.pcm[n..d.pcm.len() - n].to_vec(), d.corrupt)
}

/// Every sample size, one and two channels, plain and coded, with their low
/// bits apart.
#[test]
fn samples_of_every_size() {
    for depth in [16, 20, 24] {
        for channels in [1, 2] {
            let s = Shape { depth, channels, ..STEREO };
            for how in [How::Plain, How::Coded(0), How::Coded(1), How::Coded(2)] {
                if how == How::Coded(2) && depth == 16 {
                    continue;
                }
                let x: Vec<_> = (0..channels).map(|c| sound(s, 1, c, s.frame)).collect();
                let mut b = Bits::default();
                element(&mut b, s, channels as u32 - 1, &x, how);
                b.put(7, 3);
                let (got, corrupt) = middle(s, b.finish());
                assert_eq!(corrupt, 0, "{s:?} {how:?}");
                assert!(got == interleaved(s, &x), "{s:?} {how:?}");
            }
        }
    }
}

/// Data and fill elements of every way to state a length, two single
/// channels for a pair, a low-frequency channel, a missing channel.
#[test]
fn elements_without_sound_are_skipped() {
    let x: Vec<_> = (0..2).map(|c| sound(STEREO, 1, c, 300)).collect();
    let mut b = Bits::default();
    // Data: (align, bytes).
    for (align, n) in [(0, 0), (0, 3), (1, 7), (1, 254), (0, 255), (1, 510)] {
        b.put(4, 3);
        b.put(0, 4);
        b.put(align, 1);
        b.put(n.min(255), 8);
        if n >= 255 {
            b.put(n - 255, 8);
        }
        if align == 1 {
            b.align();
        }
        (0..n).for_each(|_| b.put(0x35, 8));
    }
    element(&mut b, STEREO, 0, &x[..1], How::Plain);
    // Fill: 14 bytes and less in 4 bits, else 15 and the rest plus one.
    for n in [0, 1, 14, 15, 200, 269] {
        b.put(6, 3);
        b.put(n.min(15), 4);
        if n >= 15 {
            b.put(n - 14, 8);
        }
        (0..n).for_each(|_| b.put(0xFF, 8));
    }
    element(&mut b, STEREO, 3, &x[1..], How::Coded(0));
    b.put(7, 3);
    let (got, corrupt) = middle(STEREO, b.finish());
    assert_eq!(corrupt, 0);
    assert!(got == interleaved(STEREO, &x));

    // The left channel only: the right one is silent, not the last frame's.
    let mut b = Bits::default();
    element(&mut b, STEREO, 0, &x[..1], How::Plain);
    b.put(7, 3);
    let (got, corrupt) = middle(STEREO, b.finish());
    assert_eq!(corrupt, 0);
    assert!(got == interleaved(STEREO, &[x[0].clone(), vec![0; 300]]));
}

/// Set `n` bits from bit `at` on.
fn forged(f: &[u8], at: usize, n: usize, v: u32) -> Vec<u8> {
    let mut f = f.to_vec();
    for i in 0..n {
        let (byte, bit) = ((at + i) / 8, 7 - (at + i) % 8);
        f[byte] = f[byte] & !(1 << bit) | ((v >> (n - 1 - i) & 1) as u8) << bit;
    }
    f
}

/// What an element cannot say: that frame is lost and reported, once.
///
/// 2026-12-26: 16-bit samples with 16 low bits apart leave nothing to code:
/// they were decoded with shifts by 32 (noise; a panic in a checked build).
#[test]
fn regress_nonsense_in_an_element_costs_that_frame() {
    let low = |s: Shape, x: &[Vec<i32>], low| {
        let mut b = Bits::default();
        element(&mut b, s, x.len() as u32 - 1, x, How::Coded(low));
        b.put(7, 3);
        b.finish()
    };
    let coded = |s, x: &[Vec<i32>]| low(s, x, 0);
    let x: Vec<_> = (0..2).map(|c| sound(STEREO, 1, c, 300)).collect();
    let pair = coded(STEREO, &x);
    let two = |second: &[i32]| {
        let mut b = Bits::default();
        element(&mut b, STEREO, 0, &x[..1], How::Plain);
        element(&mut b, STEREO, 0, &[second.to_vec()], How::Plain);
        b.put(7, 3);
        b.finish()
    };
    // Tag 3 bits, instance 4, unused 12, partial 1, low 2, plain 1, mix 8+8.
    let cases = [
        ("a coupling element", STEREO, forged(&pair, 0, 3, 2)),
        ("a program element", STEREO, forged(&pair, 0, 3, 5)),
        ("a pair in a mono stream", MONO, pair.clone()),
        ("unused bits set", STEREO, forged(&pair, 18, 1, 1)),
        ("24 low bits", STEREO, forged(&pair, 20, 2, 3)),
        ("all 16 bits low, two channels", STEREO, low(STEREO, &x, 2)),
        ("all 16 bits low", MONO, low(MONO, &x[..1], 2)),
        ("no samples", STEREO, forged(&forged(&pair, 19, 1, 1), 23, 32, 0)),
        ("more samples than a frame has", STEREO, forged(&forged(&pair, 19, 1, 1), 23, 32, 301)),
        ("a shift of 32", STEREO, forged(&pair, 23, 8, 32)),
        ("channels of different length", STEREO, two(&x[1][..200])),
    ];
    for (what, s, f) in cases {
        let (got, corrupt) = middle(s, f);
        assert_eq!((corrupt, got.len()), (1, 0), "{what}");
    }
    // A run of zeros longer than what is left: one sample, then silence.
    let mut quiet = coded(STEREO, &[vec![0; 300], vec![0; 300]]);
    let at = quiet.len();
    assert!(at < 40);
    quiet = forged(&quiet, 23 + 16 + 32 + 2, 9, 0x1FF);
    quiet.resize(400, 0xFF);
    assert_eq!(middle(STEREO, quiet).1, 1);
}

/// 2026-12-31 (fuzz target `mp4`): a fill element whose length goes on in a
/// second byte that is 0 has 14 bytes. The sum went through 0 - 1: a panic in
/// a checked build; the player's, unchecked, came to the right length.
#[test]
fn regress_a_fill_element_of_14_bytes_in_the_long_form() {
    let x: Vec<_> = (0..2).map(|c| sound(STEREO, 1, c, 300)).collect();
    let mut b = Bits::default();
    b.put(6, 3);
    b.put(15, 4);
    b.put(0, 8);
    (0..14).for_each(|_| b.put(0xFF, 8));
    element(&mut b, STEREO, 1, &x, How::Plain);
    b.put(7, 3);
    let (got, corrupt) = middle(STEREO, b.finish());
    assert_eq!((corrupt, got.len()), (0, 600));
}

/// Cut anywhere: what came before the last frame plays, nothing hangs.
#[test]
fn files_cut_short() {
    for how in [How::Plain, How::Coded(0)] {
        let x: Vec<_> = (0..2).map(|c| sound(STEREO, 1, c, 300)).collect();
        let mut b = Bits::default();
        element(&mut b, STEREO, 1, &x, how);
        b.put(7, 3);
        let last = b.finish();
        let f = file(STEREO, &[frame(STEREO, 0), last.clone()]).write();
        let start = f.len() - last.len();
        for cut in (start..f.len()).step_by(7) {
            let d = decode(&f[..cut]).unwrap();
            assert!(d.pcm == pcm(STEREO, 0), "{how:?}: {} bytes left", cut - start);
            assert_eq!(d.corrupt, 1, "{how:?}: {} bytes left", cut - start);
        }
    }
}

#[test]
fn configurations_that_are_refused() {
    let good = config(STEREO);
    let open = |config: Vec<u8>| {
        let m = Mp4 { config, ..file(STEREO, &[frame(STEREO, 0)]) };
        decode(&m.write()).map(|d| d.pcm.len())
    };
    assert_eq!(open(good.clone()), Ok(600));
    let with = |at: usize, v: &[u8]| {
        let mut c = good.clone();
        c[at..at + v.len()].copy_from_slice(v);
        open(c)
    };
    let no = |u| Err(OpenError::Unsupported(u));
    // (That one the container's reader refuses.)
    assert_eq!(open(good[..23].to_vec()), no(Unsupported::Encoding));
    assert_eq!(with(4, &[1]), no(Unsupported::Encoding));
    assert_eq!(with(5, &[32]), no(Unsupported::BitDepth(32)));
    assert_eq!(with(9, &[6]), no(Unsupported::Channels(6)));
    assert_eq!(with(9, &[0]), no(Unsupported::Channels(0)));
    assert_eq!(with(0, &4097u32.to_be_bytes()), no(Unsupported::FrameTooLarge));
    assert_eq!(with(0, &15u32.to_be_bytes()), no(Unsupported::BadHeader));
    assert_eq!(with(8, &[0]), no(Unsupported::BadHeader));
    assert_eq!(with(8, &[17]), no(Unsupported::BadHeader));
    assert_eq!(with(20, &[0; 4]), no(Unsupported::BadHeader));
}

/// A frame of fewer samples than the predictor looks back: they only add
/// up. (And a single channel has no stereo matrix, whatever its element
/// says.)
#[test]
fn a_frame_shorter_than_its_prediction() {
    let x = [700, 650, -20, -21, 4000];
    let mut b = Bits::default();
    // Single channel, partial, 5 samples; matrix 3, 77.
    b.put(0, 19);
    b.put(1, 1);
    b.put(0, 3);
    b.put(5, 32);
    b.put(3, 8);
    b.put(77, 8);
    // Shift 9, factor 4, order 6.
    b.put(0x9, 8);
    b.put(4 << 5 | 6, 8);
    (0..6).for_each(|_| b.put(1234, 16));
    let steps: Vec<_> = x.iter().scan(0, |last, &x| Some(x - std::mem::replace(last, x))).collect();
    residuals(&mut b, &steps, 40, 16);
    b.put(7, 3);
    assert_eq!(middle(MONO, b.finish()), (x.to_vec(), 0));
}

/// Without the container's track, or with another codec's, there is
/// nothing to open.
#[test]
fn only_alac_tracks() {
    let file = file(STEREO, &[frame(STEREO, 0)]).write();
    let mut src = SliceSource::new(&file);
    let track = Mp4Track::default();
    for mp4 in [None, Some(&track)] {
        let hint = ContainerInfo { mp4, ..ContainerInfo::default() };
        let refused = Some(OpenError::Unsupported(Unsupported::NotThisFormat));
        assert_eq!(AlacDecoder::inspect(&src, &hint).err(), refused);
        assert_eq!(AlacDecoder::open(&mut src, &mut [0; 100], &hint).err(), refused);
    }
    // The right one, with a bad configuration.
    let track = Mp4Track { codec: Mp4Codec::Alac, ..track };
    let hint = ContainerInfo { mp4: Some(&track), ..ContainerInfo::default() };
    let refused = Some(OpenError::Unsupported(Unsupported::BitDepth(0)));
    assert_eq!(AlacDecoder::open(&mut src, &mut [0; 100], &hint).err(), refused);
}

/// Delay and padding inside the file: cut to the sample.
#[test]
fn trimmed_to_the_sample() {
    let frames: Vec<_> = (0..6).map(|n| frame(STEREO, n)).collect();
    let all: Vec<_> = (0..6).flat_map(|n| pcm(STEREO, n)).collect();
    let m = Mp4 { smpb: Some((310, 700, 1800 - 1010)), ..file(STEREO, &frames) };
    let d = decode(&m.write()).unwrap();
    assert_eq!((d.info.delay, d.info.padding, d.info.frames), (310, 700, Some(790)));
    assert!(d.pcm == all[620..2 * 1100]);
}
