//! A tape on an old card (TAPE-2, 05 §7.3.1): the card side's steps as the
//! firmware runs them, over a card with a clock. The capture goes on inside
//! each write. The costs are the player's (2026-11-28, 2026-12-30): 8 KiB in
//! 10 ms, a song's 1,024 frames 25 ms of encoder, and on the old card 1.1 s
//! every 768 KB and 0.2 s for a write of one sector.

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::card::{image, stamp};
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, FsKind, MountOptions, OpenMode, Volume};
use orpheus_library::Song;
use orpheus_power::pace;
use orpheus_rec::Format;
use orpheus_rec::encoder::BUF_SAMPLES;
use orpheus_tape::deck::{Config, Deck, Length};
use orpheus_tape::io::{Card, Catalog, OUT_BYTES, Stage, Work};
use orpheus_tape::live::Live;
use orpheus_tape::split::{Rds, Source};

/// What the card takes.
#[derive(Clone, Copy)]
struct Costs {
    /// The pause (ms) after each 768 KB.
    pause: u64,
    /// Only in the first so many KB after the ring's stream has moved to
    /// another place or was interrupted (what the old card seems to do: the
    /// losses on the player came in stretches).
    stretch_kb: Option<u64>,
    /// A write of a single sector (ms).
    sector: u64,
    /// Kilobytes a second otherwise.
    speed: u64,
}

const GOOD: Costs = Costs { pause: 0, stretch_kb: None, sector: 6, speed: 900 };
const OLD: Costs = Costs { pause: 1_100, stretch_kb: None, sector: 200, speed: 900 };
const STRETCHES: Costs = Costs { stretch_kb: Some(8 * 1024), ..OLD };

const RATE: u32 = 44_100;
/// The capture ring's half.
const HALF: usize = 1_536;
const STAGE: usize = 48 * 1024;
/// The encoder's time for 1,024 frames (FLAC).
const ENCODE_US: u64 = 25_000;

/// The clock, the radio and what the card was asked.
struct World {
    costs: Costs,
    now: Cell<u64>,
    next_half: Cell<u64>,
    live: RefCell<Live>,
    capturing: Cell<bool>,
    /// What the card's loop owes thread mode, which is busy all the time (µs),
    /// and the most of it (`pace::owed_after`).
    owed: Cell<u32>,
    strict: Cell<bool>,
    most_owed: Cell<u32>,
    /// Frames of a song.
    song: u64,
    songs_on_air: Cell<u64>,
    /// Bytes written; the end of the last long write; bytes since it moved.
    bytes: Cell<u64>,
    last: Cell<u32>,
    since: Cell<u64>,
    /// Writes of a single sector (time in s, sector).
    singles: RefCell<Vec<(u64, u32)>>,
    /// (Time in s, frames lost so far), once for each change.
    lost: RefCell<Vec<(u64, u64)>>,
}

impl World {
    /// The card's loop runs: its waits of 50 µs give thread mode nothing.
    fn work(&self, us: u64) {
        self.spend(us);
        self.owed.set(self.owed.get().saturating_add(us as u32));
        self.most_owed.set(self.most_owed.get().max(self.owed.get()));
    }

    /// Thread mode's turn.
    fn rest(&self, us: Option<u32>) {
        if let Some(us) = us {
            self.spend(us.into());
            self.owed.set(pace::owed_after(self.owed.get(), us, false));
        }
    }

    fn spend(&self, us: u64) {
        let end = self.now.get() + us;
        while self.capturing.get() && self.next_half.get() <= end {
            self.now.set(self.next_half.get());
            let mut l = self.live.borrow_mut();
            let on_air = l.captured() / self.song;
            if on_air >= self.songs_on_air.get() {
                let title = format!("Song {on_air}");
                let item = Rds {
                    generation: on_air as u8 + 1,
                    running: true,
                    source: Source::RtPlus,
                    title: &title,
                    artist: "Artist",
                };
                l.rds(&item);
                self.songs_on_air.set(on_air + 1);
            }
            l.capture(&mut [3_000; HALF * 2], &mut |_, _| {});
            let mut lost = self.lost.borrow_mut();
            if lost.last().map_or(0, |x| x.1) != l.lost_frames() {
                lost.push((self.now.get() / 1_000_000, l.lost_frames()));
            }
            self.next_half.set(self.next_half.get() + HALF as u64 * 1_000_000 / u64::from(RATE));
        }
        self.now.set(end);
    }

