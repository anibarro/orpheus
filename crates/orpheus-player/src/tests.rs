//! The player against a simulated firmware: tracks of known length, a
//! reader that runs ahead of the decoder, a PCM sink that records which
//! (track, frame) ranges were played; and a store that can lose power in
//! the middle of a write.

use std::collections::BTreeMap;
use std::vec::Vec;

use super::*;

const RATE: u32 = 44100;

/// A store in memory; `cut` truncates the next write to that many bytes
/// (a power loss during the write).
#[derive(Default, Clone)]
struct Mem {
    kv: BTreeMap<u8, Vec<u8>>,
    cut: Option<usize>,
    writes: u32,
}

impl PlayerStore for Mem {
    fn write(&mut self, key: Key, data: &[u8]) {
        self.writes += 1;
        let n = self.cut.take().unwrap_or(data.len()).min(data.len());
        let e = self.kv.entry(key as u8).or_insert_with(|| std::vec![0; data.len()]);
        e.resize(data.len(), 0);
        e[..n].copy_from_slice(&data[..n]);
    }
    fn read(&mut self, key: Key, buf: &mut [u8]) -> usize {
        match self.kv.get(&(key as u8)) {
            Some(v) if v.len() == buf.len() => {
                buf.copy_from_slice(v);
                v.len()
            }
            _ => 0,
        }
    }
}

fn track(item: u32) -> TrackRef {
    TrackRef { serial: 0xCAFE, dir: 100, index: item * 3, name_hash: item ^ 0x5555 }
}

/// The firmware side.
struct Sim {
    lens: Vec<u64>,
    broken: Vec<u32>,
    /// Item open, frames decoded, frames read by the reader.
    cur: Option<(u32, u64, u64)>,
    prefetched: Option<u32>,
    reader_end_sent: bool,
    /// The next track is asked for when so many frames are left to decode
    /// (0: when the reader is at the file's end).
    lead: u64,
    paused: bool,
    stopped: bool,
    /// Played ranges: (item, start, end), merged when contiguous.
    played: Vec<(u32, u64, u64)>,
    /// (item, gapless) of every open.
    opens: Vec<(u32, bool)>,
    drained: bool,
}

impl Sim {
    fn new(lens: &[u64]) -> Self {
        Self {
            lens: lens.to_vec(),
            broken: Vec::new(),
            cur: None,
            prefetched: None,
            reader_end_sent: false,
            lead: 0,
            paused: false,
            stopped: true,
            played: Vec::new(),
            opens: Vec::new(),
            drained: false,
        }
    }

    fn run(&mut self, p: &mut Player, st: &mut Mem, ev: Event) {
        let mut q = std::collections::VecDeque::from([ev]);
        while let Some(ev) = q.pop_front() {
            let mut out = Actions::default();
            p.handle(ev, st, &mut out);
            for a in out.iter() {
                if let Some(e) = self.act(a) {
                    q.push_back(e);
                }
            }
        }
    }

    fn act(&mut self, a: Action) -> Option<Event> {
        match a {
            Action::Open { item, start_frame, gapless, paused } => {
                self.opens.push((item, gapless));
                if gapless {
                    assert_eq!(self.prefetched, Some(item), "gapless open of an item not prefetched");
                }
                self.prefetched = None;
                self.reader_end_sent = false;
                self.paused = paused;
                self.stopped = false;
                if self.broken.contains(&item) || item as usize >= self.lens.len() {
                    self.cur = None;
                    return Some(Event::OpenFailed);
                }
                self.cur = Some((item, start_frame, start_frame));
                Some(Event::Opened { track: track(item), rate: RATE, frames: Some(self.lens[item as usize]) })
            }
            Action::OpenTrack { track: t, start_frame, paused } => {
                let item = t.index / 3;
                self.opens.push((item, false));
                self.prefetched = None;
                self.reader_end_sent = false;
                self.paused = paused;
                self.stopped = false;
                self.cur = Some((item, start_frame, start_frame));
                Some(Event::Opened { track: t, rate: RATE, frames: Some(self.lens[item as usize]) })
            }
            Action::Prefetch { item } => {
                self.prefetched = Some(item);
                None
            }
            Action::CancelPrefetch => {
                self.prefetched = None;
                // As the firmware does: report the reader's end again.
                self.reader_end_sent = false;
                None
            }
            Action::Seek { frame } => {
                if let Some(c) = &mut self.cur {
                    c.1 = frame;
                    c.2 = frame;
                    self.reader_end_sent = false;
                }
                None
            }
            Action::Pause => {
                self.paused = true;
                None
            }
            Action::Resume => {
                self.paused = false;
                None
            }
            Action::Stop => {
                self.stopped = true;
                self.cur = None;
                None
            }
        }
    }

