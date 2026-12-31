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

const HINT: ContainerInfo =
    ContainerInfo { format: Format::Ape, gapless: None, stream_len: None, mp4: None, mp4_start: None };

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
            Ok(Step::Goto(_)) => unreachable!("not an MP4 file"),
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
    let mut old = NORMAL.to_vec();
    old[4..8].copy_from_slice(&[0x6E, 0x0F, 0xA0, 0x0F]);
    assert_eq!(ins(&old), Err(no(Unsupported::Compression(4000))));
    let mut arena = std::vec![0u8; arena_for(1)];
    let e = ApeDecoder::open(&mut SliceSource::new(&old), &mut arena, &HINT).err();
    assert_eq!(e, Some(no(Unsupported::Compression(4000))));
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

/// A test-only encoder, for files of the versions that added predictions up
/// in 64 bits (5.01 to 8.51; none of them is at hand). The predictions are
/// the decoder's own; what it writes was decoded by `mac` 12.63 as well
/// (AU-11), in both modes.
mod encoder {
    use std::vec::Vec;

    use super::super::*;

    /// The range encoder (`BitArray.cpp`).
    struct Range {
        low: u32,
        range: u32,
        pending: u32,
        help: u32,
        level: [u32; 2],
        out: Vec<u8>,
    }

    impl Range {
        fn carry(&mut self, up: bool) {
            self.out.push(self.pending as u8 + u8::from(up));
            for _ in 0..self.help {
                self.out.push(if up { 0 } else { 0xFF });
            }
            self.help = 0;
        }

        fn normalise(&mut self) {
            while self.range <= 1 << 23 {
                if self.low < 0xFF << 23 || self.low >> 31 != 0 {
                    self.carry(self.low >> 31 != 0);
                    self.pending = self.low >> 23 & 0xFF;
                } else {
                    self.help += 1;
                }
                self.low = self.low << 8 & 0x7FFF_FFFF;
                self.range <<= 8;
            }
        }

        fn symbol(&mut self, start: u32, width: u32, total: u32) {
            self.normalise();
            self.range /= total;
            self.low += self.range * start;
            self.range *= width;
        }

        fn residual(&mut self, r: i32, ch: usize) {
            let v = if r > 0 { 2 * r as u32 - 1 } else { 2 * r.unsigned_abs() };
            let level = self.level[ch];
            let pivot = (level / 32).max(1);
            let (mut q, mut rest) = (v / pivot, v % pivot);
            // A sudden loud sample: announced by an escaped 1.
            let pivot = if q > 1000 {
                self.symbol(u32::from(range::STARTS[63]), (1 << 16) - u32::from(range::STARTS[63]), 1 << 16);
                self.symbol(0, 1, 1 << 16);
                self.symbol(1, 1, 1 << 16);
                (q, rest) = (v >> 15, v & 0x7FFF);
                1 << 15
            } else {
                pivot
            };
            let s = q.min(63) as usize;
            let start = u32::from(range::STARTS[s]);
            let end = range::STARTS.get(s + 1).map_or(1 << 16, |&e| u32::from(e));
            self.symbol(start, end - start, 1 << 16);
            if s == 63 {
                self.symbol(q >> 16, 1, 1 << 16);
                self.symbol(q & 0xFFFF, 1, 1 << 16);
            }
            if pivot < 1 << 16 {
                self.symbol(rest, 1, pivot);
            } else {
                let shift = 16 - pivot.leading_zeros();
                self.symbol(rest >> shift, 1, (pivot >> shift) + 1);
                self.symbol(rest & ((1 << shift) - 1), 1, 1 << shift);
            }
            self.level[ch] = level + v.div_ceil(2) - ((level + 16) >> 5);
        }
    }

