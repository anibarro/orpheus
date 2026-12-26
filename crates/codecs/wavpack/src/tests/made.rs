//! Files put together from the blocks of real ones: other headers and
//! metadata, long files, missing and damaged blocks.

use std::vec::Vec;

use orpheus_audio::SourceError;
use orpheus_codec_conformance::card::Card;

use super::*;

/// A block taken apart.
#[derive(Debug, Clone)]
struct Parts {
    header: [u8; HEADER],
    /// Id (with the flag for data a decoder may ignore) and bytes.
    pieces: Vec<(u8, Vec<u8>)>,
}

impl Parts {
    fn flags(&self) -> u32 {
        u32::from_le_bytes(self.header[24..28].try_into().unwrap())
    }

    fn set_flags(&mut self, f: u32) {
        self.header[24..28].copy_from_slice(&f.to_le_bytes());
    }

    fn piece(&mut self, id: u8) -> &mut Vec<u8> {
        &mut self.pieces.iter_mut().find(|p| p.0 == id).unwrap().1
    }

    fn samples(&self) -> u32 {
        u32::from_le_bytes(self.header[20..24].try_into().unwrap())
    }

    fn write(&self, first: u64, total: Option<u64>) -> Vec<u8> {
        let mut b = self.header.to_vec();
        for (id, p) in &self.pieces {
            let words = p.len().div_ceil(2);
            let id = id | if p.len() % 2 == 1 { 0x40 } else { 0 };
            if words < 256 {
                b.extend([id, words as u8]);
            } else {
                b.extend([id | 0x80, words as u8, (words >> 8) as u8, (words >> 16) as u8]);
            }
            b.extend(p);
            b.resize(b.len() + p.len() % 2, 0);
        }
        let size = (b.len() - 8) as u32;
        b[4..8].copy_from_slice(&size.to_le_bytes());
        // 40 bits; the total counts from 2^32 − 1 on one further.
        let t = total.map_or(u64::from(u32::MAX), |t| t + t / u64::from(u32::MAX));
        b[12..16].copy_from_slice(&(t as u32).to_le_bytes());
        b[11] = (t >> 32) as u8;
        b[16..20].copy_from_slice(&(first as u32).to_le_bytes());
        b[10] = (first >> 32) as u8;
        b
    }
}

/// The blocks with samples.
fn parts(f: &[u8]) -> Vec<Parts> {
    blocks(f)
        .into_iter()
        .map(|at| {
            let b = Block::parse(&View::new(&f[at..], &[])).unwrap();
            let mut left = &f[at + HEADER..][..b.bytes as usize];
            let mut pieces = Vec::new();
            while !left.is_empty() {
                let m = Meta::parse(&View::new(left, &[])).unwrap();
                let p = &left[m.head as usize..][..m.size as usize];
                pieces.push((left[0] & 0x3F, p[..(m.size - m.odd) as usize].to_vec()));
                left = &left[(m.head + m.size) as usize..];
            }
            Parts { header: f[at..at + HEADER].try_into().unwrap(), pieces }
        })
        .collect()
}

/// The blocks one after the other from frame `base` on.
fn join(blocks: &[Parts], base: u64) -> Vec<u8> {
    let total = blocks.iter().map(|b| u64::from(b.samples())).sum();
    let mut at = base;
    let mut f = Vec::new();
    for b in blocks {
        f.extend(b.write(at, Some(total)));
        at += u64::from(b.samples());
    }
    f
}

/// Taken apart and put together, it is the same file (less its checksums).
#[test]
fn parts_make_the_whole() {
    for f in [S16, S24, HYBRID] {
        let (_, whole, _) = decode(f, 0, 0);
        assert_eq!(decode(&join(&parts(f), 0), 0, 0).1, whole);
    }
}

