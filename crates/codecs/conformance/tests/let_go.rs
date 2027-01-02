//! A paused song gives its memory to a book and plays on where it was (05
//! §7.15): the real player, the real decoders, a real EPUB and one piece of
//! memory for the decoder and for the book's scratch, as on the player.

use orpheus_audio::{ContainerInfo, SeekStep};
use orpheus_books::files::{self, CACHE_DIR, NormHeader};
use orpheus_books::layout::{Metrics, Params};
use orpheus_books::shelf::{Books, LibPhase, Phase, Req, Scope};
use orpheus_codec_conformance::drive::{self, Cfg, Next};
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, Volume};
use orpheus_midi::{MidiPlayer, Options, SliceSource};
use orpheus_player::{Action, Actions, Command, Config, Event, Key, Player, PlayerStore, State, TrackRef};

const DEMO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sim/web/demo/card");
/// The decoder arena (`orpheus_audio::pool`).
const ARENA: usize = 64 * 1024;

struct NoStore;
impl PlayerStore for NoStore {
    fn write(&mut self, _: Key, _: &[u8]) {}
    fn read(&mut self, _: Key, _: &mut [u8]) -> usize {
        0
    }
}

struct Mono;
impl Metrics for Mono {
    fn advance(&self, _: char, _: u8) -> u16 {
        6
    }
}

fn demo(path: &str) -> Vec<u8> {
    std::fs::read(format!("{DEMO}/{path}")).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The player and what it asked for.
struct Deck {
    p: Player,
    out: Actions,
}

impl Deck {
    fn new() -> Deck {
        Deck { p: Player::new(Config::default(), &mut NoStore), out: Actions::default() }
    }
    fn ev(&mut self, ev: Event) -> Option<Action> {
        self.out.clear();
        self.p.handle(ev, &mut NoStore, &mut self.out);
        self.out.iter().next()
    }
    fn cmd(&mut self, c: Command) -> Option<Action> {
        self.ev(Event::Command(c))
    }
    fn frame(&self) -> u64 {
        self.p.current().unwrap().frame
    }
}

const TRACK: TrackRef = TrackRef { serial: 1, dir: 2, index: 3, name_hash: 4 };

/// The firmware's loop over one open file: from `from` until the player asks
/// for something or stands at `until`. The largest block, the first frame
/// played and what the player asked for.
fn play(
    deck: &mut Deck,
    mem: &mut [u8],
    file: &[u8],
    ext: &str,
    from: u64,
    until: u64,
) -> (u64, u64, Option<Action>) {
    if ext == "mid" {
        return play_midi(deck, file, from, until);
    }
    let cfg = Cfg::device(mem.len());
    let mut src = drive::source(file, &cfg);
    let (format, mp4) = drive::probe(&mut src, &cfg, Some(ext)).unwrap();
    let hint = ContainerInfo { format, mp4: mp4.as_ref(), ..ContainerInfo::default() };
    let (mut d, info, _) = drive::open(&mut src, &cfg, format, &hint, mem).unwrap();
    let mut at = 0;
    if from > 0 {
        at = loop {
            match d.seek(&mut src, from).unwrap() {
                SeekStep::Done(f) => break f,
                SeekStep::NeedData(_) => drive::refill(&mut src, &cfg),
            }
        };
    }
    deck.ev(Event::Opened { track: TRACK, rate: info.rate, frames: info.frames });
    let (first, mut largest) = (at, 0);
    let (mut pcm, mut corrupt, mut ns) = (Vec::new(), 0, 0);
    while at < until {
        pcm.clear();
        match drive::step(&mut d, &mut src, &cfg, &mut pcm, &mut corrupt, &mut ns).unwrap() {
            Some(Next::End) => panic!("the song ended"),
            Some(Next::Pcm) => {
                let n = pcm.len() as u64 / u64::from(info.channels);
                largest = largest.max(n);
                at += n;
                if let Some(a) = deck.ev(Event::Position { frame: at }) {
                    return (largest, first, Some(a));
                }
            }
            None => {}
        }
    }
    assert_eq!(corrupt, 0);
    (largest, first, None)
}

fn play_midi(deck: &mut Deck, file: &[u8], from: u64, until: u64) -> (u64, u64, Option<Action>) {
    const BLOCK: u64 = 256;
    let mut src = SliceSource::new(file);
    let mut m = Box::new(MidiPlayer::new(Options::new(44_100)));
    m.open_from(&mut src, false).unwrap();
    if from > 0 {
        m.seek_from(&mut src, from).unwrap();
    }
    let first = m.position();
    deck.ev(Event::Opened { track: TRACK, rate: 44_100, frames: Some(m.duration()) });
    let mut pcm = [0i16; 2 * BLOCK as usize];
    while m.position() < until {
        let n = m.render_from(&mut src, &mut pcm).unwrap();
        assert!(n > 0, "the song ended");
        if let Some(a) = deck.ev(Event::Position { frame: m.position() }) {
            return (BLOCK, first, Some(a));
        }
    }
    (BLOCK, first, None)
}

/// A new EPUB opened: all that can be done without its scratch, then with
/// the memory the decoder had. The steps with it.
fn prepare(book: &[u8], mem: &mut [u8], let_go: &mut dyn FnMut() -> bool) -> u32 {
    let mut disk = RamDisk::new(1 << 17);
    let mut buf = vec![[0u8; 512]; 64];
    block_on(orpheus_fs::format::format(&mut disk, None, 1, &mut buf)).unwrap();
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(disk, &mut cache, MountOptions::default())).unwrap();
    block_on(async {
        vol.create_dir("/Books").await.unwrap();
        let mut f = vol.open("/Books/new.epub", OpenMode::Create).await.unwrap();
        vol.write(&mut f, book).await.unwrap();
        vol.close(f).await.unwrap();
    });
    let mut shelf = Books::new();
    let mut lent = 0;
    let mut gone = false;
    shelf.request(Req::Library(Scope::BooksFolder));
    let mut opened = false;
    for _ in 0..200_000 {
        // As the paused loop does: never a step that only says it waits.
        if shelf.wants_scratch_now() && !gone {
            assert!(!shelf.book.waiting, "\"Stop the music\" beside a paused song");
            gone = let_go();
            assert!(gone);
        }
        let give = (gone && shelf.needs_scratch()).then_some(&mut mem[..orpheus_books::inflate::SCRATCH]);
        lent += u32::from(give.is_some());
        let more = block_on(shelf.step_with(&mut vol, &Mono, give));
        assert!(!shelf.book.waiting);
        if shelf.lib.phase == LibPhase::Ready && !opened {
            opened = true;
            shelf.request(Req::Params(Params {
                width: 110,
                height: 100,
                line: 16,
                gap: 3,
                indent: 8,
                inset: 8,
                justify: false,
                font: 0,
            }));
            shelf.request(Req::Rows(0));
            shelf.request(Req::Open(0));
        } else if !more {
            break;
        }
    }
    let b = &shelf.book;
    assert_eq!(b.phase, Phase::Ready, "prepared");
    assert!(b.text_len > 600_000, "{} bytes of text", b.text_len);
    let id = files::book_id("/Books/new.epub");
    let mut p = files::PathBuf::new();
    let head = block_on(async {
        let mut f = vol.open(p.file(CACHE_DIR, id, "txt"), OpenMode::Read).await.unwrap();
        let mut h = [0u8; files::NORM_HEADER];
        vol.read_exact_or_eof(&mut f, &mut h).await.unwrap();
        h
    });
    assert!(NormHeader::decode(&head).is_some_and(|h| h.complete));
    lent
}

