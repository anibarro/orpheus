//! Read aloud (BOOK-3, 05 §7.15) in the Books app over the simulator's card
//! and speech: started from the menus, the sentence marked, the pages
//! following, its keys (also locked and dark), the screen reader's speech
//! and the music beside it, the sleep timer, stop and resume at the
//! sentence, the language, and the differential tests of its settings
//! (07 §5.12). The text itself: `crates/orpheus-books/tests/aloud.rs`.

use orpheus_apps::books::BooksService;
use orpheus_apps::services::PlayerService;
use orpheus_books::aloud::{Sleep, State};
use orpheus_books::layout::{self, Mark};
use orpheus_fs::OpenMode;
use orpheus_fs::host::block_on;
use orpheus_sim::AppSim;
use orpheus_sim::speech::{Said, SimSpeech};
use orpheus_ui::event::Source;

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

const LIB: &str = "set:books=on goto:Books wait:50 expect-screen:Books";

/// The book of library row `row` open, being read aloud for 200 ms.
fn read(row: usize) -> String {
    format!("{LIB} down*{row} ok wait:50 expect-screen:Reader menu up ok wait:200 expect-screen:Reader")
}

fn voice(s: &AppSim) -> &SimSpeech {
    &s.a11y.as_ref().unwrap().speech
}

fn state(s: &AppSim) -> State {
    s.sys.reading().state()
}

fn sentence(s: &AppSim) -> (u32, u32) {
    s.sys.reading().sentence().expect("a sentence")
}

/// The place of the word being spoken.
fn word(s: &AppSim) -> u32 {
    voice(s).read_at().expect("a word")
}

/// The word at place `w` begins the sentence at `at` (which starts with the
/// stream's paragraph and style bytes).
fn begins(w: u32, at: u32) -> bool {
    (at..at + 4).contains(&w)
}

/// The first and the last+1 place of the page shown.
fn page(s: &AppSim) -> (u32, u32) {
    let b = &s.sys.books().book;
    let (base, w, at_end) = b.window().unwrap();
    let face = orpheus_apps::books::Face::of(&s.sys);
    let p = orpheus_apps::books::params(&s.sys);
    let i = layout::page(w, base, at_end, b.top, b.skip, p, &face, &mut |_, _| {});
    (b.top.offset, i.next.map_or(u32::MAX, |m: Mark| m.offset))
}

/// The sentence and the page are those of the word being heard.
fn follows(s: &AppSim) {
    let (w, st, pg) = (word(s), sentence(s), page(s));
    assert!(st.0 <= w && w < st.1, "word {w} in the sentence {st:?}");
    assert!(pg.0 <= w && w < pg.1, "word {w} on the page {pg:?}");
}

/// Five minutes of a book at 4×: every word once and in order, the
/// sentence and the page always the ones heard, never late, the page
/// numbers going up by one.
#[test]
fn reads_on_and_the_pages_follow() {
    let mut s = sim(&format!("set:0x1005=16 {}", read(1)));
    let mut pages = vec![s.sys.books().book.page_no.unwrap()];
    for _ in 0..600 {
        run(&mut s, "wait:500");
        if state(&s) == State::Off {
            break;
        }
        follows(&s);
        let p = s.sys.books().book.page_no;
        if let Some(p) = p
            && Some(&p) != pages.last()
        {
            pages.push(p);
        }
    }
    assert!(pages.len() > 5 && pages.windows(2).all(|w| w[1] == w[0] + 1), "{pages:?}");
    let v = voice(&s);
    assert!(v.read_words.windows(2).all(|w| w[0].1 < w[1].1), "every word once, in order");
    assert_eq!(v.read_late, 0, "the text is always there in time");
    assert_eq!(v.log.iter().filter(|l| matches!(l, Said::Read(..))).count(), 1, "one text, no joins");
}