    /// Seconds lost between two times (s).
    fn lost_in(&self, from: u64, to: u64) -> f64 {
        let at = |t: u64| self.lost.borrow().iter().take_while(|x| x.0 < t).last().map_or(0, |x| x.1);
        (at(to) - at(from)) as f64 / f64::from(RATE)
    }

    fn singles_in(&self, from: u64, to: u64) -> usize {
        self.singles.borrow().iter().filter(|(t, _)| (from..to).contains(t)).count()
    }
}

struct SlowCard {
    d: RamDisk,
    w: Rc<World>,
}

impl BlockDevice for SlowCard {
    type Error = <RamDisk as BlockDevice>::Error;

    async fn read(&mut self, lba: u32, buf: &mut [[u8; 512]]) -> Result<(), Self::Error> {
        self.w.work(500 + buf.len() as u64 * 100);
        self.d.read(lba, buf).await
    }

    async fn write(&mut self, lba: u32, buf: &[[u8; 512]]) -> Result<(), Self::Error> {
        let (w, c) = (&self.w, self.w.costs);
        let len = buf.len() as u64 * 512;
        let mut us = 1_000 + len * 1_000 / c.speed;
        if buf.len() == 1 {
            us = c.sector * 1_000;
            w.singles.borrow_mut().push((w.now.get() / 1_000_000, lba));
        }
        if buf.len() >= 4 {
            // (A hole in the ring's file is no other place.)
            if !(0..2048).contains(&(i64::from(lba) - i64::from(w.last.get()))) {
                w.since.set(0);
            }
            w.last.set(lba + buf.len() as u32);
        }
        w.since.set(w.since.get() + len);
        let slow = c.stretch_kb.is_none_or(|k| w.since.get() < k * 1024);
        if slow {
            let before = w.bytes.get();
            w.bytes.set(before + len);
            us += ((before + len) / 786_432 - before / 786_432) * c.pause * 1_000;
        }
        // (The card driver's own rest before a transfer.)
        if w.strict.get() {
            w.rest(pace::card_rest(w.owed.get()));
        }
        w.work(us);
        self.d.write(lba, buf).await
    }

    fn sector_count(&self) -> u32 {
        self.d.sector_count()
    }
}

struct NoLibrary;

impl<'c> Catalog<'c, SlowCard> for NoLibrary {
    fn has_library(&self) -> bool {
        true
    }
    async fn find(&mut self, _: &mut Volume<'c, SlowCard>, _: &str, _: &str) -> Option<Song> {
        None
    }
}

struct Noise(Vec<u8>);

impl Stage for Noise {
    fn bytes(&self, at: usize, len: usize) -> &[u8] {
        &self.0[at..at + len]
    }
}

/// What a tape came to.
struct Tape {
    w: Rc<World>,
    saved: u16,
    songs_lost: u16,
    /// Seconds from the stop to the last song saved.
    saving: u64,
}

struct Run {
    costs: Costs,
    format: Format,
    minutes: u64,
    song_s: u64,
    buffer_min: u32,
    /// The ring file of an earlier tape is there, in full.
    ring_there: bool,
    /// The songs that wait are given up so many seconds after the stop.
    give_up: Option<u64>,
    /// The loop's rest after a step, for what is owed and whether a chunk is
    /// due, beside a thread mode that is busy all the time. (None: one with
    /// little to do.)
    rule: Option<Rule>,
}

type Rule = fn(u32, bool) -> Option<u32>;

