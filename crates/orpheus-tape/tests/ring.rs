//! The ring's writes stay bounded, also after a hole (the player's card
//! task spins for every card transfer: one long step is one long stall).

mod common;

use std::cell::RefCell;

use common::card::*;
use orpheus_fs::FsKind;
use orpheus_fs::host::block_on;
use orpheus_rec::Format;
use orpheus_rec::encoder::BUF_SAMPLES;
use orpheus_tape::deck::{Config, Deck};
use orpheus_tape::io::{Activity, Card, End, OUT_BYTES, READ_BYTES, Stage};
use orpheus_tape::live::{CHUNK, CHUNK_FRAMES, Live};
use orpheus_tape::split::{Rds, Source};

struct VecStage(Vec<u8>);

impl Stage for VecStage {
    fn bytes(&self, at: usize, len: usize) -> &[u8] {
        &self.0[at..at + len]
    }
}

/// UI-5e's first WAV tape on the player (2026-11-28, `3c769519`): 140 s of
/// radio lost in holes, one ring step 59 s long (`tape: times
/// ring=…/58936`). A hole in the ring's first pass left the next chunk's
/// place beyond the file's end; `orpheus-fs` zero-fills such a gap in one
/// write call, one sector per device write (≈ 6 ms each on the test
/// card), so a hole of seconds took longer than itself to fill and opened
/// a longer one. Now the ring step fills the gap itself, at most the
/// scratch buffer per step, and the radio's own chunk follows.
#[test]
fn regress_tape_hole_in_the_first_pass_is_filled_in_bounded_steps() {
    let rate = 16_000;
    let mut cache = vec![orpheus_fs::CacheSlot::EMPTY; 16];
    let mut vol = mount(image(64, FsKind::Fat32), &mut cache);
    let cfg = Config { rate, format: Format::Wav, ..Config::default() };
    let want = Live::ring_frames_for(&cfg, 3);
    let (mut card, frames) =
        block_on(Card::start(&mut vol, Deck::new(cfg, Some(stamp())), want, vec![0i16; BUF_SAMPLES]))
            .map_err(|(e, _)| e)
            .unwrap();
    let stage_bytes = 2 * CHUNK;
    let live = RefCell::new(Live::new(cfg, stage_bytes, frames, 101_900));
    let mut stage = VecStage(vec![0u8; stage_bytes]);
    let mut zeros = vec![0u8; 4096];
    let mut block = vec![1000i16; 512 * 2];
    let mut capture = |live: &RefCell<Live>, stage: &mut VecStage, frames: u64| {
        for _ in 0..frames / 512 {
            live.borrow_mut().capture(&mut block, &mut |at, b| stage.0[at..at + b.len()].copy_from_slice(b));
        }
    };
    // Ten seconds while the card keeps up.
    let worst = std::cell::Cell::new(0u64);
    let step = |card: &mut Card<Vec<i16>>, vol: &mut Vol<'_>, stage: &VecStage, zeros: &mut [u8]| {
        let before = vol.device().writes;
        let wrote = block_on(card.ring_step(vol, &live, stage, zeros));
        worst.set(worst.get().max(vol.device().writes - before));
        wrote
    };
    for _ in 0..20 {
        capture(&live, &mut stage, u64::from(rate) / 2);
        while step(&mut card, &mut vol, &stage, &mut zeros) {}
    }
    let before_hole = worst.get();
    // Three seconds while the card does nothing: a hole.
    capture(&live, &mut stage, 3 * u64::from(rate));
    assert!(live.borrow().lost_frames() > 2 * u64::from(rate));
    // The card back: a second of radio at a time, the steps between.
    for _ in 0..20 {
        capture(&live, &mut stage, u64::from(rate) / 4);
        for _ in 0..64 {
            if !step(&mut card, &mut vol, &stage, &mut zeros) {
                break;
            }
        }
    }
    // Every step wrote at most a chunk or the scratch, plus the allocation
    // table when the file grows (up to 28 sectors on this small-cluster
    // image, as before the hole): the 3 s gap (384 sectors without the fix)
    // never in one.
    let bound = (CHUNK.max(zeros.len()) / 512) as u64 + 32;
    let worst = worst.get();
    assert!(
        worst <= bound,
        "a ring step wrote {worst} sectors (bound {bound}; before the hole {before_hole})"
    );
    // The radio after the hole reached the card: the stage drained.
    assert_eq!(live.borrow().stage_fill() % CHUNK as u64, live.borrow().stage_fill());
    assert!(live.borrow().view().on_card > 13 * u64::from(rate), "{:?}", live.borrow().view());
}

/// The longest pause of the card (ms) without a hole: the card stands still
/// inside a write of the ring that began right after one of the capture's
/// halves (1,536 frames on the player), at the worst fill of the stage.
fn bridged(stage_bytes: usize) -> u64 {
    const HALF: usize = 1_536;
    let cfg = Config { rate: 44_100, ..Config::default() };
    (0..3_000)
        .step_by(5)
        .take_while(|ms| {
            // Each of the fills that the halves come to.
            (0..16).all(|warm| {
                let mut live = Live::new(cfg, stage_bytes, CHUNK_FRAMES * 1024, 101_900);
                let feed = |live: &mut Live| live.capture(&mut [0i16; HALF * 2], &mut |_, _| {});
                for _ in 0..warm {
                    feed(&mut live);
                    while live.next_write().is_some() {
                        live.written(true);
                    }
                }
                while live.next_write().is_none() {
                    feed(&mut live);
                }
                for _ in 0..ms * 44_100 / 1000 / HALF as u64 {
                    feed(&mut live);
                }
                live.lost_frames() == 0
            })
        })
        .last()
        .unwrap_or(0)
}

