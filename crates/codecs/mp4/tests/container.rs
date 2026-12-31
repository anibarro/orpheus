//! The container reader over files of every layout the generator writes:
//! each sample found, in order, at its bytes; seeks; damaged and cut files.

use orpheus_audio::arena::Arena;
use orpheus_audio::mp4::{Mp4Codec, Mp4Track};
use orpheus_audio::{ByteSource, Gapless, OpenError, SeekSource, SliceSource, Unsupported};
use orpheus_codec_conformance::card::Card;
use orpheus_codec_conformance::mp4gen::{Mp4, boxed};
use orpheus_codec_conformance::rng::Rng;
use orpheus_mp4::{Go, Head, HeadStep, Track, arena_need, read_all};

/// Walk to the track. Returns it and the repositions it took.
fn head(src: &mut SliceSource<'_>) -> Result<(Mp4Track, usize), OpenError> {
    let mut h = Head::new();
    let mut gotos = 0;
    for _ in 0..2_000_000 {
        match h.step(src)? {
            HeadStep::NeedData(n) => {
                assert!(n > src.available() && !src.at_end());
                src.trickle(700);
            }
            HeadStep::Goto(p) => {
                assert_ne!(p, src.position());
                gotos += 1;
                if src.seek(p).is_err() {
                    return Err(OpenError::Unsupported(Unsupported::BadHeader));
                }
                src.trickle(700);
            }
            HeadStep::Done(t) => return Ok((t, gotos)),
        }
    }
    panic!("the walk does not end");
}

struct Got {
    samples: Vec<Vec<u8>>,
    gotos: usize,
}

/// Read samples from `from` on, their lengths as a decoder would know them
/// (`real`); `bad`: samples the decoder fails on.
fn samples(src: &mut SliceSource<'_>, t: &Mp4Track, real: &[usize], from: u32, bad: &[u32]) -> Got {
    let mut mem = vec![0u8; arena_need()];
    let mut tr = Track::new(t, None, &mut Arena::new(&mut mem)).unwrap();
    if from > 0 {
        tr.seek(from);
    }
    let mut g = Got { samples: Vec::new(), gotos: 0 };
    for _ in 0..2_000_000 {
        match tr.next(src) {
            Go::Ready(size) => {
                let i = tr.sample();
                let n = real[i as usize];
                if let Some(s) = size {
                    assert!(s as usize >= n, "sample {i}: size {s}, really {n}");
                }
                while src.available() < n && !src.at_end() {
                    src.trickle(700);
                }
                if bad.contains(&i) {
                    // Read somewhere into it, then give up.
                    src.consume(n / 3);
                    tr.done(src, None);
                    continue;
                }
                let Some((a, b)) = src.peek(n) else { return g };
                g.samples.push([a, b].concat());
                src.consume(n);
                tr.done(src, Some(n as u32));
            }
            Go::NeedData(n) => {
                assert!(n > src.available() && !src.at_end());
                src.trickle(700);
            }
            Go::Goto(p) => {
                assert_ne!(p, src.position());
                g.gotos += 1;
                if src.seek(p).is_err() {
                    return g;
                }
                src.trickle(700);
            }
            Go::End => return g,
        }
    }
    panic!("the cursor does not end");
}

fn make(n: usize, rng: &mut Rng) -> Vec<Vec<u8>> {
    (0..n).map(|i| (0..20 + rng.below(700)).map(|k| (k as u8).wrapping_add(i as u8)).collect()).collect()
}

fn layouts(rng: &mut Rng) -> Vec<Mp4> {
    let mut v = Vec::new();
    for moov_first in [true, false] {
        for (per_chunk, n) in [(vec![20], 2000), (vec![1], 700), (vec![3, 5, 5, 1], 900), (vec![5000], 1200)]
        {
            for gap in [0usize, 300, 40_000] {
                if gap == 40_000 && n / per_chunk.len() > 1000 {
                    continue;
                }
                v.push(Mp4 {
                    samples: make(n, rng),
                    per_chunk: per_chunk.clone(),
                    moov_first,
                    gap,
                    co64: gap == 300,
                    quicktime: gap == 300 && !moov_first,
                    ..Mp4::default()
                });
            }
        }
    }
    v
}

