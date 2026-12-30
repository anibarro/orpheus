//! UI-5d: Stopwatch, Timer and Alarm over the simulated services: key-edge
//! timing and laps, running in the background with the status bar
//! indicators, the timer's alert and presets, alarms on their days, once,
//! snooze, the alert lighting a dark screen.

use orpheus_apps::services::{
    ClockService, PlayerCmd, PlayerService, RadioRequest, RadioService, ToolsService,
};
use orpheus_apps::settings::{SettingId, id};
use orpheus_apps::tools::{self, Alert, RING_MS, SNOOZE_MS, Sound};
use orpheus_sim::AppSim;
use orpheus_ui::event::Source;
use orpheus_ui::shell::System;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

const APP: &str = "next*7 ok wait:100 expect-screen:Stopwatch";

#[test]
fn stopwatch_times_from_the_key_edges() {
    // OK is acted on when it goes down: 60 ms press, 40 ms idle per tap.
    let mut s = sim(APP);
    let t0 = s.now.0;
    run(&mut s, "ok wait:59900 ok");
    let sw = s.sys.tools().stopwatch;
    // Down edges 60,000 ms apart exactly.
    assert_eq!(sw.elapsed(s.now.0), 60_000);
    assert!(!sw.running());
    assert!(s.now.0 - t0 >= 60_000);
}

#[test]
fn laps_and_reset() {
    let mut s = sim(&format!("{APP} ok wait:9900 next wait:4900 next wait:900 ok"));
    let sw = s.sys.tools().stopwatch;
    assert_eq!(sw.laps(), 2);
    let l2 = sw.lap_at(0).unwrap();
    let l1 = sw.lap_at(1).unwrap();
    assert_eq!((l1.number, l1.time_ms, l1.split_ms), (1, 10_000, 10_000));
    assert_eq!((l2.number, l2.time_ms, l2.split_ms), (2, 5_000, 15_000));
    assert_eq!(sw.elapsed(s.now.0), 16_000);
    // Next while stopped with laps: a confirmation; Cancel keeps it.
    run(&mut s, "next");
    assert!(s.shell.dialog_open());
    run(&mut s, "ok");
    assert_eq!(s.sys.tools().stopwatch.laps(), 2);
    run(&mut s, "next next ok wait:50");
    assert_eq!(s.sys.tools().stopwatch.laps(), 0);
    assert!(!s.sys.tools().stopwatch.started());
}

/// GAPS-1: the stopwatch runs on over a restart (its laps are gone), stays
/// at its time when stopped, and does not jump when the clock is set.
#[test]
fn stopwatch_over_a_restart() {
    let restart = |s: &mut AppSim, off_s: u8| {
        let mut t = AppSim::new();
        t.sys.clock = s.sys.clock;
        t.sys.clock.second += off_s;
        for k in orpheus_apps::kept::KEYS {
            t.sys.kept.raw(k).copy_from_slice(s.sys.kept.raw(k));
        }
        let now = t.now.0;
        tools::restore_watch(&mut t.sys, now);
        t
    };
    let mut s = sim(APP);
    (s.sys.clock.second, s.sys.clock_run) = (0, true);
    run(&mut s, "ok wait:9900 next wait:900");
    let ran = s.sys.tools().stopwatch.elapsed(s.now.0);
    let mut t = restart(&mut s, 20);
    let sw = t.sys.tools().stopwatch;
    assert!(sw.running() && sw.laps() == 0);
    let want = ran + 20_000;
    assert!(
        sw.elapsed(t.now.0).abs_diff(want) <= 1000,
        "{} for {want}, clock {}",
        sw.elapsed(t.now.0),
        s.sys.clock.second
    );
    // The clock set an hour on: nothing changes.
    let mut c = t.sys.clock;
    c.hour += 1;
    t.sys.set_now(c);
    let u = restart(&mut t, 0);
    let after = u.sys.tools().stopwatch.elapsed(u.now.0);
    assert!(after.abs_diff(want) <= 1000, "{after} for {want}");
    // Stopped: the time it stands at. Reset: nothing.
    run(&mut t, &format!("{APP} ok"));
    let stands = t.sys.tools().stopwatch.elapsed(t.now.0);
    let u = restart(&mut t, 30);
    assert!(!u.sys.tools().stopwatch.running());
    assert_eq!(u.sys.tools().stopwatch.elapsed(u.now.0), stands);
    run(&mut t, "next wait:50");
    assert!(!restart(&mut t, 0).sys.tools().stopwatch.started());
}

