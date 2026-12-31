//! The card work of the playlist screens on FAT and exFAT images: the same
//! jobs in the smallest pieces and in one go, the reads and writes of a
//! piece counted, and every job that writes cut at every sector.

#[path = "../../orpheus-fs/tests/common/mod.rs"]
mod common;

use common::{Fmt, make_image, scratch};
use core::task::Waker;
use orpheus_fs::host::{FaultyDisk, HostError, RamDisk, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, DirEntry, Error, Locator, MountOptions, OpenMode, Sector, Volume};
use orpheus_meta::text::CodePage;
use orpheus_playlist::Path;
use orpheus_playlist::desk::{
    Config, Desk, Did, FAVOURITES, FOUND_FROM, From, NEW, OPENED, Outcome, Shelf, Show, To, Work,
};
use orpheus_playlist::names::Why;

const FORMATS: [Fmt; 3] = [Fmt::Fat(32, 1, 64), Fmt::ExFat(4096, 32), Fmt::ExFat(512, 8)];

/// Counts the sectors of a piece.
struct Counted<D> {
    inner: D,
    read: u32,
    written: u32,
}

impl<D: BlockDevice<Error = HostError>> BlockDevice for Counted<D> {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        self.read += buf.len() as u32;
        self.inner.read(lba, buf).await
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        self.written += buf.len() as u32;
        self.inner.write(lba, buf).await
    }
    async fn sync(&mut self) -> Result<(), HostError> {
        self.inner.sync().await
    }
    fn sector_count(&self) -> u32 {
        self.inner.sector_count()
    }
}

type Disk = Counted<FaultyDisk<RamDisk>>;
type Vol<'c> = Volume<'c, Disk>;

fn natural(a: &str, b: &str) -> core::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}
fn audio(n: &str) -> bool {
    n.to_lowercase().ends_with(".mp3") || n.to_lowercase().ends_with(".flac")
}
fn one() -> bool {
    false
}
fn all() -> bool {
    true
}

const HOME: &str = "/Playlists";
const FAV: &str = "/Playlists/Favourites.m3u8";

fn config(left: fn() -> bool) -> Config {
    Config {
        home: HOME,
        favourites: "Favourites.m3u8",
        new_name: "Playlist",
        guard: Some("/.orpheus"),
        free: true,
        code_page: CodePage::Windows1252,
        audio,
        order: natural,
        left,
    }
}

const FILES: [(&str, &[u8]); 11] = [
    ("/Music/Ann/First/1 One.mp3", b"1"),
    ("/Music/Ann/First/2 Two.mp3", b"2"),
    ("/Music/Ann/First/cover.jpg", b"-"),
    ("/Music/Ann/First/3 Three.flac", b"3"),
    ("/Music/Bob/Café.mp3", b"4"),
    ("/Music/Bob/bob.m3u", b"#EXTM3U\r\n#EXTINF:61,Bob - Coffee\r\nCaf\xE9.mp3\r\n..\\Ann\\First\\2 Two.mp3\r\nD:\\Music\\none.mp3\r\n/music/ann/first/1 ONE.MP3\r\ncover.jpg\r\nhttp://x/y.mp3\r\n"),
    ("/zebra.pls", b"[playlist]\nFile1=Music/Bob/Caf\xC3\xA9.mp3\nTitle1=Tasse\nLength1=9\n"),
    ("/Playlists/Alpha.m3u8", b""),
    ("/top.mp3", b"5"),
    ("/disc.cue", b"FILE \"top.mp3\" MP3\nTRACK 01 AUDIO\nTITLE \"A\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"B\"\nINDEX 01 01:00:00\n"),
    ("/.orpheus/hidden.m3u", b"x"),
];

async fn put<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    path: &str,
    data: &[u8],
) -> Result<(), Error<D::Error>> {
    let mut at = 0;
    while let Some(i) = path[at + 1..].find('/') {
        at += 1 + i;
        match vol.create_dir(&path[..at]).await {
            Ok(()) | Err(Error::AlreadyExists) => {}
            Err(e) => return Err(e),
        }
    }
    let mut f = vol.open(path, OpenMode::Truncate).await?;
    vol.write(&mut f, data).await?;
    vol.close(f).await
}

fn image(name: &str, fmt: Fmt) -> RamDisk {
    let p = scratch(&format!("desk-{name}-{}", fmt.label())).join("fs.img");
    make_image(&p, fmt);
    let d = RamDisk::load(&p).unwrap();
    std::fs::remove_file(&p).unwrap();
    let mut c = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(d, &mut c, MountOptions::default())).unwrap();
    for (p, d) in FILES {
        block_on(put(&mut vol, p, d)).unwrap();
    }
    block_on(vol.flush()).unwrap();
    vol.into_device()
}

fn mount(d: RamDisk, cut: Option<u64>, c: &mut [CacheSlot]) -> Vol<'_> {
    let d = Counted { inner: FaultyDisk::new(d, cut), read: 0, written: 0 };
    let mut v = block_on(Volume::mount(d, c, MountOptions::default())).unwrap();
    v.set_write_prefix(Some("/.orpheus"));
    v
}

fn read(vol: &mut Vol<'_>, path: &str) -> Option<String> {
    block_on(async {
        let mut f = vol.open(path, OpenMode::Read).await.ok()?;
        let mut b = vec![0; f.size() as usize];
        vol.read_exact_or_eof(&mut f, &mut b).await.unwrap();
        Some(String::from_utf8_lossy(&b).into_owned())
    })
}

fn locate(vol: &mut Vol<'_>, path: &str) -> Locator {
    let mut e = DirEntry::new();
    block_on(vol.stat(path, &mut e)).unwrap();
    e.locator()
}

fn cluster(vol: &mut Vol<'_>, path: &str) -> u32 {
    block_on(vol.open_dir(path)).unwrap().dir_cluster()
}

fn name_of(vol: &mut Vol<'_>, l: Locator) -> String {
    let mut e = DirEntry::new();
    block_on(vol.open_locator(l, &mut e)).unwrap();
    e.name().to_string()
}

#[derive(Default, Debug, Clone, PartialEq)]
struct Rows {
    count: u32,
    whole: bool,
    rows: std::collections::BTreeMap<u32, (u32, String, u32, bool)>,
    /// What the user typed ([`Shelf::name`]).
    typed: String,
}