#[test]
fn every_layout_gives_every_sample() {
    let mut rng = Rng::new(10);
    for m in layouts(&mut rng) {
        let what = format!("moov first {}, chunks {:?}, gap {}", m.moov_first, m.per_chunk, m.gap);
        let file = m.write();
        let real: Vec<usize> = m.samples.iter().map(Vec::len).collect();
        let mut src = SliceSource::ring(&file, 16 * 1024);
        let (t, gotos) = head(&mut src).unwrap();
        assert_eq!(
            (t.codec, t.config(), t.samples),
            (Mp4Codec::Aac, &m.config[..], real.len() as u32),
            "{what}"
        );
        assert_eq!(t.media_end.is_some(), !m.moov_first);
        assert!(gotos < 60, "{what}: {gotos} repositions in the head");
        let g = samples(&mut src, &t, &real, 0, &[]);
        assert!(g.samples == m.samples, "{what}");
        if m.gap == 0 && m.per_chunk == [20] {
            // A song: the tables once, then the media in one go.
            assert!(g.gotos <= 5, "{what}: {} repositions", g.gotos);
        }
        // Seeks land on the sample.
        for _ in 0..6 {
            let at = rng.below(real.len() as u64) as usize;
            let g = samples(&mut src, &t, &real, at as u32, &[]);
            assert!(g.samples == m.samples[at..], "{what}: from {at}");
        }
        let g = samples(&mut src, &t, &real, real.len() as u32, &[]);
        assert!(g.samples.is_empty());
    }
}

/// A frame that does not decode costs that frame only: the sizes say where
/// the next one starts.
#[test]
fn damaged_samples_are_skipped_exactly() {
    let mut rng = Rng::new(11);
    for m in layouts(&mut rng) {
        let file = m.write();
        let real: Vec<usize> = m.samples.iter().map(Vec::len).collect();
        let mut src = SliceSource::ring(&file, 16 * 1024);
        let (t, _) = head(&mut src).unwrap();
        let n = real.len() as u32;
        let bad = [0, 1, 299, 300, 301, 600, n - 1];
        let want: Vec<_> = m
            .samples
            .iter()
            .enumerate()
            .filter(|(i, _)| !bad.contains(&(*i as u32)))
            .map(|(_, s)| s.clone())
            .collect();
        assert!(samples(&mut src, &t, &real, 0, &bad).samples == want);
    }
}

/// Bytes after the frame inside a sample: the table's sizes stay in use.
#[test]
fn padded_samples() {
    let mut rng = Rng::new(12);
    let m = Mp4 { samples: make(900, &mut rng), pad: 5, ..Mp4::default() };
    let file = m.write();
    let real: Vec<usize> = m.samples.iter().map(Vec::len).collect();
    let mut src = SliceSource::ring(&file, 16 * 1024);
    let (t, _) = head(&mut src).unwrap();
    assert!(samples(&mut src, &t, &real, 0, &[]).samples == m.samples);
}

#[test]
fn edits_and_smpb() {
    let mut rng = Rng::new(13);
    let base = Mp4 { samples: make(10, &mut rng), last_delta: 500, ..Mp4::default() };
    let of = |m: &Mp4| {
        let f = m.write();
        head(&mut SliceSource::ring(&f, 16 * 1024)).unwrap().0
    };
    let total = 9 * 1024 + 500;
    assert_eq!(of(&base).trim(1024, 44_100), (0, total, 524));
    // ffmpeg: one edit from the priming on, its length in milliseconds.
    let ms = ((total - 1024) * 1000 / 44_100) as u32;
    let e = Mp4 { edits: vec![(ms, 1024)], ..base.clone() };
    assert_eq!(of(&e).trim(1024, 44_100), (1024, total - 1024, 524));
    // An empty edit first is no media.
    let e = Mp4 { edits: vec![(250, -1), (100, 1024)], ..base.clone() };
    assert_eq!(of(&e).trim(1024, 44_100), (1024, 4410, 10_240 - 1024 - 4410));
    // Two edits: from the first to the end.
    let e = Mp4 { edits: vec![(100, 1024), (10, 0)], ..base.clone() };
    assert_eq!(of(&e).trim(1024, 44_100), (1024, total - 1024, 524));
    let s = Mp4 { smpb: Some((2112, 128, 8000)), ..base.clone() };
    assert_eq!(of(&s).smpb, Some((Gapless { delay: 2112, padding: 128 }, 8000)));
}

