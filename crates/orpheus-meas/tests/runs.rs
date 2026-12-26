//! Whole runs on the simulated player: order, times, the log.

mod common;

use common::*;
use orpheus_fs::host::{FaultyDisk, block_on};
use orpheus_input::Key;
use orpheus_meas::engine::{MARK_VOLUME, Phase};
use orpheus_meas::log::End;
use orpheus_meas::plan::{Look, Source};
use orpheus_meas::sim::{Did, Sim, card, put};
use orpheus_meas::{Header, Kind, Step};
use orpheus_power::clock::Level;
use proptest::prelude::*;

/// Every kind of step, in order, each after its marker, for its time.
#[test]
fn every_kind_of_step() {
    let quiet = |v| Look { volume: v, ..step(Kind::Idle).look };
    let steps = [
        (Step { secs: 0, loops: 2, look: quiet(20), ..step(Kind::Play) }, "/.orpheus/meas/tone.wav"),
        (Step { secs: 30, ..step(Kind::Radio(98_500)) }, ""),
        (Step { secs: 25, ..step(Kind::Record(Source::Line)) }, ""),
        (Step { secs: 0, loops: 2, look: Look { light: Some(6), ..quiet(5) }, ..step(Kind::Keys) }, "dd.o"),
        (
            Step {
                secs: 20,
                look: Look { clock: Some(Level::Low), volume: 0, ..quiet(0) },
                ..step(Kind::Idle)
            },
            "",
        ),
    ];
    let mut s = away(&header(), &steps);
    s.lengths.insert("/.orpheus/meas/tone.wav".into(), 7.0);
    assert!(s.until(400, over));
    assert_eq!(s.engine.phase(), Phase::Ended(End::Done));
    let names: Vec<(&str, u8)> = s.hw.sounded.iter().map(|x| (x.path.as_str(), x.volume)).collect();
    let m = |i| {
        [
            "/.orpheus/meas/m0.wav",
            "/.orpheus/meas/m1.wav",
            "/.orpheus/meas/m2.wav",
            "/.orpheus/meas/m3.wav",
            "/.orpheus/meas/m4.wav",
        ][i]
    };
    let tone = ("/.orpheus/meas/tone.wav", 20);
    assert_eq!(
        names,
        [
            (m(0), MARK_VOLUME),
            tone,
            tone,
            (m(1), MARK_VOLUME),
            (m(2), MARK_VOLUME),
            (m(3), MARK_VOLUME),
            (m(4), MARK_VOLUME)
        ]
    );
    // Nothing sounds over anything else, and only with the amplifier on.
    for w in s.hw.sounded.windows(2) {
        assert!(w[0].until_ms <= w[1].at_ms, "{w:?}");
    }
    let keys: Vec<Key> =
        s.hw.did.iter().filter_map(|(_, d)| if let Did::Key(k) = d { Some(*k) } else { None }).collect();
    assert_eq!(keys, [Key::Down, Key::Down, Key::Ok, Key::Down, Key::Down, Key::Ok]);
    let looks: Vec<Look> =
        s.hw.did
            .iter()
            .filter_map(|(_, d)| if let Did::Look(Some(l)) = d { Some(*l) } else { None })
            .collect();
    assert!(looks.contains(&steps[4].0.look));
    let t = s.log_text(12);
    let order: Vec<&str> = t
        .lines()
        .filter_map(|l| l.strip_prefix("# t=")?.split_once(' ').map(|x| x.1.split(" mv=").next().unwrap()))
        .collect();
    assert_eq!(
        order,
        [
            "step=0 mark",
            "step=0 begin",
            "step=0 again",
            "step=0 over",
            "step=1 mark",
            "step=1 begin",
            "step=1 over",
            "step=2 mark",
            "step=2 begin",
            "step=2 over",
            "step=3 mark",
            "step=3 begin",
            "step=3 over",
            "step=4 mark",
            "step=4 begin",
            "step=4 over",
            "step=5 end done"
        ]
    );
}