impl Shelf for Rows {
    fn list(&mut self, count: u32, whole: bool) {
        (self.count, self.whole) = (count, whole);
    }
    fn row(&mut self, i: u32, id: u32, name: &str, seconds: u32) {
        self.rows.insert(i, (id, name.to_string(), seconds, false));
    }
    fn missing(&mut self, i: u32) {
        self.rows.get_mut(&i).expect("a named row").3 = true;
    }
    fn name(&mut self, path: &mut Path) -> bool {
        !self.typed.is_empty() && path.push(&self.typed)
    }
}

struct Driver<'v, 'c> {
    vol: &'v mut Vol<'c>,
    desk: Desk,
    cfg: Config,
    e: DirEntry,
    w: Work,
    rows: Rows,
    tracks: Vec<Locator>,
    feed: Vec<Locator>,
    cap: usize,
    /// `Work::b` when an action ended.
    last: Path,
    /// `Work::a` then.
    new: Path,
    /// Most sectors read and written by a piece.
    most: (u32, u32),
}

impl<'v, 'c> Driver<'v, 'c> {
    fn new(vol: &'v mut Vol<'c>, left: fn() -> bool) -> Self {
        let desk = Desk::new(vol);
        Driver {
            vol,
            desk,
            cfg: config(left),
            e: DirEntry::new(),
            w: Work::new(),
            rows: Rows::default(),
            tracks: Vec::new(),
            feed: Vec::new(),
            cap: 256,
            last: Path::new(),
            new: Path::new(),
            most: (0, 0),
        }
    }

    /// Work until nothing is left; what the actions came to.
    fn run(&mut self) -> Vec<Did> {
        let mut out = Vec::new();
        for _ in 0..200_000 {
            // Nothing of the lent memory is kept between calls.
            self.w = Work::new();
            self.e = DirEntry::new();
            let d = self.vol.device();
            (d.read, d.written) = (0, 0);
            let did =
                self.desk.step(self.vol, Waker::noop(), &mut self.e, &mut self.w, &self.cfg, &mut self.rows);
            let d = self.vol.device();
            self.most = (self.most.0.max(d.read), self.most.1.max(d.written));
            match did {
                Did::Idle => {
                    assert!(!self.desk.busy());
                    return out;
                }
                Did::More | Did::Rows => {}
                Did::Track(l) if self.tracks.len() < self.cap => self.tracks.push(l),
                Did::Track(_) => self.desk.full(),
                Did::Feed(t) => {
                    assert_eq!(t, 7);
                    let l = (!self.feed.is_empty()).then(|| self.feed.remove(0));
                    self.desk.feed(l);
                }
                d => {
                    self.last = self.w.b;
                    self.new = self.w.a;
                    out.push(d);
                }
            }
        }
        panic!("no end: {out:?}");
    }

    fn act(&mut self, from: From, to: To) -> Outcome {
        assert!(self.desk.act(from, to));
        match self.run()[..] {
            [Did::Done(o)] => o,
            ref x => panic!("{from:?} {to:?}: {x:?}"),
        }
    }

    fn show(&mut self, what: Show, first: u32, size: u32) -> Rows {
        self.rows = Rows::default();
        self.desk.show(what, first, size);
        assert!(self.run().is_empty());
        self.rows.clone()
    }

    fn names(&mut self) -> Vec<String> {
        let t = core::mem::take(&mut self.tracks);
        t.iter().map(|l| name_of(self.vol, *l)).collect()
    }
}

/// Run on every format, with pieces of one operation and without limit.
fn everywhere(name: &str, f: impl Fn(&mut Driver<'_, '_>)) {
    for fmt in FORMATS {
        let d = image(name, fmt);
        for left in [one as fn() -> bool, all] {
            let mut c = vec![CacheSlot::EMPTY; 8];
            let mut vol = mount(d.clone(), None, &mut c);
            let mut dr = Driver::new(&mut vol, left);
            f(&mut dr);
            if !left() {
                assert!(dr.most.0 <= 40, "{} {name}: a piece read {} sectors", fmt.label(), dr.most.0);
                assert!(dr.most.1 <= 40, "{} {name}: a piece wrote {} sectors", fmt.label(), dr.most.1);
                eprintln!("{name} {}: at most {:?} sectors a piece", fmt.label(), dr.most);
            }
        }
    }
}

/// A found list's number, by its name.
fn found(d: &mut Driver<'_, '_>, name: &str) -> u32 {
    let r = d.show(Show::Found, 0, 32);
    r.rows.values().find(|r| r.1 == name).unwrap_or_else(|| panic!("{name}: {r:?}")).0
}

#[test]
fn lists_are_found_and_shown() {
    everywhere("show", |d| {
        let r = d.show(Show::Found, 0, 32);
        let names: Vec<_> = r.rows.values().map(|r| r.1.as_str()).collect();
        assert_eq!((names, r.count, r.whole), (vec!["Alpha", "bob", "zebra"], 3, true));
        assert_eq!(d.show(Show::Found, 2, 1).rows[&2].1, "zebra");
        let bob = found(d, "bob");
        let r = d.show(Show::List(bob), 0, 32);
        let rows: Vec<_> = r.rows.values().map(|r| (r.1.as_str(), r.2, r.3)).collect();
        assert_eq!(
            rows,
            [
                ("Bob - Coffee", 61, false),
                ("2 Two", 0, false),
                ("none", 0, true),
                ("1 ONE", 0, false),
                ("cover", 0, true),
                ("y", 0, true),
            ]
        );
        // A window in the middle.
        let r = d.show(Show::List(bob), 2, 2);
        assert_eq!(r.count, 6);
        assert_eq!(r.rows.keys().copied().collect::<Vec<_>>(), [2, 3]);
        // The Favourites there are not yet.
        let r = d.show(Show::List(FAVOURITES), 0, 8);
        assert_eq!((r.count, r.whole, r.rows.len()), (0, true, 0));
        // A CUE from Files.
        let cue = locate(d.vol, "/disc.cue");
        d.desk.opened(cue);
        let r = d.show(Show::List(OPENED), 0, 8);
        assert_eq!(
            r.rows.values().map(|r| (r.1.as_str(), r.3)).collect::<Vec<_>>(),
            [("A", false), ("B", false)]
        );
    });
}