/// Cut anywhere: the walk and the cursor end, and what they give is right.
#[test]
fn cut_files() {
    let mut rng = Rng::new(14);
    for moov_first in [true, false] {
        let m = Mp4 { samples: make(60, &mut rng), moov_first, edits: vec![(9, 0)], ..Mp4::default() };
        let file = m.write();
        let real: Vec<usize> = m.samples.iter().map(Vec::len).collect();
        for cut in 0..file.len() {
            if moov_first && cut > 3000 && cut % 37 != 0 || !moov_first && cut < file.len() - 1500 {
                continue;
            }
            let mut src = SliceSource::ring(&file[..cut], 4096);
            if let Ok((t, _)) = head(&mut src) {
                let g = samples(&mut src, &t, &real, 0, &[]);
                assert!(m.samples.starts_with(&g.samples), "cut at {cut}");
            }
        }
    }
}

/// Every byte of the boxes at hostile values: no panic, an end.
#[test]
fn damaged_boxes() {
    let mut rng = Rng::new(15);
    let m = Mp4 {
        samples: (0..12).map(|i| vec![i; 30]).collect(),
        per_chunk: vec![2, 3],
        edits: vec![(9, 1024)],
        smpb: Some((2112, 10, 5000)),
        gap: 10,
        ..Mp4::default()
    };
    let file = m.write();
    let moov = file.len() - 8 - 12 * 30 - 50;
    for i in 0..moov {
        for v in [0u8, 1, 0x7F, 0x80, 0xFF, rng.next_u64() as u8] {
            let mut f = file.clone();
            f[i] = v;
            let mut src = SliceSource::ring(&f, 4096);
            if let Ok((t, _)) = head(&mut src) {
                let real = vec![30usize; t.samples.min(1 << 20) as usize];
                if real.len() == t.samples as usize {
                    samples_any(&mut src, &t);
                }
            }
        }
    }
}

/// The cursor alone, taking every sample as it comes.
fn samples_any(src: &mut SliceSource<'_>, t: &Mp4Track) {
    let mut mem = vec![0u8; arena_need()];
    let mut tr = Track::new(t, None, &mut Arena::new(&mut mem)).unwrap();
    for i in 0..2_000_000u32 {
        match tr.next(src) {
            Go::Ready(_) => {
                src.refill();
                src.consume(17);
                tr.done(src, (i % 5 != 0).then_some(17));
            }
            Go::NeedData(n) => {
                assert!(n > src.available() && !src.at_end());
                src.refill();
            }
            Go::Goto(p) => {
                if src.seek(p).is_err() {
                    return;
                }
                src.refill();
            }
            Go::End => return,
        }
    }
    panic!("the cursor does not end");
}

/// `regress_`: 2026-12-25, the walk did not end when a refill brought a
/// box's header without its payload: it asked in turn for the payload's
/// place and the header's. Found by the gate's mutation run (`fuzz-smoke`)
/// in cut files, but whole files with the `moov` behind the media did the
/// same; the firmware would have refused them after 4,096 card reads. (The
/// tests before this one started with a full ring.)
#[test]
fn regress_header_and_payload_in_different_refills() {
    for moov_first in [true, false] {
        let file = Mp4 {
            samples: vec![vec![1; 9]; 5],
            moov_first,
            edits: vec![(100, 0)],
            smpb: Some((2112, 960, 2048)),
            ..Mp4::default()
        }
        .write();
        for chunk in [1, 7, 40, 460, 500] {
            for cut in 16..=file.len() {
                let mut src = SliceSource::ring(&file[..cut], 32 * 1024);
                src.seek(0).unwrap();
                let mut h = Head::new();
                let mut steps = 0;
                let done = loop {
                    src.trickle(chunk);
                    steps += 1;
                    assert!(steps < 4 * file.len(), "cut {cut} of {}, {chunk} at a time", file.len());
                    match h.step(&src) {
                        Ok(HeadStep::Done(_)) => break true,
                        Err(_) => break false,
                        Ok(HeadStep::Goto(p)) => src.seek(p).unwrap(),
                        Ok(HeadStep::NeedData(n)) => {
                            assert!(n > src.available() && n <= orpheus_audio::MAX_PEEK && !src.at_end());
                        }
                    }
                };
                assert!(done || cut < file.len());
            }
        }
    }
}

/// Where the boxes inside a box of this kind start.
fn inside(kind: &[u8]) -> usize {
    match kind {
        b"meta" => 4,
        b"stsd" => 8,
        b"mp4a" => 28,
        _ => 0,
    }
}

