//! Keys under load (UI-7): the player's key path, late. The sampling task
//! (`orpheus_input::Debouncer`, every 10 ms) and the UI loop
//! (`KeyMapper::pump`, the chords) share the thread-mode executor; here it
//! gets a turn only now and then, in any order, and the UI misses some.

use std::collections::VecDeque;

use orpheus_input::{Debouncer, Edge as Sampled, Key as Hw, Keys, stamp, time_of};
use orpheus_ui::a11y::{Chord, Chords, Edge, WhereKeys};
use orpheus_ui::event::{Instant, Key, KeyPhase};
use orpheus_ui::input::KeyMapper;
use proptest::prelude::*;

/// (the panel's key, the UI's).
const KEYS: [(Hw, Key); 10] = [
    (Hw::Power, Key::Power),
    (Hw::Back, Key::Back),
    (Hw::Menu, Key::Menu),
    (Hw::Ok, Key::Ok),
    (Hw::Prev, Key::Prev),
    (Hw::Next, Key::Next),
    (Hw::Up, Key::Up),
    (Hw::Down, Key::Down),
    (Hw::VolUp, Key::VolUp),
    (Hw::VolDown, Key::VolDown),
];

/// A key held down from `.1` to `.2` (ms).
type Press = (Hw, u64, u64);

struct Player {
    deb: Debouncer,
    /// The next sampling tick (ms).
    tick: u64,
    queue: VecDeque<Sampled>,
    seen: u16,
    mapper: KeyMapper,
    chords: Chords,
    out: Vec<(u64, Key, KeyPhase)>,
    fired: Vec<(u64, Chord)>,
    /// As before the fix: an edge happened when the UI gets to it.
    by_ui: bool,
}

impl Player {
    fn new(by_ui: bool) -> Player {
        Player {
            deb: Debouncer::new(),
            tick: 0,
            queue: VecDeque::new(),
            seen: 0,
            mapper: KeyMapper::new(),
            chords: Chords::new(),
            out: Vec::new(),
            fired: Vec::new(),
            by_ui,
        }
    }

    /// The sampling task's turn at `now`: every tick it missed, at once.
    fn sample(&mut self, keys: &[Press], now: u64) {
        let at = stamp(now * 1000);
        while self.tick <= now {
            self.tick += 10;
            let raw = keys.iter().filter(|p| (p.1..p.2).contains(&now)).fold(Keys::NONE, |k, p| k.with(p.0));
            let (e, n) = self.deb.feed(raw, at);
            self.queue.extend(&e[..n]);
            self.seen = at;
        }
    }

    /// The UI loop's turn (`fw/firmware/src/ui.rs`).
    fn ui(&mut self, now: u64) {
        let seen = Instant(if self.by_ui { now } else { time_of(self.seen, now * 1000) });
        KeyMapper::pump(
            self,
            seen,
            |s| &mut s.mapper,
            |s| {
                let Some(e) = s.queue.pop_front() else { return false };
                let t = Instant(if s.by_ui { now } else { time_of(e.at, now * 1000) });
                s.edge(KEYS.iter().find(|k| k.0 == e.key).unwrap().1, e.down, t, now);
                true
            },
            |s, k, p| s.out.push((now, k, p)),
        );
        self.chord(seen, now);
    }

    fn chord(&mut self, t: Instant, now: u64) {
        if let Some(c) = self.chords.poll(t, self.mapper.timing.hold) {
            self.fired.push((now, c));
        }
    }

    fn edge(&mut self, k: Key, down: bool, t: Instant, now: u64) {
        self.chord(t, now);
        let e = if down { self.chords.press(k, t, WhereKeys::Off) } else { self.chords.release(k) };
        match e {
            Edge::Pass if down => self.mapper.press(k, t),
            Edge::Pass => self.mapper.release(k, t),
            Edge::Swallow => {}
            Edge::Start(first) => self.mapper.cancel(first),
        }
    }

    fn phases(&self) -> Vec<KeyPhase> {
        self.out.iter().map(|o| o.2).collect()
    }
}

/// `keys` with a turn after each of `gaps` (ms, what order, whether the UI
/// gets one too), then on time until everything is over.
fn run(keys: &[Press], gaps: &[(u64, bool, bool)], by_ui: bool) -> Player {
    let mut p = Player::new(by_ui);
    let mut now = 0;
    // Some time on time after the late turns, too.
    let late: u64 = gaps.iter().map(|g| g.0).sum();
    let end = keys.iter().map(|k| k.2).max().unwrap_or(0).max(late) + 3000;
    let mut gaps = gaps.iter().copied().chain(std::iter::repeat((10, true, true)));
    while now < end {
        let (ms, first, ui) = gaps.next().unwrap();
        now += ms;
        if first {
            p.sample(keys, now);
        }
        if ui {
            p.ui(now);
        }
        if !first {
            p.sample(keys, now);
        }
    }
    p
}

const ON_TIME: &[(u64, bool, bool)] = &[];
const TAP: [KeyPhase; 2] = [KeyPhase::Down, KeyPhase::Up { held: false }];