/// `f` of block 1's samples (as stored, right-justified): what `edit` makes
/// of that block must sound like.
fn changed(file: &[u8], edit: impl Fn(&mut Parts), f: impl Fn(i32) -> i32) {
    let (info, whole, _) = decode(file, 0, 0);
    let mut p = parts(file);
    p.iter_mut().for_each(edit);
    let (new, got, bad) = decode(&join(&p, 0), 0, 0);
    assert_eq!(bad, 0);
    let (up, down) = (
        if new.bits > 16 { 32 } else { 16 } - u32::from(new.bits),
        if info.bits > 16 { 32 } else { 16 } - u32::from(info.bits),
    );
    let want: Vec<_> = whole.iter().map(|&s| f(s >> down) << up).collect();
    let at = got.iter().zip(&want).position(|(a, b)| a != b);
    assert!(got == want, "sample {at:?}: {:?}", at.map(|i| (whole[i], got[i], want[i])));
}

/// `ID_INT32_INFO`: low bits all alike are not stored but counted. Applied
/// here one by one.
#[test]
fn redundant_low_bits_come_back() {
    let bit = |kind: usize, v: i32| match kind {
        0 => v << 1,
        1 => v << 1 | 1,
        _ => v << 1 | v & 1,
    };
    // The file has 8 bits of room: take it as 24-bit.
    let edit = |fix: [u8; 4], bytes: u32| {
        move |p: &mut Parts| {
            p.set_flags(p.flags() & !flag::BYTES_STORED | (bytes - 1) | flag::INT32);
            p.pieces.insert(0, (id::INT32, fix.to_vec()));
        }
    };
    for kind in 0..3 {
        for n in [1, 5, 8] {
            let mut fix = [0; 4];
            fix[1 + kind] = n;
            changed(S16, edit(fix, 3), |v| (0..n).fold(v, |v, _| bit(kind, v)));
            // Lossy 32-bit files: they are zeros up to 8 bits.
            fix[1 + kind] = n + 6;
            let ours = n + 6 - 8.min(n + 6);
            let kept = if kind == 0 { 0 } else { ours };
            changed(HYBRID, edit(fix, 4), |v| (0..kept).fold(v, |v, _| bit(kind, v)) << (n + 6 - kept));
        }
    }
    // Lossy ones of fewer bits are not clipped.
    changed(HYBRID, edit([0, 0, 0, 5], 3), |v| (0..5).fold(v, |v, _| bit(2, v)));
    // First the zeros, then the ones, then the copies.
    changed(HYBRID, edit([0, 3, 3, 4], 4), |v| (0..2).fold(v, |v, _| bit(2, v)) << 8);
    // Bits in the file beside it: they stay 0.
    changed(S16, edit([3, 2, 0, 1], 3), |v| v << 6);
}

/// What stands behind the bit stream belongs to nothing that is decoded.
#[test]
fn metadata_behind_the_samples_is_not_used() {
    let more = |p: &mut Parts| {
        let bits = p.piece(id::BITS).clone();
        p.pieces.extend([(id::TERMS, std::vec![6; 17]), (id::BITS, bits)]);
    };
    changed(S16, more, |v| v);
}

/// Version 4.02 has two numbers per channel before a hybrid block's
/// history.
#[test]
fn history_of_the_first_hybrid_version() {
    let old = |p: &mut Parts| {
        p.header[8..10].copy_from_slice(&0x402u16.to_le_bytes());
        p.piece(id::HISTORY).splice(..0, [1, 2, 3, 4]);
    };
    changed(HYBRID, old, |v| v);
}

/// 256 KiB and more are searched by interpolation.
fn long() -> (Vec<Parts>, Vec<i32>) {
    let one = parts(S16);
    let (_, pcm, _) = decode(S16, 0, 0);
    ((0..45).flat_map(|_| one.clone()).collect(), pcm.repeat(45))
}

fn seek(d: &mut WavPackDecoder<'_>, src: &mut Card<'_>, target: u64) -> Result<u64, DecodeError> {
    loop {
        match d.seek(src, target)? {
            SeekStep::Done(f) => return Ok(f),
            SeekStep::NeedData(n) => {
                assert!(n > src.available() && !src.at_end());
                src.s.trickle(4096);
            }
        }
    }
}