    /// Play `frames` frames (in 1000-frame steps), feeding events.
    fn play(&mut self, p: &mut Player, st: &mut Mem, frames: u64) {
        let mut left = frames;
        while left > 0 {
            if self.paused || self.stopped {
                return;
            }
            let Some((item, dec, read)) = self.cur else {
                if p.state() == State::Draining && !self.drained {
                    self.drained = true;
                    self.run(p, st, Event::Drained);
                }
                return;
            };
            let len = self.lens[item as usize];
            let n = 1000.min(len - dec).min(left);
            if n > 0 {
                match self.played.last_mut() {
                    Some(l) if l.0 == item && l.2 == dec => l.2 += n,
                    _ => self.played.push((item, dec, dec + n)),
                }
            }
            let dec = dec + n;
            let read = (dec + 20_000).min(len).max(read);
            self.cur = Some((item, dec, read));
            left -= n;
            self.run(p, st, Event::Position { frame: dec });
            self.run(p, st, Event::Tick { ms: (n * 1000 / u64::from(RATE)) as u32 });
            if (read == len || len - dec <= self.lead)
                && !self.reader_end_sent
                && self.cur.is_some_and(|c| c.0 == item)
            {
                self.reader_end_sent = true;
                self.run(p, st, Event::ReaderAtEnd);
            }
            if dec == len && self.cur.is_some_and(|c| c.0 == item && c.1 == len) {
                self.cur = None;
                // What the firmware starts before telling the player.
                let early = p.gapless_next();
                let n = self.opens.len();
                self.run(p, st, Event::DecoderEnded);
                if let Some(i) = early {
                    assert_eq!(self.opens.get(n), Some(&(i, true)), "gapless_next");
                }
            }
        }
    }
}

fn setup(lens: &[u64]) -> (Player, Mem, Sim) {
    let mut st = Mem::default();
    let p = Player::new(Config::default(), &mut st);
    (p, st, Sim::new(lens))
}

fn cmd(c: Command) -> Event {
    Event::Command(c)
}

#[test]
fn queue_plays_through_gapless() {
    let lens = [50_000u64, 7_777, 123_456, 1, 30_000];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 5, start: 0 }));
    sim.play(&mut p, &mut st, 10_000_000);
    assert_eq!(p.state(), State::Stopped);
    let want: Vec<(u32, u64, u64)> = lens.iter().enumerate().map(|(i, &l)| (i as u32, 0, l)).collect();
    assert_eq!(sim.played, want);
    // Every hand-over after the first track was gapless.
    assert_eq!(sim.opens, std::vec![(0, false), (1, true), (2, true), (3, true), (4, true)]);
}

#[test]
fn shuffle_repeat_all_and_repeat_one() {
    let lens = [3000u64; 7];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::Shuffle(true)));
    sim.run(&mut p, &mut st, cmd(Command::Repeat(Repeat::All)));
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 7, start: 4 }));
    sim.play(&mut p, &mut st, 3000 * 14);
    let items: Vec<u32> = sim.played.iter().map(|r| r.0).collect();
    assert_eq!(items[0], 4, "starts with the chosen item");
    let mut first: Vec<u32> = items[..7].to_vec();
    first.sort_unstable();
    assert_eq!(first, (0..7).collect::<Vec<_>>(), "one pass is a permutation");
    assert_eq!(items.len(), 14);
    assert_eq!(&items[7..], &items[..7], "repeat-all repeats the same order");
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::Repeat(Repeat::One)));
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 7, start: 2 }));
    sim.play(&mut p, &mut st, 3000 * 3);
    assert_eq!(sim.played.iter().map(|r| r.0).collect::<Vec<_>>(), std::vec![2, 2, 2]);
    assert!(sim.opens[1..].iter().all(|&(i, g)| i == 2 && g));
}

#[test]
fn next_prev_seek() {
    let lens = [441_000u64; 4];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 9, len: 4, start: 1 }));
    sim.play(&mut p, &mut st, 44_100);
    sim.run(&mut p, &mut st, cmd(Command::Next));
    assert_eq!(p.current().unwrap().item, 2);
    sim.play(&mut p, &mut st, 1000);
    // Early in the track: Prev goes back a track.
    sim.run(&mut p, &mut st, cmd(Command::Prev));
    assert_eq!(p.current().unwrap().item, 1);
    sim.play(&mut p, &mut st, 5 * 44_100);
    // Later: Prev restarts the track.
    sim.run(&mut p, &mut st, cmd(Command::Prev));
    assert_eq!(p.current().unwrap().item, 1);
    assert_eq!(sim.cur.unwrap().1, 0);
    sim.run(&mut p, &mut st, cmd(Command::SeekMs(2500)));
    assert_eq!(sim.cur.unwrap().1, 110_250);
    sim.run(&mut p, &mut st, cmd(Command::SeekByMs(-1000)));
    assert_eq!(sim.cur.unwrap().1, 66_150);
    sim.run(&mut p, &mut st, cmd(Command::SeekMs(1_000_000)));
    assert_eq!(sim.cur.unwrap().1, 440_999);
    sim.run(&mut p, &mut st, cmd(Command::JumpTo(3)));
    sim.run(&mut p, &mut st, cmd(Command::Next));
    assert_eq!(p.state(), State::Stopped);
}