/// The payload of the box at `path` (the last of its name at each level)
/// changed, and the sizes of all around it.
fn edit(file: &[u8], path: &[&[u8; 4]], f: &mut dyn FnMut(&mut Vec<u8>)) -> Vec<u8> {
    let Some((name, rest)) = path.split_first() else {
        let mut v = file.to_vec();
        f(&mut v);
        return v;
    };
    let mut at = 0;
    let mut hit = None;
    while at + 8 <= file.len() {
        let n = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        if file[at + 4..at + 8] == name[..] {
            hit = Some((at, n));
        }
        at += n.max(8);
    }
    let (at, n) = hit.unwrap_or_else(|| panic!("no {}", String::from_utf8_lossy(&name[..])));
    let body = &file[at + 8..at + n];
    let skip = if rest.is_empty() { 0 } else { inside(&name[..]) };
    let new = [&body[..skip], &edit(&body[skip..], rest, f)].concat();
    [&file[..at], &boxed(name, &new), &file[at + n..]].concat()
}

const STBL: [&[u8; 4]; 5] = [b"moov", b"trak", b"mdia", b"minf", b"stbl"];

fn stbl(name: &'static [u8; 4]) -> Vec<&'static [u8; 4]> {
    [&STBL[..], &[name]].concat()
}

/// The media first, so that changes to the boxes do not move it.
fn base() -> Mp4 {
    let mut rng = Rng::new(16);
    Mp4 { samples: make(40, &mut rng), per_chunk: vec![3, 2], moov_first: false, ..Mp4::default() }
}

fn walk(f: &[u8]) -> Result<Mp4Track, OpenError> {
    let mut src = SliceSource::ring(f, 16 * 1024);
    src.seek(0).unwrap();
    let a = head(&mut src).map(|(t, _)| t);
    // All of it at once, as in the browser.
    let mut all = SliceSource::new(f);
    assert_eq!(read_all(&mut all), a);
    // From wherever the source stands (it was at the end now).
    assert_eq!(head(&mut src).map(|(t, _)| t), a);
    a
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_be_bytes()).collect()
}

/// The long forms (64-bit times, sizes) say the same as the short ones.
#[test]
fn long_forms() {
    let m = Mp4 { edits: vec![(300, 1024)], smpb: Some((2112, 128, 8000)), ..base() };
    let f = m.write();
    let want = walk(&f).unwrap();
    assert_eq!((want.samples, want.timescale, want.ticks), (40, 44_100, 40 * 1024));
    let same = |f: &[u8], what: &str| {
        let t = walk(f).unwrap();
        // The tables may stand elsewhere.
        assert_eq!(
            (t.trim(1024, 44_100), t.timescale, t.ticks, t.config(), t.smpb, t.bitrate),
            (want.trim(1024, 44_100), 44_100, want.ticks, want.config(), want.smpb, want.bitrate),
            "{what}"
        );
        let real: Vec<usize> = m.samples.iter().map(Vec::len).collect();
        assert!(samples(&mut SliceSource::ring(f, 4096), &t, &real, 0, &[]).samples == m.samples, "{what}");
    };
    let mvhd = |v: &mut Vec<u8>| *v = [words(&[1 << 24, 0, 0, 0, 0, 1000, 0, 0]), vec![0; 80]].concat();
    same(&edit(&f, &[b"moov", b"mvhd"], &mut { mvhd }), "mvhd");
    let mdhd = |v: &mut Vec<u8>| *v = words(&[1 << 24, 0, 0, 0, 0, 44_100, 0, 40 * 1024, 0]);
    let long = edit(&f, &[b"moov", b"trak", b"mdia", b"mdhd"], &mut { mdhd });
    same(&long, "mdhd");
    let elst = |v: &mut Vec<u8>| *v = words(&[1 << 24, 1, 0, 300, 0, 1024, 0x1_0000]);
    same(&edit(&f, &[b"moov", b"trak", b"edts", b"elst"], &mut { elst }), "elst");
    // QuickTime's `meta` has no version, its `udta` ends in zeros.
    let meta = edit(&f, &[b"moov", b"udta", b"meta"], &mut |v| drop(v.drain(..4)));
    same(&edit(&meta, &[b"moov", b"udta"], &mut |v| v.extend([0; 4])), "meta");
    same(&edit(&meta, &[b"moov", b"udta"], &mut |v| v.extend([0; 12])), "udta");
    // Version 2 of the sample description: 36 more bytes.
    let v2 = edit(&f, &stbl(b"stsd"), &mut |v| {
        v[8 + 8 + 9] = 2;
        v[11] += 36;
        v.splice(44..44, [0; 36]);
    });
    same(&v2, "version 2");
    // Sizes of 64 bits, and "to the end".
    let mut wide = edit(&f, &stbl(b"stco"), &mut |v| {
        for e in v[8..].chunks_exact_mut(4) {
            let o = u32::from_be_bytes(e.try_into().unwrap()) + 8;
            e.copy_from_slice(&o.to_be_bytes());
        }
    });
    let at = f.windows(4).position(|w| w == b"mdat").unwrap() - 4;
    let n = u32::from_be_bytes(f[at..at + 4].try_into().unwrap());
    let long = [words(&[1]), b"mdat".to_vec(), words(&[0, n + 8])].concat();
    wide.splice(at..at + 8, long);
    same(&wide, "mdat of 64 bits");
    // Whatever of it is there so far, byte by byte; and never the rest.
    let mut src = SliceSource::ring(&wide, 4096);
    src.seek(0).unwrap();
    let mut h = Head::new();
    let t = loop {
        match h.step(&src).unwrap() {
            HeadStep::Done(t) => break t,
            HeadStep::Goto(p) => src.seek(p).unwrap(),
            HeadStep::NeedData(n) => {
                assert!(n > src.available());
                src.trickle(1);
            }
        }
    };
    assert_eq!(Ok(t), walk(&wide));
    for n in 0..17 {
        let e = Err(OpenError::Unsupported(Unsupported::Encoding));
        assert_eq!(walk(&wide[..at + n]), e, "{n} bytes of it");
    }
    let mut open = f.clone();
    let moov = open.len() - moov_of(&f).len();
    open[moov..moov + 4].fill(0);
    same(&open, "moov to the end");
}

