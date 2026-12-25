//! The presenter remote (UI-6b, BT-4) with a fake computer
//! (`sim/src/remote.rs`) that shows the keys it gets.

use orpheus_apps::remote::{Blank, Link, RemoteService, Request, id, key_id};
use orpheus_apps::services::{PowerRequest, PowerService, SettingsService, UsbMode, UsbService};
use orpheus_sim::AppSim;
use orpheus_ui::Key;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

/// A computer at the cable left to charge the player, then the app from
/// the Bluetooth app's last row, and Connect.
const OPEN: &str = "set:0x0901=1 set:usb=host wait:100 goto:Bluetooth up ok expect-screen:Remote ok wait:600 \
                    expect-screen:Present expect-keys:none";

fn open(before: &str) -> AppSim {
    sim(&format!("{before} {OPEN}"))
}

fn released(s: &AppSim) -> bool {
    s.sys.remote.host.all_released()
}

/// The USB Drive app presents an image to the computer.
fn drive(s: &mut AppSim) {
    use orpheus_apps::services::{DriveMedium, DriveRequest, UsbDriveService};
    s.sys.drive_dirs();
    s.sys.media.learn("/Images/rescue.iso");
    let file = s.sys.media.file_ref("/Images/rescue.iso").expect("listed");
    s.sys.drive_start(DriveRequest { file, medium: DriveMedium::Cd, write: false }, "rescue.iso");
    assert!(s.sys.drive().phase.is_active(), "{:?}", s.sys.drive());
}

/// Whatever is pressed, wherever: a computer is offered nothing and gets
/// nothing before Connect.
#[test]
fn nothing_before_connect() {
    let mut s = sim("set:0x0901=1 set:usb=host wait:100 goto:Bluetooth up ok wait:500 expect-screen:Remote");
    assert_eq!(s.sys.remote_link(), Link::Off);
    // Present without a connection: the keys go nowhere.
    run(&mut s, "goto:Present next prev up down hold:ok:700 volup wait:500 expect-keys:none");
    assert_eq!((s.sys.remote_link(), s.sys.remote().slide()), (Link::Off, 1));
    assert!(!s.sys.remote().running());
    // OK there is Connect, not yet the show's key.
    run(&mut s, "ok wait:600 expect-keys:none");
    assert_eq!(s.sys.remote_link(), Link::Live);
    run(&mut s, "ok wait:100 expect-keys:F5");
}

/// Bluetooth is named, and says that it cannot do it yet.
#[test]
fn bluetooth_is_not_available() {
    let mut s = sim("goto:Remote down ok wait:50");
    assert!(s.shell.dialog_open());
    run(&mut s, "ok wait:50 expect-screen:Remote expect-keys:none");
    assert_eq!(s.sys.remote_link(), Link::Off);
}

/// A show in each program: start, next, previous, black, white, end, then
/// OK again (from the slide shown), the volume.
#[test]
fn each_program() {
    let show = "ok wait:100 next prev down up hold:ok:700 ok volup voldown wait:200";
    for (p, want) in [
        "F5|Right|Left|B|W|Esc|Shift+F5|Volume_+|Volume_−",
        "Cmd+Shift+Enter|Right|Left|B|W|Esc|Cmd+Enter|Volume_+|Volume_−",
        "Cmd+Option+P|Right|Left|B|W|Esc|Cmd+Option+P|Volume_+|Volume_−",
        "Ctrl+F5|Right|Left|B|W|Esc|Ctrl+F5|Volume_+|Volume_−",
        "Cmd+Shift+Enter|Right|Left|B|W|Esc|Cmd+Enter|Volume_+|Volume_−",
        "F5|Right|Left|B|W|Esc|Shift+F5|Volume_+|Volume_−",
        "F11|Right|Left|Down|Up|F11|F11|Volume_+|Volume_−",
        "Right|Left|B|W|Esc|Volume_+|Volume_−",
        "Play/Pause|Next_track|Previous_track|Mute|Play/Pause|Volume_+|Volume_−",
        "F5|Right|Left|B|W|Esc|F5|Volume_+|Volume_−",
    ]
    .into_iter()
    .enumerate()
    {
        let mut s = open(&format!("set:0x1501={p}"));
        run(&mut s, &format!("{show} expect-keys:{want}"));
        assert!(released(&s) && s.sys.remote.host.bad == 0);
        // Only Media has no show.
        assert_eq!(s.sys.remote().running(), p != 8);
        // OK during a show sends nothing: F11 would end it. The Custom
        // profile's OK is the user's.
        run(&mut s, "ok wait:100");
        run(
            &mut s,
            ["expect-keys:none", "expect-keys:Play/Pause", "expect-keys:F5"][match p {
                8 => 1,
                9 => 2,
                _ => 0,
            }],
        );
    }
}

