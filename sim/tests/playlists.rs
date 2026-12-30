//! Playlists on the screens (UI-4b, 05 §7.1): the lists found on the card,
//! Favourites, Queue, the chooser, the queue entries of the menus on
//! containers, a CUE sheet as separate tracks. The card work itself is
//! tested in `crates/orpheus-playlist` (every write cut by a power loss).

use orpheus_apps::services::{
    BrowseService, FileOp, LibList, LibraryService, Pick, PlayerCmd, PlayerService, playlist, playlist_event,
};
use orpheus_sim::AppSim;

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

/// The rows of the listing; a missing entry in brackets.
fn rows(s: &AppSim) -> Vec<String> {
    (0..s.sys.lib_listing().count)
        .map(|i| {
            let r = s.sys.lib_row(i).expect("row");
            if r.missing { format!("[{}]", r.name) } else { r.name.to_string() }
        })
        .collect()
}

fn queue(s: &AppSim) -> Vec<String> {
    s.sys.media.queue_titles()
}

fn happened(s: &AppSim, event: u32) -> usize {
    let want = format!("playlist event {event}");
    s.sys.media.log.iter().filter(|l| **l == want).count()
}

/// Music › Playlists (no library built: "Building library…" is row 1).
const LISTS: &str = "set:playlists=demo ok down*6 ok wait:100 expect-screen:MusicLibrary";
/// The same with a library.
const LISTS_READY: &str =
    "set:playlists=demo set:library=ready ok down*5 ok wait:100 expect-screen:MusicLibrary";
const TAKK: [&str; 3] = ["Glósóli", "Hoppípolla", "Með blóðnasir"];

#[test]
fn lists_need_no_library() {
    for open in [LISTS, LISTS_READY] {
        let s = sim(open);
        // Found by name, a CUE sheet is not one of them.
        assert_eq!(rows(&s), ["Latin", "Mix", "Road trip", "Streams"]);
    }
}

#[test]
fn missing_entries_are_shown_and_passed_over() {
    let mut s = sim(&format!("{LISTS} down*4 ok wait:100"));
    assert_eq!(rows(&s), ["First of all", "[Gone]", "02 Пачка сигарет", "[radio.example]", "02 Hoppípolla"]);
    // A missing one does not play.
    run(&mut s, "down ok wait:50 expect-screen:MusicLibrary");
    assert_eq!(s.sys.player().queue_len, 0);
    // The third one plays; the queue is the list without what is missing.
    run(&mut s, "down ok wait:100 expect-screen:NowPlaying");
    assert_eq!(queue(&s), ["Glósóli", "Пачка сигарет", "Hoppípolla"]);
    assert_eq!(s.sys.player().queue_pos, 1);
}

#[test]
fn old_lists_are_read_in_the_tag_code_page() {
    // Windows-1252 names, backslashes, a path from the card's root.
    let s = sim(&format!("{LISTS} down*2 ok wait:100"));
    assert_eq!(rows(&s), ["01 Glósóli", "03 Með blóðnasir"]);
}

#[test]
fn favourites_are_kept_once() {
    // Now Playing › menu › Add to Favourites (row 2), twice.
    let mut s = sim("set:queue=takk goto:NowPlaying wait:100 menu down*2 ok wait:50");
    assert_eq!(happened(&s, playlist_event::FAVOURITE), 1);
    run(&mut s, "menu down*2 ok wait:50");
    assert_eq!(happened(&s, playlist_event::ALREADY), 1);
    run(&mut s, "back back goto:Music wait:50 down*7 ok wait:100 expect-screen:MusicLibrary ok wait:100");
    assert_eq!(rows(&s), ["01 Glósóli"]);
    // Removed again from its menu (the last row).
    run(&mut s, "menu up ok wait:100");
    assert_eq!(happened(&s, playlist_event::REMOVED), 1);
    assert!(rows(&s).is_empty());
}

#[test]
fn a_new_list_and_an_old_one_take_tracks() {
    // Files › Music › Sigur Rós › Takk…: Add to playlist… on a file.
    let mut s = sim("next ok down*2 ok down*2 ok ok wait:100 expect-screen:Files");
    assert_eq!(s.sys.entry(0).unwrap().name, "01 Glósóli.mp3");
    run(&mut s, "menu down*4 ok wait:100 expect-screen:MusicLibrary");
    // New playlist, Favourites, Mix.
    assert_eq!(rows(&s), ["Mix"]);
    // No name typed: it gets a number.
    run(&mut s, "ok wait:100 expect-screen:Names hold:ok wait:100 expect-screen:Files");
    assert_eq!(happened(&s, playlist_event::ADDED), 1);
    // (Row 1 is the first song's lyrics.)
    run(&mut s, "down*2 menu down*4 ok wait:100");
    assert_eq!(rows(&s), ["Mix", "Playlist 1"]);
    run(&mut s, "down*3 ok wait:100 expect-screen:Files back*3 back goto:Music wait:50 down*6 ok wait:100");
    run(&mut s, "down*3 ok wait:100");
    assert_eq!(rows(&s), ["01 Glósóli", "02 Hoppípolla"]);
}