    /// `pcm`: interleaved stereo, 24 bits. `wide`: 64-bit sums.
    pub fn encode(pcm: &[i32], level: u16, frame_len: usize, wide: bool) -> Vec<u8> {
        let taps = [0, 16, 64][usize::from(level / 1000 - 1)];
        let mut sums = Sums::new(false);
        if wide {
            sums.mode = Mode::Wide;
        }
        let (mut data, mut table) = (Vec::new(), Vec::new());
        for frame in pcm.chunks(2 * frame_len) {
            table.push(data.len());
            let mut crc = u32::MAX;
            for &s in frame {
                for b in 0..3 {
                    crc = crc_byte(crc, (s >> (8 * b)) as u32);
                }
            }
            data.extend_from_slice(&(!crc >> 1).to_be_bytes());
            let (mut long, mut short) = ([Long::zeroed(); 2], [Short::zeroed(); 2]);
            short.iter_mut().for_each(Short::start);
            let mut e = Range { low: 0, range: 1 << 31, pending: 0, help: 0, level: [1 << 14; 2], out: data };
            // One value through both filters backwards.
            let mut value = |c: usize, v: i32, other: i32| {
                let mut r = v.wrapping_sub({ short[c] }.next(0, other, &mut sums));
                assert_eq!(short[c].next(r, other, &mut sums), v);
                if taps > 0 {
                    let mut p = [0];
                    { long[c] }.run(&mut p, 1, taps, wide);
                    let mut x = [r.wrapping_sub(p[0])];
                    r = x[0];
                    long[c].run(&mut x, 1, taps, wide);
                }
                r
            };
            let mut mid = 0;
            for f in frame.as_chunks::<2>().0 {
                let y = f[1] - f[0];
                let r = value(1, y, mid);
                e.residual(r, 1);
                mid = f[0] + y / 2;
                let r = value(0, mid, y);
                e.residual(r, 0);
            }
            e.normalise();
            let last = (e.low >> 23) + 1;
            e.carry(last > 0xFF);
            e.out.extend_from_slice(&[last as u8, 0, 0, 0]);
            data = e.out;
        }
        data.resize(data.len().next_multiple_of(4), 0);
        for w in data.as_chunks_mut::<4>().0 {
            w.reverse();
        }
        let mut f = Vec::from(*b"MAC ");
        let first = 76 + 4 * table.len();
        let last = pcm.len() / 2 - (table.len() - 1) * frame_len;
        f.extend_from_slice(&[(3990u16).to_le_bytes(), [0; 2]].concat());
        for v in [52, 24, 4 * table.len(), 0, data.len(), 0, 0, 0, 0, 0, 0] {
            f.extend_from_slice(&(v as u32).to_le_bytes());
        }
        f.extend_from_slice(&[level.to_le_bytes(), (1u16 << 5).to_le_bytes()].concat());
        for v in [frame_len, last, table.len(), 24 | 2 << 16, 48000] {
            f.extend_from_slice(&(v as u32).to_le_bytes());
        }
        for t in table {
            f.extend_from_slice(&((first + t) as u32).to_le_bytes());
        }
        f.extend_from_slice(&data);
        f
    }
}

/// `n` stereo frames of 24 bits with loud treble: a sweep up to 20 kHz and
/// noise, `quiet` bits below full scale.
fn treble(n: usize, quiet: u32) -> Vec<i32> {
    let (mut phase, mut seed) = (0f64, 1u32);
    let mut out = Vec::new();
    for i in 0..n {
        phase += core::f64::consts::TAU * (0.1 + 0.32 * i as f64 / n as f64);
        for side in [0.0, 1.0] {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = f64::from(seed as i32) / 2_147_483_648.0;
            let v = 0.7 * (phase + side).sin() + 0.25 * noise;
            out.push((v * 8_388_607.0) as i32 >> quiet);
        }
    }
    out
}

/// Files of 5.01 to 8.51 and others do not say how predictions were added
/// up. The usual way is never doubted wrongly; of the other files, the
/// first frame where it matters is lost, not the ones after it.
///
/// 2026-12-25, found with `mac`'s own files: the first version guessed from
/// a residual's size and took ordinary loud 24-bit files for the other
/// kind: noise and damaged frames.
#[test]
fn regress_ape_loud_24_bit_sums() {
    const LEN: usize = 6000;
    for quiet in [0, 1, 2, 4] {
        let pcm = treble(15_000, quiet);
        let want: Vec<i32> = pcm.iter().map(|&s| s << 8).collect();
        for level in [1000, 2000, 3000] {
            let files = [false, true].map(|wide| encoder::encode(&pcm, level, LEN, wide));
            // Not a test of nothing: the loud ones do differ.
            assert!(quiet > 1 || files[0] != files[1]);
            for (wide, f) in files.iter().enumerate() {
                let (_, out, bad) = decode(f, 0, 0);
                let first = out.iter().zip(&want).position(|(a, b)| a != b);
                if wide == 0 || quiet == 4 {
                    assert_eq!((bad, first, out.len()), (0, None, want.len()), "-{quiet} -c{level} {wide}");
                } else {
                    // The first frame is lost, then the rest is right.
                    assert_eq!(bad, 1, "-{quiet} -c{level}");
                    let tail = 2 * (15_000 - LEN);
                    assert!(out[out.len() - tail..] == want[want.len() - tail..], "-{quiet} -c{level}");
                }
            }
        }
    }
}