/// 2026-12-26 (the owner's use): a song that came back paused at start-up
/// kept every new EPUB at "Stop the music to prepare this book.", 0 %, with
/// nothing sounding. For an MP3, a FLAC, an Opus and a MIDI file: paused in
/// an A–B section, the book prepared in the decoder's memory, Play goes on
/// within one block of where it was and the section still repeats.
#[test]
fn regress_a_paused_song_kept_a_book_from_being_prepared() {
    let book = demo("Books/Bulfinch - The Age of Fable.epub");
    for (path, ext, rate) in [
        ("Music/Bach/Goldberg Variations/01 Aria.mp3", "mp3", 44_100u64),
        ("Music/Bach/Goldberg Variations/05 Variatio 4.flac", "flac", 44_100),
        ("Music/Caruso/Vesti la giubba (1907).opus", "opus", 48_000),
        ("MIDI/Bach - Prelude in C major, BWV 846.mid", "mid", 44_100),
    ] {
        let file = demo(path);
        // One memory for both, as the arena is.
        let mut mem = vec![0u8; ARENA];
        let mut deck = Deck::new();
        let open = deck.cmd(Command::PlayQueue { id: 9, len: 1, start: 0 });
        assert!(matches!(open, Some(Action::Open { item: 0, start_frame: 0, .. })), "{ext}");
        // To 2 s: A; to 6 s: B, back to A and on to 4 s; paused.
        play(&mut deck, &mut mem, &file, ext, 0, 2 * rate);
        let a = deck.frame();
        deck.cmd(Command::AbPoint);
        play(&mut deck, &mut mem, &file, ext, a, 6 * rate);
        deck.cmd(Command::AbPoint);
        let ab = deck.p.ab();
        assert!(ab.0 == Some(a) && ab.1 >= Some(6 * rate), "{ext} {ab:?}");
        assert_eq!(deck.cmd(Command::SeekMs(4_000)), Some(Action::Seek { frame: 4 * rate }));
        play(&mut deck, &mut mem, &file, ext, 4 * rate, 4 * rate + rate / 3);
        assert_eq!(deck.cmd(Command::Pause), Some(Action::Pause));
        let place = deck.frame();

        let shown = deck.p.current();
        let lent = prepare(&book, &mut mem, &mut || deck.p.let_go());
        assert!(lent > 100, "{ext}: {lent} steps in the decoder's memory");
        assert_eq!((deck.p.state(), deck.p.current(), deck.p.ab()), (State::Paused, shown, ab), "{ext}");

        // Play: the file opened in the same memory, at its place.
        let Some(Action::Open { item: 0, start_frame, gapless: false, paused: false }) =
            deck.cmd(Command::Toggle)
        else {
            panic!("{ext}: {:?}", deck.out)
        };
        assert_eq!(start_frame, place, "{ext}");
        let (block, first, asked) = play(&mut deck, &mut mem, &file, ext, start_frame, u64::MAX);
        assert!(
            first.abs_diff(place) <= block,
            "{ext}: goes on at {first}, was at {place} (blocks of {block})"
        );
        // To the end of the section, and back to its start.
        assert_eq!(asked, Some(Action::Seek { frame: a }), "{ext}");
        assert_eq!((deck.p.state(), deck.p.ab()), (State::Playing, ab), "{ext}");
        eprintln!("{ext}: paused at {place}, on at {first}, blocks of {block}, {lent} steps");
    }
}