fn some(d: &mut WavPackDecoder<'_>, src: &mut Card<'_>, n: usize) -> Vec<i32> {
    let mut got = Vec::new();
    while got.len() < n {
        match d.decode(src) {
            Ok(Step::Pcm(PcmBlock::I16(s))) => got.extend(s.iter().map(|&x| i32::from(x))),
            Ok(Step::NeedData(_)) => src.s.trickle(4096),
            Ok(Step::EndOfStream) => break,
            Err(DecodeError::Corrupt) => {}
            s => panic!("{s:?}"),
        }
    }
    got.truncate(n);
    got
}

/// Seek to `target`, compare what plays from `lands` on.
fn check(f: &[u8], whole: &[i32], target: u64, lands: u64) {
    let mut src = Card::new(f, 16 * 1024);
    let mut arena = std::vec![0u8; ARENA];
    let (mut d, _) = WavPackDecoder::open(&mut src, &mut arena, &HINT).unwrap();
    assert_eq!(seek(&mut d, &mut src, target), Ok(lands), "to {target}");
    let want = &whole[2 * lands as usize..];
    let want = &want[..want.len().min(9000)];
    assert!(some(&mut d, &mut src, want.len().max(1)) == want, "to {target}");
}

#[test]
fn seeks_in_long_files() {
    let (blocks, whole) = long();
    let total = whole.len() as u64 / 2;
    // The first frame need not be number 0; numbers have 40 bits.
    for base in [0, 5000, u64::from(u32::MAX) - 100_000] {
        let f = join(&blocks, base);
        assert!(f.len() > 700_000);
        let mut src = Card::new(&f, 16 * 1024);
        let mut arena = std::vec![0u8; ARENA];
        let (mut d, info) = WavPackDecoder::open(&mut src, &mut arena, &HINT).unwrap();
        assert_eq!(info.frames, Some(total));
        for target in [total / 2, 3, total - 1, 4096 * 7, 4096 * 7 - 1, total / 3 * 2, total, total / 9, 0] {
            assert_eq!(seek(&mut d, &mut src, target), Ok(target));
            let at = 2 * target as usize;
            let n = 9000.min(whole.len() - at);
            assert!(some(&mut d, &mut src, n.max(1)) == whole[at..at + n], "base {base}, to {target}");
        }
        // An unknown length: from block to block.
        let mut unknown = f.clone();
        unknown[12..16].fill(0xFF);
        check(&unknown, &whole, total / 3, total / 3);
        // Past the end.
        let mut src = Card::new(&unknown, 16 * 1024);
        let (mut d, _) = WavPackDecoder::open(&mut src, &mut arena, &HINT).unwrap();
        assert_eq!(seek(&mut d, &mut src, total + 700), Ok(total));
        assert!(some(&mut d, &mut src, 1).is_empty());
    }
}

