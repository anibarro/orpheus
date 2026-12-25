//! M18 Jack tools (JACK-0, JACK-1, JACK-3; 05 §7.17, §7.19): journeys
//! through the signal generator and the peripheral control over the
//! simulator's back end (`sim/src/jack.rs`), judged by the samples that
//! went out, and everything that must end in silence.

use orpheus_apps::jack::{JackRequest, JackService, Opened, config, id};
use orpheus_apps::services::{PlaybackService, PlayerCmd, PlayerService, SettingsService};
use orpheus_jack::generator::{Channels, Config, Wave};
use orpheus_jack::{Frame, Mode};
use orpheus_sim::AppSim;
use orpheus_ui::event::Source;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

const GEN: &str = "set:jack=on set:0x121D=1 goto:JackTools ok wait:50 expect-screen:Generator";
const LIST: &str =
    "set:jack=on set:0x121D=1 set:profiles=demo goto:JackTools down ok wait:50 expect-screen:Peripherals";

fn open(n: usize) -> String {
    format!("{LIST} down*{n} ok wait:50 expect-screen:Peripheral")
}

/// The samples of the next `script`.
fn heard(s: &mut AppSim, script: &str) -> Vec<Frame> {
    s.sys.jack.capture = Some(Vec::new());
    run(s, script);
    s.sys.jack.capture.take().unwrap()
}

fn peak(a: &[Frame], c: usize) -> i32 {
    a.iter().map(|f| i32::from(f[c]).abs()).max().unwrap_or(0)
}

/// Hertz by upward zero crossings (enough for clean tones).
fn hz(a: &[Frame], c: usize, rate: u32) -> f64 {
    let up: Vec<usize> =
        a.windows(2).enumerate().filter(|(_, w)| w[0][c] < 0 && w[1][c] >= 0).map(|(i, _)| i).collect();
    let (Some(a), Some(b)) = (up.first(), up.last()) else { return 0.0 };
    f64::from(rate) * (up.len() - 1) as f64 / (b - a) as f64
}

// ------------------------------------------------------- the generator

/// From Home through the list of tools; the note about USB shows once;
/// OK starts 1 kHz at −20 dBFS on both contacts and stops it without a
/// step; the bar shows the mode.
#[test]
fn play_and_stop_the_reference_tone() {
    let mut s =
        sim("set:jack=on prev*2 ok wait:50 expect-screen:JackTools ok wait:50 expect-screen:Generator");
    assert_eq!(s.sys.setting(id::NOTED), 0);
    run(&mut s, "ok wait:50");
    assert_eq!(s.sys.setting(id::NOTED), 1, "the note was read");
    assert!(!s.sys.jack.on(), "the note's OK starts nothing");
    let a = heard(&mut s, "ok wait:500");
    assert_eq!(s.sys.playing().map(|p| p.source), Some(Source::Jack));
    let mid = &a[4800..];
    assert!((hz(mid, 0, 48_000) - 1000.0).abs() < 1.0, "{}", hz(mid, 0, 48_000));
    assert!((3270..=3281).contains(&peak(mid, 0)), "{}", peak(mid, 0));
    // The same but for each contact's own dither.
    assert!(mid.iter().all(|f| (i32::from(f[0]) - i32::from(f[1])).abs() <= 3));
    let a = heard(&mut s, "ok wait:100");
    let step = a.windows(2).map(|w| (i32::from(w[1][0]) - i32::from(w[0][0])).abs()).max().unwrap();
    assert!(step < 460, "no click: {step}");
    assert_eq!(a.last(), Some(&[0, 0]));
    assert!(!s.sys.jack.on());
    assert_eq!(s.sys.playing().map(|p| p.source), None);
    run(&mut s, "back back goto:JackTools ok wait:50 ok wait:50");
    assert!(s.sys.jack.on(), "the note does not come again");
}