/// The rows of a step: ten seconds each, its own number, the counters'
/// growth and not their values.
#[test]
fn rows_every_ten_seconds() {
    let mut s = away(&header(), &[(Step { secs: 300, ..step(Kind::Play) }, "/Music/song.mp3")]);
    assert!(s.until(500, over));
    let t = s.log_text(12);
    assert!(t.starts_with("# orpheus meas log v1 run=12 plan="), "{t}");
    let columns = t.lines().nth(1).unwrap().split(',').count();
    let rows: Vec<Vec<&str>> =
        t.lines().skip(2).filter(|l| !l.starts_with('#')).map(|l| l.split(',').collect()).collect();
    assert!(rows.iter().all(|r| r.len() == columns), "{t}");
    let whole: Vec<_> = rows
        .iter()
        .filter(|r| r[5..11].iter().map(|x| x.parse::<u32>().unwrap()).sum::<u32>() == 10)
        .collect();
    assert!(whole.len() >= 29, "{t}");
    // 100 ms of the simulated decoder's 3 µs a ms: 30,000 µs in ten seconds.
    assert!(whole.iter().all(|r| r[13] == "30000"), "{t}");
}

/// A folder of the user's or a file that is gone: the step fails, the run
/// goes on.
#[test]
fn a_missing_file_costs_its_step() {
    let mut s = away(
        &header(),
        &[(step(Kind::Play), "/Music/gone.mp3"), (Step { secs: 5, ..step(Kind::Play) }, "/Music/song.mp3")],
    );
    assert!(s.until(200, over));
    let t = s.log_text(12);
    assert!(t.contains("step=0 failed") && t.contains("step=1 begin") && t.contains("end done"), "{t}");
}

/// The plan on the card is another one than was armed.
#[test]
fn an_exchanged_plan_ends_the_run() {
    let mut s = away(&header(), &[(step(Kind::Idle), ""), (step(Kind::Idle), "")]);
    s.seconds(20);
    put(&mut s.vol, PLAN, &file(&header(), &[(step(Kind::Idle), ""), (step(Kind::Radio(90_000)), "")]));
    assert!(s.until(300, over));
    assert_eq!(s.engine.phase(), Phase::Ended(End::Fault));
    assert!(s.hw.radio.is_none());
}

/// Four days of standby: no overflow, every row on the card.
#[test]
fn a_long_run() {
    let days = 4 * 24 * 3600;
    let h = Header { max_s: days, ..header() };
    let mut s = away(&h, &[(Step { secs: days - 100, ..step(Kind::Idle) }, "")]);
    s.vol = orpheus_meas::sim::mount(FaultyDisk::new(card(8), None));
    put(&mut s.vol, PLAN, &file(&h, &[(Step { secs: days - 100, ..step(Kind::Idle) }, "")]));
    block_on(orpheus_meas::card::prepare(&mut s.vol, 12)).unwrap();
    s.hw.drop = 0.0005;
    assert!(s.until(days + 100, over));
    let t = s.log_text(12);
    assert!(!t.contains("lost") && t.contains("end done"));
    assert!(t.lines().filter(|l| !l.starts_with('#')).count() as u32 >= (days - 100) / 10);
}

/// What the card has after its power was cut at any write is a log the
/// reader can use: whole lines, but the last.
#[test]
fn power_cut_at_any_write() {
    let steps = [(Step { secs: 130, ..step(Kind::Play) }, "/Music/song.mp3"), (step(Kind::Idle), "")];
    let columns = orpheus_meas::log::COLUMNS.split(',').count();
    let mut whole = 0;
    for cut in 0..400u64 {
        let mut s = away(&header(), &steps);
        let done = s.vol.device().writes_done;
        s.vol.device().writes_left = Some(cut);
        s.until(400, over);
        let ran = s.vol.device().writes_done - done;
        // Another start: the medium as it was left.
        let mut again = Sim::new(FaultyDisk::new(s.vol.into_device().inner, None));
        assert!(!again.engine.holds(), "nothing is resumed");
        let t = again.log_text(12);
        let n = t.lines().count();
        for (i, l) in t.lines().enumerate() {
            let last = i + 1 == n && !t.ends_with('\n');
            assert!(
                last || l.is_empty() || l.starts_with('#') || l.split(',').count() == columns,
                "cut {cut}: {l}"
            );
        }
        if ran < cut {
            whole += 1;
            assert!(t.contains("end done"), "cut {cut}");
            break;
        }
    }
    assert_eq!(whole, 1, "the cuts reached the end of the run");
}

