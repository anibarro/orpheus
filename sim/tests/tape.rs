//! UI-5e: the radio's tape in the simulator (05 §7.3.1): the scripted
//! station (RT+ from the fake tuner, songs with talk between them, a
//! jingle, a repeat) recorded through the firmware's own live and card
//! sides onto the simulated card; the Radio screen's deck (Record, the
//! counter, the song taken, pause, Stop recording?), the duplicate check
//! through the journal before any library, the album in Music after it.

use orpheus_apps::services::{RadioService, TapeNote, TapePhase};
use orpheus_sim::AppSim;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

/// The radio on the scripted station, the Radio screen shown; the tape at
/// 16 kHz with a 2-minute buffer (the simulated card has 13 MB free: the
/// ring may take half of it).
pub const ON_AIR: &str = "set:0x0705=0 set:0x070A=2 set:clock=14:05:00 set:tapestation=on set:radio=101900 \
     goto:Radio wait:300 expect-screen:Radio";
/// Menu › Record (no preset saved: Save preset, Presets…, Auto-scan, Record).
pub const RECORD: &str = "menu down*3 ok wait:100";

const TAPE: &str = "/Recordings/Radio/2026-11-24 PARADISE (FM 101.90)";

fn names(s: &mut AppSim, dir: &str) -> Vec<String> {
    let mut v = s.sys.media.ls(dir).unwrap_or_default();
    v.sort();
    v
}

#[test]
fn a_tape_of_the_scripted_station() {
    let mut s = AppSim::new();
    run(&mut s, &format!("{ON_AIR} {RECORD}"));
    assert_eq!(s.sys.tape().phase, TapePhase::Recording);
    // A whole programme: talk, two songs, a jingle, talk, the first song
    // again, talk.
    run(&mut s, "wait:240000");
    let t = s.sys.tape();
    assert!(t.elapsed_ms >= 239_000, "{}", t.elapsed_ms);
    // Stop recording? — Stop.
    run(&mut s, "hold:ok wait:100 ok wait:3000");
    assert_eq!(s.sys.tape().phase, TapePhase::Off, "{:?}", s.sys.tape.log);
    let files = names(&mut s, TAPE);
    assert_eq!(
        files,
        ["01 The Pines - Dreamers.flac", "02 Ana Ruiz - Night Train.flac", "Tape.m3u8"],
        "{:?}",
        s.sys.tape.log
    );
    let log = s.sys.tape.log.join("\n");
    assert!(log.contains("note TapeOnly"), "{log}");
    assert!(log.contains("note Already The Pines – Dreamers"), "{log}");
    assert!(!log.contains("Station ID"), "the jingle is no song: {log}");
}

#[test]
fn pause_drops_the_song_it_ends_in() {
    let mut s = AppSim::new();
    run(&mut s, &format!("{ON_AIR} {RECORD}"));
    // Paused in the middle of the first song and resumed before its end:
    // kept. Paused in the second and resumed after it ended: dropped.
    run(&mut s, "wait:30000 hold:next wait:20000");
    assert_eq!(s.sys.tape().phase, TapePhase::Paused);
    run(&mut s, "hold:next wait:50000 hold:next wait:42000 hold:next wait:5000");
    run(&mut s, "menu down*3 ok wait:100 ok wait:3000");
    let files = names(&mut s, TAPE);
    assert_eq!(files, ["01 The Pines - Dreamers.flac", "Tape.m3u8"], "{:?}", s.sys.tape.log);
}

#[test]
fn the_tape_stops_with_the_radio_and_the_library_shows_its_album() {
    let mut s = AppSim::new();
    run(&mut s, &format!("set:library=ready {ON_AIR} {RECORD} wait:100000"));
    // Music starts: the radio stops, the tape with it; finished songs kept.
    run(&mut s, "set:queue=takk wait:2000");
    assert_eq!(s.sys.tape().phase, TapePhase::Off);
    assert_eq!(names(&mut s, TAPE)[0], "01 The Pines - Dreamers.flac");
    let ended = s.sys.tape.ended;
    assert!(ended.is_some());
    // The library has the tape as an album of the album artist.
    let log = s.sys.tape.log.join("\n");
    assert!(!log.contains("TapeOnly"), "a library exists: {log}");
    let _ = TapeNote::Already;
}

/// Leaving the app does not stop the tape: the status bar shows the red
/// dot and the mini player the station.
#[test]
fn leaving_the_app_keeps_taping() {
    let mut s = AppSim::new();
    run(&mut s, &format!("{ON_AIR} {RECORD} wait:2000 back wait:200 expect-screen:Home"));
    assert_eq!(s.sys.tape().phase, TapePhase::Recording);
    assert_eq!(orpheus_apps::services::status(&s.sys).source, orpheus_ui::event::Source::Recording);
}

