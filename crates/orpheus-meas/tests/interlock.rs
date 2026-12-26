//! What a measurement run must never do (07 §5.11; CLAUDE.md rules 3-5),
//! one test each, on the simulated player.

mod common;

use common::*;
use orpheus_input::Key;
use orpheus_meas::engine::{ARMED_S, HOLD_MS, PULL_S, Phase};
use orpheus_meas::log::End;
use orpheus_meas::plan::{Bt, Look, Source};
use orpheus_meas::sim::{Did, Sim};
use orpheus_meas::{Header, Kind, Step};

type Cause = fn(&mut Sim);

fn idle(secs: u32) -> (Step, &'static str) {
    (Step { secs, ..step(Kind::Idle) }, "")
}

fn song(secs: u32) -> (Step, &'static str) {
    (Step { secs, ..step(Kind::Play) }, "/Music/song.mp3")
}

/// Armed with USB in: amplifier and virtual ground are off from that moment
/// until the cable has been out for the whole start delay but its end.
#[test]
fn armed_with_usb_the_amplifier_is_off() {
    let mut s = player(&header(), &[song(60)]);
    assert!(s.hw.amp);
    s.arm().unwrap();
    assert!(!s.hw.amp, "off before arming answers");
    s.seconds(600);
    assert!(!s.hw.amp && s.engine.phase() == Phase::Armed);
    s.hw.usb = false;
    s.seconds(3 + 20 - 5);
    assert!(!s.hw.amp, "the jack is plugged with the amplifier off");
    s.seconds(3);
    assert!(s.hw.amp && !s.shorted);
}

/// USB during a run, at any second of it: the amplifier is off within the
/// same key tick, the run ends, and the player restarts by itself.
#[test]
fn usb_during_a_run_cuts_the_amplifier_and_ends_it() {
    let steps = [song(20), (Step { secs: 15, ..step(Kind::Radio(98_000)) }, ""), idle(10)];
    for at in 0..95 {
        let mut s = away(&header(), &steps);
        s.seconds(at);
        if s.engine.phase() == Phase::Ended(End::Done) {
            break;
        }
        s.hw.usb = true;
        s.second();
        assert!(!s.hw.amp && !s.shorted, "at {at}");
        assert_eq!(s.engine.phase(), Phase::Pull, "at {at}");
        s.seconds(3);
        assert!(!s.hw.restarted, "the jack is in: time to pull it");
        s.hw.jack = false;
        s.seconds(4);
        assert!(s.hw.restarted, "at {at}");
        assert!(s.hw.radio.is_none() && s.log_text(12).contains("end cable"), "at {at}");
    }
}

/// The jack is never pulled: the restart comes all the same.
#[test]
fn a_forgotten_jack_does_not_keep_the_player() {
    let mut s = away(&header(), &[idle(600)]);
    s.seconds(60);
    s.hw.usb = true;
    s.seconds(u32::from(PULL_S) + 2);
    assert!(s.hw.restarted && !s.shorted);
}

/// A flicker of USB between two seconds counts.
#[test]
fn a_flicker_of_usb_ends_the_run() {
    let mut s = away(&header(), &[song(100)]);
    s.seconds(60);
    assert!(s.hw.amp);
    if s.engine.watch(true) {
        s.hw.amp = false;
    }
    s.second();
    assert!(!s.hw.amp);
    assert_eq!(s.engine.phase(), Phase::Pull);
    s.second();
    assert!(s.log_text(12).contains("end cable"));
}