/// 2026-12-26 (by review): a track given up after it was opened ("decoder too
/// slow", a rate refused in its first second) did not count as a failure in
/// a row, so a repeated folder of such files was gone through for ever.
#[test]
fn regress_refused_tracks_repeated_for_ever() {
    let lens = [441_000u64; 3];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::Repeat(Repeat::All)));
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 3, start: 0 }));
    let mut n = 0;
    while p.state() == State::Playing {
        sim.play(&mut p, &mut st, 20_000);
        sim.run(&mut p, &mut st, Event::DecoderFailed);
        n += 1;
        assert!(n <= 3, "goes on");
    }
    assert_eq!((n, p.state()), (3, State::Stopped));
    // One that plays in between: never stopped.
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 3, start: 0 }));
    for _ in 0..10 {
        for refused in [true, true, false] {
            assert_eq!(p.state(), State::Playing);
            let item = p.current().unwrap().item;
            if refused {
                sim.play(&mut p, &mut st, 20_000);
                sim.run(&mut p, &mut st, Event::DecoderFailed);
            } else {
                sim.play(&mut p, &mut st, 441_000);
            }
            assert_ne!(p.current().unwrap().item, item);
        }
    }
}

#[test]
fn broken_tracks_are_skipped_and_all_broken_stops() {
    let lens = [2000u64; 5];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.broken = std::vec![1, 2];
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 5, start: 0 }));
    sim.play(&mut p, &mut st, 100_000);
    assert_eq!(sim.played.iter().map(|r| r.0).collect::<Vec<_>>(), std::vec![0, 3, 4]);
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.broken = std::vec![0, 1, 2, 3, 4];
    sim.run(&mut p, &mut st, cmd(Command::Repeat(Repeat::All)));
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 5, start: 0 }));
    assert_eq!(p.state(), State::Stopped);
    assert!(sim.opens.len() <= 5);
}

/// 2026-12-26 (owner's use, seen on the player): the last song came back
/// paused and its decoder kept the memory an EPUB is prepared in: "Stop the
/// music to prepare this book." with nothing sounding. The decoder goes
/// ([`Player::let_go`]); the player shows the same and plays on from there.
#[test]
fn regress_a_paused_song_kept_a_book_from_being_prepared() {
    let lens = [2_000_000u64, 90 * 60 * 44_100, 700_000];
    let (mut p, mut st, mut sim) = setup(&lens);
    assert!(!p.let_go(), "nothing is loaded");
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 5, len: 3, start: 0 }));
    sim.play(&mut p, &mut st, 100_000);
    assert!(!p.let_go(), "it plays");
    sim.run(&mut p, &mut st, cmd(Command::AbPoint));
    sim.play(&mut p, &mut st, 300_000);
    sim.run(&mut p, &mut st, cmd(Command::AbPoint));
    sim.run(&mut p, &mut st, cmd(Command::SeekMs(5_000)));
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    let before = (p.current(), p.ab(), p.state(), p.len(), p.queue_id());
    // The firmware ends the file: nothing is open.
    let go = |p: &mut Player, sim: &mut Sim| {
        assert!(p.let_go() && p.parked());
        sim.cur = None;
        sim.prefetched = None;
    };
    go(&mut p, &mut sim);
    assert_eq!((p.current(), p.ab(), p.state(), p.len(), p.queue_id()), before);
    // A seek meanwhile moves the place, nothing is to be done for it.
    let mut out = Actions::default();
    p.handle(cmd(Command::SeekByMs(1_000)), &mut st, &mut out);
    assert!(out.is_empty());
    assert_eq!(p.current().unwrap().frame, 6 * 44_100);
    let opens = sim.opens.len();
    sim.run(&mut p, &mut st, cmd(Command::Toggle));
    assert_eq!((p.state(), p.parked()), (State::Playing, false));
    assert_eq!((sim.opens.len(), sim.cur), (opens + 1, Some((0, 264_600, 264_600))));
    // The section goes on: from its end back to its start.
    assert_eq!(p.ab(), (Some(100_000), Some(400_000)));
    sim.play(&mut p, &mut st, 135_400);
    assert_eq!(sim.cur.unwrap().1, 100_000);
    sim.run(&mut p, &mut st, cmd(Command::AbClear));
    // Next while it is let go: the next track, paused as before.
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    go(&mut p, &mut sim);
    sim.run(&mut p, &mut st, cmd(Command::Next));
    assert_eq!((p.state(), p.parked(), sim.cur), (State::Paused, false, Some((1, 0, 0))));
    // A long file taken back to its start stays there (its automatic
    // bookmark does not count: nobody opened it anew).
    sim.run(&mut p, &mut st, cmd(Command::Play));
    sim.play(&mut p, &mut st, 60 * 44_100);
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    go(&mut p, &mut sim);
    sim.run(&mut p, &mut st, cmd(Command::SeekMs(0)));
    sim.run(&mut p, &mut st, cmd(Command::Play));
    assert_eq!(sim.cur, Some((1, 0, 0)));
    // Stop, a new queue, a failed open: as ever.
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    go(&mut p, &mut sim);
    sim.run(&mut p, &mut st, cmd(Command::Stop));
    assert_eq!((p.state(), p.parked()), (State::Stopped, false));
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 5, len: 3, start: 0 }));
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    go(&mut p, &mut sim);
    sim.broken = std::vec![0];
    sim.run(&mut p, &mut st, cmd(Command::Play));
    assert_eq!((p.state(), p.current().unwrap().item), (State::Playing, 1));
    // A track outside the queue comes back as such.
    sim.broken.clear();
    let t = p.current().unwrap().track.unwrap();
    sim.run(&mut p, &mut st, cmd(Command::AddBookmark));
    sim.run(&mut p, &mut st, cmd(Command::JumpTo(2)));
    sim.run(&mut p, &mut st, cmd(Command::GotoBookmark(0)));
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    go(&mut p, &mut sim);
    let mut out = Actions::default();
    p.handle(cmd(Command::Play), &mut st, &mut out);
    let frame = p.current().unwrap().frame;
    assert_eq!(
        out.iter().collect::<Vec<_>>(),
        [Action::OpenTrack { track: t, start_frame: frame, paused: false }]
    );
}