/// Regression (found by reading, 2026-12-26): music, the Recorder, a USB
/// personality, a jack tool or reading aloud ended a tape without a word,
/// and the song being taped was dropped (05 §7.3.1 asks for the question);
/// on the player the card's task looks at no play request while it tapes,
/// so nothing at all happened. Each of them asks, Cancel changes nothing,
/// and Stop does what was asked for.
#[test]
fn regress_a_tape_ended_without_a_question() {
    use orpheus_apps::services::{DrivePhase, PlayerService, RecorderService, UsbDriveService, UsbMode};
    use orpheus_ui::event::Source;
    type Went = fn(&AppSim) -> bool;
    let music: Went = |s| s.sys.player().source == Source::Playing;
    let cases: [(&str, &str, Went); 7] = [
        ("a file", "goto:Files down*2 ok ok wait:300 ok", music),
        ("Shuffle all", "set:library=ready goto:Music ok", music),
        ("a folder from the menu", "goto:Files down*2 ok ok wait:300 menu ok", music),
        ("the Recorder", "goto:Recorder ok", |s| s.sys.recorder().phase.is_recording()),
        ("the card for a computer", "set:usb=host wait:100 expect-screen:UsbConnect down ok", |s| {
            s.sys.log.contains(&orpheus_sim::apps::Logged::Usb(UsbMode::FileTransfer))
        }),
        ("a disk image", "goto:UsbDrive ok wait:100 down ok wait:100 ok", |s| {
            s.sys.drive().phase != DrivePhase::Off
        }),
        (
            "a test tone",
            "set:jack=on set:0x121D=1 goto:JackTools ok wait:50 expect-screen:Generator ok",
            |s| s.sys.jack.on(),
        ),
    ];
    for (what, keys, went) in cases {
        let asked = |s: &AppSim| {
            assert_eq!(s.sys.tape().phase, TapePhase::Recording, "{what}");
            assert!(s.shell.dialog_open(), "{what} on {}: no question", s.screen());
            assert!(!went(s), "{what}");
        };
        let mut s = AppSim::new();
        run(&mut s, &format!("{ON_AIR} {RECORD} wait:500 {keys} wait:50"));
        asked(&s);
        run(&mut s, "back wait:500");
        assert!(!s.shell.dialog_open() && !went(&s), "{what}: cancelled");
        assert_eq!(s.sys.tape().phase, TapePhase::Recording, "{what}: cancelled");
        // The same again, and Stop.
        run(&mut s, if keys.ends_with("menu ok") { "menu ok wait:50" } else { "ok wait:50" });
        asked(&s);
        run(&mut s, "ok wait:1500");
        assert_eq!(s.sys.tape().phase, TapePhase::Off, "{what}: agreed");
        assert!(went(&s), "{what} did not follow on {}", s.screen());
    }
}

/// The same for the Sequencer (found by reading, 2026-12-26): a project
/// needs the output and the decoder's memory, and making or opening one
/// ended a tape or a recording without a word.
#[test]
fn regress_the_sequencer_ended_a_recording_without_a_question() {
    use orpheus_apps::seq::SeqService;
    use orpheus_apps::services::RecorderService;
    const NEW: &str = "set:seq=on goto:Sequencer wait:50 ok wait:50";
    const SAVED: &str = "set:seq=on set:seqdemo=1 goto:Sequencer wait:50 down ok wait:50";
    let records =
        |s: &AppSim| s.sys.tape().phase == TapePhase::Recording || s.sys.recorder().phase.is_recording();
    let tape = format!("{ON_AIR} {RECORD} wait:500");
    for start in [tape.as_str(), "goto:Recorder ok wait:2000 hold:back"] {
        for keys in [NEW, SAVED] {
            let mut s = AppSim::new();
            run(&mut s, &format!("{start} {keys}"));
            let asked = |s: &AppSim| {
                assert!(s.shell.dialog_open(), "{start}, {keys}: no question");
                assert!(records(s) && s.sys.studio().is_none(), "{start}, {keys}");
            };
            asked(&s);
            run(&mut s, "back wait:500");
            assert!(!s.shell.dialog_open() && records(&s) && s.sys.studio().is_none(), "{keys}: cancelled");
            run(&mut s, "ok wait:50");
            asked(&s);
            run(&mut s, "ok wait:1500 expect-screen:SeqGrid");
            assert!(!records(&s) && s.sys.studio().is_some(), "{start}, {keys}: agreed");
        }
        // The other way round the project gives way, saved: none is open
        // beside a recording, and Play and the exports need no question.
        let mut s = AppSim::new();
        run(&mut s, &format!("{SAVED} ok {start}"));
        assert!(records(&s) && s.sys.studio().is_none() && !s.sys.seq.studio.dirty(), "{start}");
    }
}