/// OK pauses and goes on at the sentence; Next, Prev, Down and Up move by
/// sentences and paragraphs, held Next and Prev by chapters; Back stops,
/// the book stays open; Back again closes it.
#[test]
fn keys() {
    let mut s = sim(&format!("{} wait:4000", read(1)));
    let (at, end) = sentence(&s);
    run(&mut s, "ok wait:300");
    assert_eq!(state(&s), State::Paused);
    let n = voice(&s).read_words.len();
    run(&mut s, "wait:3000");
    assert_eq!(voice(&s).read_words.len(), n, "silent");
    run(&mut s, "ok wait:300");
    assert_eq!((state(&s), sentence(&s)), (State::Reading, (at, end)));
    assert!(begins(voice(&s).read_words[n].1, at), "from its start");
    run(&mut s, "next wait:300");
    assert_eq!(sentence(&s).0, end);
    run(&mut s, "prev wait:300");
    assert_eq!(sentence(&s).0, at);
    run(&mut s, "down wait:300");
    let para = sentence(&s).0;
    assert!(para > at);
    follows(&s);
    run(&mut s, "down wait:300 up wait:300");
    assert_eq!(sentence(&s).0, para);
    run(&mut s, "hold:ok wait:50 expect-screen:BookMenu back wait:50 expect-screen:Reader");
    assert_eq!(state(&s), State::Reading, "the menu does not stop it");
    run(&mut s, "back wait:300 expect-screen:Reader");
    assert_eq!(state(&s), State::Off);
    run(&mut s, "back wait:50 expect-screen:Books");
    // Alice has chapters.
    let mut s = sim(&format!("{} wait:1000", read(0)));
    let title = sentence(&s).0;
    run(&mut s, "hold:next wait:500");
    let one = sentence(&s).0;
    run(&mut s, "hold:next wait:500");
    let two = sentence(&s).0;
    assert!(title < one && one < two, "{title} {one} {two}");
    follows(&s);
    // Back to this chapter's start, then to the one before.
    run(&mut s, "wait:2000 hold:prev wait:300");
    assert_eq!(sentence(&s).0, two);
    run(&mut s, "hold:prev wait:300");
    assert_eq!(sentence(&s).0, one);
}

/// Locked and dark: reading goes on; OK, Next and Prev are the reader's.
#[test]
fn locked_and_dark() {
    let mut s = sim(&format!("set:0x0404=2 {} power wait:3000", read(1)));
    assert!(!s.shell.gate.screen_on && s.shell.gate.locked);
    assert_eq!(state(&s), State::Reading);
    follows(&s);
    let end = sentence(&s).1;
    run(&mut s, "next wait:300");
    assert_eq!(sentence(&s).0, end);
    run(&mut s, "ok wait:300");
    assert_eq!(state(&s), State::Paused);
    run(&mut s, "ok wait:300");
    assert_eq!(state(&s), State::Reading);
    run(&mut s, "wait:20000");
    follows(&s);
    assert!(!s.shell.gate.screen_on);
}

/// Stopped (Back, and leaving for Home), the book closed and opened again:
/// it goes on at the sentence it stopped in.
#[test]
fn resumes_at_the_sentence() {
    let mut s = sim(&format!("{} next wait:9000", read(1)));
    let (at, _) = sentence(&s);
    assert!(at > 0);
    run(&mut s, "back wait:200 back wait:200 expect-screen:Books ok wait:200 menu up ok wait:300");
    assert_eq!((state(&s), sentence(&s).0), (State::Reading, at));
    run(&mut s, "wait:9000");
    let (at, _) = sentence(&s);
    run(&mut s, "hold:back wait:300 expect-screen:Home");
    assert_eq!(state(&s), State::Off, "leaving the app stops it");
    let n = voice(&s).read_words.len();
    run(&mut s, "wait:1000 goto:Books wait:50 down ok wait:200 menu up ok wait:300");
    assert_eq!(sentence(&s).0, at);
    assert!(begins(voice(&s).read_words[n].1, at), "from its first word");
}

/// A book in another language is not read (D-14: English only).
#[test]
fn only_english() {
    for row in [4, 5, 6] {
        let s = sim(&read(row));
        assert_eq!(state(&s), State::Off, "row {row}");
        assert!(voice(&s).read_words.is_empty());
    }
}