/// The file from `moov` on (the last box).
fn moov_of(f: &[u8]) -> &[u8] {
    let at = f.windows(4).rposition(|w| w == b"moov").unwrap();
    &f[at - 4..]
}

/// Boxes too short for what they must hold, or missing what makes a track.
#[test]
fn boxes_that_say_too_little() {
    let f = Mp4 { edits: vec![(300, 1024)], ..base() }.write();
    let want = walk(&f).unwrap();
    let no = Err(OpenError::Unsupported(Unsupported::Encoding));
    let mdia: [&[u8; 4]; 3] = [b"moov", b"trak", b"mdia"];
    let mdia = |name: &'static [u8; 4]| [&mdia[..], &[name]].concat();
    for (path, room) in [
        (mdia(b"mdhd"), 20),
        (mdia(b"hdlr"), 12),
        (stbl(b"stsd"), 16),
        (stbl(b"stsc"), 8),
        (stbl(b"stsz"), 12),
        (stbl(b"stco"), 8),
    ] {
        for n in [room - 1, 0] {
            assert_eq!(walk(&edit(&f, &path, &mut |v| v.truncate(n))), no, "{path:?} of {n}");
        }
        // No entries, no name, no time.
        assert_eq!(walk(&edit(&f, &path, &mut |v| v[4..room].fill(0))), no, "{path:?}");
    }
    let co64 = Mp4 { co64: true, ..base() }.write();
    assert_eq!(walk(&edit(&co64, &stbl(b"co64"), &mut |v| v.truncate(7))), no);
    let wide = |v: &mut Vec<u8>| *v = words(&[1 << 24, 0, 0, 0, 0, 44_100, 0]);
    assert_eq!(walk(&edit(&f, &mdia(b"mdhd"), &mut { wide })), no, "a long one of 28 bytes");
    // Without these there is a track all the same.
    let not = |path: &[&[u8; 4]], n: usize| walk(&edit(&f, path, &mut |v| v.truncate(n))).unwrap();
    assert_eq!(not(&[b"moov", b"mvhd"], 23).edit, Some((1024, 0)), "no scale for the edit's length");
    assert_eq!(not(&[b"moov", b"trak", b"edts", b"elst"], 7).edit, None);
    assert_eq!(not(&[b"moov", b"trak", b"edts", b"elst"], 15).edit, None);
    assert_eq!(not(&stbl(b"stts"), 7).ticks, 0);
    assert_eq!(not(&[b"moov", b"udta", b"meta"], 7).ticks, want.ticks);
    // More entries said than there are.
    let t = walk(&edit(&f, &stbl(b"stsz"), &mut |v| v[8] = 9)).unwrap();
    assert_eq!(t.samples, 40);
    // Too many times to add up: the media header's length.
    let many = |v: &mut Vec<u8>| *v = [words(&[0, 5000]), words(&[1, 7]).repeat(5000)].concat();
    assert_eq!(walk(&edit(&f, &stbl(b"stts"), &mut { many })).unwrap().ticks, 40 * 1024);
    // An entry of another codec, no entry, no sound.
    assert_eq!(walk(&edit(&f, &stbl(b"stsd"), &mut |v| v[12..16].copy_from_slice(b"enca"))), no);
    assert_eq!(walk(&edit(&f, &mdia(b"hdlr"), &mut |v| v[8..12].copy_from_slice(b"text"))), no);
    // A second track is not taken.
    let two = edit(&f, &[b"moov"], &mut |v| {
        let trak = v.windows(4).position(|w| w == b"trak").unwrap() - 4;
        let udta = v.windows(4).position(|w| w == b"udta").unwrap() - 4;
        let more = edit(&v[trak..udta], &STBL[1..], &mut |v| v.clear());
        v.extend(more);
    });
    assert_eq!(walk(&two).map(|t| t.samples), Ok(40));
    // A size that cannot be ends the file: nothing after it is looked at.
    for size in [2u32, 7] {
        let junk = [&size.to_be_bytes()[..], b"junk"].concat();
        assert_eq!(walk(&[&f[..24], &junk, &f[24..]].concat()), no);
        assert_eq!(walk(&[&f[..], &junk].concat()).map(|t| t.samples), Ok(40));
    }
    // Neither does the other codec's box say anything.
    let path = [&stbl(b"stsd")[..], &[b"mp4a"]].concat();
    let both = |v: &mut Vec<u8>| v.splice(28..28, boxed(b"alac", &[0; 28])).for_each(drop);
    assert_eq!(walk(&edit(&f, &path, &mut { both })).unwrap().config(), want.config());
    let alac = Mp4 { alac: true, config: vec![7; 24], ..base() }.write();
    let entry = |new: Vec<u8>| {
        walk(&edit(&alac, &stbl(b"stsd"), &mut |v| v.splice(8 + 8 + 28.., new.clone()).for_each(drop)))
    };
    assert_eq!(
        entry([boxed(b"esds", &[3; 40]), boxed(b"alac", &[7; 28])].concat()).unwrap().config(),
        [7; 24]
    );
    assert_eq!(entry(boxed(b"alac", &[7; 27])), no);
    // Fragments, before or inside the boxes.
    assert_eq!(walk(&edit(&f, &[b"moov"], &mut |v| v.extend(boxed(b"mvex", &[])))), no);
    assert_eq!(walk(&[&f[..24], &boxed(b"moof", &[0; 8]), &f[24..]].concat()), no);
}