#[test]
fn tracks_go_to_the_queue() {
    everywhere("queue", |d| {
        let bob = found(d, "bob");
        assert_eq!(d.act(From::List(bob), To::Queue), Outcome::Taken { n: 3, at: 0, start_ms: None });
        assert_eq!(d.names(), ["Café.mp3", "2 Two.mp3", "1 One.mp3"]);
        // Played from the last row: the third track of those there are.
        assert_eq!(d.act(From::Around(bob, 3), To::Queue), Outcome::Taken { n: 3, at: 2, start_ms: None });
        d.tracks.clear();
        // From a missing row: the next one there is.
        assert_eq!(d.act(From::Around(bob, 2), To::Queue), Outcome::Taken { n: 3, at: 2, start_ms: None });
        d.tracks.clear();
        assert_eq!(d.act(From::Around(bob, 5), To::Queue), Outcome::Taken { n: 3, at: 2, start_ms: None });
        d.tracks.clear();
        assert_eq!(d.act(From::Row(bob, 1), To::Queue), Outcome::Taken { n: 1, at: 0, start_ms: None });
        assert_eq!(d.names(), ["2 Two.mp3"]);
        assert_eq!(d.act(From::Row(bob, 2), To::Queue), Outcome::Nothing);
        assert_eq!(d.act(From::Row(bob, 99), To::Queue), Outcome::Nothing);
        assert_eq!(d.act(From::List(FOUND_FROM + 60), To::Queue), Outcome::Nothing);
        let f = locate(d.vol, "/Music/Ann/First");
        assert_eq!(d.act(From::Folder(f), To::Queue), Outcome::Taken { n: 3, at: 0, start_ms: None });
        assert_eq!(d.names(), ["1 One.mp3", "2 Two.mp3", "3 Three.flac"]);
        let f = locate(d.vol, "/Music");
        assert_eq!(d.act(From::Folder(f), To::Queue), Outcome::Nothing);
        // The queue is full after two.
        d.cap = 2;
        assert!(matches!(d.act(From::List(bob), To::Queue), Outcome::Taken { .. }));
        assert_eq!(d.names().len(), 2);
        d.cap = 256;
        d.feed = vec![locate(d.vol, "/top.mp3"), locate(d.vol, "/Music/Bob/Café.mp3")];
        assert_eq!(d.act(From::Driver(7), To::Queue), Outcome::Taken { n: 2, at: 0, start_ms: None });
        assert_eq!(d.names(), ["top.mp3", "Café.mp3"]);
        // A CUE's tracks are one file, played from the track's place.
        let cue = locate(d.vol, "/disc.cue");
        d.desk.opened(cue);
        for (row, start_ms) in [(0, Some(0)), (1, Some(60_000))] {
            assert_eq!(d.act(From::Around(OPENED, row), To::Queue), Outcome::Taken { n: 1, at: 0, start_ms });
            assert_eq!(d.names(), ["top.mp3"]);
        }
    });
}

/// A list whose first entries are missing still fills the queue: rows are
/// passed over, not counted (2026-12-25: 200 missing entries of 600 left a
/// queue of 56, 300 of them "Nothing to add" though half the list was
/// there).
#[test]
fn regress_missing_entries_take_no_place_in_the_queue() {
    let list = |missing: usize, there: usize| {
        let mut l = String::from("#EXTM3U\n");
        (0..missing).for_each(|i| l.push_str(&format!("../Music/Ann/First/gone {i}.mp3\n")));
        (0..there).for_each(|_| l.push_str("../top.mp3\n../Music/Bob/Café.mp3\n"));
        l
    };
    let d = image("missing", FORMATS[0]);
    let mut c = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(d, None, &mut c);
    // (missing, pairs there, row asked for) -> (tracks, at).
    for (missing, there, row, want) in [
        (200, 200, 0, Some((256, 0))),
        (300, 200, 0, Some((256, 0))),
        // A row in the list's middle, and its last one.
        (300, 200, 310, Some((256, 10))),
        (300, 200, 699, Some((256, 255))),
        // The end of a list near the row: what there is.
        (300, 10, 319, Some((20, 19))),
        (300, 0, 0, None),
        // Not without end: each is a look into a folder.
        (2000, 1, 0, None),
    ] {
        vol.set_write_prefix(None);
        block_on(put(&mut vol, "/Playlists/Alpha.m3u8", list(missing, there).as_bytes())).unwrap();
        let mut d = Driver::new(&mut vol, all);
        let id = found(&mut d, "Alpha");
        let got = d.act(From::Around(id, row), To::Queue);
        let label = format!("{missing} missing, {there} pairs, row {row}: {got:?}");
        match (got, want) {
            (Outcome::Taken { at, start_ms: None, .. }, Some(w)) => {
                assert_eq!((d.tracks.len(), at), w, "{label}");
                assert_eq!(
                    d.names()[at as usize],
                    if (row as usize).saturating_sub(missing) % 2 == 0 { "top.mp3" } else { "Café.mp3" },
                    "{label}"
                );
            }
            (Outcome::Nothing, None) => {}
            _ => panic!("{label}"),
        }
    }
}

#[test]
fn favourites_are_made_and_kept_once() {
    everywhere("fav", |d| {
        // The lists are on show meanwhile.
        d.show(Show::Found, 0, 32);
        let one = locate(d.vol, "/Music/Ann/First/1 One.mp3");
        let top = locate(d.vol, "/top.mp3");
        assert_eq!(d.act(From::File(one), To::List(FAVOURITES)), Outcome::Added { list: 0, n: 1 });
        assert_eq!(d.act(From::File(top), To::List(FAVOURITES)), Outcome::Added { list: 0, n: 1 });
        assert_eq!(d.act(From::File(one), To::List(FAVOURITES)), Outcome::Already);
        let bob = found(d, "bob");
        assert_eq!(d.act(From::Row(bob, 3), To::List(FAVOURITES)), Outcome::Added { list: 0, n: 1 });
        assert_eq!(d.act(From::Row(bob, 0), To::List(FAVOURITES)), Outcome::Added { list: 0, n: 1 });
        assert_eq!(d.act(From::Row(bob, 0), To::List(FAVOURITES)), Outcome::Already);
        assert_eq!(d.act(From::Row(bob, 2), To::List(FAVOURITES)), Outcome::Nothing);
        assert_eq!(
            read(d.vol, FAV).unwrap(),
            "#EXTM3U\n../Music/Ann/First/1 One.mp3\n../top.mp3\n../music/ann/first/1 ONE.MP3\n\
             #EXTINF:61,Bob - Coffee\n../Music/Bob/Café.mp3\n"
        );
        // Not among the lists found.
        assert_eq!(d.show(Show::Found, 0, 32).count, 3);
        assert_eq!(d.act(From::Row(FAVOURITES, 1), To::Out), Outcome::Removed);
        let r = d.show(Show::List(FAVOURITES), 0, 32);
        assert_eq!(
            r.rows.values().map(|r| (r.1.as_str(), r.3)).collect::<Vec<_>>(),
            [("1 One", false), ("1 ONE", false), ("Bob - Coffee", false)]
        );
        assert_eq!(d.act(From::File(top), To::List(FAVOURITES)), Outcome::Added { list: 0, n: 1 });
    });
}