/// Up and Down change the focused value while it plays; Next goes to the
/// level; the frequency step setting and notes.
#[test]
fn change_values_while_playing() {
    let mut s = sim(&format!("{GEN} ok wait:100 up up"));
    assert_eq!(config(&s.sys).left.chz, 102_000);
    let a = heard(&mut s, "wait:500");
    assert!((hz(&a, 0, 48_000) - 1020.0).abs() < 1.0);
    run(&mut s, "next up*4 wait:100");
    assert_eq!(config(&s.sys).left.db10, -180);
    let a = heard(&mut s, "wait:200");
    assert!((4120..=4130).contains(&peak(&a, 0)), "{}", peak(&a, 0));
    run(&mut s, "ok wait:50 prev set:0x1202=440 set:0x121A=6 up");
    assert_eq!(config(&s.sys).left.chz, 46_616, "a note up from A4");
    run(&mut s, "set:0x1219=432 set:0x1202=432 set:0x1203=0 up");
    assert_eq!(config(&s.sys).left.chz, 45_769, "against A4 = 432 Hz");
}

/// Left and right apart: each contact has its own tone.
#[test]
fn two_channels() {
    let mut s =
        sim(&format!("{GEN} set:0x1205=3 set:0x1202=440 set:0x1207=880 set:0x1209=52 wait:50 ok wait:100"));
    let a = heard(&mut s, "wait:500");
    assert!((hz(&a, 0, 48_000) - 440.0).abs() < 1.0);
    assert!((hz(&a, 1, 48_000) - 880.0).abs() < 1.0);
    assert!((1.98..2.02).contains(&(f64::from(peak(&a, 0)) / f64::from(peak(&a, 1)))));
    run(&mut s, "ok wait:50 set:0x1205=1 ok wait:100");
    let a = heard(&mut s, "wait:200");
    assert!(peak(&a, 0) > 3000 && peak(&a, 1) == 0, "left only");
}

/// 44.1 kHz: chosen while it plays, the tone ramps down, the output
/// changes its rate and the tone is the same.
#[test]
fn sample_rate_changes_between_ramps() {
    let mut s =
        sim(&format!("{GEN} ok wait:200 menu down*4 ok expect-screen:JackSettings down next wait:100"));
    assert_eq!(s.sys.jack.engine.rate(), 44_100);
    assert!(s.sys.jack.on());
    let a = heard(&mut s, "wait:500");
    assert!((hz(&a, 0, 44_100) - 1000.0).abs() < 1.0);
}

/// Above "Ask above" a start asks; Cancel (focused) starts nothing, Start
/// plays and it does not ask again until the screen is left. Raising the
/// level past it while playing asks too, and No keeps the old level.
#[test]
fn loud_signals_ask_first() {
    let mut s = sim(&format!("{GEN} set:0x1204=20 ok wait:50"));
    assert!(!s.sys.jack.on());
    run(&mut s, "ok wait:50");
    assert!(!s.sys.jack.on(), "Cancel is focused");
    run(&mut s, "ok wait:50 next ok wait:50");
    assert!(s.sys.jack.on(), "Start");
    run(&mut s, "ok wait:50 ok wait:50");
    assert!(s.sys.jack.on(), "asked once");
    run(&mut s, "back ok wait:50 ok wait:50");
    assert!(!s.sys.jack.on(), "left and back: asks again");

    let mut s = sim(&format!("{GEN} set:0x1204=24 ok wait:50 next up wait:50"));
    assert!(s.sys.jack.on(), "at −12 dBFS it plays");
    assert_eq!(config(&s.sys).left.db10, -115);
    let a = heard(&mut s, "wait:200");
    assert!(peak(&a, 0) < 8250, "not louder before the answer: {}", peak(&a, 0));
    run(&mut s, "ok wait:50");
    assert_eq!(config(&s.sys).left.db10, -120, "No: as before");
    run(&mut s, "up wait:50 next ok wait:50 up wait:50");
    assert_eq!(config(&s.sys).left.db10, -110, "Yes: goes on");
    let a = heard(&mut s, "wait:200");
    assert!(peak(&a, 0) > 9000);
}

/// A settings page cannot make a playing signal louder than the limit for
/// asking behind the dialog's back: the signal stops.
#[test]
fn a_page_does_not_go_round_the_question() {
    let mut s = sim(&format!(
        "{GEN} set:0x1204=24 ok wait:50 menu down ok expect-screen:JackSettings down*3 next wait:100"
    ));
    assert_eq!(config(&s.sys).left.db10, -115, "Next is louder");
    assert!(!s.sys.jack.on());
    run(&mut s, "back ok wait:50");
    assert!(!s.sys.jack.on(), "the start asks");
}