#[test]
fn resume_after_pause_and_power_loss_is_exact() {
    let lens = [1_000_000u64; 6];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::Shuffle(true)));
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 77, len: 6, start: 3 }));
    sim.play(&mut p, &mut st, 1_000_000 + 123_000);
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    let at = p.current().unwrap();
    // Power loss: the player and the simulation vanish; the store stays.
    let _ = p;
    let mut p = Player::new(Config::default(), &mut st);
    let mut sim = Sim::new(&lens);
    let mut out = Actions::default();
    assert!(p.resume(77, 6, false, &mut out));
    assert_eq!(
        out.iter().next(),
        Some(Action::Open { item: at.item, start_frame: 123_000, gapless: false, paused: true })
    );
    assert!(p.shuffled());
    for a in out.iter() {
        if let Some(e) = sim.act(a) {
            sim.run(&mut p, &mut st, e);
        }
    }
    assert_eq!(p.state(), State::Paused);
    // The same shuffled order continues.
    sim.run(&mut p, &mut st, cmd(Command::Play));
    sim.play(&mut p, &mut st, 1_000_000);
    assert_eq!(sim.played[0], (at.item, 123_000, 1_000_000));
}

#[test]
fn power_loss_while_playing_loses_at_most_the_save_interval() {
    let lens = [100 * 44_100u64; 2];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 5, len: 2, start: 0 }));
    sim.play(&mut p, &mut st, 75 * 44_100);
    let _ = p;
    let mut p = Player::new(Config::default(), &mut st);
    let r = p.saved().unwrap();
    assert!(r.playing && r.item == 0);
    assert!(75 * 44_100 - r.frame <= 60 * 44_100 && r.frame >= 60 * 44_100);
    let mut out = Actions::default();
    assert!(p.resume(5, 2, true, &mut out));
    // A queue that changed meanwhile: resume opens the track directly.
    let mut p = Player::new(Config::default(), &mut st);
    let mut out = Actions::default();
    assert!(p.resume(6, 2, true, &mut out));
    assert!(
        matches!(out.iter().next(), Some(Action::OpenTrack { track, .. }) if track == super::tests::track(0))
    );
}

#[test]
fn torn_write_keeps_the_previous_record() {
    let lens = [10_000_000u64; 3];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 3, start: 1 }));
    sim.play(&mut p, &mut st, 50_000);
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    let good = p.current().unwrap().frame;
    sim.run(&mut p, &mut st, cmd(Command::Play));
    sim.play(&mut p, &mut st, 10_000);
    for cut in [0usize, 1, 20, 40, 63] {
        let mut s2 = st.clone();
        s2.cut = Some(cut);
        let mut p2 = Player::new(Config::default(), &mut s2);
        p2.handle(Event::Shutdown, &mut s2, &mut Actions::default());
        let r = Player::new(Config::default(), &mut s2).saved().unwrap();
        assert_eq!(r.frame, good, "cut at {cut}");
    }
    p.handle(Event::Shutdown, &mut st, &mut Actions::default());
    assert_eq!(Player::new(Config::default(), &mut st).saved().unwrap().frame, 60_000);
}