/// VER-5, 2026-12-26, found by reading: an entry behind the end of a list
/// whose exFAT entry says that it is longer than what is valid of it wrote
/// zeros over the whole gap, gigabytes for a damaged one. A gap a computer
/// can have left is filled, a larger one refused and the list not touched.
#[test]
fn regress_a_list_with_a_gap_was_filled_without_end() {
    for (gap, filled) in [(64 << 10, true), ((64 << 10) + 1, false), (8 << 20, false)] {
        let mut c = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(image("gap", Fmt::ExFat(4096, 32)), None, &mut c);
        let mut d = Driver::new(&mut vol, all);
        let one = locate(d.vol, "/Music/Ann/First/1 One.mp3");
        let top = locate(d.vol, "/top.mp3");
        assert_eq!(d.act(From::File(one), To::List(FAVOURITES)), Outcome::Added { list: 0, n: 1 });
        let old = read(d.vol, FAV).unwrap();
        let size = old.len() as u64 + gap;
        block_on(async {
            d.vol.set_write_prefix(None);
            let mut f = d.vol.open(FAV, OpenMode::ReadWrite).await.unwrap();
            d.vol.set_len(&mut f, size).await.unwrap();
            d.vol.close(f).await.unwrap();
            d.vol.set_write_prefix(Some("/.orpheus"));
        });
        let done = d.act(From::File(top), To::List(FAVOURITES));
        let f = block_on(d.vol.open(FAV, OpenMode::Read)).unwrap();
        if filled {
            assert_eq!(done, Outcome::Added { list: 0, n: 1 });
            assert_eq!(f.valid_length(), f.size());
            let is = read(d.vol, FAV).unwrap();
            assert!(is.starts_with(&old) && is.ends_with("\0\n../top.mp3\n"), "{:?}", &is[is.len() - 20..]);
        } else {
            assert_eq!(done, Outcome::Failed, "a gap of {gap}");
            assert_eq!((f.size(), f.valid_length()), (size, old.len() as u64), "a gap of {gap}");
        }
    }
}

#[test]
fn lists_are_made_filled_and_deleted() {
    everywhere("lists", |d| {
        let bob = found(d, "bob");
        assert_eq!(d.act(From::List(bob), To::List(NEW)), Outcome::Added { list: NEW, n: 3 });
        // It is there at once, in its place, and the others keep theirs.
        let r = d.show(Show::Found, 0, 32);
        let names: Vec<_> = r.rows.values().map(|r| r.1.as_str()).collect();
        assert_eq!(names, ["Alpha", "bob", "Playlist 1", "zebra"]);
        assert_eq!(found(d, "bob"), bob);
        let made = found(d, "Playlist 1");
        let f = locate(d.vol, "/Music/Ann/First");
        assert_eq!(d.act(From::Folder(f), To::List(made)), Outcome::Added { list: made, n: 3 });
        assert_eq!(d.show(Show::List(made), 0, 32).count, 6);
        // Into a list someone else made, in its own folder.
        d.feed = vec![locate(d.vol, "/Music/Bob/Café.mp3"), locate(d.vol, "/top.mp3")];
        assert_eq!(d.act(From::Driver(7), To::List(bob)), Outcome::Added { list: bob, n: 2 });
        assert!(read(d.vol, "/Music/Bob/bob.m3u").unwrap().ends_with("y.mp3\r\nCafé.mp3\n../../top.mp3\n"));
        // A PLS is read only.
        let pls = found(d, "zebra");
        assert_eq!(d.act(From::List(bob), To::List(pls)), Outcome::Failed);
        assert_eq!(d.act(From::Row(pls, 0), To::Out), Outcome::Failed);
        // Nothing to add makes no list.
        assert_eq!(d.act(From::Row(bob, 2), To::List(NEW)), Outcome::Nothing);
        assert_eq!(read(d.vol, "/Playlists/Playlist 2.m3u8"), None);
        let l = locate(d.vol, "/Playlists/Playlist 1.m3u8");
        assert_eq!(d.act(From::File(l), To::Bin), Outcome::Deleted(l));
        assert_eq!(d.last.name(), "Playlist 1.m3u8");
        assert_eq!(d.show(Show::Found, 0, 32).count, 3);
        assert_eq!(found(d, "bob"), bob);
    });
}

#[test]
fn a_file_is_deleted_and_a_test_may_not() {
    everywhere("bin", |d| {
        let l = locate(d.vol, "/Music/Ann/First/2 Two.mp3");
        d.cfg.free = false;
        assert_eq!(d.act(From::File(l), To::Bin), Outcome::Failed);
        assert_eq!(d.act(From::File(l), To::List(FAVOURITES)), Outcome::Failed);
        assert_eq!(read(d.vol, FAV), None);
        d.cfg.home = "/.orpheus/test/Playlists";
        assert_eq!(d.act(From::File(l), To::List(FAVOURITES)), Outcome::Failed, "its parent is missing");
        block_on(d.vol.create_dir("/.orpheus/test")).unwrap();
        assert_eq!(d.act(From::File(l), To::List(FAVOURITES)), Outcome::Added { list: 0, n: 1 });
        assert_eq!(
            read(d.vol, "/.orpheus/test/Playlists/Favourites.m3u8").unwrap(),
            "#EXTM3U\n../../../Music/Ann/First/2 Two.mp3\n"
        );
        d.cfg.free = true;
        assert_eq!(d.act(From::File(l), To::Bin), Outcome::Deleted(l));
        assert_eq!(d.last.as_str(), "/Music/Ann/First/2 Two.mp3");
        assert_eq!(read(d.vol, "/Music/Ann/First/2 Two.mp3"), None);
        assert_eq!(read(d.vol, "/Music/Ann/First/1 One.mp3").unwrap(), "1");
        // The guard stands again.
        assert!(block_on(d.vol.open("/x", OpenMode::Create)).is_err());
    });
}