#[test]
fn runs_in_the_background_with_indicators() {
    let mut s = sim(&format!("{APP} ok back expect-screen:Home"));
    assert!(s.sys.status().activity, "stopwatch dot");
    run(&mut s, "wait:30000");
    assert!(s.sys.tools().stopwatch.elapsed(s.now.0) >= 30_000);
    // An alarm switched on: the bell.
    assert!(!s.sys.status().alarm);
    run(&mut s, "set:0x0d32=1");
    assert!(s.sys.status().alarm);
}

#[test]
fn timer_rings_once_and_the_alert_closes() {
    // Timer tab (Next from an idle stopwatch), the 1:00 preset.
    let mut s = sim(&format!("{APP} next ok"));
    assert!(s.sys.tools().timer.running());
    assert!(s.sys.status().alarm, "bell while the timer runs");
    run(&mut s, "wait:59000 expect-screen:Stopwatch");
    run(&mut s, "wait:1100 expect-screen:Alert");
    assert_eq!(s.sys.tools().ringing(), Some(Alert::Timer));
    run(&mut s, "ok expect-screen:Stopwatch");
    assert_eq!(s.sys.tools().ringing(), None);
    // Ready to run the same duration again.
    assert_eq!(s.sys.tools().timer.left(s.now.0), 60_000);
}

#[test]
fn timer_alert_lights_a_dark_screen_and_ends_by_itself() {
    let mut s = sim(&format!("{APP} next ok power"));
    assert!(!s.shell.gate.screen_on);
    run(&mut s, "wait:60500");
    assert!(s.shell.gate.screen_on, "the alert lit the screen");
    run(&mut s, "expect-screen:Alert");
    run(&mut s, &format!("wait:{}", RING_MS + 500));
    assert_eq!(s.sys.tools().ringing(), None);
    assert_ne!(s.screen(), "Alert", "closed when the ringing ended");
}

#[test]
fn custom_duration_becomes_the_first_preset() {
    // Menu › Set duration from 0:01:00: minutes +1, seconds +30 → 2:30.
    let mut s = sim(&format!("{APP} next menu ok wait:100 expect-screen:Picker"));
    run(&mut s, "next up next up*30 ok expect-screen:Stopwatch");
    assert_eq!(s.sys.tools().timer.duration(), 150_000);
    run(&mut s, "ok");
    assert_eq!(tools::preset(&s.sys, 0), 150);
    assert_eq!(tools::preset(&s.sys, 1), 60, "older presets move down");
    assert_eq!(s.sys.settings.get(SettingId(id::TIMER_PRESET0.0 + 4)), 600, "25:00 dropped out");
}

#[test]
fn alarm_rings_on_its_days_only() {
    // Alarm 1: 07:30 on weekdays. The fake clock: Tuesday.
    let mut s = sim("set:0x0d35=1 set:clock=07:29:58 set:clockrun=1");
    run(&mut s, "wait:3000 expect-screen:Alert");
    assert_eq!(s.sys.tools().ringing(), Some(Alert::Alarm(1)));
    run(&mut s, "ok");
    assert_eq!(s.sys.tools().ringing(), None);
    assert_eq!(s.sys.settings.get(SettingId(0x0D35)), 1, "a repeating alarm stays on");
    // Saturday at 07:30: nothing.
    let mut s = sim("set:0x0d35=1 set:weekday=5 set:clock=07:29:58 set:clockrun=1");
    run(&mut s, "wait:3000 expect-screen:Home");
    assert_eq!(s.sys.tools().ringing(), None);
}

#[test]
fn a_one_time_alarm_switches_itself_off() {
    // Alarm 3: 12:00, once.
    let mut s = sim("set:0x0d3b=1 set:clock=11:59:59 set:clockrun=1 wait:2000 expect-screen:Alert");
    assert_eq!(s.sys.settings.get(SettingId(0x0D3B)), 0);
    run(&mut s, "ok expect-screen:Home");
}

#[test]
fn snooze_rings_again() {
    let mut s = sim("set:0x0d35=1 set:clock=07:29:58 set:clockrun=1 wait:3000 expect-screen:Alert");
    run(&mut s, "next expect-screen:Home");
    assert!(s.sys.tools().snoozed());
    assert!(s.sys.status().alarm);
    run(&mut s, &format!("wait:{}", SNOOZE_MS - 2000));
    assert_eq!(s.sys.tools().ringing(), None);
    run(&mut s, "wait:2500 expect-screen:Alert");
    assert_eq!(s.sys.tools().ringing(), Some(Alert::Alarm(1)));
}