#[test]
fn bookmarks_ab_and_sleep() {
    let lens = [10 * 44_100u64; 3];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 3, start: 0 }));
    sim.play(&mut p, &mut st, 44_100);
    sim.run(&mut p, &mut st, cmd(Command::AddBookmark));
    sim.run(&mut p, &mut st, cmd(Command::Next));
    sim.play(&mut p, &mut st, 2000);
    sim.run(&mut p, &mut st, cmd(Command::GotoBookmark(0)));
    assert_eq!(sim.cur.unwrap().0, 0);
    assert_eq!(sim.cur.unwrap().1, 44_100);
    // Bookmarks survive a restart.
    assert_eq!(Player::new(Config::default(), &mut st).bookmarks().len(), 1);
    // A–B: from 1 s to 2 s.
    sim.run(&mut p, &mut st, cmd(Command::SeekMs(1000)));
    sim.run(&mut p, &mut st, Event::Position { frame: 44_100 });
    sim.run(&mut p, &mut st, cmd(Command::AbPoint));
    sim.play(&mut p, &mut st, 44_100);
    sim.run(&mut p, &mut st, cmd(Command::AbPoint));
    assert_eq!(p.ab(), (Some(44_100), Some(2 * 44_100)));
    sim.play(&mut p, &mut st, 10_000);
    assert!(sim.cur.unwrap().1 < 2 * 44_100 && sim.cur.unwrap().1 >= 44_100);
    sim.run(&mut p, &mut st, cmd(Command::AbClear));
    assert_eq!(p.ab(), (None, None));
    // Sleep timer pauses.
    sim.run(&mut p, &mut st, cmd(Command::SleepAfterMs(500)));
    assert_eq!(p.sleep_timer(), (Some(500), false));
    sim.play(&mut p, &mut st, 44_100);
    assert_eq!(p.state(), State::Paused);
    assert_eq!(p.sleep_timer(), (None, false));
    // A time cancels "after this track", 0 cancels everything.
    sim.run(&mut p, &mut st, cmd(Command::SleepAfterTrack));
    sim.run(&mut p, &mut st, cmd(Command::SleepAfterMs(0)));
    assert_eq!(p.sleep_timer(), (None, false));
    // Sleep after track: stops at the end of the current one.
    sim.run(&mut p, &mut st, cmd(Command::Play));
    sim.run(&mut p, &mut st, cmd(Command::SleepAfterTrack));
    assert_eq!(p.sleep_timer(), (None, true));
    sim.play(&mut p, &mut st, 20 * 44_100);
    assert_eq!(p.state(), State::Stopped);
    assert_eq!(sim.played.last().unwrap().0, 0);
}

#[test]
fn player_size() {
    std::eprintln!("Player {} B", core::mem::size_of::<Player>());
    assert!(core::mem::size_of::<Player>() <= 768);
}

#[test]
fn shuffled_queue_from_an_item_plays_every_item_once() {
    for len in [1u32, 2, 7, 33, 256] {
        for start in [0, len / 2, len - 1] {
            let lens = std::vec![1000u64; len as usize];
            let (mut p, mut st, mut sim) = setup(&lens);
            sim.run(&mut p, &mut st, cmd(Command::Shuffle(true)));
            sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len, start }));
            sim.play(&mut p, &mut st, 1000 * u64::from(len) + 5000);
            let mut items: Vec<u32> = sim.played.iter().map(|r| r.0).collect();
            assert_eq!(items[0], start, "len {len} start {start}");
            items.sort_unstable();
            assert_eq!(items, (0..len).collect::<Vec<_>>(), "len {len} start {start}");
            assert_eq!(p.state(), State::Stopped);
        }
    }
}

#[test]
fn requeue_keeps_playing_and_follows_the_new_order() {
    let lens = [5000u64, 6000, 7000, 8000];
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 4, start: 0 }));
    sim.play(&mut p, &mut st, 4000);
    assert_eq!(sim.prefetched, Some(1));
    // Play next: a 999-frame track goes in after the current one.
    sim.lens = std::vec![5000, 999, 6000, 7000, 8000];
    sim.run(&mut p, &mut st, cmd(Command::Requeue { id: 2, len: 5, pos: 0 }));
    assert_eq!(sim.prefetched, None);
    assert_eq!((p.queue_id(), p.len(), p.current().unwrap().item), (2, 5, 0));
    sim.play(&mut p, &mut st, 1_000_000);
    let got: Vec<(u32, u64, u64)> = sim.played.clone();
    let want: Vec<(u32, u64, u64)> =
        std::vec![(0, 0, 5000), (1, 0, 999), (2, 0, 6000), (3, 0, 7000), (4, 0, 8000)];
    assert_eq!(got, want);
    // Every hand-over still gapless (the new next track was read ahead).
    assert!(sim.opens[1..].iter().all(|&(_, g)| g), "{:?}", sim.opens);
}