/// The letters are typed for the computer's keyboard layout.
#[test]
fn the_keyboard_layout() {
    let mut s = open("set:0x0904=3");
    run(&mut s, "up wait:100 expect-keys:W");
    let last = s.sys.remote.host.presses().last();
    assert_eq!(last, Some(orpheus_hid::combo::Report::key(0, 0x1D)), "Z's place on a US keyboard");
}

#[test]
fn the_slides_and_the_blank_screens() {
    let mut s = open("");
    run(&mut s, "ok next*3 prev");
    assert_eq!(s.sys.remote().slide(), 3);
    run(&mut s, "down");
    assert_eq!(s.sys.remote().blank(), Some(Blank::Black));
    run(&mut s, "up");
    assert_eq!(s.sys.remote().blank(), Some(Blank::White));
    run(&mut s, "up");
    assert_eq!(s.sys.remote().blank(), None);
    run(&mut s, "down next");
    assert_eq!((s.sys.remote().blank(), s.sys.remote().slide()), (None, 4));
    run(&mut s, "prev*9");
    assert_eq!(s.sys.remote().slide(), 1);
    // From the menu too (the second row), the program's keys.
    run(&mut s, "wait:300 expect-screen:Present menu down ok wait:100");
    assert_eq!(s.sys.remote().blank(), Some(Blank::Black));
}

/// The timer runs with the show, stops with it and goes on with it; the
/// menu's Reset starts over, and OK from the beginning again.
#[test]
fn the_timer() {
    let mut s = open("");
    run(&mut s, "wait:5000");
    assert_eq!(s.sys.remote().seconds(s.now), 0);
    run(&mut s, "ok wait:10000");
    assert_eq!(s.sys.remote().seconds(s.now), 10);
    // A menu's choice in between: Program.
    run(&mut s, "menu down*4 ok wait:2000 expect-screen:Choice back wait:1000 expect-screen:Present");
    assert!((12..=14).contains(&s.sys.remote().seconds(s.now)));
    run(&mut s, "hold:ok:700 wait:9000");
    let at = s.sys.remote().seconds(s.now);
    assert!((13..=15).contains(&at));
    run(&mut s, "ok wait:3000 expect-keys:F5|Esc|Shift+F5");
    assert_eq!(s.sys.remote().seconds(s.now), at + 3);
    run(&mut s, "hold:ok:700 next menu down*3 ok wait:100");
    assert_eq!((s.sys.remote().seconds(s.now), s.sys.remote().slide()), (0, 1));
    run(&mut s, "ok wait:100 expect-keys:Esc|Right|F5");
}

/// A show somebody started at the computer: the menu's first row runs the
/// timer without a key.
#[test]
fn a_show_started_at_the_computer() {
    let mut s = open("");
    run(&mut s, "menu ok wait:100");
    assert!(s.sys.remote().running());
    run(&mut s, "back back wait:100 expect-keys:none");
}

/// Back during a show asks; leaving ends nothing on the computer, and the
/// show is there when the user comes back.
#[test]
fn back_asks_while_a_show_runs() {
    let mut s = open("");
    run(&mut s, "ok next wait:100 expect-keys:F5|Right back wait:50");
    assert!(s.shell.dialog_open());
    run(&mut s, "back wait:50 expect-screen:Present back wait:50 ok wait:50 expect-screen:Remote");
    run(&mut s, "next prev volup wait:200 expect-keys:none");
    assert!(s.sys.remote().running() && s.sys.remote_link() == Link::Live);
    run(&mut s, "ok wait:50 expect-screen:Present next wait:100 expect-keys:Right hold:ok:700 back wait:50");
    assert!(!s.shell.dialog_open());
    run(&mut s, "expect-screen:Remote");
}

mod released {
    use super::*;

    /// Press Next and stop while it is down at the computer.
    fn pressed(s: &mut AppSim) {
        s.press(Key::Next);
        s.advance(1);
        assert!(!released(s), "the key is down");
    }

    /// Nobody asks for it: 24 ms later it is up again, held as it may be
    /// on the player.
    #[test]
    fn by_itself() {
        let mut s = open("");
        pressed(&mut s);
        s.advance(40);
        assert!(released(&s));
        s.advance(5000);
        s.release(Key::Next);
        run(&mut s, "expect-keys:Right");
    }

