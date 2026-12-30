//! TXT-1: names typed on the player: Rename… and New folder… in Files. The
//! card work itself is tested in `crates/orpheus-playlist` (every write cut
//! by a power loss).

use orpheus_apps::services::{BrowseService, LibraryService, PlayerService};
use orpheus_sim::AppSim;
use orpheus_sim::keyboard::type_text;
use orpheus_ui::a11y::Desc;
use orpheus_ui::event::Source;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

fn describe(s: &mut AppSim) -> Desc {
    let mut d = Desc::new();
    s.shell.describe(&mut s.sys, &mut d);
    d
}

fn said(s: &mut AppSim) -> String {
    describe(s).focus.map_or(String::new(), |f| f.label.as_str().to_string())
}

/// Menu, then the item called `label`; `false`: there is none.
fn menu(s: &mut AppSim, label: &str) -> bool {
    run(s, "menu");
    for _ in 0..16 {
        if said(s) == label {
            run(s, "ok wait:50");
            return true;
        }
        run(s, "down");
    }
    run(s, "back wait:50");
    false
}

fn go(s: &mut AppSim, name: &str) {
    for _ in 0..40 {
        if said(s) == name {
            return;
        }
        run(s, "down wait:20");
    }
    panic!("no {name}");
}

fn log(s: &AppSim, line: &str) -> bool {
    s.sys.media.log.iter().any(|l| l == line)
}

/// Delete everything (the caret is at the end), then type.
fn retype(s: &mut AppSim, text: &str) {
    for _ in 0..s.sys.media.naming.text().chars().count() {
        run(s, "back");
    }
    run(s, &type_text(text));
}

const FILES: &str = "goto:Files wait:100";

#[test]
fn a_new_folder_and_its_other_name() {
    let mut s = sim(FILES);
    assert!(menu(&mut s, "New folder…"));
    run(&mut s, "expect-screen:Names");
    run(&mut s, &format!("{} hold:ok wait:100 expect-screen:Files", type_text("demo")));
    assert!(log(&s, "made /demo"));
    assert_eq!(said(&mut s), "demo", "the focus goes to it");
    // Taken: the text stays there, and nothing is made.
    assert!(menu(&mut s, "New folder…"));
    run(&mut s, &format!("{} hold:ok wait:100 expect-screen:Names", type_text("Demo")));
    assert!(log(&s, "playlist event 16"));
    assert_eq!(s.sys.media.naming.text(), "Demo");
    run(&mut s, &format!("{} hold:ok wait:100 expect-screen:Files", type_text("s")));
    assert!(log(&s, "made /Demos"));
    // Leaving without a change asks nothing.
    assert!(menu(&mut s, "Rename…"));
    run(&mut s, "expect-screen:Names hold:ok wait:100 expect-screen:Files");
    assert_eq!(said(&mut s), "Demos");
}

#[test]
fn a_song_that_plays_gets_a_name() {
    let mut s = sim(FILES);
    for n in ["Music", "Sigur Rós", "Takk…"] {
        go(&mut s, n);
        run(&mut s, "ok wait:100");
    }
    run(&mut s, "ok wait:200 expect-screen:NowPlaying back wait:100 expect-screen:Files");
    let before = s.sys.listing().count;
    assert_eq!(said(&mut s), "01 Glósóli.mp3");
    assert!(menu(&mut s, "Rename…"));
    assert_eq!((s.sys.media.naming.text(), s.sys.media.naming.ext()), ("01 Glósóli", ".mp3"));
    retype(&mut s, "one");
    // Playlists may name it: a question first; Cancel leaves the text.
    run(&mut s, "hold:ok wait:100 back wait:100 expect-screen:Names");
    assert!(!s.sys.media.log.iter().any(|l| l.starts_with("renamed")));
    assert_eq!(s.sys.media.naming.text(), "one");
    run(&mut s, "hold:ok wait:100 down ok wait:100 expect-screen:Files");
    assert!(log(&s, "renamed /Music/Sigur Rós/Takk…/01 Glósóli.mp3 to /Music/Sigur Rós/Takk…/one.mp3"));
    assert_eq!(s.sys.listing().count, before);
    assert_eq!(said(&mut s), "one.mp3");
    // It plays on, and is the one that plays.
    let p = s.sys.player();
    assert_eq!(p.source, Source::Playing);
    assert_eq!(p.queue_pos, 0);
}

#[test]
fn what_stays_says_why() {
    let mut s = sim(FILES);
    go(&mut s, "Books");
    assert!(menu(&mut s, "Rename…"));
    run(&mut s, "expect-screen:Files");
    assert!(log(&s, "playlist event 12"));
    run(&mut s, "ok wait:50 ok wait:100");
    assert!(menu(&mut s, "Rename…"));
    run(&mut s, "expect-screen:Files");
    assert!(log(&s, "playlist event 11"), "{:?}", s.sys.media.log);
}

