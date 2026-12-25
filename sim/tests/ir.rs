//! M18 IR remote (JACK-2, 05 §7.18): journeys through the app over the
//! simulator's back end (`sim/src/ir.rs`), whose fake receiver decodes
//! the samples that would go to the jack.

use orpheus_apps::ir::{FAVOURITES, IrService, Lease};
use orpheus_apps::jack::JackService;
use orpheus_apps::services::{PlayerCmd, PlayerService};
use orpheus_ir::receiver::Frame;
use orpheus_jack::Mode;
use orpheus_sim::AppSim;
use orpheus_sim::games::read;
use orpheus_ui::event::Source;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

const LIST: &str = "goto:JackTools down*2 ok wait:50 expect-screen:IrList";
/// The built-in "TV · LG" (the second one), without files on the card.
const LG: &str = "goto:JackTools down*2 ok wait:50 down*3 ok wait:50 expect-screen:IrRemote";
/// "Living room.txt" of the demo files (the third, after Hi-fi and Lamp).
const ROOM: &str = "set:irdemo=1 goto:JackTools down*2 ok wait:50 down*4 ok wait:50 expect-screen:IrRemote";
const POWER: Frame = Frame::Nec([4, 0xFB, 8, 0xF7]);

/// A tap sends the code once; OK held repeats it until it comes up.
#[test]
fn a_tap_and_a_held_key() {
    let mut s = sim(LG);
    assert_eq!(s.sys.ir.state().title(), "TV · LG");
    run(&mut s, "ok wait:300");
    assert_eq!(s.sys.ir.frames(), [POWER]);
    assert!((s.sys.ir.carrier - 38_000.0).abs() < 30.0, "{} Hz", s.sys.ir.carrier);
    assert_eq!(s.sys.ir.unbalanced, 0);
    assert_eq!(s.sys.ir.state().deck.last(), "NEC 4 8");
    // The grid: right of Power is Mute.
    run(&mut s, "set:irclear=1 next hold:ok:1000 wait:300");
    let f = s.sys.ir.frames();
    assert_eq!(f[0], Frame::Nec([4, 0xFB, 9, 0xF6]));
    assert!((9..=11).contains(&f.len()), "{} frames in a second", f.len());
    assert!(f[1..].iter().all(|x| *x == Frame::NecRepeat));
    assert!(!s.sys.ir.busy());
}

/// The files of the card in every format, sorted, with what is left out
/// said; the volume buttons a file names.
#[test]
fn files_of_the_card() {
    let mut s = sim(&format!("set:irdemo=1 {LIST}"));
    let files = &s.sys.ir.state().files;
    let v: Vec<&str> = (0..files.len()).map(|i| files.get(i).unwrap()).collect();
    assert_eq!(v, ["Hi-fi.conf", "Lamp.csv", "Living room.txt", "Pronto.hex"]);
    for (downs, ok, frame) in [
        (2, "ok", POWER),
        (3, "ok", Frame::Sirc { bits: 12, device: 1, ext: 0, function: 21 }),
        (4, "next ok", Frame::Rc5 { toggle: false, device: 16, function: 12 }),
        (5, "ok", Frame::Rc5 { toggle: false, device: 0, function: 12 }),
    ] {
        run(&mut s, &format!("goto:Home set:irclear=1 {LIST} down*{downs} ok wait:50 {ok} wait:400"));
        assert_eq!(s.sys.ir.frames()[0], frame, "row {downs}");
    }
}

/// A macro presses its buttons with its pauses; OK again or Back stops
/// it; a code whose carrier the jack cannot make says so and sends
/// nothing.
#[test]
fn macros_and_refusals() {
    // The grid of two columns: Film is the sixth button, Off the seventh,
    // Old lamp the eighth.
    let mut s = sim(ROOM);
    assert_eq!(s.sys.ir.state().title(), "Living room");
    run(&mut s, "down*2 next ok wait:3000");
    let amp =
        |function| move |f: &Frame| matches!(*f, Frame::Rc5 { device: 16, function: g, .. } if g == function);
    let f = s.sys.ir.frames();
    assert_eq!(f.len(), 3, "{f:?}");
    assert!(f[0] == POWER && amp(12)(&f[1]) && amp(16)(&f[2]));
    let t: Vec<u64> = s.sys.ir.seen.iter().map(|x| x.0).collect();
    assert!((1100..1350).contains(&(t[1] - t[0])), "a second between: {t:?}");
    for stop in ["ok", "back"] {
        run(&mut s, &format!("set:irclear=1 ok wait:300 {stop} wait:3000 expect-screen:IrRemote"));
        assert_eq!(s.sys.ir.frames(), [POWER], "stopped by {stop}");
    }
    run(&mut s, "set:irclear=1 down ok wait:500");
    assert_eq!(s.sys.ir.samples, 0);
    assert!(!s.sys.ir.busy());
}