#[test]
fn no_alarm_without_a_clock() {
    let mut s = sim("set:0x0d35=1 set:clockvalid=0 set:clock=07:29:58 set:clockrun=1");
    run(&mut s, "wait:3000 expect-screen:Home");
    assert!(!s.sys.clock_valid());
    assert_eq!(s.sys.tools().ringing(), None);
}

/// Regression: the release of the Prev that switched to the Alarm tab
/// paged the alarm list, with roll-around to its last row (found on the way
/// in UI-8, 2026-11-24): `prev ok` must switch the first alarm on.
#[test]
fn alarm_list_edits() {
    // Alarm tab (Prev from the stopwatch); the first alarm on.
    let mut s = sim(&format!("{APP} prev ok"));
    assert_eq!(s.sys.settings.get(SettingId(0x0D32)), 1);
    // Time: 08:00 (hour +1), switched on.
    run(&mut s, "down menu ok wait:100 expect-screen:Picker up ok expect-screen:Stopwatch");
    assert_eq!(s.sys.settings.get(SettingId(0x0D33)), 8 * 60 + 30);
    assert_eq!(s.sys.settings.get(SettingId(0x0D35)), 1);
    // Repeat: Saturday added.
    run(&mut s, "menu down ok wait:100 expect-screen:AlarmDays down*5 ok back");
    assert_eq!(s.sys.settings.get(SettingId(0x0D34)), 0x3F);
    // Off again: OK on the row.
    run(&mut s, "ok");
    assert_eq!(s.sys.settings.get(SettingId(0x0D35)), 0);
}

#[test]
fn the_note_says_alarms_need_the_player_on() {
    let s = sim(&format!("{APP} prev"));
    assert!(!s.sys.alarm_wakes_from_off());
    // Five rows: four alarms and the note (scrolls below them).
    let s2 = sim(&format!("set:alarmwake=1 {APP} prev down*4"));
    assert!(s2.sys.alarm_wakes_from_off());
    drop(s);
}

const ALARM2: &str = "set:0x0d35=1 set:clock=07:29:58 set:clockrun=1";

/// The alert's level (GAPS-1): heard at volume 0, the setting's, never above
/// the volume limit, rising; the timer's follows the same settings; the
/// player's own volume is not changed.
#[test]
fn an_alert_has_its_own_volume() {
    for (set, want) in [
        ("set:volume=0", 15),
        ("set:volume=22", 22),
        ("set:volume=22 set:0x0d45=1", 10),
        ("set:volume=0 set:0x0d45=5", 30),
        ("set:volume=0 set:0x0d45=5 set:0x0107=18", 18),
    ] {
        let mut s = sim(&format!("{set} {ALARM2} wait:3000 expect-screen:Alert"));
        assert_eq!(s.sys.alert, Sound::Beep(want), "{set}");
        let own = s.sys.volume;
        run(&mut s, "ok");
        assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, own), "{set}");
    }
    let mut s = sim(&format!("set:volume=20 set:0x0d46=1 {ALARM2} wait:3000"));
    let Sound::Beep(first) = s.sys.alert else { panic!("{:?}", s.sys.alert) };
    assert!(first <= 6, "begins low: {first}");
    run(&mut s, "wait:15000");
    assert!(matches!(s.sys.alert, Sound::Beep(11..=14)), "{:?}", s.sys.alert);
    run(&mut s, "wait:15000");
    assert_eq!(s.sys.alert, Sound::Beep(20));
}

/// An alarm that plays the radio: it starts, OK stops it, Next stops it until
/// the snooze is over; left alone it plays on after the minute.
#[test]
fn an_alarm_starts_the_radio() {
    let start = format!("set:0x0d49=2 set:volume=0 {ALARM2} wait:3000 expect-screen:Alert");
    let mut s = sim(&start);
    assert_eq!(s.sys.alert, Sound::Play(15));
    run(&mut s, "wait:2000");
    assert!(s.sys.radio().phase.is_on());
    run(&mut s, "ok wait:1000");
    assert!(!s.sys.radio().phase.is_on());
    assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, 0));
    let mut s = sim(&start);
    run(&mut s, "wait:2000 next wait:1000");
    assert!(!s.sys.radio().phase.is_on());
    run(&mut s, &format!("wait:{SNOOZE_MS}"));
    assert!(s.sys.radio().phase.is_on());
    let mut s = sim(&start);
    run(&mut s, &format!("wait:{RING_MS}"));
    assert_eq!(s.sys.tools().ringing(), None);
    assert!(s.sys.radio().phase.is_on(), "nobody stopped it");
    assert_eq!((s.sys.alert, s.sys.volume), (Sound::Play(15), 0), "heard, and the user's volume kept");
    s.sys.radio_request(RadioRequest::Stop);
    run(&mut s, "wait:1000");
    assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, 0));
}