/// Bug (2026-12-30, on the player): deleting a file of 105 MB was one piece
/// and ended in a watchdog reset. Now the answer comes with the entry gone,
/// and the space is given back a FAT sector a piece.
#[test]
fn regress_deleting_a_long_file_was_one_piece() {
    everywhere("long", |d| {
        let before = block_on(d.vol.free_clusters()).unwrap();
        // 8 MB, or three quarters of a small card.
        let len = (u64::from(before) * u64::from(d.vol.cluster_size()) / 4 * 3).min(8 << 20);
        block_on(async {
            d.vol.set_write_prefix(None);
            let mut f = d.vol.open("/long.mp3", OpenMode::Create).await.unwrap();
            for _ in 0..len >> 17 {
                d.vol.write(&mut f, &[5; 128 * 1024]).await.unwrap();
            }
            d.vol.close(f).await.unwrap();
            d.vol.set_write_prefix(Some("/.orpheus"));
        });
        let free = block_on(d.vol.free_clusters()).unwrap();
        let l = locate(d.vol, "/long.mp3");
        // Sectors wait in the cache: the first piece wrote them all (0.96 s
        // without a turn for the screen on the player's card, 2026-12-30).
        block_on(async {
            for p in ["/.orpheus/w1", "/.orpheus/w2"] {
                d.vol.create_dir(p).await.unwrap();
                let mut f = d.vol.open(&format!("{p}/f"), OpenMode::Create).await.unwrap();
                d.vol.write(&mut f, &[1; 700]).await.unwrap();
                d.vol.close(f).await.unwrap();
            }
        });
        let kept = free - block_on(d.vol.free_clusters()).unwrap();
        let (before, free) = (before - kept, free - kept);
        d.most = (0, 0);
        assert_eq!(d.act(From::File(l), To::Bin), Outcome::Deleted(l));
        assert_eq!(d.last.as_str(), "/long.mp3");
        if d.cfg.left as usize == one as fn() -> bool as usize {
            assert!(d.most.1 <= 6, "{} sectors written in one piece", d.most.1);
        }
        assert!(before - free >= 1000, "a short file: {} clusters", before - free);
        assert_eq!(block_on(d.vol.free_clusters()).unwrap(), before);
    });
}

/// TXT-1: rename a file and a folder, make a folder; what is refused.
#[test]
fn files_and_folders_get_names() {
    everywhere("names", |d| {
        let name = |d: &mut Driver<'_, '_>, from: From, to: To, typed: &str| {
            typed.clone_into(&mut d.rows.typed);
            d.act(from, to)
        };
        let old = locate(d.vol, "/Music/Ann/First/2 Two.mp3");
        assert_eq!(d.act(From::File(old), To::Look), Outcome::Look(None));
        assert_eq!(d.last.as_str(), "/Music/Ann/First/2 Two.mp3");
        // Taken, by a file and by a folder; not a word is written.
        d.vol.device().written = 0;
        assert_eq!(name(d, From::File(old), To::Rename, "3 three.FLAC"), Outcome::Exists);
        let ann = locate(d.vol, "/Music/Ann");
        assert_eq!(name(d, From::File(ann), To::Rename, "bob"), Outcome::Exists);
        let music = cluster(d.vol, "/Music");
        assert_eq!(name(d, From::In(music), To::Make, "Ann"), Outcome::Exists);
        assert_eq!(d.vol.device().written, 0);
        // A longer name, one that is not ASCII, then only the case.
        let mut at = old;
        for (typed, was) in [
            ("A name that needs several entries of the folder, longer than the old one.mp3", "2 Two.mp3"),
            (
                "Zwölf 十二.mp3",
                "A name that needs several entries of the folder, longer than the old one.mp3",
            ),
            ("ZWÖLF 十二.mp3", "Zwölf 十二.mp3"),
        ] {
            let o = name(d, From::File(at), To::Rename, typed);
            let to = locate(d.vol, &format!("/Music/Ann/First/{typed}"));
            assert_eq!(o, Outcome::Renamed { from: at, to, folder: false }, "{typed}");
            assert_eq!(d.last.name(), was);
            assert_eq!(d.new.name(), typed);
            assert_eq!(name_of(d.vol, to), typed);
            assert_eq!(read(d.vol, &format!("/Music/Ann/First/{typed}")).unwrap(), "2");
            at = to;
        }
        // A folder: what is in it keeps its place, a playlist in it is found
        // under the new way.
        let coffee = locate(d.vol, "/Music/Bob/Café.mp3");
        found(d, "bob");
        let bob = locate(d.vol, "/Music/Bob");
        let o = name(d, From::File(bob), To::Rename, "Robert");
        let to = locate(d.vol, "/Music/Robert");
        assert_eq!(o, Outcome::Renamed { from: bob, to, folder: true });
        assert_eq!(locate(d.vol, "/Music/Robert/Café.mp3"), coffee);
        assert_eq!(d.act(From::File(coffee), To::Look), Outcome::Look(None));
        assert_eq!(d.last.as_str(), "/Music/Robert/Café.mp3");
        let l = found(d, "bob");
        assert!(!d.show(Show::List(l), 0, 8).rows[&0].3);
        // A playlist's own name.
        let list = locate(d.vol, "/Music/Robert/bob.m3u");
        assert!(matches!(name(d, From::File(list), To::Rename, "aaa.m3u"), Outcome::Renamed { .. }));
        let names: Vec<_> = d.show(Show::Found, 0, 32).rows.values().map(|r| r.1.clone()).collect();
        assert_eq!(names, ["aaa", "Alpha", "zebra"]);
        // New folders: in a folder, in the root, the player's own by name.
        for (dir, typed, path) in [(music, "Neu", "/Music/Neu"), (0, "Top", "/Top"), (0, "Books", "/Books")] {
            let o = name(d, From::In(dir), To::Make, typed);
            assert_eq!(o, Outcome::Made(locate(d.vol, path)), "{path}");
        }
        // What stays, and what no name is.
        for (path, why) in [
            ("/Books", Why::ByName),
            ("/Playlists", Why::ByName),
            ("/.orpheus", Why::ByName),
            ("/.orpheus/hidden.m3u", Why::ByName),
        ] {
            let l = locate(d.vol, path);
            assert_eq!(d.act(From::File(l), To::Look), Outcome::Look(Some(why)), "{path}");
            assert_eq!(name(d, From::File(l), To::Rename, "x"), Outcome::NotNamed, "{path}");
        }
        let own = cluster(d.vol, "/.orpheus");
        assert_eq!(d.act(From::In(own), To::Look), Outcome::Look(Some(Why::ByName)));
        let books = cluster(d.vol, "/Books");
        assert_eq!(d.act(From::In(books), To::Look), Outcome::Look(None));
        assert_eq!(d.act(From::In(0), To::Look), Outcome::Look(None));
        assert_eq!(name(d, From::In(own), To::Make, "x"), Outcome::NotNamed);
        let top = locate(d.vol, "/top.mp3");
        for typed in ["a/b.mp3", "a:b.mp3", "", "end.", &"x".repeat(600)] {
            assert_eq!(name(d, From::File(top), To::Rename, typed), Outcome::NotNamed, "{typed:?}");
        }
        assert_eq!(read(d.vol, "/top.mp3").unwrap(), "5");
        // An automated test may not, and the guard stands.
        d.cfg.free = false;
        assert_eq!(name(d, From::File(top), To::Rename, "y.mp3"), Outcome::NotNamed);
        assert_eq!(name(d, From::In(music), To::Make, "y"), Outcome::NotNamed);
        assert!(block_on(d.vol.open("/x", OpenMode::Create)).is_err());
    });
}