/// Favourites: added once, kept on the card, sent from there, removed.
#[test]
fn favourites() {
    let mut s = sim(&format!("{LG} menu ok wait:50 menu ok wait:50 next menu ok wait:50 back wait:50"));
    let file = read(&mut s.sys.media, FAVOURITES).expect("written");
    assert_eq!(String::from_utf8(file).unwrap(), "Power · TV · LG = nec 4 8\nMute · TV · LG = nec 4 9\n");
    run(&mut s, &format!("goto:Home {LIST} ok wait:50 expect-screen:IrRemote ok wait:300"));
    assert_eq!(s.sys.ir.frames(), [POWER]);
    run(&mut s, "menu ok wait:50 set:irclear=1 ok wait:300");
    assert_eq!(s.sys.ir.frames(), [Frame::Nec([4, 0xFB, 9, 0xF6])]);
    run(&mut s, "menu ok wait:50 ok wait:300");
    assert!(s.sys.ir.state().deck.remote().buttons().is_empty());
    assert_eq!(read(&mut s.sys.media, FAVOURITES).unwrap(), b"");
    // Nothing else was written, and only under /.orpheus.
    assert_eq!(s.sys.media.ls("/.orpheus/ir").unwrap(), ["Favourites.txt"]);
}

/// The search: a code after the other, stopped by OK, one back by hand,
/// kept as a favourite.
#[test]
fn find_a_code() {
    let mut s = sim(
        "goto:JackTools down*2 ok wait:50 down ok wait:50 expect-screen:IrSearch ok wait:1500 ok wait:300",
    );
    assert_eq!(s.sys.ir.frames(), [Frame::Samsung([7, 7, 2, 0xFD]), POWER]);
    run(&mut s, "wait:3000");
    assert_eq!(s.sys.ir.frames().len(), 2, "it stays stopped");
    run(&mut s, "set:irclear=1 up wait:300");
    assert_eq!(s.sys.ir.frames(), [Frame::Samsung([7, 7, 2, 0xFD])]);
    run(&mut s, "menu ok wait:50");
    assert_eq!(read(&mut s.sys.media, FAVOURITES).unwrap(), b"Power = samsung 7 2\n");
    // Another protocol; Back leaves and stops.
    run(&mut s, "set:irclear=1 next ok wait:200 back wait:3000 expect-screen:IrList");
    assert_eq!(s.sys.ir.frames(), [Frame::Nec([0, 255, 8, 247])]);
}

/// A row of the jack tools; Back returns there, and the generator has the
/// output again.
#[test]
fn from_the_jack_tools_and_back() {
    let mut s = sim("set:jack=on set:0x121D=1 prev*2 ok wait:50 expect-screen:JackTools down*2 ok wait:50 \
         expect-screen:IrList");
    assert!(s.sys.jack().kept, "the output is taken with the app");
    run(
        &mut s,
        "down*3 ok wait:50 ok wait:300 back wait:50 expect-screen:IrList back wait:50 expect-screen:JackTools",
    );
    assert_eq!(s.sys.ir.frames(), [POWER]);
    assert!(!s.sys.jack.on() && s.sys.ir_lease() == Lease::No);
    run(&mut s, "up*2 ok wait:50 expect-screen:Generator ok wait:100");
    assert_eq!(s.sys.jack().mode, Mode::Generator);
    assert!(!s.sys.jack().kept);
}

/// Opening the app stops the music, its place is kept; leaving it by a
/// long Back stops the macro and gives output and memory back.
#[test]
fn music_and_leaving() {
    let mut s = sim("set:queue=takk wait:300");
    let source = |s: &AppSim| s.sys.media.state().source;
    assert_eq!(source(&s), Source::Playing);
    run(&mut s, LIST);
    assert_eq!(source(&s), Source::Paused);
    run(&mut s, &format!("goto:Home {ROOM} down*2 next ok wait:300"));
    assert!(s.sys.ir.busy());
    run(&mut s, "hold:back wait:50 expect-screen:Home wait:3000");
    assert_eq!(s.sys.ir.frames(), [POWER]);
    assert!(!s.sys.jack.on() && s.sys.ir_lease() == Lease::No);
}