/// The volume limit is the generator's too, unless "Line level" is on.
#[test]
fn volume_limit_and_line_level() {
    let loud = format!("{GEN} set:0x121B=3 set:0x1204=20 set:0x0107=20 ok wait:50");
    let mut s = sim(&loud);
    assert!(!s.sys.jack.on(), "−10 dBFS is above step 20's −15 dB");
    run(&mut s, "set:0x121C=1 ok wait:50");
    assert!(s.sys.jack.on());
    let s = sim(&loud.replace("0x0107=20", "0x0107=30"));
    assert!(s.sys.jack.on());
}

/// Signals the unmeasured output may not give are refused with a word.
#[test]
fn a_loud_very_low_square_is_refused() {
    let s =
        sim(&format!("{GEN} set:0x1201=1 set:0x1202=1 set:0x1204=0 set:0x121B=3 ok wait:50 next ok wait:50"));
    assert!(!s.sys.jack.on());
}

/// The timer, a single sweep: they end by themselves, in silence.
#[test]
fn timer_and_single_sweep_end() {
    let mut s = sim(&format!("{GEN} set:0x1218=1 ok wait:4900"));
    assert!(s.sys.jack.on());
    run(&mut s, "wait:200");
    assert!(!s.sys.jack.on(), "5 s");
    let mut s = sim(&format!("{GEN} set:0x1201=7 set:0x120F=2 set:0x1211=0 ok wait:1900"));
    assert!(s.sys.jack.on());
    run(&mut s, "wait:200");
    assert!(!s.sys.jack.on(), "one pass of 2 s");
}

/// Presets: a built-in one goes into the settings; the user's are kept on
/// the card under `/.orpheus/jack` and survive a restart; a write that
/// fails changes nothing.
#[test]
fn presets() {
    let mut s = sim(&format!(
        "{GEN} menu ok wait:50 expect-screen:JackPresets down*4 ok wait:50 expect-screen:Generator"
    ));
    let c = config(&s.sys);
    assert_eq!((c.channels, c.left.chz, c.right.chz), (Channels::Separate, 44_000, 88_000));
    run(&mut s, "set:0x1201=4 set:0x120C=10 menu ok wait:50 up ok wait:50");
    let mine = config(&s.sys);
    assert_eq!(mine.left.wave, Wave::Pulse);
    assert_eq!(s.sys.jack_preset(3), Some(mine), "an empty slot takes the signal");
    s.sys.jack = orpheus_sim::jack::SimJack::default();
    run(&mut s, "back menu ok wait:50 ok wait:50");
    assert_eq!(config(&s.sys), Config::DEFAULT);
    run(&mut s, "menu ok wait:50 up ok wait:50");
    assert_eq!(config(&s.sys), mine, "read from the card again");
    run(&mut s, "set:jackfail=on menu ok wait:50 up menu down ok wait:50");
    assert_eq!(s.sys.jack_preset(3), Some(mine), "could not be removed");
    run(&mut s, "set:jackfail=off menu down ok wait:50");
    assert_eq!(s.sys.jack_preset(3), None);
}

// ------------------------------------------------ what ends the output

/// Playing goes on with the screen off and under another screen.
#[test]
fn goes_on_with_the_screen_off() {
    let mut s = sim(&format!("{GEN} ok wait:100 power wait:500"));
    let a = heard(&mut s, "wait:500");
    assert!(peak(&a, 0) > 3000 && peak(&a[a.len() - 480..], 0) > 3000);
}

/// Music pauses for the mode and can go on afterwards; Bluetooth audio is
/// off meanwhile and back after it.
#[test]
fn music_pauses_and_bluetooth_audio_is_off() {
    let mut s = sim("set:queue=takk set:track=1 set:bt=connected wait:100");
    s.sys.bt.audio = true;
    run(&mut s, &format!("{GEN} ok wait:100"));
    assert_eq!(s.sys.media.state().source, Source::Paused);
    assert!(!s.sys.bt.audio);
    run(&mut s, "ok wait:100");
    assert!(s.sys.bt.audio, "back as it was");
    assert_eq!(s.sys.media.state().source, Source::Paused, "music waits for a key");
}