#[test]
fn a_folder_is_found_from_a_file() {
    everywhere("place", |d| {
        let l = locate(d.vol, "/Music/Ann/First/1 One.mp3");
        let own = locate(d.vol, "/Music/Ann/First");
        d.desk.find(l.dir);
        assert_eq!(d.run(), [Did::Place(Ok(Some(own)))]);
        let l = locate(d.vol, "/top.mp3");
        d.desk.find(l.dir);
        assert_eq!(d.run(), [Did::Place(Ok(None))]);
        let l = locate(d.vol, "/Playlists/Alpha.m3u8");
        let own = locate(d.vol, "/Playlists");
        d.desk.find(l.dir);
        assert_eq!(d.run(), [Did::Place(Ok(Some(own)))]);
        d.desk.find(0x00FF_FF00);
        assert_eq!(d.run(), [Did::Place(Err(()))]);
    });
}

/// Actions asked for while the lists are still being looked for, and rows
/// of one list wanted while another goes to the queue: both come right.
#[test]
fn work_that_overlaps() {
    everywhere("overlap", |d| {
        let bob = found(d, "bob");
        let whole = d.show(Show::List(bob), 0, 32);
        for steps in 0..40 {
            let (mut e, mut w) = (DirEntry::new(), Work::new());
            d.desk = Desk::new(d.vol);
            found(d, "bob");
            d.rows = Rows::default();
            d.desk.show(Show::List(bob), 0, 32);
            for _ in 0..steps {
                let _ = d.desk.step(d.vol, Waker::noop(), &mut e, &mut w, &d.cfg, &mut d.rows);
            }
            assert!(d.desk.act(From::Row(bob, 1), To::Queue));
            d.desk.find(0x00FF_FF00);
            assert!(d.desk.act(From::List(FAVOURITES), To::Queue));
            let out = d.run();
            assert_eq!(
                out,
                [
                    Did::Place(Err(())),
                    Did::Done(Outcome::Taken { n: 1, at: 0, start_ms: None }),
                    Did::Done(Outcome::Nothing)
                ]
            );
            assert_eq!(d.names(), ["2 Two.mp3"]);
            assert_eq!(d.rows, whole, "after {steps} steps");
        }
        for steps in 0..40 {
            let (mut e, mut w) = (DirEntry::new(), Work::new());
            d.desk = Desk::new(d.vol);
            d.rows = Rows::default();
            d.desk.show(Show::Found, 0, 32);
            for _ in 0..steps {
                let _ = d.desk.step(d.vol, Waker::noop(), &mut e, &mut w, &d.cfg, &mut d.rows);
            }
            let l = locate(d.vol, "/Music/Ann/First/1 One.mp3");
            d.desk.find(l.dir);
            assert_eq!(d.run().len(), 1);
            assert_eq!((d.rows.count, d.rows.whole, d.rows.rows.len()), (3, true, 3), "after {steps} steps");
        }
    });
}

/// The entries of a list as a reader of the card finds them.
fn entries(d: RamDisk, path: &str) -> Vec<String> {
    let mut c = vec![CacheSlot::EMPTY; 4];
    let mut vol = mount(d, None, &mut c);
    let s = read(&mut vol, path).unwrap_or_default();
    s.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).map(ToString::to_string).collect()
}

/// `job` with the power gone after every number of sector writes: the list
/// `path` holds a state `good` accepts, and no other file changed.
fn cut(
    name: &str,
    path: &str,
    job: impl Fn(&mut Driver<'_, '_>),
    good: impl Fn(&[String]) -> bool,
    end: usize,
) {
    for fmt in FORMATS {
        let base = image(name, fmt);
        for cuts in 0..2000 {
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = mount(base.clone(), Some(cuts), &mut c);
            let mut d = Driver::new(&mut vol, all);
            job(&mut d);
            let dev = vol.into_device().inner;
            let whole = !dev.is_cut();
            let e = entries(dev.inner.clone(), path);
            assert!(good(&e), "{name} {}: cut after {cuts}: {e:?}", fmt.label());
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = mount(dev.inner, None, &mut c);
            for (p, data) in FILES.iter().filter(|(p, _)| *p != path) {
                assert_eq!(read(&mut vol, p), Some(String::from_utf8_lossy(data).into_owned()), "{p}");
            }
            if whole {
                assert_eq!(e.len(), end, "{name}: finished");
                assert!(cuts > 0);
                break;
            }
        }
    }
}