/// The screen reader speaks over the book; then the sentence is read again
/// from its start. The pages that turn are not announced.
#[test]
fn beside_the_screen_reader() {
    let mut s = sim(&format!("set:0x1004=1 {} wait:12000", read(1)));
    assert_eq!(state(&s), State::Reading);
    let before = voice(&s).texts().len();
    run(&mut s, "wait:30000");
    follows(&s);
    assert_eq!(voice(&s).texts().len(), before, "{:?}", voice(&s).texts());
    let (at, end) = sentence(&s);
    let n = voice(&s).read_words.len();
    run(&mut s, "vol+ wait:300");
    assert!(voice(&s).last().unwrap().starts_with("Volume"), "{:?}", voice(&s).last());
    assert_eq!(voice(&s).read_words.len(), n, "the book is silent under the volume");
    run(&mut s, "wait:3000");
    assert!(begins(voice(&s).read_words[n].1, at), "the sentence again ({at}..{end})");
    follows(&s);
}

/// Music while speaking (Settings › Accessibility) holds for the book:
/// lowered under it, or paused until it stops; left alone.
#[test]
fn beside_music() {
    let play = "set:queue=takk set:track=1 set:playing=1";
    let mut s = sim(&format!("{play} {} wait:4000", read(1)));
    assert!(voice(&s).ducked > 0, "lowered");
    assert_eq!(s.sys.media.state().source, Source::Playing);
    let mut s2 = sim(&format!("set:0x100D=1 {play} {} wait:4000", read(1)));
    assert_eq!(s2.sys.media.state().source, Source::Paused, "paused while it reads");
    run(&mut s2, "wait:9000");
    assert_eq!(s2.sys.media.state().source, Source::Paused, "also between sentences");
    run(&mut s2, "ok wait:1500");
    assert_eq!(s2.sys.media.state().source, Source::Playing, "back when it pauses");
    run(&mut s, "ok wait:500");
    assert_eq!((state(&s), s.sys.media.state().source), (State::Paused, Source::Playing));
}

/// Now Playing › Levels shows the music (AU-6, merged with BOOK-3): the bars
/// go on under a book that is read over it, and are at rest while the music
/// waits for the book, although the player speaks.
#[test]
fn levels_beside_a_book() {
    let bars = |s: &AppSim| {
        let l = PlayerService::levels(&s.sys);
        l.peak.iter().chain(&l.bands).map(|&x| u32::from(x)).sum::<u32>()
    };
    let play = "set:queue=takk set:track=1 set:playing=1";
    let s = sim(&format!("{play} {} wait:4000", read(1)));
    assert_eq!((state(&s), s.sys.media.state().source), (State::Reading, Source::Playing));
    assert!(bars(&s) > 0, "the music under the book");
    let mut s = sim(&format!("set:0x100D=1 {play} {} wait:4000", read(1)));
    assert_eq!((state(&s), s.sys.media.state().source), (State::Reading, Source::Paused));
    assert_eq!(bars(&s), 0, "the music waits");
    run(&mut s, "ok wait:1500");
    assert!(bars(&s) > 0, "the music is back");
}

/// The sleep timer pauses the book and the music, keeps the sentence and
/// goes back to Off. (Its minutes: `orpheus-books`' tests.)
#[test]
fn sleep_timer() {
    let play = "set:queue=takk set:track=1 set:playing=1";
    let mut s = sim(&format!("{play} set:0x0402=2 {} wait:1000", read(1)));
    assert!(matches!(s.sys.reading().sleep(), Sleep::After(ms) if (1_795_000..1_800_000).contains(&ms)));
    s.sys.reading.aloud.set_sleep(Sleep::After(5000));
    run(&mut s, "wait:4000");
    assert_eq!(state(&s), State::Reading);
    run(&mut s, "wait:2500");
    assert_eq!(state(&s), State::Paused);
    assert_eq!(s.sys.settings.get(orpheus_apps::settings::id::SLEEP_TIMER), 0);
    assert_eq!(s.sys.media.state().source, Source::Paused);
    // End of track: the chapter's end.
    let mut s = sim(&format!("set:0x0402=6 set:0x1005=40 {}", read(3)));
    assert_eq!(s.sys.reading().sleep(), Sleep::Chapter);
    run(&mut s, "wait:120000");
    assert_eq!(state(&s), State::Paused);
}