#[test]
fn containers_join_the_queue() {
    // Artists › Sigur Rós (row 2 of Artists): Play next, then Add to queue
    // of the playlist Mix.
    let mut s = sim("set:library=ready set:queue=kino goto:Music wait:50 down*2 ok wait:100");
    let row =
        (0..s.sys.lib_listing().count).find(|i| s.sys.lib_row(*i).unwrap().name == "Sigur Rós").unwrap();
    run(
        &mut s,
        &format!("{} menu down*2 ok wait:50", if row == 0 { String::new() } else { format!("down*{row}") }),
    );
    let mut want = vec!["Звезда по имени Солнце".to_string()];
    want.extend(TAKK.map(String::from));
    want.extend(["Пачка сигарет", "Апрель"].map(String::from));
    assert_eq!(queue(&s), want);
    run(&mut s, "back goto:Music wait:50 down*6 ok wait:100 down*2 menu down*3 ok wait:50");
    want.push("Hoppípolla".into());
    assert_eq!(queue(&s), want);
    assert_eq!(s.sys.player().queue_pos, 0);
}

#[test]
fn an_artists_albums_end_in_all_songs() {
    let open = |setup: &str| {
        let mut s = sim(&format!("{setup} set:library=ready ok down ok wait:100"));
        let artists = s.sys.lib_listing().count;
        let row = (0..artists).find(|i| s.sys.lib_row(*i).unwrap().name == "Sigur Rós").unwrap();
        assert!(row > 0);
        run(&mut s, &format!("down*{row} ok wait:100"));
        s
    };
    // One album: no such row, OK on the last one opens it.
    let mut s = open("");
    run(&mut s, "down*5 ok wait:100");
    assert_eq!(rows(&s), TAKK);
    // Two: the row below them.
    let mut s = open("set:playlists=demo");
    assert_eq!(rows(&s), ["( )", "Takk…"]);
    run(&mut s, "down*5 ok wait:100");
    assert_eq!(rows(&s), ["Vaka", TAKK[0], TAKK[1], TAKK[2]]);
    // Its menu takes them all.
    run(&mut s, "back wait:100 menu down*3 ok wait:50");
    assert_eq!(queue(&s).len(), 4);
}

#[test]
fn queue_opens_up_next() {
    let mut s = sim(&format!("{LISTS} down ok wait:50 expect-screen:MusicLibrary"));
    run(&mut s, "set:queue=takk ok wait:100 expect-screen:NowPlaying down*2 ok wait:50");
    assert_eq!(s.sys.player().queue_pos, 2, "OK jumps in Up next");
    // The view last used stays the setting's.
    assert_eq!(s.sys.settings.get(orpheus_apps::settings::id::NP_VIEW), 0);
}

#[test]
fn a_cue_sheet_is_separate_tracks() {
    // Files › Music: the sheet is the last entry.
    let mut s =
        sim("set:playlists=demo next ok down*2 ok wait:100 up ok wait:100 expect-screen:MusicLibrary");
    assert_eq!(rows(&s), ["Opening", "Second half"]);
    run(&mut s, "down ok wait:20 expect-screen:NowPlaying");
    assert_eq!(s.sys.player().queue_len, 1, "one file");
    let at = s.sys.player().position_ms;
    assert!((60_000..61_000).contains(&at), "{at}");
}

/// What the log says was deleted.
fn deleted(s: &AppSim) -> Vec<String> {
    s.sys.media.log.iter().filter_map(|l| l.strip_prefix("deleted ")).map(str::to_string).collect()
}

/// Now Playing's Delete file… question, on the album's first song.
fn ask_in_now_playing() -> AppSim {
    let s = sim("set:queue=album goto:NowPlaying wait:100 menu down*10 ok wait:50");
    assert!(deleted(&s).is_empty());
    s
}

#[test]
fn delete_in_now_playing_skips_one_song() {
    let mut s = ask_in_now_playing();
    let file = s.sys.track().expect("a song").path.to_string();
    run(&mut s, "next ok wait:100");
    assert_eq!(deleted(&s), [file]);
    assert_eq!(s.sys.player().queue_pos, 1);
}

/// Regression (2026-12-25, found by reading, UI-4b): Now Playing's Delete
/// file… asked about the song that played and then deleted the one that
/// played at the answer. When a song ended while the question was open, the
/// next one was deleted, which nobody had chosen.
#[test]
fn regress_delete_takes_the_song_the_question_named() {
    let mut s = ask_in_now_playing();
    let file = s.sys.track().expect("a song").path.to_string();
    s.sys.command(PlayerCmd::Next);
    run(&mut s, "wait:50");
    assert_ne!(s.sys.track().expect("a song").path, file);
    run(&mut s, "next ok wait:100");
    assert_eq!(deleted(&s), [file]);
    // The song that plays now is left alone.
    assert_eq!(s.sys.player().queue_pos, 1);
}