#[test]
fn requeue_of_a_shuffled_queue_keeps_the_order() {
    let lens: Vec<u64> = (1..=6).map(|i| i * 1000).collect();
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::Shuffle(true)));
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 6, start: 2 }));
    sim.play(&mut p, &mut st, 3000 + 4000 + 100);
    let order: Vec<u32> = (0..6).map(|pos| p.item_at(pos)).collect();
    let c = p.current().unwrap();
    // The firmware writes the play order into the queue.
    sim.lens = order.iter().map(|&i| lens[i as usize]).collect();
    let (item, dec, read) = sim.cur.unwrap();
    assert_eq!(item, c.item);
    sim.cur = Some((c.pos, dec, read));
    sim.played.clear();
    sim.run(&mut p, &mut st, cmd(Command::Requeue { id: 3, len: 6, pos: c.pos }));
    assert!(!p.shuffled());
    assert_eq!(p.current().unwrap().item, c.pos);
    sim.play(&mut p, &mut st, 1_000_000);
    let played: Vec<u64> = sim.played.iter().map(|r| sim.lens[r.0 as usize]).collect();
    let want: Vec<u64> = order[c.pos as usize..].iter().map(|&i| lens[i as usize]).collect();
    assert_eq!(played, want);
    // The resume record follows: new identity, unshuffled.
    p.handle(Event::Shutdown, &mut st, &mut Actions::default());
    let r = Player::new(Config::default(), &mut st).saved().unwrap();
    assert_eq!((r.queue_id, r.queue_len, r.shuffle), (3, 6, false));
}

/// `position` (the playback loop's per-block call, AU-PERF) does what
/// `handle(Event::Position)` does: the frame, and at B of an A–B loop the
/// seek back to A.
#[test]
fn position_is_what_handle_does_with_a_position() {
    let lens = [10 * 44_100u64; 2];
    let mk = || {
        let (mut p, mut st, mut sim) = setup(&lens);
        sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 2, start: 0 }));
        sim.play(&mut p, &mut st, 44_100);
        sim.run(&mut p, &mut st, Event::Position { frame: 44_100 });
        sim.run(&mut p, &mut st, cmd(Command::AbPoint));
        sim.play(&mut p, &mut st, 44_100);
        sim.run(&mut p, &mut st, cmd(Command::AbPoint));
        (p, st)
    };
    let (mut a, mut sa) = mk();
    let (mut b, _) = mk();
    assert_eq!(a.ab(), b.ab());
    assert!(a.ab().1.is_some());
    for f in [0, 1000, 2 * 44_100 - 1, 2 * 44_100, 3 * 44_100, 5] {
        let (mut oa, mut ob) = (Actions::default(), Actions::default());
        a.handle(Event::Position { frame: f }, &mut sa, &mut oa);
        b.position(f, &mut ob);
        assert_eq!(oa.as_slice(), ob.as_slice(), "frame {f}");
        assert_eq!(a.current(), b.current(), "frame {f}");
    }
    // No track: nothing happens.
    let (mut p, mut st, _) = setup(&lens);
    let mut out = Actions::default();
    p.position(1000, &mut out);
    assert!(out.is_empty());
    p.handle(Event::Position { frame: 1000 }, &mut st, &mut out);
    assert!(out.is_empty() && p.current().is_none());
}

/// Settings › Playback › Gapless off (VER-13): the same tracks play in
/// full, but nothing is read ahead and every track after the first is a
/// fresh open (the firmware plays out the PCM ring and restarts the DAC:
/// a short silence); on again, the hand-overs are gapless.
#[test]
fn gapless_off_starts_each_track_fresh() {
    let lens = [50_000u64, 7_777, 123_456, 1, 30_000];
    let (mut p, mut st, mut sim) = setup(&lens);
    assert!(p.gapless());
    sim.run(&mut p, &mut st, cmd(Command::Gapless(false)));
    assert!(!p.gapless());
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 5, start: 0 }));
    sim.play(&mut p, &mut st, 10_000_000);
    assert_eq!(p.state(), State::Stopped);
    let want: Vec<(u32, u64, u64)> = lens.iter().enumerate().map(|(i, &l)| (i as u32, 0, l)).collect();
    assert_eq!(sim.played, want);
    assert_eq!(sim.opens, std::vec![(0, false), (1, false), (2, false), (3, false), (4, false)]);
    assert_eq!(sim.prefetched, None);
    // Switched off while the next file is read ahead: the read-ahead is
    // cancelled and the next track opens fresh.
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 5, start: 0 }));
    sim.play(&mut p, &mut st, 40_000);
    assert_eq!(sim.prefetched, Some(1));
    sim.run(&mut p, &mut st, cmd(Command::Gapless(false)));
    assert_eq!(sim.prefetched, None);
    sim.play(&mut p, &mut st, 20_000);
    assert_eq!(sim.opens, std::vec![(0, false), (1, false), (2, false)]);
    // On again: the next hand-over is gapless.
    sim.run(&mut p, &mut st, cmd(Command::Gapless(true)));
    sim.play(&mut p, &mut st, 200_000);
    assert_eq!(sim.opens[3..], [(3, true), (4, true)]);
}