/// Music started while the search runs takes the output and keeps it: the
/// search is over, the screen says so and OK goes on; leaving instead
/// leaves the music alone.
#[test]
fn the_player_takes_the_output() {
    let source = |s: &AppSim| s.sys.media.state().source;
    for screen in ["down ok wait:50 expect-screen:IrSearch ok wait:700", "down*3 ok wait:50 ok wait:300", ""]
    {
        let mut s = sim(&format!("set:queue=takk wait:300 {LIST} {screen}"));
        s.sys.command(PlayerCmd::PlayPause);
        run(&mut s, "wait:100 set:irclear=1 wait:3000");
        assert_eq!(source(&s), Source::Playing, "{screen}");
        assert_eq!((s.sys.ir_lease(), s.sys.ir.samples), (Lease::Lost, 0), "{screen}");
        assert!(!s.sys.jack.on());
        let mut left = sim(&format!("set:queue=takk wait:300 {LIST} {screen}"));
        left.sys.command(PlayerCmd::PlayPause);
        run(&mut left, "wait:100 goto:Home wait:50");
        assert_eq!((source(&left), left.sys.ir_lease()), (Source::Playing, Lease::No), "{screen}");
        run(&mut s, "ok wait:50");
        assert_eq!((source(&s), s.sys.ir_lease()), (Source::Paused, Lease::Here), "{screen}");
        run(&mut s, "wait:300 ok wait:300");
        assert_eq!(s.sys.ir.frames().is_empty(), screen.is_empty(), "{screen}");
    }
}

/// One owner of the output, one set of limits: the volume limit holds for
/// codes too, "Line level" lifts it.
#[test]
fn the_volume_limit_holds() {
    let peak = |set: &str| {
        let mut s = sim(&format!("{set} {LG}"));
        s.sys.jack.capture = Some(Vec::new());
        run(&mut s, "ok wait:200");
        let c = s.sys.jack.capture.take().unwrap();
        c.iter().map(|f| i32::from(f[0]).abs()).max().unwrap()
    };
    assert!(peak("wait:1") > 32_000);
    let low = peak("set:0x0107=20");
    // Step 20 is 15 dB below step 30.
    assert!((5700..5900).contains(&low), "{low}");
    assert!(peak("set:0x0107=20 set:0x121C=1") > 32_000);
}

/// A learned code as long as an air conditioner's goes out whole.
#[test]
fn a_long_raw_code() {
    let bits: String = (0..290).map(|i| if i % 3 == 0 { " 450 1300" } else { " 450 420" }).collect();
    let mut s = AppSim::new();
    assert!(orpheus_sim::ir::SimIr::write_file(
        &mut s.sys.media,
        "Cool.txt",
        &format!("Cool = raw 38000: 3500 1700{bits} 450 29000\n")
    ));
    run(&mut s, &format!("{LIST} down*2 ok wait:50 expect-screen:IrRemote ok wait:1000"));
    let marks: usize = s.sys.ir.unknown.iter().map(Vec::len).sum();
    assert_eq!(marks, 292);
}

/// Random walks through the app, with music that takes the output and card
/// work on its way: a full redraw is always what was on the panel, a long
/// Back leads home, and nothing goes on there. (The fuzz target `ui_keys`
/// does not open the Jack tools.)
#[test]
fn random_walks() {
    const STEPS: [&str; 16] = [
        "up",
        "down",
        "down",
        "prev",
        "next",
        "ok",
        "ok",
        "back",
        "menu",
        "volup",
        "press:ok",
        "release:ok",
        "wait:3",
        "wait:40",
        "wait:700",
        "play",
    ];
    let mut lost = 0;
    for walk in 0u32..60 {
        let mut s = sim(&format!("set:queue=takk wait:200 set:0x1301={} {LIST}", walk % 2));
        let mut x = walk.wrapping_mul(2_654_435_761) | 1;
        let mut path = String::new();
        for _ in 0..60 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let step = STEPS[(x >> 8) as usize % STEPS.len()];
            path.push_str(step);
            path.push(' ');
            if step == "play" {
                s.sys.command(PlayerCmd::PlayPause);
                run(&mut s, "wait:1");
            } else {
                run(&mut s, step);
            }
            lost += u32::from(s.sys.ir_lease() == Lease::Lost);
            s.draw();
            let before = s.fb.clone();
            s.shell.invalidate();
            s.draw();
            // The overlay of the volume keys blends over itself (F-UI-1).
            let ours = s.screen().starts_with("Ir") || s.screen() == "JackTools";
            if ours && s.fb != before && !s.shell.overlay_shown() {
                panic!("walk {walk}: stale frame on {} after {path}", s.screen());
            }
        }
        run(
            &mut s,
            "release:ok wait:200 hold:back wait:50 back*3 hold:back wait:50 expect-screen:Home wait:500",
        );
        assert!(!s.sys.ir.busy() && !s.sys.jack.on(), "walk {walk}: {path}");
        assert_eq!(s.sys.ir_lease(), Lease::No, "walk {walk}: {path}");
    }
    assert!(lost > 50, "{lost}");
}