/// The player's stage (05 §7.3.1), 48 KiB since REC-FIX (2026-12-26); before,
/// 16 KiB.
#[test]
fn what_the_stage_bridges() {
    let ms = [16, 32, 48].map(|k| bridged(k * 1024));
    println!("{ms:?} ms with 16, 32 and 48 KiB");
    assert!(ms[2] >= 240 && ms[2] > ms[1] && ms[1] > ms[0], "{ms:?}");
}

/// REC-FIX (`7f4c0c3f`, found by the host's model of an old card,
/// 2026-12-30): one pause of the card longer than the stage bridges, and the
/// rest of the tape was silence. After an overflow the stage takes nothing
/// until it is empty, but only whole chunks of 8 KiB were written. The
/// capture's halves had just become 6 KiB (8 KiB before): the last 2, 4 or
/// 6 KiB stayed in the stage.
#[test]
fn regress_tape_goes_on_after_a_pause_of_the_card() {
    const HALF: usize = 1_536;
    let cfg = Config { rate: 44_100, ..Config::default() };
    for warm in 0..16 {
        let mut live = Live::new(cfg, 48 * 1024, CHUNK_FRAMES * 1024, 101_900);
        let write_all = |live: &mut Live| {
            while live.next_write().is_some() {
                live.written(true);
            }
        };
        let feed = |live: &mut Live| live.capture(&mut [0i16; HALF * 2], &mut |_, _| {});
        for _ in 0..warm {
            feed(&mut live);
            write_all(&mut live);
        }
        // The card stands still for a second, then keeps up.
        for _ in 0..29 {
            feed(&mut live);
        }
        write_all(&mut live);
        let lost = live.lost_frames();
        assert!(lost > 0);
        for _ in 0..29 {
            feed(&mut live);
            write_all(&mut live);
        }
        assert_eq!(live.lost_frames(), lost, "after {warm} halves");
        assert!(live.captured() - live.view().on_card < CHUNK_FRAMES);
    }
}

/// Found with the host's model of an old card (2026-12-30): a tape stopped
/// while the card stood still never ended. The last song went on to the last
/// captured frame, the ring file only to the last one that the stage took, and
/// the extraction waited for the rest.
#[test]
fn regress_tape_stopped_in_a_hole_ends() {
    let rate = 16_000;
    let mut cache = vec![orpheus_fs::CacheSlot::EMPTY; 16];
    let mut vol = mount(image(64, FsKind::Fat32), &mut cache);
    let cfg = Config { rate, format: Format::Wav, partial: true, ..Config::default() };
    let want = Live::ring_frames_for(&cfg, 3);
    let (mut card, frames) =
        block_on(Card::start(&mut vol, Deck::new(cfg, Some(stamp())), want, vec![0i16; BUF_SAMPLES]))
            .map_err(|(e, _)| e)
            .unwrap();
    let live = RefCell::new(Live::new(cfg, 6 * CHUNK, frames, 101_900));
    let stage = VecStage(vec![1u8; 6 * CHUNK]);
    let (mut read, mut out) = (vec![0u8; READ_BYTES], vec![0u8; OUT_BYTES]);
    let mut lib = Lib::default();
    live.borrow_mut().rds(&Rds {
        generation: 1,
        running: true,
        source: Source::RtPlus,
        title: "Song",
        artist: "Artist",
    });
    let second = |live: &RefCell<Live>| {
        for _ in 0..rate / 500 {
            live.borrow_mut().capture(&mut [1_000i16; 1_000], &mut |_, _| {});
        }
    };
    let mut step = |card: &mut Card<Vec<i16>>| {
        block_on(card.step(&mut vol, &live, &stage, &mut lib, &mut read, &mut out))
    };
    for _ in 0..60 {
        second(&live);
        while step(&mut card) != Activity::Idle {}
    }
    // The card stands still, and the tape is stopped.
    (0..3).for_each(|_| second(&live));
    live.borrow_mut().stop();
    let end = (0..100_000).find_map(|_| match step(&mut card) {
        Activity::Finished(e) => Some(e),
        _ => None,
    });
    assert_eq!(end, Some(End::Stopped));
    assert_eq!(card.deck.counts.saved, 1);
}

/// Found by reading (2026-12-30): only the last four holes were remembered,
/// and an old card makes one every few seconds. The ring file has the audio of
/// its last pass where the fifth was: a song had pieces of another in it, not
/// silence.
#[test]
fn regress_tape_forgot_all_but_four_holes() {
    let cfg = Config { rate: 44_100, ..Config::default() };
    let mut live = Live::new(cfg, 48 * 1024, CHUNK_FRAMES * 4096, 101_900);
    let mut holes = Vec::new();
    for _ in 0..40 {
        let feed = |live: &mut Live, n| {
            for _ in 0..n {
                live.capture(&mut [0i16; 1_536 * 2], &mut |_, _| {});
            }
        };
        let from = live.captured() + 8 * 1_536;
        feed(&mut live, 29);
        while live.next_write().is_some() {
            live.written(true);
        }
        holes.push((from, live.captured()));
        feed(&mut live, 1);
    }
    for (from, to) in holes {
        let silent: u64 = live.holes_in(from, to).map(|(a, b)| b - a).sum();
        assert!(silent >= to - from - 1_536, "{from}..{to}: {silent}");
    }
}