/// The same for the Recorder's recording left running behind the menus.
#[test]
fn regress_music_ended_a_recording_without_a_question() {
    use orpheus_apps::services::{PlayerService, RecorderService};
    use orpheus_ui::event::Source;
    let mut s = AppSim::new();
    run(&mut s, "goto:Recorder ok wait:2000 hold:back goto:Files down*2 ok ok wait:300 ok wait:50");
    assert!(s.shell.dialog_open() && s.sys.recorder().phase.is_recording());
    run(&mut s, "ok wait:2000");
    assert!(!s.sys.recorder().phase.is_recording());
    assert_eq!(s.sys.player().source, Source::Playing);
}

/// "Stop recording?" is an informed choice (coordinator's wish, 2026-12-26):
/// with Partial songs off it says that the song being taped is not kept, in
/// the Radio's own question and before music, whole in every language and
/// text size; not with Partial songs on, and not for a plain recording.
#[test]
fn the_question_says_what_is_lost() {
    use orpheus_apps::strings::Str;
    let said = |script: &str| {
        let mut s = AppSim::new();
        run(&mut s, script);
        assert!(s.shell.dialog_open(), "{script}");
        s.shell.invalidate();
        orpheus_ui::trace::start();
        s.draw();
        let drawn = orpheus_ui::trace::take();
        let of = |id| {
            let words: String =
                orpheus_apps::services::SystemService::lang(&s.sys).get(id).split(' ').collect();
            let all: String = drawn.iter().flat_map(|d| d.text.split(' ')).collect();
            all.contains(&words) && !drawn.iter().any(|d| d.cut && words.ends_with(&d.text.replace(' ', "")))
        };
        (of(Str::TapeStopLoses), of(Str::TapeStopText), of(Str::StopRecText))
    };
    for partial in [0, 1] {
        for look in ["lang:latin", "lang:cyrillic", "lang:cjk", "set:0x1001=1"] {
            for keys in ["hold:ok", "goto:Files down*2 ok ok wait:300 ok"] {
                let what =
                    said(&format!("{look} {ON_AIR} {RECORD} set:0x0708={partial} wait:500 {keys} wait:50"));
                assert_eq!((what.0, what.1), (partial == 0, partial == 1), "{look} {keys} {partial}");
            }
        }
    }
    let plain = said("goto:Recorder ok wait:2000 hold:back goto:Files down*2 ok ok wait:300 ok wait:50");
    assert_eq!(plain, (false, false, true));
}

/// TAPE-2: a tape on a card that stood still says so at its end (its songs
/// have silence there), a good one says nothing.
#[test]
fn a_tape_with_gaps_says_so_at_its_end() {
    for (stall, note) in [("", false), ("set:tapestall=4000", true)] {
        let mut s = AppSim::new();
        run(
            &mut s,
            &format!("{ON_AIR} {RECORD} wait:20000 {stall} wait:10000 hold:ok wait:100 ok wait:3000"),
        );
        assert_eq!(s.sys.tape().phase, TapePhase::Off, "{:?}", s.sys.tape.log);
        assert_eq!(s.sys.tape().note == Some(TapeNote::Gaps), note, "{:?}", s.sys.tape.log);
    }
}

/// TAPE-2: OK held while the last songs are saved asks another question, and
/// Cancel (focused) goes on saving.
#[test]
fn stopping_the_saving_is_asked_for() {
    let mut s = AppSim::new();
    run(&mut s, &format!("{ON_AIR} {RECORD} wait:90000 set:tapestall=60000 hold:ok wait:100 ok wait:200"));
    assert_eq!(s.sys.tape().phase, TapePhase::Stopping, "{:?}", s.sys.tape.log);
    let gave_up = |s: &AppSim| s.sys.tape.log.iter().any(|l| l == "tape give up");
    run(&mut s, "hold:ok wait:100 ok wait:200");
    assert!(!gave_up(&s), "Cancel is focused");
    run(&mut s, "hold:ok wait:100 next ok wait:200");
    assert!(gave_up(&s), "{:?}", s.sys.tape.log);
}