/// The gate's fuzzers on 273fbd11, 2026-12-31: a text with nothing to speak
/// in it was never over. Read from a book's last paragraph on, "* * *" or
/// "♪ ♪", the reading stayed on for good, silent, the music lowered under it.
#[test]
fn regress_a_reading_from_a_last_page_without_a_word_was_never_over() {
    for last in ["\\* \\* \\*", "♪ ♪ ♪", "日本語。"] {
        let mut s = sim("set:queue=takk set:track=1 set:playing=1 set:books=on");
        let vol = s.sys.media.volume();
        let _ = block_on(vol.create_dir("/Books"));
        let mut f = block_on(vol.open("/Books/tune.md", OpenMode::Truncate)).unwrap();
        let text = format!("# AAA Tune\n\nThey sang it all the way home.\n\n{last}\n");
        block_on(vol.write(&mut f, text.as_bytes())).unwrap();
        block_on(vol.close(f)).unwrap();
        run(&mut s, "goto:Books wait:50 expect-screen:Books");
        let lib = &s.sys.books().lib;
        let row = (0..lib.count).find(|&i| lib.row(i).is_some_and(|r| r.title.as_str() == "AAA Tune"));
        let row = row.unwrap_or_else(|| panic!("{} books, not listed", lib.count));
        run(&mut s, &format!("down*{row} ok wait:50 expect-screen:Reader menu up ok wait:300"));
        assert_eq!(state(&s), State::Reading, "{last}");
        // To the last paragraph.
        run(&mut s, "next wait:100 next wait:1500");
        assert_eq!(state(&s), State::Off, "{last}: read to the book's end");
        assert!(!voice(&s).busy(), "{last}: the voice is at rest");
        assert_eq!(voice(&s).read_status().0, 3);
    }
}

/// The radio stops for the book, as it does for music.
#[test]
fn the_radio_stops() {
    let s = sim(&format!("goto:Radio wait:3000 {} wait:1000", read(1)));
    assert!(!s.sys.radio.info().phase.is_on());
    assert_eq!(state(&s), State::Reading);
    assert!(!voice(&s).read_words.is_empty());
}

/// Regression (2026-12-25, merge of JACK-1 and BOOK-3, built apart): the
/// signal generator and the book had the jack at the same time. A book
/// being started ends the generator ...
#[test]
fn regress_the_generator_stops_for_the_book() {
    let mut s = sim("set:jack=on set:0x121D=1 goto:JackTools ok wait:50 expect-screen:Generator ok wait:200");
    assert!(s.sys.jack.on());
    run(&mut s, &format!("{} wait:1000", read(1)));
    assert!(!s.sys.jack.on());
    assert_eq!(state(&s), State::Reading);
    assert!(!voice(&s).read_words.is_empty());
}

/// ... and the generator, started while a book is read, holds the reading
/// until it ends.
#[test]
fn regress_the_book_waits_for_the_generator() {
    let mut s = sim(&format!("set:jack=on set:0x121D=1 {} wait:3000", read(1)));
    let before = word(&s);
    run(&mut s, "goto:JackTools ok wait:50 expect-screen:Generator ok wait:3000");
    assert!(s.sys.jack.on());
    let at = voice(&s).read_words.len();
    run(&mut s, "wait:3000");
    assert_eq!(voice(&s).read_words.len(), at, "words spoken over the generator (from {before})");
}

mod settings_effects {
    use super::*;

    /// How far the reading came in ten seconds, and its audio.
    fn heard(script: &str) -> (u32, u64) {
        let s = sim(&format!("{script} {} wait:10000", read(1)));
        (word(&s), voice(&s).audio_hash())
    }

