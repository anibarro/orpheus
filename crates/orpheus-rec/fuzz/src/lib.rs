//! Fuzz-target body of `orpheus-rec` (AU-13c), shared by the cargo-fuzz
//! target in `fuzz_targets/` (nightly) and the stable replay of the
//! committed corpus (`tests/fuzz_corpus.rs`, every `cargo test`).
//!
//! * [`rec_session`] — a recording by script: every format, with and
//!   without the pre-record queue, any signal in blocks of any size, a
//!   card that comes late or fails, pauses, marks, lost captures, splits.
//!   Oracles: no panic; the writes stay in the ring and follow each other;
//!   closing ends; every file decodes with this repository's decoders to as
//!   many samples as the session says; what was heard is in the files, was
//!   counted as dropped, or is still held.

#![forbid(unsafe_code)]

use orpheus_audio::{ContainerInfo, Decoder, PcmBlock, SliceSource, Step};
use orpheus_rec::chain::{Chain, ChainConfig};
use orpheus_rec::encoder::{BUF_SAMPLES, Format, MAX_BLOCK_BYTES, MAX_HEADER, Params};
use orpheus_rec::preroll::{PreRoll, bytes_for, keep_samples};
use orpheus_rec::session::{Config, FILE_MAX, Session, State, Status, StopReason};

type S = Session<Vec<i16>, Vec<u8>>;

const MAX_OPS: usize = 160;

/// Interleaved samples in a file, by the decoder for its format.
fn decoded(f: Format, file: &[u8]) -> usize {
    fn all<'a, D: Decoder<'a>>(file: &[u8], arena: &'a mut Vec<u8>) -> usize {
        let mut src = SliceSource::new(file);
        let hint = ContainerInfo::default();
        let plan = D::inspect(&src, &hint).expect("inspect");
        arena.resize(plan.arena, 0);
        let (mut d, _) = D::open(&mut src, arena, &hint).expect("open");
        let mut n = 0;
        loop {
            match d.decode(&mut src).expect("decode") {
                Step::Pcm(PcmBlock::I16(s)) => n += s.len(),
                Step::Pcm(PcmBlock::I32(s)) => n += s.len(),
                Step::EndOfStream => return n,
                Step::NeedData(_) | Step::Goto(_) => panic!("all data was there"),
            }
        }
    }
    let mut arena = Vec::new();
    match f {
        Format::Flac => all::<orpheus_codec_flac::FlacDecoder<'_>>(file, &mut arena),
        Format::Speex => all::<orpheus_codec_speex::SpeexDecoder<'_>>(file, &mut arena),
        _ => all::<orpheus_codec_wav::WavDecoder<'_>>(file, &mut arena),
    }
}

struct Card {
    ring: Vec<u8>,
    file: Vec<u8>,
    next: u64,
    /// Samples accounted for in the files that splits ended.
    split: u64,
}

/// `file` with its final header holds what the session says; returns that
/// with what it dropped.
fn sound(p: Params, file: &[u8], st: &Status) -> u64 {
    let frames = st.frames as usize;
    let got = decoded(p.format, file) / usize::from(p.channels);
    // ADPCM and Speex end on a whole block.
    let slack = match p.format {
        Format::Adpcm => 1100,
        Format::Speex => 640,
        _ => 0,
    };
    assert!(got.abs_diff(frames) <= slack, "{got} samples in a file of {frames}: {p:?} {st:?}");
    st.frames + st.dropped_frames
}

impl Card {
    /// At most `n` writes, the first refused with `fail`.
    fn write(&mut self, s: &mut S, now: u64, n: usize, fail: bool) {
        for _ in 0..n {
            let Some(w) = s.next_write(now) else {
                let Some(e) = s.ended() else { return };
                assert_eq!(e.status.produced, self.next, "not all of the file");
                self.file[..e.header().len()].copy_from_slice(e.header());
                self.split += sound(s.params(), &self.file, &e.status);
                (self.file, self.next) = (Vec::new(), 0);
                s.next_file(Some(1 << 30));
                continue;
            };
            assert!(w.len > 0 && w.at + w.len <= self.ring.len(), "a write outside the ring");
            assert_eq!(w.file_at, self.next, "a gap in the file");
            if fail {
                return s.written(false, now);
            }
            self.file.extend_from_slice(&self.ring[w.at..w.at + w.len]);
            self.next += w.len as u64;
            s.written(true, now);
        }
    }
}

fn signal(kind: u8, n: usize, seed: &mut u32) -> Vec<i16> {
    (0..n)
        .map(|i| {
            *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (*seed >> 16) as i16;
            match kind {
                0 => 0,
                1 => r,
                2 => r >> 8,
                3 if i / 40 % 2 == 0 => i16::MAX,
                3 => i16::MIN,
                4 => ((i * 700 % 60_000) as i32 - 30_000) as i16,
                5 => i16::from(i % 97 == 0) * i16::MAX,
                6 => i16::MIN,
                _ => (r >> 3) & if i % 1600 < 800 { -1 } else { 0 },
            }
        })
        .collect()
}