/// `esds` of every shape: optional fields, other codecs, a config of no use.
#[test]
fn elementary_stream_descriptors() {
    let m = base();
    let f = m.write();
    let path = [&stbl(b"stsd")[..], &[b"mp4a", b"esds"]].concat();
    let with = |esds: &[u8]| walk(&edit(&f, &path, &mut |v| *v = [&[0; 4], esds].concat()));
    // Descriptors with one-byte lengths.
    let d = |tag: u8, body: &[u8]| [&[tag, body.len() as u8], body].concat();
    let dec = |kind: u8, config: &[u8]| {
        d(4, &[&[kind, 0x15, 0, 0, 0], &words(&[9, 128_000])[..], &d(5, config)].concat())
    };
    let es = |flags: u8, extra: &[u8], rest: &[u8]| d(3, &[&[0, 1, flags], extra, rest].concat());
    for (flags, extra) in [
        (0, &[][..]),
        (0x80, &[7, 7]),
        (0x40, &[3, b'u', b'r', b'l']),
        (0x20, &[8, 8]),
        (0xE0, &[7, 7, 1, b'u', 8, 8]),
    ] {
        for kind in [0x40, 0x66, 0x67, 0x68] {
            let t = with(&es(flags, extra, &dec(kind, &[0x12, 0x10]))).unwrap();
            assert_eq!((t.config(), t.bitrate), (&[0x12, 0x10][..], 128_000), "{flags:x} {kind:x}");
        }
    }
    let no = Err(OpenError::Unsupported(Unsupported::Encoding));
    assert_eq!(with(&es(0, &[], &dec(0x6B, &[0x12, 0x10]))), no, "MP3");
    assert_eq!(with(&es(0, &[], &dec(0x40, &[0x12]))), no, "half a config");
    assert_eq!(with(&d(4, &[0; 30])), no);
    assert_eq!(with(&es(0, &[], &d(6, &[0; 30]))), no);
    assert_eq!(with(&[3, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80]), no, "a length without end");
    // Cut anywhere.
    let whole = es(0x60, &[1, b'u', 8, 8], &dec(0x40, &[0x12, 0x10]));
    for n in 0..whole.len() {
        assert_eq!(with(&whole[..n]), no, "{n} bytes");
    }
    // A longer one than any decoder looks at is taken as far as it goes.
    let t = with(&es(0, &[], &dec(0x40, &[0x12; 90]))).unwrap();
    assert!(t.config().len() < 90 && t.config().iter().all(|&b| b == 0x12));
    // `wave` in `wave` in …: as deep as anything real, no deeper.
    let quick = Mp4 { quicktime: true, ..m }.write();
    for (deep, ok) in [(0, true), (1, true), (2, true), (3, false), (60, false)] {
        let f = edit(&quick, &stbl(b"stsd"), &mut |v| {
            let wave = v.split_off(8 + 8 + 28 + 16);
            let nested = (0..deep).fold(wave, |b, _| boxed(b"wave", &b));
            v.extend(nested);
        });
        assert_eq!(walk(&f).is_ok(), ok, "{deep}");
    }
}