/// 2026-12-25, found by `regress_ape_loud_24_bit_sums`: a frame with a wrong
/// checksum took the next one with it, if that one started inside the
/// 32-bit word read last (three of four do).
#[test]
fn regress_ape_frame_after_a_bad_checksum() {
    const LEN: usize = 1200;
    for n in 0..8 {
        let pcm = treble(3 * LEN + 40 * n, 4);
        let want: Vec<i32> = pcm.iter().map(|&s| s << 8).collect();
        let mut f = encoder::encode(&pcm, 1000, LEN, false);
        // The stored checksum's lowest byte: byte 3 of the first word.
        f[76 + 4 * if n == 0 { 3 } else { 4 }] ^= 1;
        let (_, out, bad) = decode(&f, 16 * 1024, 4096);
        assert_eq!(bad, 1);
        let tail = pcm.len() - 2 * LEN;
        assert!(out.len() > tail && out[out.len() - tail..] == want[2 * LEN..], "{n}");
    }
}

/// 2026-12-25, found by the conformance crate's `ape_header_fields_at_
/// their_edges`: a damaged header with four billion frames held a seek, and
/// the way on after a damaged frame, for as many steps (seconds on a PC,
/// minutes on the player).
#[test]
fn regress_ape_frame_count_is_not_walked() {
    let mut f = FAST.to_vec();
    f[64..68].copy_from_slice(&u32::MAX.to_le_bytes());
    f[3000] ^= 0x10;
    let t = std::time::Instant::now();
    let mut src = SliceSource::new(&f);
    let mut arena = std::vec![0u8; arena_for(u32::MAX)];
    let (mut d, info) = ApeDecoder::open(&mut src, &mut arena, &HINT).unwrap();
    for _ in 0..20 {
        let to = info.frames.unwrap() - 5;
        assert_eq!(d.seek(&mut src, to).unwrap(), SeekStep::Done(to));
        while !matches!(d.decode(&mut src), Ok(Step::EndOfStream)) {}
    }
    assert!(t.elapsed().as_secs() < 5);
}

/// 2026-12-31 (fuzz target `ape`): a damaged header whose frames take more
/// than 2^64 bytes with what comes before them: the sum went over, a panic in
/// a checked build. The player's is not checked: the end lay anywhere.
#[test]
fn regress_ape_size_of_the_frames_past_64_bits() {
    let (_, whole, _) = decode(FAST, 0, 0);
    let word = |i: usize| u64::from(u32::from_le_bytes(FAST[8 + 4 * i..][..4].try_into().unwrap()));
    let before = word(0) + word(1) + word(2) + word(3);
    // One past the edge, at it, and just below, where the next sum goes over.
    for size in [u64::MAX, u64::MAX - before + 1, u64::MAX - before, u64::MAX - before - 3] {
        let mut f = FAST.to_vec();
        f[24..32].copy_from_slice(&size.to_le_bytes());
        for ring in [0, 16 * 1024] {
            let (info, out, _) = decode(&f, ring, 4096);
            assert_eq!(info.frames, Some(whole.len() as u64));
            assert!(out.len() <= whole.len(), "{size:#x}");
        }
    }
}

/// More frames than the table keeps (two hours of audio): every second one
/// is known.
#[test]
fn seeks_in_a_file_with_more_frames_than_entries() {
    const LEN: usize = 9;
    let pcm = treble(LEN * (ENTRIES + 700) + 4, 2);
    let want: Vec<i32> = pcm.iter().map(|&s| s << 8).collect();
    let mut f = encoder::encode(&pcm, 1000, LEN, false);
    let total = (pcm.len() / 2) as u64;
    let at = |f: &[u8], to: u64| {
        let mut src = SliceSource::ring(f, 16 * 1024);
        let mut arena = std::vec![0u8; arena_for(u32::MAX)];
        let (mut d, info) = ApeDecoder::open(&mut src, &mut arena, &HINT).unwrap();
        assert_eq!(info.frames, Some(total));
        while let SeekStep::NeedData(_) = d.seek(&mut src, to).unwrap() {
            src.trickle(4096);
        }
        let mut out = Vec::new();
        while out.len() < 200 {
            match d.decode(&mut src) {
                Ok(Step::Pcm(PcmBlock::I32(s))) => out.extend_from_slice(s),
                Ok(Step::NeedData(_)) => {
                    src.trickle(4096);
                }
                Ok(Step::EndOfStream) => break,
                Ok(Step::Goto(_)) => unreachable!("not an MP4 file"),
                Ok(Step::Pcm(PcmBlock::I16(_))) => panic!(),
                Err(_) => out.clear(),
            }
        }
        out
    };
    for to in [0, 8, 9, 17, 18, 20_000, 20_005, 43_163, total - 5, total - 1] {
        let out = at(&f, to);
        let i = 2 * to as usize;
        assert!(!out.is_empty() && out[..] == want[i..i + out.len()], "{to}");
    }
    // Frame 101 damaged: on from 102.
    let table = |k: usize| u32::from_le_bytes(f[76 + 4 * k..][..4].try_into().unwrap()) as usize;
    let b = table(101) - table(0);
    let b = table(0) + (b ^ 3);
    f[b] ^= 0x10;
    let out = at(&f, 101 * LEN as u64);
    assert_eq!(out[..], want[2 * 102 * LEN..][..out.len()]);
}