#[test]
fn power_cut_in_every_write() {
    let folder = ["1 One.mp3", "2 Two.mp3", "3 Three.flac"].map(|n| format!("../Music/Ann/First/{n}"));
    // A folder into a new list: none, or its first tracks in order.
    cut(
        "cut-new",
        "/Playlists/Playlist 1.m3u8",
        |d| {
            let f = locate(d.vol, "/Music/Ann/First");
            let _ = d.act(From::Folder(f), To::List(NEW));
        },
        |e| folder.starts_with(e),
        3,
    );
    cut(
        "cut-fav",
        FAV,
        |d| {
            let f = locate(d.vol, "/Music/Ann/First/1 One.mp3");
            let _ = d.act(From::File(f), To::List(FAVOURITES));
        },
        |e| folder[..1].starts_with(e),
        1,
    );
    // An entry leaves someone else's list; the others stay as they were.
    let bob = [
        "Caf\u{FFFD}.mp3",
        "..\\Ann\\First\\2 Two.mp3",
        "D:\\Music\\none.mp3",
        "/music/ann/first/1 ONE.MP3",
        "cover.jpg",
        "http://x/y.mp3",
    ];
    cut(
        "cut-out",
        "/Music/Bob/bob.m3u",
        |d| {
            let bob = locate(d.vol, "/Music/Bob/bob.m3u");
            d.desk.opened(bob);
            let _ = d.act(From::Row(OPENED, 1), To::Out);
        },
        |e| e == bob || (e[0] == bob[0] && e[1..] == bob[2..]),
        5,
    );
}

#[test]
fn power_cut_while_deleting() {
    for fmt in FORMATS {
        let base = image("cut-bin", fmt);
        for cuts in 0..100 {
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = mount(base.clone(), Some(cuts), &mut c);
            let l = locate(&mut vol, "/top.mp3");
            let mut d = Driver::new(&mut vol, all);
            let o = d.act(From::File(l), To::Bin);
            let dev = vol.into_device().inner;
            let whole = !dev.is_cut();
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = mount(dev.inner, None, &mut c);
            for (p, data) in FILES.iter().filter(|(p, _)| *p != "/top.mp3") {
                assert_eq!(read(&mut vol, p), Some(String::from_utf8_lossy(data).into_owned()), "{p}");
            }
            if whole {
                assert_eq!(o, Outcome::Deleted(l));
                assert_eq!(read(&mut vol, "/top.mp3"), None);
                break;
            }
        }
    }
}

#[test]
fn playlists_get_names() {
    everywhere("list-names", |d| {
        let name = |d: &mut Driver<'_, '_>, from: From, to: To, typed: &str| {
            typed.clone_into(&mut d.rows.typed);
            let o = d.act(from, to);
            d.rows.typed.clear();
            o
        };
        let names = |d: &mut Driver<'_, '_>| -> Vec<String> {
            d.show(Show::Found, 0, 32).rows.values().map(|r| r.1.clone()).collect()
        };
        let (bob, zebra) = (found(d, "bob"), found(d, "zebra"));
        assert_eq!(d.act(From::List(bob), To::Look), Outcome::Look(None));
        assert_eq!(d.last.as_str(), "/Music/Bob/bob.m3u");
        // It keeps its number (the screen's focus goes by it), not its row.
        let o = name(d, From::List(bob), To::Rename, "zz top.m3u");
        assert!(matches!(o, Outcome::Renamed { folder: false, .. }), "{o:?}");
        assert_eq!(names(d), ["Alpha", "zebra", "zz top"]);
        assert_eq!((found(d, "zz top"), found(d, "zebra")), (bob, zebra));
        assert_eq!(d.show(Show::List(bob), 0, 8).rows[&0].1, "Bob - Coffee");
        // A new one by its name; never over another.
        let one = locate(d.vol, "/Music/Ann/First/1 One.mp3");
        let two = locate(d.vol, "/Music/Ann/First/2 Two.mp3");
        let o = name(d, From::File(one), To::List(NEW), "Party.m3u8");
        assert_eq!(o, Outcome::Added { list: NEW, n: 1 });
        let party = read(d.vol, "/Playlists/Party.m3u8").unwrap();
        assert!(party.contains("1 One.mp3"), "{party}");
        assert_eq!(name(d, From::File(two), To::List(NEW), "PARTY.m3u8"), Outcome::Exists);
        assert_eq!(read(d.vol, "/Playlists/Party.m3u8").unwrap(), party);
        // Without a name it gets a number.
        assert_eq!(d.act(From::File(two), To::List(NEW)), Outcome::Added { list: NEW, n: 1 });
        assert_eq!(names(d), ["Alpha", "Party", "Playlist 1", "zebra", "zz top"]);
        // The Favourites are found by their name.
        assert_eq!(d.act(From::File(one), To::List(FAVOURITES)), Outcome::Added { list: FAVOURITES, n: 1 });
        let fav = locate(d.vol, FAV);
        for from in [From::File(fav), From::List(FAVOURITES)] {
            assert_eq!(d.act(from, To::Look), Outcome::Look(Some(Why::ByName)));
            assert_eq!(name(d, from, To::Rename, "Other.m3u8"), Outcome::NotNamed);
        }
    });
}

/// Bug (TXT-1, 2026-12-30, found by reading): Rename… on an entry that was
/// gone from the card ended with `Nothing`, which is no answer about a name:
/// the player's name buffer stayed with the card task, and every later
/// Rename… said "Could not be changed" until the card was mounted again.
#[test]
fn regress_a_gone_entry_kept_the_name_buffer() {
    everywhere("gone-name", |d| {
        let l = locate(d.vol, "/top.mp3");
        d.vol.set_write_prefix(None);
        block_on(d.vol.remove("/top.mp3")).unwrap();
        d.vol.set_write_prefix(Some("/.orpheus"));
        for (from, to) in [(From::File(l), To::Look), (From::File(l), To::Rename), (From::List(60), To::Look)]
        {
            "x.mp3".clone_into(&mut d.rows.typed);
            assert_eq!(d.act(from, to), Outcome::NotNamed, "{from:?} {to:?}");
        }
    });
}