/// A card that fails for a while: what could not be written is written
/// later, once.
#[test]
fn a_card_that_recovers() {
    let mut s = away(&header(), &[(Step { secs: 300, ..step(Kind::Idle) }, "")]);
    s.seconds(50);
    s.vol.device().writes_left = Some(1);
    let mut tries = 0;
    while !s.vol.device().is_cut() || tries < 1 {
        s.second();
        tries += u32::from(s.vol.device().is_cut());
    }
    s.vol.device().writes_left = None;
    assert!(s.until(400, over));
    assert_eq!(s.engine.phase(), Phase::Ended(End::Done));
    let t = s.log_text(12);
    let mut at: Vec<u32> =
        t.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split(',').next()?.parse().ok()).collect();
    at.dedup();
    let n = at.len();
    at.sort_unstable();
    at.dedup();
    assert_eq!(at.len(), n);
    assert!(n >= 30);
}

/// Everything at random: the cable, keys, hangs, voltages. USB and the
/// amplifier never meet, and the player always comes back by itself.
#[derive(Clone, Debug)]
enum Happens {
    Usb(bool),
    Jack(bool),
    Mv(u16),
    Stop,
    Back(u32),
    Hang(bool),
    CardCut,
    Wait(u32),
}

fn happens() -> impl Strategy<Value = Happens> {
    prop_oneof![
        3 => any::<bool>().prop_map(Happens::Usb),
        1 => any::<bool>().prop_map(Happens::Jack),
        1 => (3200u16..4200).prop_map(Happens::Mv),
        1 => Just(Happens::Stop),
        1 => (0u32..4000).prop_map(Happens::Back),
        1 => any::<bool>().prop_map(Happens::Hang),
        1 => Just(Happens::CardCut),
        6 => (1u32..120).prop_map(Happens::Wait),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]
    #[test]
    fn whatever_happens(v in proptest::collection::vec(happens(), 1..30)) {
        let steps = [
            (Step { secs: 40, ..step(Kind::Play) }, "/Music/song.mp3"),
            (Step { secs: 20, ..step(Kind::Radio(98_000)) }, ""),
            (Step { secs: 20, ..step(Kind::Record(Source::Mic)) }, ""),
        ];
        let mut s = player(&header(), &steps);
        s.arm().unwrap();
        for h in v {
            match h {
                Happens::Usb(u) => s.hw.usb = u,
                Happens::Jack(j) => s.hw.jack = j,
                Happens::Mv(m) => s.hw.mv = f64::from(m),
                Happens::Stop => s.engine.stop(),
                Happens::Back(ms) => {
                    let t = s.hw.ms;
                    let _ = s.engine.owner_key(Key::Back, true, t);
                    s.seconds(ms / 1000);
                    let _ = s.engine.owner_key(Key::Back, false, t + ms);
                }
                Happens::Hang(x) => s.hw.hung = x,
                Happens::CardCut => s.vol.device().writes_left = Some(3),
                Happens::Wait(n) => s.seconds(n),
            }
        }
        prop_assert!(!s.shorted);
        // The cable stays out: the run ends; it comes back: a restart.
        s.hw.usb = false;
        s.hw.mv = 3900.0;
        s.until(1200, |s| s.hw.restarted || s.hw.switched_off || over(s));
        prop_assert!(s.hw.restarted || s.hw.switched_off || over(&s), "{:?}", s.engine.phase());
        s.hw.usb = true;
        s.seconds(u32::from(orpheus_meas::engine::PULL_S) + 10);
        prop_assert!(s.hw.restarted || s.hw.switched_off);
        prop_assert!(!s.shorted && s.hw.radio.is_none() && s.hw.recording.is_none());
    }
}