/// From silence to full scale: numbers that need both ways of writing large
/// ones.
#[test]
fn sudden_loud_samples() {
    let mut pcm = std::vec![0; 6000];
    for (i, s) in pcm.iter_mut().enumerate().skip(2000) {
        *s = match i % 700 {
            0..100 => 8_388_607 - i as i32,
            100..200 => -8_388_608 + i as i32,
            200 => 70_000,
            _ => 0,
        };
    }
    let want: Vec<i32> = pcm.iter().map(|&s| s << 8).collect();
    let f = encoder::encode(&pcm, 1000, 6000, false);
    assert!(decode(&f, 0, 0) == decode(&f, 16 * 1024, 4096));
    let (_, out, bad) = decode(&f, 0, 0);
    assert!(bad == 0 && out == want);
    // Damaged there: at most one report (none if the file ended before it
    // showed), and never sound of another length.
    for at in (100..f.len() - 8).step_by(7) {
        let mut f = f.clone();
        f[at] ^= 0x55;
        let (_, out, bad) = decode(&f, 0, 0);
        assert!(bad <= 1 && out.len() < want.len(), "{at}: {bad}, {}", out.len());
    }
}

/// A table that has frame 2 start inside frame 1: after damage there, the
/// next frame behind the read position is played, which is frame 3.
#[test]
fn a_table_that_goes_back() {
    const LEN: usize = 1200;
    let pcm = treble(5 * LEN, 2);
    let want: Vec<i32> = pcm.iter().map(|&s| s << 8).collect();
    let mut f = encoder::encode(&pcm, 1000, LEN, false);
    let one = u32::from_le_bytes(f[80..84].try_into().unwrap());
    f[84..88].copy_from_slice(&(one + 40).to_le_bytes());
    let (_, out, bad) = decode(&f, 16 * 1024, 4096);
    assert_eq!(bad, 1);
    assert!(out[..2 * LEN] == want[..2 * LEN]);
    assert!(out.ends_with(&want[6 * LEN..]) && out.len() < 9 * LEN);
}

/// Silent frames hold no codes. The last one's checksum is wrong, which
/// shows without another byte read: reported, once, whatever follows.
#[test]
fn a_silent_last_frame_with_a_bad_checksum() {
    let pcm = std::vec![0; 6000];
    let mut f = encoder::encode(&pcm, 1000, 3000, false);
    f.truncate(76);
    f[16..20].copy_from_slice(&0u32.to_le_bytes());
    f[24..28].copy_from_slice(&16u32.to_le_bytes());
    f[64..68].copy_from_slice(&1u32.to_le_bytes());
    let mut crc = u32::MAX;
    (0..9000 * 2).for_each(|_| crc = crc_byte(crc, 0));
    let last = 5999 / (2 * FRAMES) * 2 * FRAMES;
    for (sum, tail, bad, n) in [(0, 40, 0, 6000), (1, 40, 1, last), (1, 0, 1, last)] {
        let mut f = f.clone();
        for w in [(!crc >> 1 | 1 << 31) ^ sum, 3, 0, 0] {
            f.extend(w.to_le_bytes());
        }
        f.extend(std::vec![b'T'; tail]);
        let (_, out, errors) = decode(&f, 0, 0);
        assert_eq!((errors, out.len()), (bad, n), "{sum} {tail}");
        assert!(out.iter().all(|&s| s == 0));
    }
}

/// Nothing in it: a file, of no length.
#[test]
fn a_file_without_frames() {
    let mut f = encoder::encode(&treble(20, 0), 1000, 20, false);
    f[60..68].fill(0);
    let (info, out, bad) = decode(&f, 0, 0);
    assert_eq!((info.frames, out.len(), bad), (Some(0), 0, 0));
}