    #[test]
    fn on_leaving_the_app() {
        for leave in ["goto:Home", "goto:Lock", "goto:Remote", "goto:QuickPanel"] {
            let mut s = open("");
            for _ in 0..4 {
                s.tap(Key::VolUp);
            }
            s.sys.remote.host = Default::default();
            pressed(&mut s);
            s.press(Key::Up);
            run(&mut s, &format!("{leave} wait:40"));
            assert!(released(&s), "{leave}");
            let n = s.sys.remote.host.count();
            run(&mut s, "wait:1000");
            assert_eq!(s.sys.remote.host.count(), n, "{leave}: nothing that waited comes out");
        }
    }

    /// The cable is pulled with a key down; what is pressed without a
    /// computer is not kept for the next one.
    #[test]
    fn on_a_cable_pull() {
        let mut s = open("");
        run(&mut s, "ok next*2 wait:100 expect-keys:F5|Right|Right");
        pressed(&mut s);
        run(&mut s, "set:usb=off wait:100");
        assert!(released(&s) && s.sys.remote_link() == Link::Waiting);
        s.release(Key::Next);
        run(&mut s, "expect-keys:Right next prev down wait:500 set:usb=host wait:600 expect-keys:none");
        assert_eq!(s.sys.remote_link(), Link::Live);
        // The show went on, and the player still knows it.
        assert!(s.sys.remote().running() && s.sys.remote().slide() == 4);
        run(&mut s, "expect-screen:Present next wait:100 expect-keys:Right");
    }

    #[test]
    fn when_the_computer_sleeps() {
        let mut s = open("");
        pressed(&mut s);
        run(&mut s, "set:remotepc=asleep wait:50");
        assert!(released(&s) && s.sys.remote_link() == Link::Asleep);
        s.release(Key::Next);
        run(&mut s, "expect-keys:Right next wait:100 set:remotepc=awake wait:100 expect-keys:none");
        assert_eq!(s.sys.remote_link(), Link::Live);
    }

