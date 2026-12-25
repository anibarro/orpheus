//! The container reader over files of every layout the generator writes:
//! each sample found, in order, at its bytes; seeks; damaged and cut files.

use orpheus_audio::arena::Arena;
use orpheus_audio::mp4::{Mp4Codec, Mp4Track};
use orpheus_audio::{ByteSource, Gapless, OpenError, SeekSource, SliceSource, Unsupported};
use orpheus_codec_conformance::mp4gen::Mp4;
use orpheus_codec_conformance::rng::Rng;
use orpheus_mp4::{Go, Head, HeadStep, Track, arena_need};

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
    let mut tr = Track::new(t, &mut Arena::new(&mut mem)).unwrap();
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
    let mut tr = Track::new(t, &mut Arena::new(&mut mem)).unwrap();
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
        for chunk in [1, 7, 40] {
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