/// Every end but the cable's: silent, amplifier off, dark, everything a
/// step started stopped, nothing more done until USB; then a restart
/// without a key.
#[test]
fn every_end_is_silent_dark_and_restarts_on_usb() {
    let steps = [
        (Step { secs: 30, ..step(Kind::Record(Source::Mic)) }, ""),
        (Step { secs: 30, bt: Bt::Stream, ..step(Kind::Play) }, "/Music/song.mp3"),
        (Step { secs: 30, ..step(Kind::Radio(98_000)) }, ""),
    ];
    let ends: [(End, Cause); 7] = [
        (End::Done, |_| {}),
        (End::Floor, |s| s.hw.mv = 3540.0),
        (End::Time, |_| {}),
        (End::Stopped, |s| s.engine.stop()),
        (End::Fault, |s| s.hw.hung = true),
        (End::Card, |s| s.vol.device().writes_left = Some(0)),
        (End::Weak, |_| {}),
    ];
    for (end, cause) in ends {
        let h = Header { max_s: if end == End::Time { 50 } else { 3600 }, ..header() };
        let mut s = away(&h, &steps);
        if end == End::Weak {
            s.hw.mv = 3600.0;
        }
        s.seconds(45);
        cause(&mut s);
        assert!(s.until(400, over), "{end:?}");
        assert_eq!(s.engine.phase(), Phase::Ended(end));
        s.seconds(40);
        s.hw.hung = false;
        assert!(s.hw.radio.is_none() && s.hw.recording.is_none(), "{end:?}");
        assert_eq!((s.hw.bt, s.hw.look), (Bt::Off, Some(Look::DARK)), "{end:?}");
        let did = s.hw.did.len();
        s.seconds(24 * 3600 / 8);
        assert_eq!(s.hw.did.len(), did, "{end:?}: it waits, nothing else");
        assert!(!s.hw.restarted && !s.hw.amp && !s.shorted);
        // USB first, the jack still in: not yet.
        s.hw.usb = true;
        s.seconds(20);
        assert!(!s.hw.restarted && s.engine.phase() == Phase::Pull, "{end:?}");
        s.hw.jack = false;
        s.seconds(4);
        assert!(s.hw.restarted, "{end:?}");
    }
}

/// The engine never switches the player off; the firmware's own rule does,
/// in a discharge plan, and the log has the end of the curve.
#[test]
fn only_the_firmware_switches_off() {
    let h = Header { discharge: true, floor_mv: 0, ..header() };
    let mut s = away(&h, &[(Step { secs: 0, loops: 0, until_mv: 3300, ..step(Kind::Idle) }, "")]);
    // The step's own end is at 3300: hold it under a slightly higher drain.
    s.hw.drop = 0.5;
    assert!(s.until(3600, |s| s.hw.switched_off || over(s)));
    let t = s.log_text(12);
    assert!(t.contains("end done") || t.contains("end battery"), "{t}");

    let mut s = away(&h, &[idle(4 * 3600)]);
    s.hw.drop = 0.5;
    assert!(s.until(3600, |s| s.hw.switched_off));
    let t = s.log_text(12);
    assert!(t.trim_end().lines().last().unwrap().contains("end battery"), "{t}");
}

/// Without the flag the run ends a good way above that, whatever the step.
#[test]
fn a_normal_plan_ends_at_its_floor() {
    let mut s = away(&header(), &[idle(4 * 3600)]);
    s.hw.drop = 0.5;
    assert!(s.until(3600, over));
    assert_eq!(s.engine.phase(), Phase::Ended(End::Floor));
    assert!(s.hw.mv > 3500.0, "{}", s.hw.mv);
    assert!(s.log_text(12).contains("end floor mv=35"));
    assert!(!s.hw.switched_off);
}

/// Too little charge to begin with: refused at arming with the voltages,
/// and again once the charger no longer holds the voltage up.
#[test]
fn a_weak_battery_does_not_start() {
    let mut s = player(&header(), &[song(60)]);
    s.hw.mv = 3649.0;
    assert_eq!(s.arm().unwrap_err(), "battery 3649 mV, the plan needs 3650 mV");
    assert!(!s.engine.holds() && s.hw.amp, "nothing has happened");
    s.hw.mv = 3700.0;
    s.arm().unwrap();
    s.hw.usb = false;
    s.hw.mv = 3640.0;
    assert!(s.until(60, over));
    assert_eq!(s.engine.phase(), Phase::Ended(End::Weak));
    assert!(s.hw.did.iter().all(|(_, d)| *d != Did::Amp(true)));
    // The card task writes the end at its next turn.
    s.second();
    assert!(s.log_text(12).contains("end weak"));
}