/// Settings › Playback › Auto-bookmark long files (VER-13, 05 §7.1): a
/// file over 20 min left part-way (Next, a jump, pause, a new queue)
/// continues there when it is opened again from its start; a short file,
/// a file played to its end, and the setting off start at 0.
#[test]
fn auto_bookmark_continues_long_files() {
    let min = 60 * u64::from(RATE);
    let lens = [45 * min, 30 * min, 3 * min, 25 * min];
    let jump_back = |off: bool, leave: &dyn Fn(&mut Sim, &mut Player, &mut Mem)| {
        let (mut p, mut st, mut sim) = setup(&lens);
        if off {
            sim.run(&mut p, &mut st, cmd(Command::AutoBookmark(false)));
        }
        sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 4, start: 0 }));
        sim.play(&mut p, &mut st, 1000);
        sim.run(&mut p, &mut st, cmd(Command::SeekMs(10 * 60 * 1000)));
        sim.play(&mut p, &mut st, 5000);
        leave(&mut sim, &mut p, &mut st);
        sim.run(&mut p, &mut st, cmd(Command::JumpTo(0)));
        if p.state() == State::Paused {
            sim.run(&mut p, &mut st, cmd(Command::Play));
        }
        sim.play(&mut p, &mut st, 1000);
        (p, sim.played.last().copied())
    };
    let at = 10 * min + 5000;
    // Left by Next, a jump, a pause (then Next while paused), a new queue.
    let next = |s: &mut Sim, p: &mut Player, m: &mut Mem| s.run(p, m, cmd(Command::Next));
    let jump = |s: &mut Sim, p: &mut Player, m: &mut Mem| s.run(p, m, cmd(Command::JumpTo(2)));
    let pause = |s: &mut Sim, p: &mut Player, m: &mut Mem| {
        s.run(p, m, cmd(Command::Pause));
        s.run(p, m, cmd(Command::Next));
    };
    let queue = |s: &mut Sim, p: &mut Player, m: &mut Mem| {
        s.run(p, m, cmd(Command::PlayQueue { id: 1, len: 4, start: 3 }));
        s.play(p, m, 1000);
    };
    for (name, leave) in [
        ("next", &next as &dyn Fn(&mut Sim, &mut Player, &mut Mem)),
        ("jump", &jump),
        ("pause", &pause),
        ("queue", &queue),
    ] {
        let (p, last) = jump_back(false, leave);
        assert_eq!(last.map(|l| (l.0, l.2)), Some((0, at + 1000)), "{name}: continues where it was left");
        assert_eq!(p.current().map(|c| c.frame), Some(at + 1000), "{name}");
        let (p, last) = jump_back(true, leave);
        assert_eq!(last, Some((0, 0, 1000)), "{name}, off: from the start");
        assert!(p.auto_marks().as_slice().is_empty(), "{name}, off: nothing kept");
    }
    // Every 30 s of play the place is noted (here: power lost after 65 s,
    // the store as it was).
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 4, start: 1 }));
    sim.play(&mut p, &mut st, 65 * u64::from(RATE));
    let t1 = track(1);
    let noted = p.auto_marks().get(t1).unwrap_or(0);
    assert!((60 * RATE..65 * RATE).contains(&noted), "noted at 60 s of play (ticks): {noted}");
    let mut st2 = st.clone();
    let p2 = Player::new(Config::default(), &mut st2);
    assert_eq!(p2.auto_marks().get(t1), Some(noted), "kept in the store");
    // A short file keeps nothing; a long one played to its end forgets its
    // place.
    let (mut p, mut st, mut sim) = setup(&lens);
    sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 4, start: 2 }));
    sim.play(&mut p, &mut st, 60 * u64::from(RATE));
    sim.run(&mut p, &mut st, cmd(Command::Next));
    assert!(p.auto_marks().as_slice().is_empty(), "3 min file");
    sim.play(&mut p, &mut st, 60 * u64::from(RATE));
    sim.run(&mut p, &mut st, cmd(Command::Pause));
    let t3 = track(3);
    assert_eq!(p.auto_marks().get(t3), Some(60 * RATE));
    sim.run(&mut p, &mut st, cmd(Command::SeekMs(25 * 60 * 1000 - 2000)));
    sim.run(&mut p, &mut st, cmd(Command::Play));
    sim.play(&mut p, &mut st, 3 * u64::from(RATE));
    assert_eq!(p.auto_marks().get(t3), None, "played to its end");
}