/// `[format and rate, processing, ring, seed]`, then `[op, amount]` pairs.
pub fn rec_session(data: &[u8]) {
    let Some((&[f, c, r, seed], ops)) = data.split_first_chunk::<4>() else { return };
    let format = [Format::Wav, Format::Adpcm, Format::Flac, Format::Speex][usize::from(f & 3)];
    let queued = f & 4 != 0;
    let voice = format == Format::Speex;
    let p = Params {
        rate: if voice { 16_000 } else { [16_000, 44_100, 48_000][usize::from(f >> 3) % 3] },
        channels: if voice || queued { 1 } else { 1 + (f >> 5 & 1) },
        format,
        level: f >> 6,
    };
    let chain = ChainConfig {
        lowcut: c & 1 != 0,
        agc: c & 2 != 0,
        vox_db: [0, -50, -40, -30][usize::from(c >> 2 & 3)],
    };
    let ring = (12 + usize::from(r % 32)) * 1024;
    let cfg = Config {
        params: p,
        chain,
        limit_ms: None,
        split_ms: (r >> 5 > 3).then(|| 400 * u64::from(r >> 5 & 3) + 300),
        file_max: if r >> 5 == 3 { 100_000 } else { FILE_MAX },
        ring_bytes: ring,
        chunk: 4096,
        max_wait_ms: 500,
    };
    let session = |now| S::new(cfg, 1 << 30, now, vec![0; BUF_SAMPLES], vec![0; MAX_BLOCK_BYTES]);
    let ch = usize::from(p.channels);
    let mut seed = u32::from(seed);
    let mut now = 0;
    // The meters first, then the start.
    let mut heard = 0u64;
    let mut s = session(now);
    if queued {
        let mut pre = PreRoll::new(vec![0; bytes_for(p.rate)]);
        let mut chain = Chain::new(chain, p.rate, 1);
        for _ in 0..c >> 4 {
            let mut b = signal(1, 2048, &mut seed);
            chain.process(&mut b);
            pre.hold(&b, keep_samples(p.rate));
        }
        heard = pre.len() as u64;
        s = s.with_pre(pre, chain);
    }
    // Everything heard is accounted for (no pause, no voice activation).
    let mut exact = chain.vox_db == 0;
    let mut filed = 0;
    let mut card = Card { ring: vec![0; ring], file: Vec::new(), next: 0, split: 0 };
    macro_rules! put {
        () => {
            &mut |at: usize, b: &[u8]| card.ring[at..at + b.len()].copy_from_slice(b)
        };
    }
    s.begin(now, put!());
    let close = |s: &mut S, card: &mut Card, why, now: &mut u64| {
        s.finish(why, *now, &mut |at, b: &[u8]| card.ring[at..at + b.len()].copy_from_slice(b));
        let mut turns = 0;
        while !s.drained() && s.state() != State::Done {
            card.write(s, *now, usize::MAX, false);
            *now += 5;
            s.work(2000, *now, &mut |at, b: &[u8]| card.ring[at..at + b.len()].copy_from_slice(b));
            turns += 1;
            assert!(turns < 1000, "closing does not end");
        }
        if s.state() == State::Done {
            return None;
        }
        let mut h = [0u8; MAX_HEADER];
        let n = s.final_header(&mut h);
        card.file[..n].copy_from_slice(&h[..n]);
        Some(sound(p, &card.file, &s.status()))
    };
    for op in ops.as_chunks::<2>().0.iter().take(MAX_OPS) {
        let n = usize::from(op[1]) * 16 + 1;
        match op[0] % 20 {
            k @ 0..=11 => {
                let mut b = signal(k % 8, n * ch, &mut seed);
                now += n as u64 * 1000 / u64::from(p.rate);
                s.feed(&mut b, now, put!());
                heard += n as u64;
                exact &= s.state() == State::Recording;
                if k < 8 {
                    card.write(&mut s, now, usize::MAX, false);
                }
            }
            12 => card.write(&mut s, now, 1, false),
            13 => {
                card.write(&mut s, now, 1, true);
                now += u64::from(op[1]);
            }
            14 => s.lost(n as u64),
            15 => {
                s.pause();
                exact = false;
            }
            16 => s.resume(),
            17 => s.mark(),
            18 => {
                let mut h = [0u8; MAX_HEADER];
                assert!(s.header(&mut h, now) <= MAX_HEADER);
            }
            _ => {
                // Stopped and started again: the queue goes on.
                let Some(n) = close(&mut s, &mut card, StopReason::User, &mut now) else { return };
                filed += n;
                let next = session(now);
                s = match s.take_pre() {
                    Some((pre, chain)) => next.with_pre(pre, chain),
                    None => next,
                };
                (card.file, card.next) = (Vec::new(), 0);
                s.begin(now, put!());
            }
        }
        if s.due_stop().is_some() || s.state() == State::Done {
            break;
        }
    }
    let Some(n) = close(&mut s, &mut card, StopReason::User, &mut now) else { return };
    let filed = filed + n + card.split;
    assert!(filed <= heard, "{filed} samples of {heard}");
    if exact {
        assert_eq!(filed, heard, "samples unaccounted for");
    }
}