/// Loud and quiet stretches (blocks of very different size), a hole of
/// zeros, a missing block, a file that says it is longer than it is.
///
/// 2026-12-26: in a file cut off a seek behind its end failed (the track was
/// given up) when the cut was inside a block.
#[test]
fn regress_seeks_in_a_cut_file_failed() {
    let (blocks, whole) = long();
    let total = whole.len() as u64 / 2;
    let good = join(&blocks, 0);
    // 300 KB of something else before the last eighth: probes find nothing
    // there.
    let at = super::blocks(&good)[blocks.len() / 8 * 7];
    let mut hole = good[..at].to_vec();
    hole.extend(std::vec![b'w'; 300_000]);
    hole.extend(&good[at..]);
    for target in [total / 2, total / 4 * 3, total / 8 * 7 - 3000, total - 5000] {
        check(&hole, &whole, target, target);
    }
    // 4 MB of it in the middle, or at the end with nothing after it: probes
    // in it find the first block behind it, or none.
    for (cut, lost) in [(blocks.len() / 4, 0), (blocks.len() / 2, 1)] {
        let at = super::blocks(&good)[cut];
        let first = blocks[..cut].iter().map(|b| u64::from(b.samples())).sum::<u64>();
        let mut f = good[..at].to_vec();
        f.extend(std::vec![b'w'; 4_000_000]);
        if lost == 0 {
            f.extend(&good[at..]);
        }
        for target in [first / 2, first - 5000, first - 40_000] {
            check(&f, &whole, target, target);
        }
        if lost == 0 {
            check(&f, &whole, first, first);
            check(&f, &whole, total - 9000, total - 9000);
        }
    }
    // The second quarter of the bytes holds no header: the first block of
    // the third is played instead.
    let starts = super::blocks(&good);
    let (a, b) = (blocks.len() / 4, blocks.len() / 2);
    let mut f = good.clone();
    f[starts[a]..starts[b]].fill(0);
    let first = |n: usize| blocks[..n].iter().map(|b| u64::from(b.samples())).sum::<u64>();
    check(&f, &whole, first(a) - 5000, first(a) - 5000);
    check(&f, &whole, first(a) + 9999, first(b));
    check(&f, &whole, first(b) + 1, first(b) + 1);
    // Cut in a block, and between two: past the end there is nothing.
    for cut in [starts[b] + 1000, starts[b]] {
        let mut src = Card::new(&good[..cut], 16 * 1024);
        let mut arena = std::vec![0u8; ARENA];
        let (mut d, _) = WavPackDecoder::open(&mut src, &mut arena, &HINT).unwrap();
        for target in [total - 1, first(b) + 5000] {
            let landed = seek(&mut d, &mut src, target).unwrap();
            assert!(landed >= first(b) && landed <= target, "{landed} for {target}");
            assert!(some(&mut d, &mut src, 1).is_empty());
        }
        let n = first(b) - 5000;
        assert_eq!(seek(&mut d, &mut src, n), Ok(n));
        assert!(some(&mut d, &mut src, 9000) == whole[2 * n as usize..][..9000]);
    }
}

/// Every source seek of a search fails once: reported, and the next search
/// is right.
#[test]
fn seeks_with_card_errors() {
    let (blocks, whole) = long();
    let f = join(&blocks, 0);
    let mut fail = 0;
    loop {
        let mut src = Card::new(&f, 16 * 1024);
        let mut arena = std::vec![0u8; ARENA];
        let (mut d, _) = WavPackDecoder::open(&mut src, &mut arena, &HINT).unwrap();
        src.fail = Some(fail);
        match seek(&mut d, &mut src, 400_000) {
            Ok(at) => {
                assert_eq!(at, 400_000);
                break;
            }
            Err(e) => assert_eq!(e, DecodeError::Source(SourceError::Io)),
        }
        src.fail = None;
        let target = if fail % 2 == 0 { 400_000 } else { 90_000 };
        assert_eq!(seek(&mut d, &mut src, target), Ok(target));
        assert!(some(&mut d, &mut src, 9000) == whole[2 * target as usize..][..9000]);
        fail += 1;
    }
    assert!(fail > 1);
}