/// The power goes after any write of a rename or a new folder: the file is
/// whole under the old name, the new one or both, nothing else is touched.
#[test]
fn power_cut_while_naming() {
    for fmt in FORMATS {
        let base = image("cut-name", fmt);
        for (path, to, typed) in [
            ("/top.mp3", To::Rename, "bottom of the card.mp3"),
            ("/Music/Bob", To::Rename, "Robert"),
            ("", To::Make, "New folder"),
        ] {
            for cuts in 0..400 {
                let mut c = vec![CacheSlot::EMPTY; 4];
                let mut vol = mount(base.clone(), Some(cuts), &mut c);
                let from = match to {
                    To::Make => From::In(vol.root().dir_cluster()),
                    _ => From::File(locate(&mut vol, path)),
                };
                let mut d = Driver::new(&mut vol, all);
                typed.clone_into(&mut d.rows.typed);
                let o = d.act(from, to);
                let dev = vol.into_device().inner;
                let whole = !dev.is_cut();
                let mut c = vec![CacheSlot::EMPTY; 4];
                let mut vol = mount(dev.inner, None, &mut c);
                let new = format!("/{}{typed}", if path.starts_with("/Music") { "Music/" } else { "" });
                for (p, data) in FILES {
                    let moved = (!path.is_empty() && p.starts_with(path)).then(|| p.replacen(path, &new, 1));
                    let here = read(&mut vol, p);
                    let there = moved.as_ref().and_then(|m| read(&mut vol, m));
                    let want = String::from_utf8_lossy(data).into_owned();
                    assert!(
                        [&here, &there].iter().any(|r| r.as_ref() == Some(&want)),
                        "{} {p} after {cuts} writes",
                        fmt.label()
                    );
                    assert!(!whole || moved.is_none() || here.is_none(), "{p}: the old name is left");
                }
                if whole {
                    assert!(matches!(o, Outcome::Renamed { .. } | Outcome::Made(_)), "{o:?}");
                    eprintln!("{} {typed}: {cuts} writes", fmt.label());
                    break;
                }
                assert!(cuts < 399);
            }
        }
    }
}

/// The playlists' `finish` and `queue` polled every 200 µs on the RT
/// executor while a notice waited for the UI (thread mode) to make room in
/// its queue: RAM-1's starvation again (found 2026-12-25 by the check of the
/// short waits, PG-4; not seen on a player).
#[test]
fn regress_finish_polled_for_the_ui() {
    // Well above what the UI needs to load its code again (3 ms).
    const { assert!(orpheus_playlist::desk::NOTICE_US >= 10_000) };
}

/// The home folder does not exist and the way to the source is long: how
/// many pieces an action takes and how many of them say they make it.
fn pieces(d: &mut Driver<'_, '_>, from: From, to: To) -> (u32, u32, Did) {
    assert!(d.desk.act(from, to));
    let (mut n, mut makes) = (0, 0);
    loop {
        d.w = Work::new();
        makes += u32::from(d.desk.makes_folder());
        n += 1;
        let did = d.desk.step(d.vol, Waker::noop(), &mut d.e, &mut d.w, &d.cfg, &mut d.rows);
        assert!(n < 200_000, "no end");
        if let Did::Done(_) = did {
            return (n, makes, did);
        }
    }
}

/// 2026-12-26, on the player: the first list of a card, from a folder,
/// beside music. Every piece of the search for the folder's path said it
/// made the lists' folder (34 ms, never room for it beside a track), so
/// each waited for two to four seconds.
#[test]
fn regress_the_search_for_the_first_track_said_it_made_the_folder() {
    for from in 0..4 {
        everywhere(&format!("first{from}"), |d| {
            // A card without the lists' folder.
            d.cfg.home = "/.orpheus/New/Lists";
            block_on(d.vol.create_dir("/.orpheus/New")).unwrap();
            let bob = found(d, "bob");
            let ann = locate(d.vol, "/Music/Ann/First");
            let (from, n) = match from {
                0 => (From::Folder(ann), 3),
                1 => (From::File(locate(d.vol, "/Music/Ann/First/2 Two.mp3")), 1),
                2 => (From::List(bob), 3),
                _ => (From::Row(bob, 3), 1),
            };
            let (all, makes, did) = pieces(d, from, To::List(NEW));
            assert_eq!(did, Did::Done(Outcome::Added { list: NEW, n }), "{from:?}");
            // (A list's row takes a few pieces to find again.)
            let most = if matches!(from, From::List(_) | From::Row(..)) { 12 } else { 1 };
            assert!((1..=most).contains(&makes), "{from:?}: {makes} of {all} pieces");
            let text = read(d.vol, "/.orpheus/New/Lists/Playlist 1.m3u8").unwrap();
            assert_eq!(text.lines().filter(|l| !l.starts_with('#')).count() as u32, n, "{text}");
            // The folder is there now.
            let (_, makes, _) = pieces(d, from, To::List(NEW));
            assert_eq!(makes, 0);
        });
    }
}

/// 2026-12-26, on the player: 2,000 tracks of a hidden folder (Files shows
/// them when asked to) to a new list: the search left hidden folders out,
/// went through the whole card for each track and held up every other
/// action until a restart.
#[test]
fn regress_tracks_of_a_hidden_folder_had_no_path() {
    everywhere("hidden", |d| {
        block_on(put(d.vol, "/.orpheus/deep/Songs/a.mp3", b"a")).unwrap();
        block_on(put(d.vol, "/.orpheus/deep/Songs/b.mp3", b"b")).unwrap();
        let songs = locate(d.vol, "/.orpheus/deep/Songs");
        assert_eq!(d.act(From::Folder(songs), To::List(NEW)), Outcome::Added { list: NEW, n: 2 });
        let text = read(d.vol, "/Playlists/Playlist 1.m3u8").unwrap();
        assert!(text.contains("../.orpheus/deep/Songs/a.mp3"), "{text}");
        // Go to folder finds it as well.
        let a = locate(d.vol, "/.orpheus/deep/Songs/a.mp3");
        d.desk.find(a.dir);
        assert_eq!(d.run(), [Did::Place(Ok(Some(songs)))]);
        // The lists in hidden folders stay out of the found ones.
        let r = d.show(Show::Found, 0, 32);
        assert!(r.rows.values().all(|r| r.1 != "hidden"), "{r:?}");
    });
}

/// A folder deeper than the search goes: its tracks have no path, and the
/// card is gone through for the first of them only.
#[test]
fn a_folder_without_a_way_is_looked_for_once() {
    let mut c = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(image("deep", FORMATS[0]), None, &mut c);
    let mut d = Driver::new(&mut vol, one);
    let deep = "/.orpheus/x/x/x/x/x/x/x/x/x/x/x";
    let mut taken = [0; 2];
    for (n, files) in [(0, 1), (1, 60)] {
        for i in 0..files {
            block_on(put(d.vol, &format!("{deep}/{n}/{i}.mp3"), b"x")).unwrap();
        }
        let f = locate(d.vol, &format!("{deep}/{n}"));
        let (all, _, did) = pieces(&mut d, From::Folder(f), To::List(NEW));
        assert_eq!(did, Did::Done(Outcome::Nothing));
        taken[n] = all;
    }
    assert!(taken[1] < taken[0] + 200, "{taken:?} pieces for 1 and 60 tracks");
}
