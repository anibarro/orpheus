//! What the recorder bridges on a card that stands still (REC-FIX, 04 §5.2):
//! the session, the ring and the small jobs between its writes with the
//! player's sizes, over a card that pauses every 768 KB, as an old one does
//! (measured on the player, 2026-12-26: 1.1 s, whatever the size of the
//! writes). The SD specification lets a card take 250 ms for a write, 500 ms
//! an SDXC card: a card that keeps to that must leave no gap.

use orpheus_rec::chain::ChainConfig;
use orpheus_rec::encoder::{BUF_SAMPLES, MAX_BLOCK_BYTES, MAX_HEADER};
use orpheus_rec::fake::{FakeAdc, Signal};
use orpheus_rec::keep::{Job, Keep};
use orpheus_rec::session::{CHUNK, Config, FILE_MAX, RING_BYTES, Session};
use orpheus_rec::{Format, Params};

/// The capture ring's half on the player.
const HALF_BYTES: usize = 6 * 1024;
/// Bytes of a cluster of an old 2 GB card.
const CLUSTER: u32 = 16 << 10;

#[derive(Clone, Copy)]
struct Card {
    /// The pause in ms, after each 768 KB.
    pause: u64,
    /// One write of a single sector in ms.
    sector: u64,
}

/// 100 seconds of `p`: the gaps, and the fullest that the ring was.
fn gaps(p: Params, signal: Signal, card: Card, ring_bytes: usize) -> (u32, u32) {
    let cfg = Config {
        params: p,
        chain: ChainConfig { lowcut: false, agc: false, ..ChainConfig::default() },
        limit_ms: None,
        split_ms: None,
        file_max: FILE_MAX,
        ring_bytes,
        chunk: CHUNK,
        max_wait_ms: 1000,
    };
    let mut ring = vec![0u8; ring_bytes];
    let mut s = Session::new(cfg, 1 << 30, vec![0i16; BUF_SAMPLES], vec![0u8; MAX_BLOCK_BYTES]);
    s.begin(0, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
    let mut keep = Keep::new(p.bytes_per_second(), 1 << 30, CLUSTER, 0);
    let ch = usize::from(p.channels);
    let mut half = vec![0i16; HALF_BYTES / 2];
    let half_us = (half.len() / ch) as u64 * 1_000_000 / u64::from(p.rate);
    let mut adc = FakeAdc::new(p.rate, p.channels, signal, 9);
    // The card: when it is done with what, bytes so far, dirty sectors.
    let mut busy: Option<(u64, Option<Job>)> = None;
    let (mut bytes, mut dirty, mut fat, mut reserved) = (0u64, 0u32, 0u32, 0u64);
    let mut next_half = half_us;
    let mut now = 0;
    while now < 100_000_000 {
        let ms = now / 1000;
        if busy.is_none() {
            let write = |len: u64, us: u64, bytes: &mut u64| {
                let before = *bytes / 786_432;
                *bytes += len;
                us + (*bytes / 786_432 - before) * card.pause * 1000
            };
            if let Some(w) = s.next_write(ms) {
                let us = 800 + w.len as u64 * 1_000_000 / 9_000_000;
                busy = Some((now + write(w.len as u64, us, &mut bytes), None));
            } else if let Some(j) = keep.next(ms, s.status().written, s.header_ready()) {
                let us = match j {
                    Job::Header => {
                        let mut h = [0u8; MAX_HEADER];
                        s.header(&mut h);
                        dirty += 1;
                        0
                    }
                    Job::Entry => {
                        dirty += 1;
                        0
                    }
                    // (A FAT sector holds 2 MB of 16 KB clusters.)
                    Job::Room(len) => {
                        fat += (len.div_ceil(2 << 20) - reserved.div_ceil(2 << 20)).max(1) as u32;
                        reserved = len;
                        5_000
                    }
                    // Both copies of the FAT's sector in one step.
                    Job::Back if fat > 0 => write(1024, 2 * card.sector * 1000, &mut bytes),
                    Job::Back if dirty > 0 => write(512, card.sector * 1000, &mut bytes),
                    Job::Back => 0,
                };
                busy = Some((now + us, Some(j)));
            }
        }
        // What comes next: a half, the card, or the writer's own look.
        let wake = busy.map_or(now + 100_000, |(t, _)| t).min(next_half);
        now = wake.max(now);
        if let Some((_, j)) = busy.take_if(|(t, _)| *t <= now) {
            match j {
                None => s.written(true, now / 1000),
                Some(Job::Back) => {
                    // (The FAT first.)
                    *(if fat > 0 { &mut fat } else { &mut dirty }) -= u32::from(fat + dirty > 0);
                    keep.done(Job::Back, fat + dirty > 0);
                }
                Some(j) => keep.done(j, true),
            }
        }
        if now >= next_half {
            next_half += half_us;
            adc.fill(&mut half);
            s.feed(&mut half, now / 1000, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        }
    }
    let st = s.status();
    (st.gaps, st.ring_peak)
}

/// What the Recorder and the tape settings offer: the microphone in mono, FM
/// in stereo, three qualities. FLAC of music: about 60 % of WAV.
fn offered() -> Vec<Params> {
    let mut v = vec![];
    for channels in [1, 2] {
        for rate in [16_000, 44_100, 48_000] {
            for format in [Format::Wav, Format::Adpcm, Format::Flac] {
                v.push(Params { rate, channels, format, level: 1 });
            }
        }
    }
    v
}

const MUSIC: Signal = Signal::Noise(500);

/// The longest pause without a gap, in steps of 10 ms up to 4 s.
fn bridges(p: Params, sector: u64, ring: usize) -> u64 {
    let (mut good, mut bad) = (0, 401);
    while bad - good > 1 {
        let k = (good + bad) / 2;
        let clean = gaps(p, MUSIC, Card { pause: k * 10, sector }, ring).0 == 0;
        *(if clean { &mut good } else { &mut bad }) = k;
    }
    good * 10
}

/// The longest pause in ms that each format must bridge with the player's
/// ring at 44.1 kHz and 48 kHz, a little under what it does (04 §5.2 has the
/// table). At 16 kHz nothing is under 600 ms.
fn floor(p: Params) -> u64 {
    match (p.format, p.channels, p.rate) {
        (_, _, 16_000) => 800,
        (Format::Wav, 1, 44_100) => 600,
        (Format::Wav, 1, _) => 550,
        (Format::Wav, _, 44_100) => 300,
        (Format::Wav, ..) => 270,
        (Format::Adpcm, 1, _) => 2_400,
        (Format::Adpcm, ..) => 1_150,
        (_, 1, _) => 850,
        _ => 430,
    }
}

/// The table of 04 §5.2 (`cargo test -p orpheus-rec --test slow_card --
/// --nocapture`).
#[test]
fn a_card_that_stands_still_is_bridged() {
    for p in offered() {
        let n = bridges(p, 2, RING_BYTES);
        println!("{:?} {} Hz x{}: {n} ms", p.format, p.rate, p.channels);
        assert!(n >= floor(p), "{p:?}: {n} ms");
    }
}

/// A gap is counted, and the file has all the rest.
#[test]
fn a_longer_pause_is_told() {
    let p = Params { rate: 44_100, channels: 2, format: Format::Wav, level: 1 };
    let (gaps, peak) = gaps(p, MUSIC, Card { pause: 1_120, sector: 2 }, RING_BYTES);
    // 100 s at 176.4 KB/s cross 768 KB 22 times.
    assert!((15..=23).contains(&gaps), "{gaps}");
    assert!(peak as usize > RING_BYTES - 8 * 1024);
}

/// Each single sector takes as long as the specification lets a write take
/// (the old card did 205 ms): between two of them the ring runs empty.
#[test]
fn slow_single_sectors_come_one_at_a_time() {
    for p in offered() {
        let n = gaps(p, MUSIC, Card { pause: 0, sector: 250 }, RING_BYTES).0;
        println!("{:?} {} Hz x{}: {n} gaps", p.format, p.rate, p.channels);
        // (Both copies of a FAT sector go in one step: 500 ms.)
        if p.bytes_per_second() < 80_000 {
            assert_eq!(n, 0, "{p:?}");
        }
    }
}