/// Metadata that makes no sense: the block is reported once and not
/// played, the others are.
#[test]
fn nonsense_in_a_block_costs_that_block() {
    type Edit = fn(&mut Parts);
    let cases: [(&str, &[u8], Edit); 14] = [
        ("17 passes", S16, |p| *p.piece(id::TERMS) = std::vec![6; 17]),
        ("term 9", S16, |p| p.piece(id::TERMS)[0] = 14),
        ("term 0", S16, |p| p.piece(id::TERMS)[0] = 5),
        ("weights of more passes", S16, |p| *p.piece(id::WEIGHTS) = std::vec![0; 34]),
        ("no history", S16, |p| p.piece(id::HISTORY).clear()),
        ("half a history of a term over both channels", S16, |p| {
            *p.piece(id::TERMS) = std::vec![4];
            p.piece(id::WEIGHTS).truncate(2);
            p.piece(id::HISTORY).truncate(2);
        }),
        ("a history cut short", S16, |p| {
            p.piece(id::HISTORY).pop();
            p.piece(id::HISTORY).pop();
        }),
        ("a history of odd length", S16, |p| {
            p.piece(id::HISTORY).pop();
        }),
        ("a history too long", S16, |p| p.piece(id::HISTORY).extend([0; 2])),
        ("medians of one channel", S16, |p| p.piece(id::ENTROPY).truncate(6)),
        ("a profile cut short", HYBRID, |p| p.piece(id::PROFILE).truncate(2)),
        ("a piece longer than any", S16, |p| *p.piece(id::WEIGHTS) = std::vec![0; 1100]),
        ("no bit stream", S16, |p| p.pieces.retain(|p| p.0 != id::BITS)),
        ("a bit stream cut short", S16, |p| p.piece(id::BITS).truncate(300)),
    ];
    for (what, file, edit) in cases {
        // (One has only one block.)
        let whole = decode(file, 0, 0).1.repeat(3);
        let mut p: Vec<_> = (0..3).flat_map(|_| parts(file)).collect();
        let (a, b) = (2 * p[0].samples() as usize, 2 * p[1].samples() as usize);
        edit(&mut p[1]);
        let f = join(&p, 0);
        for ring in [0, 16 * 1024] {
            let (_, pcm, bad) = decode(&f, ring, 1000);
            assert_eq!(bad, 1, "{what}");
            assert!(pcm[..a] == whole[..a], "{what}: before");
            let rest = &whole[a + b..];
            assert!(pcm[pcm.len() - rest.len()..] == *rest, "{what}: after");
            assert!(pcm.len() < whole.len(), "{what}: {}", pcm.len());
        }
    }
    // A term of two channels in a file of one.
    let mut p = parts(S24);
    p[0].piece(id::TERMS)[0] = 4;
    let (_, pcm, bad) = decode(&join(&p, 0), 0, 0);
    assert_eq!((bad, pcm.len()), (1, 4800 - p[0].samples() as usize));
    // A piece that goes on past the block's end, or whose header does; and
    // one byte left over at the end, which nobody misses.
    let (_, whole, _) = decode(S16, 0, 0);
    let p = parts(S16);
    let n = 2 * p[0].samples() as usize;
    for (size, tail, bad) in [(5u8, 0u8, 1), (0x80, 1, 1), (0, 0, 0)] {
        let mut f = p[0].write(0, Some(13_230));
        let end = f.len();
        // An unknown piece first, longer than the block; or a lone byte.
        if bad == 1 {
            let mut b = f[..HEADER].to_vec();
            b.extend([0x25 | if tail == 1 { 0x80 } else { 0 }, 0xFF]);
            b.resize(HEADER + if tail == 1 { 2 } else { 100 }, size);
            f = b;
        } else {
            f.extend([0x21, 0]);
        }
        assert!(bad == 1 || f.len() == end + 2);
        let bytes = (f.len() - 8) as u32;
        f[4..8].copy_from_slice(&bytes.to_le_bytes());
        let mut at = u64::from(p[0].samples());
        for b in &p[1..] {
            f.extend(b.write(at, Some(13_230)));
            at += u64::from(b.samples());
        }
        let (_, pcm, errors) = decode(&f, 16 * 1024, 1000);
        assert_eq!(errors, bad);
        assert!(pcm == whole[if bad == 1 { n } else { 0 }..]);
    }
}

/// A wrong checksum in every block: all samples, a report for each but the
/// last one (nothing follows that could tell of it); at every length of
/// the ring's content.
#[test]
fn wrong_checksums_are_reported() {
    let (_, whole, _) = decode(S16, 0, 0);
    let mut p = parts(S16);
    for p in &mut p {
        let bits = p.pieces.iter().position(|p| p.0 == id::BITS).unwrap();
        p.pieces.truncate(bits + 1);
        p.header[28] ^= 1;
    }
    let f = join(&p, 0);
    for (ring, chunk) in [(0, 0), (4096, 1), (5000, 17)] {
        let (_, pcm, bad) = decode(&f, ring, chunk);
        assert!(pcm == whole);
        assert_eq!(bad as usize, p.len() - 1, "ring {ring}");
    }
}