fn tape(r: &Run) -> Tape {
    let cfg = Config {
        format: r.format,
        rate: RATE,
        length: Length::Unlimited,
        partial: true,
        buffer_min: r.buffer_min,
        ..Config::default()
    };
    let w = Rc::new(World {
        costs: r.costs,
        now: Cell::new(0),
        next_half: Cell::new(0),
        live: RefCell::new(Live::new(cfg, STAGE, 0, 101_900)),
        capturing: Cell::new(false),
        owed: Cell::new(0),
        strict: Cell::new(r.rule.is_some()),
        most_owed: Cell::new(0),
        song: r.song_s * u64::from(RATE),
        songs_on_air: Cell::new(0),
        bytes: Cell::new(0),
        last: Cell::new(0),
        since: Cell::new(0),
        singles: RefCell::default(),
        lost: RefCell::default(),
    });
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let opts = MountOptions { read_only: false, write_prefix: Some("/.orpheus"), partition: None };
    let disk = SlowCard { d: image(1024, FsKind::Fat32), w: w.clone() };
    let mut vol = block_on(Volume::mount(disk, &mut cache, opts)).expect("mount");
    let want = Live::ring_frames_for(&cfg, cfg.buffer_min);
    if r.ring_there {
        block_on(async {
            vol.create_dir("/.orpheus").await.expect("folder");
            vol.create_dir("/.orpheus/radio").await.expect("folder");
            let mut f = vol.open("/.orpheus/radio/tape.ring", OpenMode::Create).await.expect("ring");
            vol.reserve(&mut f, want * 4).await.expect("room");
            for _ in 0..want * 4 / (64 * 1024) {
                vol.write(&mut f, &[1; 64 * 1024]).await.expect("ring");
            }
            let size = f.size();
            vol.set_len(&mut f, size).await.expect("ring");
            vol.close(f).await.expect("ring");
        });
    }
    let deck = Deck::new(cfg, Some(stamp()));
    let Ok((mut card, frames)) = block_on(Card::start(&mut vol, deck, want, vec![0i16; BUF_SAMPLES])) else {
        panic!("start")
    };
    *w.live.borrow_mut() = Live::new(cfg, STAGE, frames, 101_900);
    w.live.borrow_mut().station_info("TEST FM", 10);
    // What the capture's time starts with; the singles from here on.
    w.now.set(0);
    w.singles.borrow_mut().clear();
    w.owed.set(0);
    w.most_owed.set(0);
    w.next_half.set(HALF as u64 * 1_000_000 / u64::from(RATE));
    w.capturing.set(true);
    // Quiet noise: FLAC makes about 60 % of it.
    let mut x = 1u32;
    let stage = Noise(
        (0..STAGE / 2)
            .flat_map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((x >> 16) as i16 / 64).to_le_bytes()
            })
            .collect(),
    );
    let (mut read, mut out) = (vec![0u8; 4 * 1024], vec![0u8; OUT_BYTES]);
    let end = r.minutes * 60_000_000;
    loop {
        if w.capturing.get() && w.now.get() >= end {
            w.capturing.set(false);
            w.live.borrow_mut().stop();
        }
        if r.give_up.is_some_and(|s| w.now.get() >= end + s * 1_000_000) {
            w.live.borrow_mut().give_up();
        }
        let work = card.work(&w.live);
        match work {
            Work::Finished(_) => break,
            Work::Idle => w.spend(5_000),
            _ => {
                let t0 = w.now.get();
                block_on(card.step(&mut vol, &w.live, &stage, &mut NoLibrary, &mut read, &mut out));
                if work == Work::Extract {
                    w.work(ENCODE_US);
                }
                // The turn of thread mode (REST-1), about.
                if let Some(rule) = r.rule {
                    let due = w.live.borrow().write_due();
                    w.rest(rule(w.owed.get(), due));
                } else if work != Work::Ring {
                    w.spend((w.now.get() - t0) / 4);
                }
            }
        }
        while card.deck.take_note().is_some() {}
    }
    let c = card.deck.counts;
    Tape { saved: c.saved, songs_lost: c.lost, saving: (w.now.get() - end) / 1_000_000, w }
}

fn told(name: &str, r: &Run) -> Tape {
    let t = tape(r);
    let end = r.minutes * 60;
    let first = r.song_s;
    let wrap = u64::from(r.buffer_min) * 60;
    println!(
        "{name}: lost {:.1} s (0-35 s {:.1}, to {first} s {:.1}, later {:.1}, of it {wrap}-{} s {:.1}); \
         saved {}, songs lost {}, saving {} s; single writes 0-35 s {}, all {}",
        t.w.lost_in(0, end + 1),
        t.w.lost_in(0, 35),
        t.w.lost_in(35, first),
        t.w.lost_in(first, end + 1),
        wrap + 52,
        t.w.lost_in(wrap, wrap + 52),
        t.saved,
        t.songs_lost,
        t.saving,
        t.w.singles_in(0, 35),
        t.w.singles_in(0, end),
    );
    t
}

