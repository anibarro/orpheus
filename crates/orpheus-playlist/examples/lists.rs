//! One step of the playlists' desk after the other, for `cargo xtask
//! per-step` (xtask/src/perstep.rs): each lies between two calls of
//! [`orpheus_step_mark`], and a line on stdout says what kind it was.
//!
//! `lists IMAGE`: IMAGE is a freshly formatted card.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::task::Waker;

use orpheus_fs::host::{FileDisk, block_on};
use orpheus_fs::{CacheSlot, DirEntry, Locator, MountOptions, OpenMode, Volume};
use orpheus_meta::text::CodePage;
use orpheus_playlist::Path;
use orpheus_playlist::desk::{
    Config, Desk, Did, FAVOURITES, From, NEW, OPENED, Outcome, Shelf, Show, To, Work,
};

/// Between two steps.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn orpheus_step_mark(n: u32) {
    std::hint::black_box(n);
}

type Vol<'c> = Volume<'c, FileDisk>;

/// Card operations of a step: what a chore's few milliseconds hold.
const OPS: u32 = 4;
static LEFT: AtomicU32 = AtomicU32::new(0);

fn left() -> bool {
    LEFT.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_ok()
}

fn natural(a: &str, b: &str) -> core::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

fn audio(n: &str) -> bool {
    n.ends_with(".mp3")
}

const CONFIG: Config = Config {
    home: "/Playlists",
    favourites: "Favourites.m3u8",
    new_name: "Playlist",
    guard: Some("/.orpheus"),
    free: true,
    code_page: CodePage::Windows1252,
    audio,
    order: natural,
    left,
};

/// The rows of the screen: the found lists' numbers.
#[derive(Default)]
struct Rows(Vec<(u32, String)>, &'static str);

impl Shelf for Rows {
    fn list(&mut self, _: u32, _: bool) {}
    fn row(&mut self, _: u32, id: u32, name: &str, _: u32) {
        self.0.push((id, name.into()));
    }
    fn missing(&mut self, _: u32) {}
    fn name(&mut self, path: &mut Path) -> bool {
        !self.1.is_empty() && path.push(self.1)
    }
}

struct Run<'v, 'c> {
    vol: &'v mut Vol<'c>,
    desk: Desk,
    rows: Rows,
    n: u32,
}

impl Run<'_, '_> {
    /// Until nothing is left to do; the last action's outcome.
    fn run(&mut self) -> Option<Outcome> {
        let mut out = None;
        let (mut e, mut w) = (DirEntry::new(), Work::new());
        self.rows.0.clear();
        while self.desk.busy() {
            // `playlists::kind`.
            let kind = match (self.desk.alone(), self.desk.writes()) {
                (true, _) => "lfolder",
                (_, true) => "lwrite",
                _ => "lread",
            };
            println!("{} {kind}", self.n);
            LEFT.store(OPS, Relaxed);
            orpheus_step_mark(self.n);
            let did = self.desk.step(self.vol, Waker::noop(), &mut e, &mut w, &CONFIG, &mut self.rows);
            orpheus_step_mark(u32::MAX);
            self.n += 1;
            if let Did::Done(o) = did {
                out = Some(o);
            }
        }
        out
    }

    fn act(&mut self, from: From, to: To) -> Outcome {
        assert!(self.desk.act(from, to));
        self.run().expect("an outcome")
    }

    fn show(&mut self, what: Show) {
        self.desk.show(what, 0, 32);
        self.run();
    }
}

fn locate(vol: &mut Vol<'_>, path: &str) -> Locator {
    let mut e = DirEntry::new();
    block_on(vol.stat(path, &mut e)).unwrap();
    e.locator()
}

fn main() {
    let img = std::env::args().nth(1).expect("lists IMAGE");
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let dev = FileDisk::open(std::path::Path::new(&img)).unwrap();
    let mut vol = block_on(Volume::mount(dev, &mut cache, MountOptions::default())).unwrap();
    for d in ["/Music", "/Music/Ann", "/Music/Ann/First", "/.orpheus"] {
        block_on(vol.create_dir(d)).unwrap();
    }
    let mut put = |path: &str, data: &[u8]| {
        let mut f = block_on(vol.open(path, OpenMode::CreateNew)).unwrap();
        block_on(vol.write(&mut f, data)).unwrap();
        block_on(vol.close(f)).unwrap();
    };
    let song = |i: u32| format!("{i:02} Caf\u{e9} Title.mp3");
    let mut m3u = String::from("\u{feff}#EXTM3U\r\n");
    let mut pls = String::from("[playlist]\n");
    for i in 1..=10 {
        put(&format!("/Music/Ann/First/{}", song(i)), b"x");
        m3u.push_str(&format!("#EXTINF:{i},Ann - Title {i}\r\n..\\Ann\\First\\{}\r\n", song(i)));
        pls.push_str(&format!("File{i}=First/{}\nTitle{i}=Title {i}\nLength{i}=9\n", song(i)));
    }
    m3u.push_str("none.mp3\r\nhttp://x/y.mp3\r\n");
    put("/Music/Ann/ann.m3u8", m3u.as_bytes());
    put("/Music/Ann/first.pls", pls.as_bytes());
    let cue = "FILE \"First/01 Caf\u{e9} Title.mp3\" MP3\nTRACK 01 AUDIO\nTITLE \"A\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"B\"\nINDEX 01 01:00:00\n";
    put("/Music/Ann/disc.cue", cue.as_bytes());
    block_on(vol.flush()).unwrap();
    vol.set_write_prefix(Some("/.orpheus"));

    let one = locate(&mut vol, "/Music/Ann/First/07 Caf\u{e9} Title.mp3");
    let folder = locate(&mut vol, "/Music/Ann/First");
    let desk = Desk::new(&vol);
    let mut r = Run { vol: &mut vol, desk, rows: Rows::default(), n: 0 };
    // The first list makes the folder.
    assert_eq!(r.act(From::File(one), To::List(FAVOURITES)), Outcome::Added { list: FAVOURITES, n: 1 });
    r.rows.1 = "Mine.m3u8";
    let Outcome::Added { n: 10, .. } = r.act(From::Folder(folder), To::List(NEW)) else { panic!("no list") };
    r.show(Show::Found);
    // (Its number is another once the card has been searched.)
    let mine = r.rows.0.iter().find(|x| x.1 == "Mine").expect("the new list").0;
    let mut found: Vec<u32> = r.rows.0.iter().map(|x| x.0).collect();
    found.sort_unstable();
    found.dedup();
    assert_eq!(found.len(), 3, "{:?}", r.rows.0);
    // One opened from Files.
    let cue = locate(r.vol, "/Music/Ann/disc.cue");
    r.desk.opened(cue);
    for id in [FAVOURITES, OPENED].into_iter().chain(found) {
        r.show(Show::List(id));
        r.act(From::List(id), To::Queue);
    }
    assert_eq!(r.act(From::Row(mine, 3), To::Out), Outcome::Removed);
    r.act(From::File(one), To::Look);
    r.rows.1 = "Other name.mp3";
    let o = r.act(From::File(one), To::Rename);
    assert!(matches!(o, Outcome::Renamed { .. }), "{o:?}");
    let two = locate(r.vol, "/Music/Ann/First/08 Caf\u{e9} Title.mp3");
    assert_eq!(r.act(From::File(two), To::Bin), Outcome::Deleted(two));
}