/// Channels and rate that stand in the first block's metadata, behind
/// blocks without samples.
#[test]
fn what_the_first_block_says() {
    let ins = |f: &[u8]| WavPackDecoder::inspect(&SliceSource::new(f), &HINT).map(|p| p.info);
    let no = |u| Err(OpenError::Unsupported(u));
    let one = parts(S16)[0].clone();
    // 90 ms of silence before it: a block without samples, then the audio.
    let mut empty = one.clone();
    empty.pieces = std::vec![(0x21, std::vec![7; 501])];
    empty.header[20..24].fill(0);
    let with = |p: &Parts| [empty.write(0, Some(4096)), p.write(0, Some(4096))].concat();
    assert_eq!(ins(&with(&one)).map(|i| (i.rate, i.frames)), Ok((44_100, Some(4096))));
    assert_eq!(decode(&with(&one), 0, 0).1, decode(S16, 0, 0).1[..8192]);
    assert_eq!(ins(&with(&one)[..560]), no(Unsupported::BadHeader));
    let mut bad = with(&one);
    bad[HEADER + 2 + 502 + 3] = b'x';
    assert_eq!(ins(&bad), no(Unsupported::BadHeader));

    assert_eq!(Block::parse(&View::new(&empty.header[..31], &[])).map(|b| b.bytes), None);
    let mut arena = std::vec![0u8; ARENA];
    let e = WavPackDecoder::open(&mut SliceSource::new(&bad), &mut arena, &HINT).err();
    assert_eq!(e, Some(OpenError::Unsupported(Unsupported::BadHeader)));

    // Rate code 15: 3 or 4 bytes.
    let rate = |bytes: &[u8]| {
        let mut p = one.clone();
        p.set_flags(p.flags() | 0xF << 23);
        if !bytes.is_empty() {
            p.pieces.insert(1, (id::RATE, bytes.to_vec()));
        }
        ins(&with(&p)).map(|i| i.rate)
    };
    assert_eq!(rate(&[0x39, 0x30, 0]), Ok(12_345));
    assert_eq!(rate(&[0, 0xEE, 2, 0]), Ok(192_000));
    assert_eq!(rate(&[]), Ok(44_100));
    assert_eq!(rate(&[0, 0, 0]), Err(OpenError::Unsupported(Unsupported::Rate(0))));

    // Not the only block of its frames: how many channels there are.
    let channels = |bytes: &[u8]| {
        let mut p = one.clone();
        p.set_flags(p.flags() & !flag::FINAL);
        p.pieces.insert(0, (id::CHANNELS, bytes.to_vec()));
        ins(&p.write(0, None))
    };
    assert_eq!(channels(&[6, 0x3F]), no(Unsupported::Channels(6)));
    assert_eq!(channels(&[7, 0, 0, 0, 0, 0]), no(Unsupported::Channels(8)));
    assert_eq!(channels(&[7, 0, 1, 0, 0, 0]), no(Unsupported::Channels(255)));
    assert_eq!(channels(&[0xFF, 0, 0, 0, 0, 0, 0]), no(Unsupported::Channels(255)));

    // Not all there yet, or never: the metadata is read piece by piece.
    let mut p = one;
    p.set_flags(p.flags() | 0xF << 23);
    p.pieces.insert(0, (0x21, std::vec![1; 900]));
    p.pieces.insert(1, (id::RATE, std::vec![0x39, 0x30, 0]));
    let f = with(&p);
    let mut src = SliceSource::ring(&f, 16 * 1024);
    src.seek(0).unwrap();
    while let Err(e) = WavPackDecoder::inspect(&src, &HINT) {
        let OpenError::NeedData(n) = e else { panic!("{e:?}") };
        assert!(n > src.available() && n < 2000);
        src.trickle(1);
    }
    let seen = src.available();
    for cut in 0..seen {
        assert_eq!(ins(&f[..cut]), no(Unsupported::BadHeader), "{cut}");
    }
    // Two blocks of a megabyte without samples: past what a source shows.
    let mut far = empty.clone();
    far.pieces = std::vec![(0x21, std::vec![7; 40_000])];
    let f = [far.write(0, None), p.write(0, None)].concat();
    let src = SliceSource::ring(&f, 20_000);
    assert_eq!(WavPackDecoder::inspect(&src, &HINT).map(|p| p.info), no(Unsupported::BadHeader));
}