/// `iTunSMPB` that is not what iTunes writes: no trimming by it.
#[test]
fn smpb_texts() {
    let f = Mp4 { smpb: Some((2112, 128, 8000)), ..base() }.write();
    let path: [&[u8; 4]; 5] = [b"moov", b"udta", b"meta", b"ilst", b"----"];
    let at = |name: &'static [u8; 4]| [&path[..], &[name]].concat();
    let with = |t: &str| {
        walk(&edit(&f, &at(b"data"), &mut |v| *v = [&words(&[1, 0]), t.as_bytes()].concat())).unwrap().smpb
    };
    let some = |delay, padding, n| Some((Gapless { delay, padding }, n));
    assert_eq!(with(" 00000000 00000840 000001C0 0000000000001F40 0"), some(2112, 448, 8000));
    assert_eq!(with("0 840 1c0 1f40"), some(2112, 448, 8000));
    assert_eq!(with("0 0 0 FFFFFFFFFFFFFFFF"), some(0, 0, u64::MAX));
    for bad in ["", " ", "0 840 1C0", "0 840 1C0 ", "0 840 x 1", "0 100000000 0 1", "0 0 100000000 1"] {
        assert_eq!(with(bad), None, "{bad}");
    }
    assert_eq!(with("0 0 0 00000000000000001"), None, "17 digits");
    // Another item's text.
    for name in [&b"\0\0\0\0iTunNORM"[..], b"\0\0\0\0iTunSMPB2", b"\0\0\0\0iTu"] {
        assert_eq!(walk(&edit(&f, &at(b"name"), &mut |v| *v = name.to_vec())).unwrap().smpb, None);
    }
    assert_eq!(walk(&edit(&f, &at(b"data"), &mut |v| v.truncate(7))).unwrap().smpb, None);
}

/// A megabyte of empty boxes is given up; a reasonable number is not.
#[test]
fn empty_boxes_without_end() {
    let f = base().write();
    let n = f.len() - moov_of(&f).len();
    for (count, ok) in [(3000, true), (200_001, false)] {
        let f = [&f[..n], &boxed(b"free", &[]).repeat(count), &f[n..]].concat();
        let t = walk(&f).map(|t| t.samples);
        assert_eq!(t, if ok { Ok(40) } else { Err(OpenError::Unsupported(Unsupported::BadHeader)) });
    }
}

/// All samples of one size, which stands in the header; seeks and damage
/// inside a chunk need no table then.
#[test]
fn samples_of_one_size() {
    let samples_of: Vec<Vec<u8>> = (0..500).map(|i| vec![i as u8; 77]).collect();
    let m = Mp4 { samples: samples_of.clone(), per_chunk: vec![13, 1, 40], gap: 9, ..Mp4::default() };
    let f = Mp4 { moov_first: false, ..m }.write();
    let f = edit(&f, &stbl(b"stsz"), &mut |v| *v = words(&[0, 77, 500]));
    let t = walk(&f).unwrap();
    assert_eq!((t.fixed_size, t.samples), (77, 500));
    let mut src = SliceSource::ring(&f, 4096);
    for (from, bad) in [(0, &[][..]), (0, &[0, 5, 13, 14, 15, 300, 499]), (7, &[]), (13, &[]), (200, &[201])]
    {
        let g = samples(&mut src, &t, &[77; 500], from, bad);
        let want: Vec<_> =
            (from..500).filter(|i| !bad.contains(i)).map(|i| samples_of[i as usize].clone()).collect();
        assert!(g.samples == want, "from {from}");
    }
}