/// Regression (2026-12-25, found by reading, UI-4b): the same in Files,
/// where the listing can change (sorted, a file gone) under the question.
#[test]
fn regress_delete_in_files_takes_the_file_the_question_named() {
    let mut s = sim("next ok down*2 ok down*2 ok ok wait:100 down*2 menu down*7 ok wait:50");
    let (first, asked) = (s.sys.entry(0).expect("a file"), s.sys.entry(2).expect("a file"));
    let (above, name) = (first.file, asked.name.to_string());
    assert!(s.sys.file_op(FileOp::Delete(above)));
    run(&mut s, "wait:50 next ok wait:100");
    let gone = deleted(&s);
    assert_eq!(gone.len(), 2);
    assert!(gone[1].ends_with(&format!("/{name}")), "{gone:?}, asked about {name}");
}

/// The formats that came with the merge (WavPack, Monkey's Audio) are music
/// like the others: in a playlist, under a CUE sheet, for Add to queue and
/// Delete file….
#[test]
fn wavpack_and_ape_files_are_tracks() {
    let mut s = AppSim::new();
    let m = &mut s.sys.media;
    for f in ["01 Wave.wv", "02 Monkey.APE", "disc.ape"] {
        m.put_file(&format!("/Music/Lossless/{f}"), b"");
    }
    m.put_file("/Playlists/Aaa.m3u8", b"../Music/Lossless/02 monkey.ape\n../Music/Lossless/01 Wave.wv\n");
    m.put_file(
        "/Music/Lossless/disc.cue",
        b"FILE \"disc.ape\" WAVE\nTRACK 01 AUDIO\nTITLE \"A\"\nINDEX 01 00:00:00\n\
          TRACK 02 AUDIO\nTITLE \"B\"\nINDEX 01 01:00:00\n",
    );
    let file = |s: &AppSim, p: &str| s.sys.media.file_ref(&format!("/Music/Lossless/{p}")).expect("a file");
    run(&mut s, "ok down*6 ok wait:100 expect-screen:MusicLibrary down*2 ok wait:100");
    assert_eq!(rows(&s), ["02 monkey", "01 Wave"]);
    run(&mut s, "down ok wait:100 expect-screen:NowPlaying");
    assert_eq!((queue(&s), s.sys.player().queue_pos), (vec!["02 Monkey".into(), "01 Wave".into()], 1));
    // The folder's three files behind them, one of them alone.
    let dir = s.sys.media.file_ref("/Music/Lossless").expect("the folder");
    s.sys.command(PlayerCmd::Enqueue { pick: Pick::Folder(dir), next: false });
    let wave = file(&s, "01 Wave.wv");
    s.sys.command(PlayerCmd::Enqueue { pick: Pick::File(wave), next: false });
    let q = queue(&s);
    assert_eq!(q.len(), 6);
    assert_eq!(q[5], "01 Wave");
    assert_eq!(q[2..5].iter().filter(|t| *t == "02 Monkey" || *t == "disc" || *t == "01 Wave").count(), 3);
    // The sheet's second track is a place in the image.
    let sheet = file(&s, "disc.cue");
    s.sys.command(PlayerCmd::OpenList(sheet));
    s.sys.command(PlayerCmd::PlayLib {
        list: LibList::Playlist(playlist::OPENED),
        start: Some(1),
        shuffle: false,
    });
    assert_eq!((queue(&s), s.sys.player().position_ms), (vec!["disc".into()], 60_000));
    // Deleted, it is missing in the list.
    assert!(s.sys.file_op(FileOp::Delete(wave)));
    assert_eq!(deleted(&s), ["/Music/Lossless/01 Wave.wv"]);
    s.sys.lib_open(LibList::Playlists);
    let id = s.sys.lib_row(0).expect("Aaa").id;
    s.sys.lib_open(LibList::Playlist(id));
    assert_eq!(rows(&s), ["02 monkey", "[01 Wave]"]);
}

/// A file the player skips ("APE level too high") does not hide what a
/// playlist's work says, nor the other way round, and the list plays on.
#[test]
fn a_skipped_file_and_a_list_both_have_their_say() {
    let mut s = sim("set:queue=takk goto:NowPlaying wait:100 menu down*2 ok wait:50");
    let n = happened(&s, playlist_event::FAVOURITE);
    run(&mut s, "set:skipped=ape-level wait:50 menu down*2 ok wait:50 expect-screen:NowPlaying");
    assert_eq!((n, happened(&s, playlist_event::ALREADY)), (1, 1));
    assert_eq!(queue(&s).len(), 3);
}