/// The table of 05 §7.3.1 (`cargo test -p orpheus-tape --test slow_card --
/// --nocapture`). Before TAPE-2, in seconds lost: old 251 with the ring file
/// there; the songs were saved 92 minutes after the tape.
#[test]
fn a_tape_on_an_old_card() {
    let r = |costs, ring_there| Run {
        costs,
        format: Format::Flac,
        minutes: 12,
        song_s: 150,
        buffer_min: 10,
        ring_there,
        give_up: None,
        rule: None,
    };
    let t = told("good, ring there", &r(GOOD, true));
    assert_eq!((t.w.lost_in(0, 721), t.saved, t.songs_lost), (0.0, 5, 0));
    // A song's writes are whole sectors; what is left are the file system's.
    // (One or two for each of the encoder's blocks before: 9,895.)
    assert!(t.w.singles_in(0, 720) < 150, "{}", t.w.singles_in(0, 720));
    // The ring alone: no song is touched before the tape's end. The first
    // song is over by then: the ring went over it.
    for (name, costs, most) in [("old", OLD, 135.0), ("old, in stretches", STRETCHES, 25.0)] {
        let t = told(&format!("{name}, ring there"), &r(costs, true));
        assert!(t.w.lost_in(0, 721) < most, "{name}");
        assert!(t.w.singles_in(1, 720) < 4, "{name}");
        assert_eq!((t.saved, t.songs_lost), (4, 1), "{name}");
        assert!(t.saving < 1_200, "{name}: {} s", t.saving);
    }
    // The first tape on a card finds its clusters on the way.
    let t = told("old, in stretches, first tape", &r(STRETCHES, false));
    assert!(t.w.lost_in(0, 721) < 80.0);
}

/// The songs of a slow card are saved after the tape: the user can end that,
/// and what is on the card by then stays.
#[test]
fn the_rest_of_a_tape_can_be_given_up() {
    let r = Run {
        costs: STRETCHES,
        format: Format::Flac,
        minutes: 6,
        song_s: 100,
        buffer_min: 10,
        ring_there: true,
        give_up: Some(300),
        rule: None,
    };
    let t = tape(&r);
    assert!((1..3).contains(&t.saved), "{}", t.saved);
    // The song under way is removed first, a write at a time.
    assert!(t.saving < 320, "{}", t.saving);
}

/// Found in review (2026-12-30): while a chunk is due the tape's loop only
/// yielded, which is no turn for thread mode; after 5.6 s the watchdog resets
/// the player. An overflow ends it (the stage empties, and nothing is due), but
/// a card that is just slower than the capture fills the stage for a long time
/// first, a chunk due after every step. Here for a minute.
#[test]
fn regress_a_card_slower_than_the_tape_gave_thread_mode_no_turn() {
    let most = |speed, rule: Rule| {
        let r = Run {
            costs: Costs { pause: 0, stretch_kb: None, sector: 50, speed },
            format: Format::Flac,
            minutes: 1,
            song_s: 100,
            buffer_min: 2,
            ring_there: true,
            give_up: Some(0),
            rule: Some(rule),
        };
        let t = tape(&r);
        (t.w.most_owed.get(), t.w.lost_in(0, 61))
    };
    let before: Rule = |owed, due| if due { None } else { pace::turn_us(owed) };
    let mut longest = 0;
    // (With the driver's own rests 197 is just below what the capture makes.)
    for speed in [20, 100, 180, 190, 194, 197, 200, 900] {
        let (was, lost_before) = most(speed, before);
        let (now, lost) = most(speed, pace::turn_beside);
        println!("{speed} KB/s: owed {was} us, now {now}; lost {lost_before:.1} s, now {lost:.1}");
        longest = longest.max(was);
        // The limit, and one write.
        assert!(now < pace::DUE_OWED_US + 2_000 + 8_192_000 / speed as u32, "{speed}: {now}");
        assert!(lost < lost_before + 12.0, "{speed}: {lost_before} then {lost}");
    }
    assert!(longest > 5_600_000, "{longest}");
}