mod settings_effects {
    use super::*;

    /// 0x1301: the volume keys press the remote's volume buttons on its
    /// screen (and nowhere else), or are the player's.
    #[test]
    fn volume_keys() {
        let volume = |s: &AppSim| s.sys.volume;
        for v in [0, 1] {
            let mut s = sim(&format!("set:0x1301={v} {LG}"));
            let before = volume(&s);
            run(&mut s, "volup wait:300 voldown wait:300");
            let f = s.sys.ir.frames();
            if v == 0 {
                assert!(f.is_empty());
            } else {
                assert_eq!(f, [Frame::Nec([4, 0xFB, 2, 0xFD]), Frame::Nec([4, 0xFB, 3, 0xFC])]);
            }
            run(&mut s, "volup");
            assert_eq!(volume(&s) != before, v == 0);
            // Under a menu, and on the list, they are the player's.
            let before = volume(&s);
            run(&mut s, "menu volup back back wait:50 expect-screen:IrList volup");
            assert_eq!(volume(&s), before + 2);
        }
        // Held, it repeats like the remote's own key.
        let mut s = sim(&format!("set:0x1301=1 {LG} hold:volup:600 wait:300"));
        assert!(s.sys.ir.frames().len() >= 5);
        // A remote without volume buttons leaves the keys alone.
        run(
            &mut s,
            "goto:Home set:irclear=1 goto:JackTools down*2 ok wait:50 down*8 ok wait:50 volup wait:200",
        );
        assert_eq!(s.sys.ir.state().title(), "CD player · RC5");
        assert!(s.sys.ir.frames().is_empty());
    }

    /// 0x1302: as the file says, a list, a grid.
    #[test]
    fn view() {
        // LG opens as a grid of two: Next goes to Mute; in a list it pages.
        for (v, second) in [(0, 9), (1, 9), (2, 9)] {
            let key = if v == 1 { "down" } else { "next" };
            let s = sim(&format!("set:0x1302={v} {LG} {key} ok wait:300"));
            assert_eq!(s.sys.ir.frames(), [Frame::Nec([4, 0xFB, second, 255 - second])], "{v}");
        }
        // A file without a layout is a list, or a grid if asked for.
        for (v, columns) in [(0, 1), (1, 1), (2, 3)] {
            let s = sim(&format!(
                "set:0x1302={v} set:irdemo=1 goto:JackTools down*2 ok wait:50 down*2 ok wait:50"
            ));
            assert_eq!(orpheus_apps::ir::columns(&s.sys), columns, "{v}");
        }
        // Large text leaves room for two.
        let s = sim("set:0x1001=1 goto:JackTools down*2 ok wait:50 down*2 ok wait:50");
        assert_eq!(s.sys.ir.state().title(), "TV · Samsung");
        assert_eq!(orpheus_apps::ir::columns(&s.sys), 2);
    }

    /// 0x1303: the time between two codes of the search.
    #[test]
    fn pace() {
        for (v, n) in [(0, 9), (1, 9), (2, 5), (3, 3)] {
            let s = sim(&format!(
                "set:0x1303={v} goto:JackTools down*2 ok wait:50 down ok wait:50 ok wait:10000"
            ));
            let sent = usize::from(s.sys.ir.state().deck.search.index) + 1;
            assert_eq!(sent, n, "{v}");
            assert_eq!(orpheus_apps::ir::pace(&s.sys), orpheus_apps::ir::PACE_MS[v]);
        }
    }
}