#[test]
fn typed_text_is_not_lost_without_a_question() {
    let mut s = sim(FILES);
    assert!(menu(&mut s, "New folder…"));
    run(&mut s, &type_text("ab"));
    // The quick panel over it, and back.
    run(&mut s, "hold:menu wait:100 back wait:100 expect-screen:Names");
    assert_eq!(s.sys.media.naming.text(), "ab");
    // Back with nothing left to delete is Cancel; the question's first
    // button stays.
    run(&mut s, "back*3 wait:100 ok wait:100 expect-screen:Names");
    run(&mut s, "back wait:100 down ok wait:100 expect-screen:Files");
    assert!(!s.sys.media.log.iter().any(|l| l.starts_with("made")));
}

/// Music › Playlists: a list gets another name and keeps the focus; a new
/// one is named as it is made, or gets a number.
#[test]
fn playlists_get_names() {
    let mut s = sim("goto:Music wait:50 down*6 ok wait:100 expect-screen:MusicLibrary down*2");
    assert_eq!(said(&mut s), "Mix");
    assert!(menu(&mut s, "Rename…"));
    run(&mut s, "wait:100 expect-screen:Names");
    assert_eq!((s.sys.media.naming.text(), s.sys.media.naming.ext()), ("Mix", ".m3u8"));
    retype(&mut s, "tape");
    // (No question: nothing finds a list by its name.)
    run(&mut s, "hold:ok wait:100 expect-screen:MusicLibrary");
    assert!(log(&s, "renamed /Music/Mix.m3u8 to /Music/tape.m3u8"), "{:?}", s.sys.media.log);
    assert_eq!(said(&mut s), "tape");
    // A song into a new list, then into one whose first name is taken.
    run(&mut s, "ok wait:100");
    assert!(menu(&mut s, "Add to playlist…"));
    run(&mut s, "wait:100 ok wait:100 expect-screen:Names");
    run(&mut s, &format!("{} hold:ok wait:100 expect-screen:MusicLibrary", type_text("mine")));
    assert!(log(&s, "playlist event 1"));
    assert!(menu(&mut s, "Add to playlist…"));
    run(&mut s, "wait:100 ok wait:100");
    run(&mut s, &format!("{} hold:ok wait:100 expect-screen:Names", type_text("Mine")));
    assert!(log(&s, "playlist event 16"));
    run(&mut s, &format!("{} hold:ok wait:100 expect-screen:MusicLibrary", type_text("s")));
    // And one without a name.
    assert!(menu(&mut s, "Add to playlist…"));
    run(&mut s, "wait:100 ok wait:100 hold:ok wait:100 expect-screen:MusicLibrary back wait:100");
    let names: Vec<_> =
        (0..s.sys.lib_listing().count).map(|i| s.sys.lib_row(i).unwrap().name.to_string()).collect();
    assert_eq!(names, ["mine", "Mines", "Playlist 1", "tape"]);
    assert_eq!(said(&mut s), "tape");
}

/// The recorder writes into a folder it opened by name.
#[test]
fn not_while_it_records() {
    let mut s = sim("goto:Recorder wait:100 ok wait:500 goto:Files wait:100");
    let was = s.sys.media.log.len();
    assert!(menu(&mut s, "Rename…"));
    run(&mut s, "expect-screen:Files");
    assert_eq!(s.sys.media.log.len(), was, "the card was not asked");
}

/// GAPS-1: a song renamed while its words are open: they are looked for by
/// the new name (its entry may still be the same one), and the renamed
/// `.lrc` is found again.
#[test]
fn lyrics_go_by_the_new_name() {
    use orpheus_apps::lyrics::Kind;
    let mut s = sim("set:0x0d03=2 set:queue=lyrics set:track=1 goto:NowPlaying wait:200");
    let kind = |s: &AppSim| {
        s.sys.lyrics().map(|v| (v.head.kind, s.sys.track().is_some_and(|t| t.file == v.head.file)))
    };
    assert_eq!(kind(&s), Some((Kind::Timed, true)));
    let mut rename = |file: &str| {
        run(&mut s, "goto:Files wait:100");
        for n in ["Music", "Lyrics"] {
            go(&mut s, n);
            run(&mut s, "ok wait:100");
        }
        go(&mut s, file);
        assert!(menu(&mut s, "Rename…"), "{file}");
        retype(&mut s, "two");
        run(&mut s, "hold:ok wait:100");
        if s.shell.dialog_open() {
            run(&mut s, "down ok wait:100");
        }
        run(&mut s, "expect-screen:Files goto:NowPlaying wait:300");
        assert_eq!(s.sys.player().source, Source::Playing);
        kind(&s)
    };
    assert_eq!(rename("02 Long story.mp3"), Some((Kind::None, true)));
    assert_eq!(rename("02 Long story.lrc"), Some((Kind::Timed, true)));
}