/// A track of a CUE sheet starts at its place in the file
/// ([`Command::StartAt`]). 2026-12-25, found while merging WavPack and
/// APE: the place was a `SeekMs` sent after the queue, so when the file
/// could not be played ("APE level too high") the *next* track started
/// there; and a sheet's first track (place 0) of a long disc image began
/// where the image had been left.
#[test]
fn regress_a_cue_tracks_place_is_only_its_own() {
    let long = 60 * 60 * u64::from(RATE);
    let start = |broken: bool, kept: bool, ms: u32| {
        let (mut p, mut st, mut sim) = setup(&[long, 300_000]);
        if kept {
            sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 1, len: 2, start: 0 }));
            sim.play(&mut p, &mut st, 120 * u64::from(RATE));
            sim.run(&mut p, &mut st, cmd(Command::Pause));
            assert_eq!(p.auto_marks().get(track(0)), Some(120 * RATE));
        }
        if broken {
            sim.broken.push(0);
        }
        // The firmware's order: both before the file is opened.
        let mut out = Actions::default();
        p.handle(cmd(Command::PlayQueue { id: 2, len: 2, start: 0 }), &mut st, &mut out);
        p.handle(cmd(Command::StartAt(ms)), &mut st, &mut out);
        sim.played.clear();
        for a in out.iter() {
            if let Some(e) = sim.act(a) {
                sim.run(&mut p, &mut st, e);
            }
        }
        sim.play(&mut p, &mut st, 1000);
        sim.played[0]
    };
    let at = 60 * u64::from(RATE);
    for kept in [false, true] {
        assert_eq!(start(false, kept, 60_000), (0, at, at + 1000), "kept: {kept}");
        assert_eq!(start(false, kept, 0), (0, 0, 1000), "kept: {kept}");
        assert_eq!(start(true, kept, 60_000), (1, 0, 1000), "skipped, kept: {kept}");
    }
}

/// The next track is asked for 40 s before the join (`chore::AHEAD_MS`), so
/// everything a user does falls between the two: a random walk over all of
/// it. What is read ahead is always the track the player goes on with
/// (`Sim::act` and `Sim::play` compare them at every gapless join), a resume
/// record is always of the track that plays, and a restart opens that one.
#[test]
fn anything_may_happen_between_the_asking_and_the_join() {
    let lens: Vec<u64> = [90, 20, 200, 41, 3, 60, 130].map(|s| s * u64::from(RATE)).to_vec();
    let n = lens.len() as u32;
    let (mut joins, mut dropped) = (0, 0);
    for seed in 1..=60u32 {
        let mut x = seed.wrapping_mul(0x9E37_79B9);
        let mut rnd = move |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x % n
        };
        let (mut p, mut st, mut sim) = setup(&lens);
        sim.lead = 40 * u64::from(RATE);
        sim.run(&mut p, &mut st, cmd(Command::PlayQueue { id: 7, len: n, start: 0 }));
        for _ in 0..300 {
            let had = sim.prefetched;
            let c = match rnd(18) {
                0 => Command::Next,
                1 => Command::Prev,
                2 => Command::JumpTo(rnd(n)),
                3 => Command::SeekMs(0),
                4 => Command::SeekMs(rnd(200_000)),
                5 => Command::SeekByMs(-10_000),
                6 => Command::Shuffle(rnd(2) == 0),
                7 | 8 => Command::Repeat([Repeat::Off, Repeat::One, Repeat::All][rnd(3) as usize]),
                9 => Command::SleepAfterTrack,
                10 => Command::Gapless(rnd(4) > 0),
                11 => Command::Pause,
                // A file on the card changed (`next_check` in the firmware).
                12 => {
                    if sim.prefetched.is_some() {
                        sim.run(&mut p, &mut st, cmd(Command::Gapless(false)));
                        assert_eq!(sim.prefetched, None);
                    }
                    Command::Gapless(true)
                }
                // The player starts anew, and goes on where it was.
                13 => {
                    sim.run(&mut p, &mut st, Event::Shutdown);
                    let was = p.current();
                    let state = p.state();
                    p = Player::new(Config::default(), &mut st);
                    sim.cur = None;
                    sim.prefetched = None;
                    let mut out = Actions::default();
                    let r = p.saved();
                    if matches!(state, State::Playing | State::Paused) {
                        let (r, was) = (r.expect("a resume record"), was.expect("a track"));
                        assert_eq!((r.track, r.frame), (was.track, was.frame), "seed {seed}");
                        p.resume(7, n, true, &mut out);
                        for a in out.iter() {
                            if let Some(e) = sim.act(a) {
                                sim.run(&mut p, &mut st, e);
                            }
                        }
                        assert_eq!(sim.cur.map(|c| c.0), Some(was.item), "seed {seed}");
                    }
                    Command::Play
                }
                _ => Command::Play,
            };
            sim.run(&mut p, &mut st, cmd(c));
            dropped += u32::from(had.is_some() && sim.prefetched.is_none());
            if sim.stopped {
                sim.run(&mut p, &mut st, cmd(Command::JumpTo(rnd(n))));
            }
            let before = sim.opens.len();
            sim.play(&mut p, &mut st, u64::from(rnd(30)) * u64::from(RATE));
            joins += sim.opens[before..].iter().filter(|o| o.1).count();
            if let (Some(c), Some(s)) = (p.current(), sim.cur) {
                assert_eq!(c.item, s.0, "seed {seed}: the player and the decoder at different tracks");
            }
        }
    }
    assert!(joins > 500 && dropped > 500, "{joins} joins, {dropped} dropped");
}