    /// Everything else that has the cable (06 §2.3), and switching off:
    /// the key comes up before the computer loses the remote, and nothing
    /// is sent afterwards.
    #[test]
    fn on_a_take_over() {
        use orpheus_apps::services::{AuthRequest, AuthService};
        use orpheus_apps::soundcard::{Request as Card, SoundCardService};
        type Taker = (&'static str, fn(&mut AppSim));
        let all: [Taker; 7] = [
            ("card reader", |s| s.sys.select_usb(UsbMode::FileTransfer)),
            ("charging only", |s| s.sys.select_usb(UsbMode::ChargeOnly)),
            ("sound card", |s| s.sys.sound_card_request(Card::Start)),
            ("USB Drive", |s| drive(s)),
            ("a code typed", |s| s.sys.auth_request(AuthRequest::Type(0))),
            ("power off", |s| s.sys.power(PowerRequest::PowerOff)),
            ("restart", |s| s.sys.power(PowerRequest::Restart)),
        ];
        for (name, take) in all {
            let mut s = open("set:vault=unlocked");
            pressed(&mut s);
            take(&mut s);
            assert!(released(&s), "{name}");
            assert_eq!(s.sys.remote_link(), Link::Taken, "{name}");
            s.release(Key::Next);
            run(&mut s, "expect-keys:Right next up wait:200 expect-keys:none");
        }
    }

    #[test]
    fn on_disconnect() {
        let mut s = open("");
        pressed(&mut s);
        s.sys.remote_request(Request::Disconnect);
        assert!(released(&s) && s.sys.remote_link() == Link::Off);
        s.release(Key::Next);
        run(&mut s, "expect-keys:Right next wait:100 expect-keys:none");
    }
}

/// The computer has a disk image, or the card: Connect would take a drive
/// from under it, so it is refused.
#[test]
fn a_drive_is_not_taken_away() {
    use orpheus_apps::services::UsbDriveService;
    let mut s = sim("set:0x0901=1 set:usb=host wait:100");
    drive(&mut s);
    run(&mut s, "wait:100 goto:Remote ok wait:600 expect-screen:Remote");
    assert_eq!(s.sys.remote_link(), Link::Off);
    s.sys.drive_stop();
    run(&mut s, "ok wait:600 expect-screen:Present");
}

/// Connecting ends the sound card.
#[test]
fn the_sound_card_ends() {
    use orpheus_apps::soundcard::{Request as Card, SoundCardService};
    let mut s = sim("set:0x0901=1 set:usb=host wait:100");
    s.sys.sound_card_request(Card::Start);
    run(&mut s, "goto:Remote ok wait:600 expect-screen:Present next wait:100 expect-keys:Right");
    assert!(!s.sys.sound_card().phase.is_on());
}

/// Locked keys never reach the computer, a show running or not; the volume
/// keys are the player's then.
#[test]
fn locked_keys_send_nothing() {
    for start in ["", "ok wait:100"] {
        // Keys when locked = Volume and transport.
        let mut s = open(&format!("set:0x0404=2 {}", "set:0x1505=1"));
        run(&mut s, start);
        let _ = s.sys.remote.news(orpheus_hid::Layout::Us);
        let v = s.sys.volume;
        run(&mut s, "power wait:100 next prev ok up down hold:ok:700 volup wait:300 expect-keys:none");
        assert_eq!(s.sys.volume, v + 1);
        assert_eq!(s.sys.remote_link(), Link::Live);
        // Power unlocks; the remote goes on.
        run(&mut s, "power wait:3000 expect-screen:Present next wait:100 expect-keys:Right");
    }
}

/// The screen went dark by itself: without a show the first key only wakes
/// it, and the volume is the player's.
#[test]
fn a_dark_screen_sends_nothing_without_a_show() {
    let mut s = open("set:0x0302=0");
    run(&mut s, "set:timers=run wait:5200");
    assert!(!s.shell.gate.screen_on);
    let v = s.sys.volume;
    run(&mut s, "volup wait:100 expect-keys:none");
    assert_eq!(s.sys.volume, v + 1);
    run(&mut s, "wait:5200");
    assert!(!s.shell.gate.screen_on);
    run(&mut s, "next wait:100 expect-keys:none");
    assert!(s.shell.gate.screen_on);
    run(&mut s, "next wait:100 expect-keys:Right");
}

/// The screen reader's keys with the screen dark are no exception.
#[test]
fn nor_with_the_screen_reader() {
    let mut s = open("set:0x1004=1 set:0x1009=1 set:0x0302=0");
    s.shell.gate.reader_keys = true;
    s.shell.gate.screen_on = false;
    s.press(Key::Next);
    s.advance(50);
    s.release(Key::Next);
    run(&mut s, "wait:100 expect-keys:none");
}

/// While a show runs: the screen stays on, or goes dark and the keys go on
/// working, dark, without a lock; the end of the show ends that.
#[test]
fn a_dark_screen_in_a_show() {
    let mut s = open("set:0x0302=0 set:0x0303=1 set:timers=run");
    run(&mut s, "ok wait:60000");
    assert!(s.shell.gate.screen_on && !s.shell.gate.locked);
    run(&mut s, "hold:ok:700 wait:5200");
    assert!(!s.shell.gate.screen_on);

    let mut s = open("set:0x1505=1 set:0x0302=0 set:0x0303=1 set:timers=run");
    run(&mut s, "ok wait:60000 expect-keys:F5");
    assert!(!s.shell.gate.screen_on && !s.shell.gate.locked);
    run(&mut s, "next down volup wait:200 expect-keys:Right|B|Volume_+");
    assert!(!s.shell.gate.screen_on, "it stays dark");
    // Back and Menu wake it.
    run(&mut s, "back wait:50 expect-screen:Present expect-keys:none");
    assert!(s.shell.gate.screen_on && !s.shell.dialog_open());
    run(&mut s, "wait:5200");
    run(&mut s, "hold:ok:700 wait:200 expect-keys:Esc next wait:200 expect-keys:none");
}

/// Under a dialog or a menu the keys are theirs.
#[test]
fn menus_and_dialogs_have_the_keys() {
    let mut s = open("");
    run(&mut s, "ok wait:100 expect-keys:F5 menu down up back wait:100 expect-keys:none");
    run(&mut s, "back wait:50 next prev wait:100 expect-keys:none");
    assert!(s.shell.dialog_open());
}

/// The connection outlasts the app, but only to that computer: with the
/// cable out, the next one is asked about as ever.
#[test]
fn the_connection_outlasts_the_app() {
    let mut s = open("");
    run(&mut s, "goto:Home wait:500");
    assert_eq!(s.sys.remote_link(), Link::Live);
    run(&mut s, "next down ok wait:200 expect-keys:none goto:Home set:0x0901=0 set:usb=off wait:200");
    assert_eq!(s.sys.remote_link(), Link::Off);
    run(&mut s, "set:usb=host wait:200 expect-screen:UsbConnect");
}

/// Connect without a cable waits for it, as long as the app is open.
#[test]
fn connect_before_the_cable() {
    let mut s = sim("set:0x0901=0 goto:Remote ok wait:500 expect-screen:Remote");
    assert_eq!(s.sys.remote_link(), Link::Waiting);
    run(&mut s, "set:usb=host wait:600 expect-screen:Present");
    let mut s = sim("goto:Remote ok wait:500 back wait:100");
    assert_eq!(s.sys.remote_link(), Link::Off, "left without a computer");
    run(&mut s, "wait:10");
}

/// The Custom profile's editor: the player's key, then what it presses.
#[test]
fn the_custom_keys() {
    let mut s = open("set:0x1501=9");
    run(&mut s, "back wait:50 expect-screen:Remote down*3 ok wait:50 expect-screen:RemoteKeys");
    run(&mut s, "down*4 ok wait:50 expect-screen:RemoteKey down*2 ok wait:50 expect-screen:RemoteKeys");
    assert_eq!(s.sys.setting(key_id(4)), 21);
    run(&mut s, "back wait:50 up*3 ok wait:50 expect-screen:Present up wait:100 expect-keys:Ctrl+L");
    // Up and Down of this profile repeat; the slides never do.
    run(&mut s, "set:0x1514=3 hold:up:1500 wait:100");
    assert!(s.sys.remote.news(orpheus_hid::Layout::Us).len() > 3);
    run(&mut s, "hold:next:1500 wait:100 expect-keys:Right");
}

/// Each setting, on and off, where it acts.
mod settings_effects {
    use super::*;
    use orpheus_apps::remote::{Level, clock};