/// Bluetooth steps want a device paired before; the engine pairs nothing
/// (it has no way to). One that does not come: the step is left out.
#[test]
fn bluetooth_needs_a_paired_device() {
    let steps = [(Step { bt: Bt::Stream, ..step(Kind::Play) }, "/Music/song.mp3"), idle(10)];
    let mut s = player(&header(), &steps);
    s.hw.paired = false;
    assert_eq!(s.arm().unwrap_err(), "NoDevice");
    let mut s = away(&header(), &steps);
    s.hw.link_s = None;
    assert!(s.until(300, over));
    assert_eq!(s.engine.phase(), Phase::Ended(End::Done));
    let t = s.log_text(12);
    assert!(t.contains("step=0 failed") && t.contains("step=1 begin"), "{t}");
}

/// The owner's keys do not reach the player; Back held ends the run and,
/// held on, does not restart it; held again it does.
#[test]
fn back_held_ends_the_run() {
    let mut s = away(&header(), &[song(300)]);
    s.seconds(60);
    let t = s.hw.ms;
    assert!(s.engine.owner_key(Key::Menu, true, t) && s.engine.owner_key(Key::Menu, false, t + 90));
    assert!(s.engine.owner_key(Key::Back, true, t) && s.engine.owner_key(Key::Back, false, t + 500));
    s.seconds(5);
    assert_eq!(s.engine.phase(), Phase::Step(0), "a tap is nothing");
    let t = s.hw.ms;
    assert!(s.engine.owner_key(Key::Back, true, t));
    s.seconds(HOLD_MS / 1000 + 60);
    assert_eq!(s.engine.phase(), Phase::Ended(End::Stopped));
    assert!(!s.hw.restarted && !s.hw.amp);
    let t = s.hw.ms;
    s.hw.jack = false;
    assert!(s.engine.owner_key(Key::Back, false, t) && s.engine.owner_key(Key::Back, true, t + 100));
    s.seconds(3);
    assert!(s.hw.restarted);
    // Not armed, keys are the player's.
    assert!(!Sim::new(s.vol.into_device()).engine.owner_key(Key::Back, true, 0));
}

/// Armed and forgotten with the cable in: over after half an hour.
#[test]
fn armed_and_forgotten() {
    let mut s = player(&header(), &[song(60)]);
    s.arm().unwrap();
    s.seconds(u32::from(ARMED_S) - 5);
    assert!(!s.hw.restarted);
    s.seconds(10);
    assert!(s.hw.restarted);
}

/// The card task hangs at any second of a run of timed steps: it ends.
#[test]
fn a_hanging_card_task_ends_the_run() {
    for at in 0..90 {
        let mut s = away(&header(), &[song(20), (Step { secs: 15, ..step(Kind::Radio(98_000)) }, "")]);
        s.seconds(at);
        s.hw.hung = true;
        assert!(s.until(120, over), "at {at}: {:?}", s.engine.phase());
    }
}

/// The amplifier does not come on: no run, and no hang.
#[test]
fn a_dead_amplifier_ends_the_run() {
    let mut s = away(&header(), &[song(60)]);
    s.hw.amp_dead = true;
    assert!(s.until(60, over));
    assert_eq!(s.engine.phase(), Phase::Ended(End::Fault));
}

/// A finished run is not written over.
#[test]
fn a_run_with_a_log_is_not_armed_again() {
    let mut s = away(&header(), &[idle(5)]);
    assert!(s.until(100, over));
    s.hw.usb = true;
    s.seconds(10);
    let before = s.log_text(12);
    let mut again = Sim::new(s.vol.into_device());
    assert_eq!(again.arm().unwrap_err(), "Exists");
    assert_eq!(again.log_text(12), before);
    assert!(again.hw.amp);
}