/// Chunk tables that do not match: chunks before the first run hold
/// nothing; chunks the samples do not reach are not read; offsets no card
/// has end the track; runs without samples are stepped over.
#[test]
fn odd_chunk_tables() {
    let m = Mp4 { per_chunk: vec![4], ..base() };
    let f = m.write();
    let t = walk(&f).unwrap();
    assert_eq!((t.stco.count, t.stsc.count), (10, 1));
    let real: Vec<usize> = m.samples.iter().map(Vec::len).collect();
    let play = |f: &[u8], from: u32| {
        let t = walk(f).unwrap();
        samples(&mut SliceSource::ring(f, 4096), &t, &real, from, &[]).samples
    };
    // Two chunks of something else in front.
    let two = edit(&f, &stbl(b"stco"), &mut |v| {
        v[7] = 12;
        v.splice(8..8, words(&[50, 60]));
    });
    let late = edit(&two, &stbl(b"stsc"), &mut |v| v[11] = 3);
    let none = edit(&two, &stbl(b"stsc"), &mut |v| *v = words(&[0, 2, 1, 0, 1, 3, 4, 1]));
    for f in [&late, &none] {
        for from in [0, 1, 4, 17, 39] {
            assert!(play(f, from) == m.samples[from as usize..]);
        }
    }
    // Ten more behind.
    let more = edit(&f, &stbl(b"stco"), &mut |v| {
        v[7] = 20;
        v.extend(words(&[70; 10]));
    });
    assert!(play(&more, 0) == m.samples && play(&more, 38) == m.samples[38..]);
    // Fewer than the samples need: what they hold.
    let few = edit(&f, &stbl(b"stco"), &mut |v| v[7] = 6);
    assert!(play(&few, 0) == m.samples[..24] && play(&few, 30).is_empty());
    let few = edit(&f, &stbl(b"stsc"), &mut |v| *v = words(&[0, 2, 1, 4, 1, 4, 0, 1]));
    assert!(play(&few, 0) == m.samples[..12] && play(&few, 12).is_empty());
    // Runs in the wrong order count from where the last one ended.
    let back = edit(&f, &stbl(b"stsc"), &mut |v| *v = words(&[0, 3, 1, 4, 1, 5, 4, 1, 3, 4, 1]));
    assert!(play(&back, 0) == m.samples);
    // Beyond 4 GiB.
    let far = Mp4 { co64: true, ..m.clone() }.write();
    let far = edit(&far, &stbl(b"co64"), &mut |v| v[8 + 8 * 5 + 3] = 1);
    assert!(play(&far, 0).is_empty(), "the window of offsets is one");
    // Beyond the file's end.
    let far = edit(&f, &stbl(b"stco"), &mut |v| v[8 + 4 * 5] = 1);
    assert!(play(&far, 0) == m.samples[..20]);
}

/// The file ends inside its last table, the chunk offsets; the first
/// window of them is there.
#[test]
fn a_chunk_table_cut_short() {
    let mut rng = Rng::new(17);
    let m = Mp4 { samples: make(700, &mut rng), per_chunk: vec![1], moov_first: false, ..Mp4::default() };
    let f = m.write();
    let t = walk(&f).unwrap();
    let real: Vec<usize> = m.samples.iter().map(Vec::len).collect();
    for entries in [255, 256, 257, 300, 512] {
        let f = &f[..t.stco.pos as usize + 4 * entries];
        let g = samples(&mut SliceSource::ring(f, 4096), &t, &real, 0, &[]);
        assert!(g.samples == m.samples[..entries / 256 * 256], "{entries}");
    }
}

/// [`read_all`] is for a file that is there: with half of one it stops, and
/// does not wait for what nobody will bring; so it does if a seek fails.
#[test]
fn read_all_needs_all() {
    let f = base().write();
    let bad = Err(OpenError::Unsupported(Unsupported::BadHeader));
    let mut src = SliceSource::ring(&f, 4096);
    src.seek(0).unwrap();
    assert_eq!(read_all(&mut src), bad);
    let mut src = Card::new(&f, 4096);
    src.fail = Some(0);
    assert_eq!(read_all(&mut src), bad);
}