    /// Program, and the Custom keys only with Custom.
    #[test]
    fn program_and_keys() {
        for (set, want) in [
            ("set:0x1501=0", "F5"),
            ("set:0x1501=2", "Cmd+Option+P"),
            ("set:0x1501=0 set:0x1512=16", "F5"),
            ("set:0x1501=9 set:0x1512=16", "Ctrl+F5"),
        ] {
            let mut s = open(set);
            run(&mut s, &format!("ok wait:100 expect-keys:{want}"));
        }
        // Each of the eight is its own key's.
        let keys = ["next", "prev", "ok", "hold:ok:700", "up", "down", "volup", "voldown"];
        for (n, key) in keys.into_iter().enumerate() {
            let mut s = open(&format!("set:0x1501=9 set:0x{:04X}=13", 0x1510 + n));
            for (m, other) in keys.into_iter().enumerate() {
                run(&mut s, &format!("{other} wait:100"));
                let tab = s.sys.remote.news(orpheus_hid::Layout::Us) == ["Tab"];
                assert_eq!(tab, n == m, "{key} set, {other} pressed");
            }
        }
    }

    /// Timer, Countdown from, Warning before.
    #[test]
    fn countdown() {
        let at = |set: &str, secs: u64| {
            let mut s = open(set);
            run(&mut s, "ok");
            let c = clock(&s.sys, orpheus_ui::Instant(s.now.0 + secs * 1000));
            (c.seconds, c.level, c.left.is_some())
        };
        assert_eq!(at("", 0), (0, Level::Normal, false));
        assert_eq!(at("", 7200), (7200, Level::Normal, false), "counting up is never late");
        assert_eq!(at("set:0x1502=1", 0), (1200, Level::Normal, true));
        assert_eq!(at("set:0x1502=1", 899), (301, Level::Normal, true));
        assert_eq!(at("set:0x1502=1", 900), (300, Level::Amber, true));
        assert_eq!(at("set:0x1502=1", 1200), (0, Level::Red, true));
        assert_eq!(at("set:0x1502=1", 1272), (72, Level::Red, true));
        assert_eq!(at("set:0x1502=1 set:0x1503=0", 0), (300, Level::Normal, true));
        assert_eq!(at("set:0x1502=1 set:0x1504=0", 900), (300, Level::Normal, true));
        assert_eq!(at("set:0x1502=1 set:0x1504=0", 1140), (60, Level::Amber, true));
        // Their settings do nothing to a timer that counts up.
        assert_eq!(at("set:0x1503=0 set:0x1504=0", 900), (900, Level::Normal, false));
    }