/// Regression (2026-12-26, on the player): with thread mode getting a turn
/// only every 0.2 to 1.2 s (96 kHz WavPack), a press of 50 to 65 ms was a
/// hold: Menu opened the quick panel, Back went Home. The hold was judged by
/// when the UI got to the edges.
#[test]
fn regress_a_short_press_under_load_was_a_hold() {
    let mut wrong = 0;
    for (hw, k) in KEYS {
        for ms in [50u64, 65] {
            for late in (0..=1500).step_by(50) {
                for first in [false, true] {
                    // Seen going down on time, then no turn for `late` ms.
                    let press = [(hw, 100, 100 + ms)];
                    let mut gaps = vec![(10, first, true); 13];
                    gaps.push((late, first, true));
                    let p = run(&press, &gaps, false);
                    assert_eq!(p.phases(), TAP, "{k:?} for {ms} ms, {late} ms late, sampled first: {first}");
                    wrong += usize::from(run(&press, &gaps, true).phases() != TAP);
                }
            }
        }
    }
    assert!(wrong > 0, "this delivery shows the fault when the UI's time counts");
}

/// On time nothing is changed: a hold comes at its threshold, repeats
/// follow, and the release says so.
#[test]
fn holds_and_repeats_on_time() {
    for (hw, k) in KEYS {
        let need = if k == Key::Power { 1500 } else { 500 };
        let p = run(&[(hw, 100, 100 + need + 700)], ON_TIME, false);
        assert_eq!((p.out[0].2, p.out[1].2), (KeyPhase::Down, KeyPhase::Hold), "{k:?}");
        let after = p.out[1].0 - p.out[0].0;
        assert!((need..=need + 20).contains(&after), "{k:?} held after {after} ms");
        let repeats = p.phases().iter().filter(|p| **p == KeyPhase::Repeat).count();
        assert_eq!(repeats, if k.repeats() { 6 } else { 0 }, "{k:?}");
        assert_eq!(p.out.last().unwrap().2, KeyPhase::Up { held: true });
        // Just short of it.
        let p = run(&[(hw, 100, 100 + need - 20)], ON_TIME, false);
        assert_eq!(p.phases(), TAP, "{k:?}");
    }
}

/// Back and Menu together (the screen reader's switch): 2 s by the samples,
/// and also when the loop gets to it only after the release.
#[test]
fn chords_are_judged_by_the_samples() {
    let pair = |ms: u64| [(Hw::Back, 100, 100 + ms), (Hw::Menu, 130, 100 + ms)];
    for (gaps, what) in [(vec![], "on time"), (vec![(10, true, true); 20], "late")] {
        for (ms, want) in [(1000, 0), (1900, 0), (2200, 1)] {
            let mut gaps = gaps.clone();
            if what == "late" {
                // Sampled, but the UI has no turn before all is over.
                gaps.extend(vec![(10, true, false); 250]);
            }
            let p = run(&pair(ms), &gaps, false);
            assert_eq!(p.fired.len(), want, "{ms} ms, {what}: {:?}", p.fired);
            assert!(!p.phases().contains(&KeyPhase::Hold), "{ms} ms, {what}: {:?}", p.out);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    /// Any key, any length, any lateness up to 1.5 s: a hold only for a key
    /// that was down that long, once, with a release that says so; repeats
    /// only after it and never more than on time; nothing is left down.
    #[test]
    fn late_keys_say_nothing_untrue(
        which in 0usize..10,
        from in 20u64..1000,
        ms in 20u64..4000,
        gaps in proptest::collection::vec(
            (prop_oneof![3 => 1u64..30, 1 => 30u64..1500], any::<bool>(), any::<bool>()), 0..200),
    ) {
        let (hw, k) = KEYS[which];
        let keys = [(hw, from, from + ms)];
        let p = run(&keys, &gaps, false);
        let got = p.phases();
        prop_assert!(p.mapper.next_deadline().is_none() && !p.mapper.any_down(), "{:?}", p.out);
        prop_assert_eq!(p.mapper.overflows, 0);
        // Nobody looked while it was down: nothing. Else one press.
        if got.is_empty() {
            return Ok(());
        }
        let need = u64::from(if k == Key::Power { p.mapper.timing.power_hold } else { p.mapper.timing.hold });
        let holds = got.iter().filter(|p| **p == KeyPhase::Hold).count();
        prop_assert_eq!(got[0], KeyPhase::Down);
        prop_assert_eq!(got.iter().filter(|p| **p == KeyPhase::Down).count(), 1);
        prop_assert!(holds <= 1 && (holds == 0 || ms + 2 >= need), "{} ms: {:?}", ms, p.out);
        prop_assert_eq!(*got.last().unwrap(), KeyPhase::Up { held: holds == 1 });
        let on_time = run(&keys, ON_TIME, false);
        let repeats = |p: &Player| p.phases().iter().filter(|p| **p == KeyPhase::Repeat).count();
        prop_assert!(repeats(&p) <= repeats(&on_time) + 1, "{:?}", p.out);
        if holds == 0 {
            prop_assert_eq!(repeats(&p), 0);
        }
        prop_assert!(!got.contains(&KeyPhase::Long) || ms + 2 >= u64::from(p.mapper.timing.power_long));
    }

    /// A key held on is a hold however late the turns come, at the latest
    /// at the first turn of both after its time.
    #[test]
    fn a_real_hold_is_not_lost(
        which in 0usize..10,
        gaps in proptest::collection::vec((1u64..1500, any::<bool>(), any::<bool>()), 0..20),
    ) {
        let p = run(&[(KEYS[which].0, 100, 40_000)], &gaps, false);
        prop_assert!(p.phases().contains(&KeyPhase::Hold), "{:?}", p.out);
    }
}