    /// Speech rate (reading): its own; 0 follows the screen reader's.
    #[test]
    fn speed() {
        let (normal, h) = heard("wait:1");
        let (fast, _) = heard("set:0x0f08=8");
        assert!(fast > normal * 3 / 2, "{fast} against {normal}");
        assert_eq!(heard("set:0x0f08=4"), (normal, h), "1x is the default");
        assert_eq!(heard("set:0x1005=8").0, fast, "the screen reader's, unless set");
        assert_eq!(heard("set:0x1005=8 set:0x0f08=4"), (normal, h));
        // Not the screen reader's speech.
        let said = |x: &str| {
            let s = sim(&format!("{x} set:0x1004=1 goto:Settings wait:4000"));
            voice(&s).audio_hash()
        };
        assert_eq!(said("set:0x0f08=8"), said("wait:1"));
        // Changed while it reads: from the next word on.
        let mut s = sim(&format!("{} wait:3000 set:0x0f08=40 wait:3000", read(1)));
        assert!(word(&s) > normal, "{} at 10x after 3 s, {normal} in 10 s", word(&s));
        run(&mut s, "wait:100");
        follows(&s);
    }

    #[test]
    fn voice_of_its_own() {
        let (place, neutral) = heard("wait:1");
        for v in 2..=3 {
            let (p, h) = heard(&format!("set:0x0f09={v}"));
            assert!(h != neutral && p == place, "voice {v}: another sound, the same words");
        }
        assert_eq!(heard("set:0x0f09=1").1, neutral);
        assert_eq!(heard("set:0x1006=2").1, heard("set:0x0f09=3").1, "the screen reader's, unless set");
        assert_eq!(heard("set:0x1006=2 set:0x0f09=1").1, neutral);
    }

    /// The reader menu's last rows: Read aloud (Stop reading while it is
    /// on), Speech rate and Voice with their values.
    #[test]
    fn menu_shows_them() {
        let menu = |x: &str| {
            let s =
                sim(&format!("{x} {LIB} down ok wait:50 ok wait:50 expect-screen:BookMenu up*2 wait:500"));
            s.fb.clone()
        };
        let plain = menu("wait:1");
        assert!(menu("set:0x0f08=6") != plain);
        assert!(menu("set:0x0f09=2") != plain);
        assert!(menu("set:0x0f08=6") != menu("set:0x0f08=40"));
        let open = format!("{LIB} down ok wait:50 ok wait:50 up*3");
        let s =
            sim(&format!("{open} ok wait:50 expect-screen:Slider next*4 ok wait:50 expect-screen:BookMenu"));
        assert_eq!(s.sys.settings.get(orpheus_apps::read_aloud::id::SPEED), 4);
        let s = sim(&format!("{open} down ok wait:50 expect-screen:Choice down ok wait:50"));
        assert_eq!(s.sys.settings.get(orpheus_apps::read_aloud::id::VOICE), 1);
        let s = sim(&format!("{open} up ok wait:300 expect-screen:Reader"));
        assert_eq!(state(&s), State::Reading, "Read aloud is the row above them");
        let s = sim(&format!("{open} up ok wait:300 hold:ok wait:50 up*4 ok wait:300 expect-screen:Reader"));
        assert_eq!(state(&s), State::Off, "Stop reading");
    }
}

/// Playlist work and Delete file… while a book is read aloud over music:
/// the reading goes on, also when the song that plays is deleted.
#[test]
fn lists_and_deletes_beside_the_reading() {
    use orpheus_apps::services::{BrowseService, FileOp, Pick, PlayerCmd, PlayerService, playlist};
    let mut s = sim("set:queue=album goto:NowPlaying wait:100");
    run(&mut s, &format!("back {}", read(1)));
    let on = |s: &mut AppSim| {
        let w = word(s);
        run(s, "wait:3000");
        assert_eq!(state(s), State::Reading);
        assert!(word(s) > w, "the reading goes on");
        follows(s);
    };
    on(&mut s);
    let song = s.sys.track().expect("a song").file;
    s.sys.command(PlayerCmd::Hold(Pick::Queue));
    s.sys.command(PlayerCmd::AddTo(playlist::NEW));
    on(&mut s);
    assert!(s.sys.file_op(FileOp::Delete(song)));
    on(&mut s);
    assert_ne!(s.sys.track().expect("the next song").file, song);
}