/// Now Playing › Levels (AU-6, merged with JACK-1) shows music, not the jack
/// tools' signal: at rest from the moment the generator takes the output,
/// and moving again when the music goes on.
#[test]
fn levels_rest_while_a_tool_has_the_output() {
    let bars = |s: &AppSim| {
        let l = s.sys.levels();
        l.peak.iter().chain(&l.bands).map(|&x| u32::from(x)).sum::<u32>()
    };
    let mut s = sim("set:queue=takk set:track=1 wait:500");
    assert!(bars(&s) > 0);
    run(&mut s, &format!("{GEN} ok wait:100"));
    assert!(s.sys.jack.on());
    assert!(peak(&heard(&mut s, "wait:100"), 0) > 0, "the tone is out");
    assert_eq!(bars(&s), 0);
    run(&mut s, "ok wait:100");
    assert!(!s.sys.jack.on());
    PlayerService::command(&mut s.sys, PlayerCmd::PlayPause);
    run(&mut s, "wait:200");
    assert!(bars(&s) > 0, "the music again");
}

/// Everything that ends the mode ends it at once: held Back from the
/// generator and from a profile's running sequence, Back, a computer on
/// USB, music, the radio, an alarm, the power menu's off.
#[test]
fn every_end_is_silent() {
    let running = [
        format!("{GEN} ok wait:200"),
        // The camera's "Every 10 s, 100 times".
        format!("{} down*3 ok next ok wait:50", open(0)),
        // The relay on.
        format!("{} ok next ok wait:50", open(3)),
    ];
    type End = (&'static str, fn(&mut AppSim));
    let ends: [End; 7] = [
        ("held Back", |s| run(s, "hold:back expect-screen:Home")),
        ("Back", |s| run(s, "back")),
        ("USB", |s| run(s, "set:usb=host")),
        ("music", |s| {
            run(s, "set:queue=takk set:track=1");
            if s.sys.media.state().source != Source::Playing {
                PlayerService::command(&mut s.sys, PlayerCmd::PlayPause);
            }
            run(s, "wait:20");
        }),
        ("radio", |s| {
            use orpheus_apps::services::{RadioRequest, RadioService};
            s.sys.radio_request(RadioRequest::Start);
            run(s, "wait:20");
        }),
        ("alarm", |s| run(s, "set:0x0d32=1 set:clock=06:59:59 set:clockrun=1 wait:2000")),
        ("power off", |s| {
            use orpheus_apps::services::{PowerRequest, PowerService};
            s.sys.power(PowerRequest::PowerOff);
        }),
    ];
    for r in &running {
        for (name, end) in &ends {
            let mut s = sim(r);
            assert!(s.sys.jack.on(), "{r}");
            end(&mut s);
            assert!(!s.sys.jack.on(), "{name} after {r}");
            let a = heard(&mut s, "wait:11000");
            assert_eq!((peak(&a, 0), peak(&a, 1)), (0, 0), "{name} after {r}");
        }
    }
}

// ----------------------------------------------------------- profiles

/// The camera: focus is a steady 10 kHz on the right, "Shoot" a 200 ms
/// burst on the left; -6 dBFS is above −12, so the first press asks.
#[test]
fn camera_shutter() {
    let mut s = sim(&open(0));
    assert_eq!(s.sys.jack().opened, Opened::Yes);
    assert_eq!(s.sys.jack().mode, Mode::Rig);
    let a = heard(&mut s, "wait:200 ok wait:50");
    assert_eq!((peak(&a, 0), peak(&a, 1)), (0, 0), "silent until asked and answered");
    let a = heard(&mut s, "next ok wait:300");
    assert!((hz(&a[a.len() - 4800..], 1, 48_000) - 10_000.0).abs() < 50.0);
    assert_eq!(peak(&a, 0), 0);
    let a = heard(&mut s, "down ok wait:500");
    let on = a.iter().filter(|f| f[0] != 0).count();
    let first = a.iter().position(|f| f[0] != 0).unwrap();
    let last = a.iter().rposition(|f| f[0] != 0).unwrap();
    let ms = (last - first) as f64 / 48.0;
    assert!((195.0..=205.0).contains(&ms), "{ms} ms");
    assert!(on > 9000);
    assert!(peak(&a, 1) > 0, "the focus stays on");
    let a = heard(&mut s, "menu ok wait:100");
    assert_eq!(a.last(), Some(&[0, 0]), "All off");
    assert_eq!(s.sys.jack().opened, Opened::Yes, "the profile stays open");
}

/// The intervalometer runs with the screen off, 10 s apart to the sample.
#[test]
fn intervalometer_with_the_screen_off() {
    let mut s = sim(&open(0));
    let a = heard(&mut s, "down*3 ok next ok wait:50 power wait:21000");
    let mut starts = Vec::new();
    let mut quiet = 48_000;
    for (i, f) in a.iter().enumerate() {
        if f[0] != 0 {
            if quiet > 4800 {
                starts.push(i);
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    assert_eq!(starts.len(), 3, "{starts:?}");
    assert_eq!((starts[1] - starts[0], starts[2] - starts[1]), (480_000, 480_000));
    assert_eq!(s.sys.jack().progress.map(|p| (p.pass, p.repeat)), Some((2, 100)));
}

/// The servo slider: 1500 µs pulses every 20 ms, then 1600 µs after ten
/// steps.
#[test]
fn servo_slider() {
    let mut s = sim(&format!("{} ok next ok wait:100", open(4)));
    let width = |a: &[Frame]| {
        let up: Vec<usize> = (1..a.len()).filter(|&i| a[i][0] > 8000 && a[i - 1][0] <= 8000).collect();
        let down = (up[1]..a.len()).find(|&i| a[i][0] <= 8000).unwrap();
        ((down - up[1]) as f64 / 0.048, (up[2] - up[1]) as f64 / 48.0)
    };
    let (w, p) = width(&heard(&mut s, "wait:200"));
    assert!((w - 1500.0).abs() < 25.0 && (p - 20.0).abs() < 0.05, "{w} µs every {p} ms");
    run(&mut s, "next*10 wait:50");
    let (w, _) = width(&heard(&mut s, "wait:200"));
    assert!((w - 1600.0).abs() < 25.0, "{w}");
}

/// A profile with a mistake names its line; an unreadable one says so;
/// neither gives a sound.
#[test]
fn bad_profiles() {
    for text in ["name_Test|level_-6|buton_~A~", "name_A", "button_~A~_left_pulse_0ms", "|||"] {
        let mut s = sim(&format!(
            "set:jack=on set:0x121D=1 set:profile={text} goto:JackTools down ok wait:50 expect-screen:Peripherals"
        ));
        let a = heard(&mut s, "ok wait:50 expect-screen:Peripheral ok down ok next wait:500");
        assert!(matches!(s.sys.jack().opened, Opened::Wrong(_)), "{text}: {:?}", s.sys.jack().opened);
        assert_eq!((peak(&a, 0), peak(&a, 1)), (0, 0));
        run(&mut s, "back expect-screen:Peripherals");
        assert_eq!(s.sys.jack().opened, Opened::No);
    }
}

/// Without `/Peripherals` the tool says where profiles go.
#[test]
fn no_profiles() {
    let s = sim("set:jack=on goto:JackTools down ok wait:50 expect-screen:JackTools");
    assert!(!s.sys.jack.on());
}

/// Key clicks and volume keys do not reach the signal.
#[test]
fn volume_and_clicks_are_bypassed() {
    let plain = heard(&mut sim(&format!("{GEN} ok wait:100")), "wait:300");
    let mut s = sim(&format!("set:0x0108=2 {GEN} ok wait:100"));
    let clicks = s.sys.clicks;
    let keys = heard(&mut s, "wait:300");
    assert_eq!(peak(&plain, 0), peak(&keys, 0));
    let loud = heard(&mut s, "vol+ vol+ vol+ wait:100");
    assert_eq!(peak(&plain, 0), peak(&loud, 0));
    assert_eq!(s.sys.clicks, clicks, "no click while the output is the jack's");
}

/// JACK-2's way in: a keyed code goes out while the key is held.
#[test]
fn keyed_codes_take_the_output() {
    use orpheus_jack::keyed::{Carrier, Code, Segment};
    let mut s = sim("set:queue=takk set:track=1 wait:100");
    let mut code =
        Code::new(Carrier::antiphase(38_000, 48_000, 0, &orpheus_jack::limits::Limits::UNMEASURED).unwrap());
    code.extend_first([Segment { on: true, samples: 480 }, Segment { on: false, samples: 4320 }]).unwrap();
    code.extend_repeat([Segment { on: true, samples: 240 }, Segment { on: false, samples: 4560 }]).unwrap();
    assert!(s.sys.jack_code(&code, true));
    assert_eq!(s.sys.media.state().source, Source::Paused);
    let a = heard(&mut s, "wait:1000");
    assert!(a.iter().all(|f| i32::from(f[0]) == -i32::from(f[1]) || f[0] == i16::MIN || f[1] == i16::MIN));
    assert!(peak(&a, 0) > 30_000);
    s.sys.jack_release();
    let a = heard(&mut s, "wait:300");
    assert_eq!(peak(&a[a.len() / 2..], 0), 0);
    // Kept for the next code, until it is given back.
    assert!(s.sys.jack.on() && s.sys.jack().kept && !s.sys.jack().sounding);
    s.sys.jack_request(JackRequest::Close);
    assert!(!s.sys.jack.on());
}

/// VER-13: each parameter of the generator (list byte 0x12) by what goes
/// out, at values under test and at its default, and where it must change
/// nothing.
mod settings_effects {
    use super::*;

    /// What goes out in the `ms` after a start with `set`, from its first
    /// sample that is not silence (a key press takes simulated time).
    fn out(set: &str, ms: u32) -> Vec<Frame> {
        let mut s = sim(&format!("{GEN} {set} wait:20"));
        let mut a = heard(&mut s, &format!("ok wait:{}", ms + 60));
        let first = a.iter().position(|f| *f != [0, 0]).unwrap_or(0);
        a.drain(..first);
        a.truncate(ms as usize * 48);
        a
    }

    /// Without its first 20 ms (the ramp).
    fn steady(set: &str, ms: u32) -> Vec<Frame> {
        out(set, ms + 40)[960..].to_vec()
    }

    fn near(got: f64, want: f64, part: f64) {
        assert!((got - want).abs() <= want * part, "{got} for {want}");
    }

    /// `set` changes nothing of the default signal.
    fn no_effect_on_a_sine(set: &str) {
        assert!(out(set, 300) == out("", 300), "{set}");
    }

    #[test]
    fn waveform() {
        let mut seen: Vec<Vec<Frame>> = Vec::new();
        for v in 0..12 {
            let a = steady(&format!("set:0x1201={v} set:0x120F=1"), 400);
            assert!(!seen.contains(&a), "wave {v} sounds like another");
            assert!(peak(&a, 0) <= 3281, "wave {v}: {}", peak(&a, 0));
            assert_eq!(peak(&a, 0) == 0, v == 11, "wave {v}");
            seen.push(a);
        }
    }

    #[test]
    fn frequency_and_fine() {
        for (f, fine) in [(50, 0), (440, 25), (997, 0), (12_000, 99)] {
            let a = steady(&format!("set:0x1202={f} set:0x1203={fine}"), 2000);
            near(hz(&a, 0, 48_000), f64::from(f) + f64::from(fine) / 100.0, 2e-4);
        }
    }

    #[test]
    fn level() {
        for v in [20, 40, 41, 80, 120] {
            let a = steady(&format!("set:0x121B=3 set:0x1204={v}"), 200);
            let want = 32_767.0 * 10f64.powf(-0.5 * f64::from(v) / 20.0);
            assert!((f64::from(peak(&a, 0)) - want).abs() <= 2.0 + want * 1e-3, "{v}: {}", peak(&a, 0));
        }
    }

    #[test]
    fn channels() {
        for (v, l, r) in [(0, true, true), (1, true, false), (2, false, true), (3, true, true)] {
            let a = steady(&format!("set:0x1205={v}"), 100);
            assert_eq!((peak(&a, 0) > 0, peak(&a, 1) > 0), (l, r), "{v}");
        }
    }

    /// The right channel's own signal: heard with L, R apart only.
    #[test]
    fn right_channel() {
        for set in ["set:0x1206=1", "set:0x1207=300", "set:0x1208=50", "set:0x1209=60"] {
            no_effect_on_a_sine(set);
        }
        // Not from the first sample that sounds: the lefts are compared.
        let apart = |set: &str| {
            let mut s = sim(&format!("{GEN} set:0x1205=3 {set} wait:20"));
            heard(&mut s, "ok wait:2200")[9600..].to_vec()
        };
        let base = apart("");
        let wave = apart("set:0x1206=1");
        let freq = apart("set:0x1207=300");
        let fine = apart("set:0x1208=50");
        let level = apart("set:0x1209=60");
        for a in [&wave, &freq, &fine, &level] {
            assert!(
                a.iter().zip(&base).all(|(x, y)| (i32::from(x[0]) - i32::from(y[0])).abs() <= 3),
                "the left is as it was"
            );
        }
        let rms =
            |a: &[Frame]| (a.iter().map(|f| f64::from(f[1]).powi(2)).sum::<f64>() / a.len() as f64).sqrt();
        // A band-limited square: a little less than a full one.
        near(rms(&wave), rms(&base) * 2f64.sqrt(), 0.025);
        near(hz(&freq, 1, 48_000), 300.0, 2e-4);
        near(hz(&fine, 1, 48_000), 1000.5, 1e-4);
        near(f64::from(peak(&level, 1)), 1036.2, 0.003);
    }

    /// The right contact ahead by the phase: at 90° its peak comes where
    /// the left crosses zero.
    #[test]
    fn phase_and_polarity() {
        let a = steady("set:0x1202=100 set:0x120A=90", 100);
        let up = a.windows(2).position(|w| w[0][0] < 0 && w[1][0] >= 0).unwrap();
        assert!(i32::from(a[up][1]) > 3200, "{:?}", a[up]);
        let a = steady("set:0x120B=1", 100);
        assert!(a.iter().all(|f| (i32::from(f[0]) + i32::from(f[1])).abs() <= 3));
    }

    #[test]
    fn duty() {
        no_effect_on_a_sine("set:0x120C=60");
        for v in [10, 25, 50, 90] {
            let a = steady(&format!("set:0x1201=4 set:0x1202=100 set:0x120C={v}"), 500);
            let mid = (a.iter().map(|f| f[0]).max().unwrap() + a.iter().map(|f| f[0]).min().unwrap()) / 2;
            let high = a.iter().filter(|f| f[0] > mid).count() as f64 / a.len() as f64;
            near(high * 100.0, f64::from(v), 0.03);
        }
    }

    /// Hertz in the 40 ms from `ms`.
    fn at(a: &[Frame], ms: usize) -> f64 {
        hz(&a[ms * 48..(ms + 40) * 48], 0, 48_000)
    }

    #[test]
    fn sweep_range_duration_and_law() {
        for set in ["set:0x120D=100", "set:0x120E=300", "set:0x120F=3", "set:0x1210=0"] {
            no_effect_on_a_sine(set);
        }
        let sweep = |set: &str, ms| {
            out(&format!("set:0x1201=7 set:0x120D=500 set:0x120E=8000 set:0x120F=2 {set}"), ms)
        };
        let a = sweep("", 2000);
        near(at(&a, 20), 500.0, 0.10);
        near(at(&a, 980), 2000.0, 0.05);
        near(at(&a, 1950), 8000.0, 0.05);
        near(at(&sweep("set:0x120D=2000", 100), 20), 2000.0, 0.05);
        near(at(&sweep("set:0x120E=2000", 2000), 1950), 2000.0, 0.05);
        near(at(&sweep("set:0x120F=4", 2100), 1980), 2000.0, 0.05);
        near(at(&sweep("set:0x1210=0", 1100), 980), 4250.0, 0.05);
    }

    #[test]
    fn repeat() {
        no_effect_on_a_sine("set:0x1211=0");
        let ends = |v| {
            let s = sim(&format!("{GEN} set:0x1201=7 set:0x120F=1 set:0x1211={v} ok wait:1300"));
            !s.sys.jack.on()
        };
        assert!(ends(0) && !ends(1));
    }

    #[test]
    fn steps() {
        no_effect_on_a_sine("set:0x1212=3");
        for n in [2usize, 4, 10] {
            let a = out(
                &format!("set:0x1201=8 set:0x120D=500 set:0x120E=5000 set:0x120F=2 set:0x1212={n}"),
                2000,
            );
            let each = 2000 / n;
            for k in 0..n {
                let want = 500.0 * 10f64.powf(k as f64 / (n - 1) as f64);
                near(at(&a, k * each + each / 2 - 20), want, 0.03);
            }
        }
    }

    /// Lines of a multi-tone, counted by correlating at where they are.
    #[test]
    fn lines() {
        no_effect_on_a_sine("set:0x1213=8");
        for n in [2u32, 4, 8] {
            let a = steady(&format!("set:0x1201=9 set:0x120D=200 set:0x120E=12800 set:0x1213={n}"), 1000);
            let at = |f: f64| {
                let (mut re, mut im) = (0.0, 0.0);
                for (i, s) in a[..48_000].iter().enumerate() {
                    let p = 2.0 * std::f64::consts::PI * f * i as f64 / 48_000.0;
                    re += f64::from(s[0]) * p.cos();
                    im += f64::from(s[0]) * p.sin();
                }
                (re * re + im * im).sqrt() / 24_000.0
            };
            for k in 0..n {
                let f = 200.0 * 64f64.powf(f64::from(k) / f64::from(n - 1));
                near(at(f), 3276.7 / f64::from(n), 0.05);
            }
        }
    }

    #[test]
    fn bursts() {
        no_effect_on_a_sine("set:0x1215=3");
        for (on, off) in [(2, 3), (5, 10), (31, 1)] {
            let a = out(&format!("set:0x1214={on} set:0x1215={off}"), 700);
            // The power against that of the tone all the time.
            let a = &a[960..];
            let power = a.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>() / a.len() as f64;
            let share = power / (3276.7f64.powi(2) / 2.0);
            near(share, f64::from(on) / f64::from(on + off), 0.08);
        }
    }

    #[test]
    fn rate() {
        let s = sim(&format!("{GEN} set:0x1216=1 ok wait:200"));
        assert_eq!(s.sys.jack.engine.rate(), 44_100);
        let s = sim(&format!("{GEN} ok wait:200"));
        assert_eq!(s.sys.jack.engine.rate(), 48_000);
    }

    /// Hard edges: a square is at its level from the first sample; else it
    /// comes up over 10 ms.
    #[test]
    fn hard_edges() {
        let first = |v| {
            let a = out(&format!("set:0x1201=1 set:0x1202=100 set:0x1217={v}"), 100);
            let i = a.iter().position(|f| f[0] != 0).unwrap();
            peak(&a[i..i + 48], 0)
        };
        assert!(first(1) > 3000, "{}", first(1));
        assert!(first(0) < 200, "{}", first(0));
    }

    #[test]
    fn timer() {
        for (v, s) in [(1, 5), (2, 10), (3, 30)] {
            let set = format!("{GEN} set:0x1218={v} ok wait:{}", s * 1000 - 200);
            let mut x = sim(&set);
            assert!(x.sys.jack.on(), "{v}");
            run(&mut x, "wait:400");
            assert!(!x.sys.jack.on(), "{v}");
        }
        assert!(sim(&format!("{GEN} ok wait:31000")).sys.jack.on(), "off: it runs on");
    }

    #[test]
    fn frequency_step() {
        let up = |v: i16| config(&sim(&format!("{GEN} set:0x121A={v} up")).sys).left.chz;
        assert_eq!(
            [0, 1, 2, 3, 4, 5, 6, 7].map(up),
            [100_001, 100_010, 100_100, 101_000, 110_000, 200_000, 104_650, 125_000]
        );
    }

    #[test]
    fn ask_above() {
        for (v, ask) in
            [(0, [true, true, true]), (1, [false, true, true]), (2, [false, false, true]), (3, [false; 3])]
        {
            // −20, −12.5 and −6 dBFS.
            for (level, ask) in [40, 25, 12].iter().zip(ask) {
                let s = sim(&format!("{GEN} set:0x121B={v} set:0x1204={level} ok wait:50"));
                assert_eq!(s.sys.jack.on(), !ask, "above {v}, level {level}");
            }
        }
    }

    /// The note about USB and the jack's ground: until it was read.
    #[test]
    fn ground_note_once() {
        for v in [0, 1] {
            let s = sim(&format!("set:jack=on set:0x121D={v} goto:JackTools ok wait:50"));
            assert_eq!(s.shell.dialog_open(), v == 0);
        }
    }
}