/// Nobody reacted and the music plays on: the alarm's volume ends with that
/// playing, or when the user starts something else; the user's value is never
/// changed, so none but theirs can be stored. A volume key goes on from what
/// is heard, and that is the user's.
#[test]
fn an_alarms_volume_never_becomes_the_users() {
    let left = || {
        let s = sim(&format!(
            "set:0x0204=0 set:resume=1 set:0x0d49=1 set:volume=3 set:0x0d45=3 {ALARM2} wait:3000 \
             expect-screen:Alert wait:{RING_MS}"
        ));
        assert_eq!((s.sys.tools().ringing(), s.sys.player().source), (None, Source::Playing));
        assert_eq!((s.sys.alert, s.sys.volume), (Sound::Play(20), 3));
        s
    };
    // The end: a pause (playing on is the user's), a stop.
    for c in [PlayerCmd::PlayPause, PlayerCmd::Stop] {
        let mut s = left();
        s.sys.command(c);
        run(&mut s, "wait:200");
        assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, 3), "{c:?}");
        s.sys.command(PlayerCmd::PlayPause);
        run(&mut s, "wait:200");
        assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, 3), "{c:?}, on again");
    }
    // Something else, without a pause between.
    let mut s = left();
    s.sys.command(PlayerCmd::ShuffleAll);
    run(&mut s, "wait:200");
    assert_eq!(s.sys.player().source, Source::Playing);
    assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, 3));
    let mut s = left();
    s.sys.radio_request(RadioRequest::Start);
    run(&mut s, "wait:1000");
    assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, 3));
    let mut s = left();
    run(&mut s, "vol+ wait:200");
    assert_eq!((s.sys.alert, s.sys.volume), (Sound::None, 21));
}

/// An alarm that plays music goes on where it stopped; with nothing to go on
/// with, or while something plays already, it beeps.
#[test]
fn an_alarm_resumes_the_music() {
    let mut s =
        sim(&format!("set:0x0204=0 set:resume=1 set:0x0d49=1 {ALARM2} wait:3000 expect-screen:Alert"));
    assert!(matches!(s.sys.alert, Sound::Play(_)), "{:?}", s.sys.alert);
    run(&mut s, "wait:2000");
    assert_eq!(s.sys.player().source, Source::Playing);
    run(&mut s, "ok wait:200");
    assert_eq!(s.sys.player().source, Source::Paused);
    let s = sim(&format!("set:0x0d49=1 {ALARM2} wait:3000 expect-screen:Alert"));
    assert!(matches!(s.sys.alert, Sound::Beep(_)), "{:?}", s.sys.alert);
}

/// Diagnostics › Sound: the tone goes with the screen (nothing tells the
/// player that it went), and music that would hide it pauses.
#[test]
fn the_test_tone_ends_with_its_screen() {
    let mut s = sim("goto:Settings wait:50 down*11 ok down*2 ok down*7 ok expect-screen:Checks ok wait:2000");
    assert_eq!(s.sys.test_tone_now(), 1, "left, still asked for");
    run(&mut s, "down wait:50");
    assert_eq!(s.sys.test_tone_now(), 3, "both");
    run(&mut s, "back wait:1000 expect-screen:Info");
    assert_eq!(s.sys.test_tone_now(), 0, "over");
}

/// Diagnostics › Keys: every key is only shown, Menu and the volume too; a
/// held Back leaves.
#[test]
fn the_key_check_takes_every_key_and_can_be_left() {
    let mut s = sim("goto:Settings wait:50 down*11 ok down*2 ok down*5 ok expect-screen:Checks");
    let v = s.sys.volume;
    run(&mut s, "menu vol+ vol- back ok up down prev next wait:50 expect-screen:Checks");
    assert_eq!(s.sys.volume, v);
    run(&mut s, "hold:back wait:100 expect-screen:Home");
}