    /// The backlight flashes as the countdown reaches its warning and
    /// zero, for three seconds each; nothing else does it.
    #[test]
    fn the_backlight_flashes() {
        let changes = |set: &str, to: u64| {
            let mut s = open(set);
            run(&mut s, "ok");
            let start = s.now.0;
            let steady = s.backlight();
            let mut at = Vec::new();
            while s.now.0 - start < to * 1000 {
                s.advance(250);
                let sec = (s.now.0 - start) / 1000;
                if s.backlight() != steady && at.last() != Some(&sec) {
                    at.push(sec);
                }
            }
            at
        };
        let c = changes("set:0x1502=1 set:0x1503=0 set:0x1504=0", 310);
        assert!(c.iter().all(|t| (239..=243).contains(t) || (299..=303).contains(t)), "{c:?}");
        assert!(c.iter().any(|t| *t < 250) && c.iter().any(|t| *t > 290), "{c:?}");
        assert!(changes("set:0x1503=0 set:0x1504=0", 310).is_empty());
    }

    /// Screen in a show: `a_dark_screen_in_a_show`; without a show it
    /// changes nothing.
    #[test]
    fn screen() {
        for v in [0, 1] {
            let mut s = open(&format!("set:0x1505={v} set:0x0302=0 set:timers=run"));
            assert_eq!(s.sys.setting(id::SCREEN), v);
            run(&mut s, "wait:5200");
            assert!(!s.shell.gate.screen_on);
        }
    }
}

/// Random walks through the app with the cable, the computer's sleep, other
/// users of USB and the Power key on their way: keys arrive only while
/// `may_send` holds, nothing is down on a computer that lost the remote or
/// a moment after the last key, and a full redraw is what was on the panel.
#[test]
fn random_walks() {
    use orpheus_apps::remote::may_send;
    const STEPS: [&str; 30] = [
        "next",
        "next",
        "prev",
        "up",
        "down",
        "down",
        "ok",
        "ok",
        "ok",
        "hold:ok:700",
        "press:next",
        "release:next",
        "press:volup",
        "release:volup",
        "menu",
        "back",
        "back",
        "power",
        "power",
        "wait:3",
        "wait:30",
        "wait:400",
        "set:usb=off",
        "set:usb=host",
        "set:remotepc=asleep",
        "set:remotepc=awake",
        "again",
        "again",
        "again",
        "taken",
    ];
    let (mut keys, mut shows, mut unsent) = (0, 0, 0);
    for walk in 0u32..80 {
        let mut s = open(&format!("set:0x1501={} set:0x1505={}", walk % 10, walk / 10 % 2));
        let mut x = walk.wrapping_mul(2_654_435_761) | 1;
        let mut path = String::new();
        for _ in 0..80 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let step = STEPS[(x >> 8) as usize % STEPS.len()];
            path.push_str(step);
            path.push(' ');
            let (could, link, was) = (may_send(&s.sys), s.sys.remote_link(), s.sys.remote.host.count());
            if step == "taken" {
                s.sys.select_usb(UsbMode::Keyboard);
                run(&mut s, "wait:1");
            } else if step == "again" {
                // Unlocked, and back to the show.
                s.shell.gate.wake_for_test();
                run(&mut s, "goto:Remote wait:10 ok wait:600");
            } else {
                run(&mut s, step);
            }
            let sent = s.sys.remote.host.count() - was;
            keys += sent;
            shows += u32::from(s.sys.remote().running());
            // (A link that comes up within the step lets a held key through
            // before the step's Power locks it.)
            if !could && !may_send(&s.sys) && link == s.sys.remote_link() {
                unsent += 1;
                assert_eq!(sent, 0, "walk {walk}: sent on {} by {path}", s.screen());
            }
            assert!(s.sys.remote_link() == Link::Live || released(&s), "walk {walk}: held after {path}");
            s.draw();
            let before = s.fb.clone();
            s.shell.invalidate();
            s.draw();
            // The overlay of the volume keys blends over itself (F-UI-1).
            let ours = matches!(s.screen(), "Remote" | "Present");
            if ours && s.fb != before && !s.shell.overlay_shown() {
                panic!("walk {walk}: stale frame on {} after {path}", s.screen());
            }
        }
        run(&mut s, "release:next release:volup wait:300");
        assert!(released(&s), "walk {walk}: held after {path}");
        assert_eq!(s.sys.remote.host.bad, 0);
    }
    assert!(keys > 200 && shows > 200 && unsent > 200, "{keys} {shows} {unsent}");
}
