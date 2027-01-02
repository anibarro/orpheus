//! What one step of the Books desk costs the card, counted (BOOK-GAP,
//! 2026-12-26): card commands and sectors of every step, by kind, for the worst books there are here
//! (one huge chapter, hundreds of small files, a long folder), on images
//! with the owner's card's geometry (FAT32 and exFAT, 128 KiB clusters)
//! and on the smallest clusters, where chains are longest. While music
//! plays a step that writes is one the card may hold for 200 ms, so which
//! steps write, and how often, is the bound that counts.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

#[path = "common/epubkit.rs"]
mod kit;

use orpheus_books::layout::{self, Metrics, Params};
use orpheus_books::shelf::{
    COLD, Desk, KIND_NAMES, Kind, LibPhase, Phase, Req, STEP_WRITES, Scope, Shelf, StepMem,
};
use orpheus_fs::host::{FileDisk, HostError, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, MountOptions, OpenMode, Sector, Volume};

/// A disk image that notes every command: write or read, first sector,
/// sectors.
struct Log {
    disk: FileDisk,
    ops: Vec<(bool, u32, u32)>,
}

impl BlockDevice for Log {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        self.ops.push((false, lba, buf.len() as u32));
        self.disk.read(lba, buf).await
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        self.ops.push((true, lba, buf.len() as u32));
        self.disk.write(lba, buf).await
    }
    fn sector_count(&self) -> u32 {
        self.disk.sector_count()
    }
}

type Vol<'c> = Volume<'c, Log>;

fn have(tool: &str) -> bool {
    Command::new("sh").arg("-c").arg(format!("command -v {tool}")).output().is_ok_and(|o| o.status.success())
}

/// File system and cluster size of an image.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Card {
    /// As the test card in the player: 58 GB FAT32 (its clusters are
    /// 128 KiB; mkfs.fat makes 64 KiB at most).
    Fat32Big,
    /// The owner's card: exFAT, 128 KiB clusters.
    ExfatBig,
    /// 512-byte clusters: a FAT entry per sector.
    Fat32Small,
}
const CARDS: [Card; 3] = [Card::Fat32Big, Card::ExfatBig, Card::Fat32Small];

fn image(card: Card) -> Option<PathBuf> {
    let (tool, args, bytes): (&str, &[&str], u64) = match card {
        Card::Fat32Big => ("mkfs.fat", &["-F", "32", "-s", "128"], 58 << 30),
        Card::ExfatBig => ("mkfs.exfat", &["-q", "-c", "131072"], 58 << 30),
        Card::Fat32Small => ("mkfs.fat", &["-F", "32", "-s", "1"], 64 << 20),
    };
    if !have(tool) {
        eprintln!("{tool} missing: skipped");
        return None;
    }
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("orpheus-books-steps");
    std::fs::create_dir_all(&d).unwrap();
    let test = std::thread::current().name().unwrap_or("test").replace("::", "-");
    let p = d.join(format!("{test}-{card:?}.img"));
    let _ = std::fs::remove_file(&p);
    // Sparse: only what is written takes room.
    std::fs::File::create(&p).unwrap().set_len(bytes).unwrap();
    assert!(Command::new(tool).args(args).arg(&p).output().unwrap().status.success());
    Some(p)
}

struct Mono;
impl Metrics for Mono {
    fn advance(&self, c: char, _: u8) -> u16 {
        if layout::breaks_around(c) { 12 } else { 6 }
    }
}

const P: Params =
    Params { width: 110, height: 100, line: 16, gap: 3, indent: 8, inset: 8, justify: false, font: 0 };

/// The most any step of a kind did, and the sums.
#[derive(Clone, Copy, Default, Debug)]
struct Most {
    steps: u32,
    reads: usize,
    read_sectors: u32,
    writes: usize,
    write_sectors: u32,
    /// Steps that wrote anything.
    writing: u32,
    all_writes: usize,
}

struct Rig<'c> {
    vol: Vol<'c>,
    sh: Shelf,
    desk: Desk,
    mem: StepMem,
    most: BTreeMap<&'static str, Most>,
    /// Steps whose kind was not foretold.
    unforetold: u32,
}

impl<'c> Rig<'c> {
    fn new(card: Card, cache: &'c mut [CacheSlot]) -> Option<(Rig<'c>, PathBuf)> {
        let p = image(card)?;
        let dev = Log { disk: FileDisk::open(&p).unwrap(), ops: Vec::new() };
        let mut vol = block_on(Volume::mount(dev, cache, MountOptions::default())).unwrap();
        block_on(vol.create_dir("/Books")).unwrap();
        for d in orpheus_books::files::DIRS {
            block_on(vol.create_dir(d)).unwrap();
        }
        let (sh, desk) = (Shelf::new(), Desk::new());
        Some((Rig { vol, sh, desk, mem: StepMem::new(), most: BTreeMap::new(), unforetold: 0 }, p))
    }

    fn put(&mut self, path: &str, data: &[u8]) {
        let mut f = block_on(self.vol.open(path, OpenMode::Truncate)).unwrap();
        block_on(self.vol.write(&mut f, data)).unwrap();
        block_on(self.vol.close(f)).unwrap();
    }

    /// One step: false if there was nothing to do.
    fn step(&mut self, scratch: Option<&mut [u8]>) -> bool {
        let kind = self.desk.next_kind(&self.sh);
        self.vol.device().ops.clear();
        let more = block_on(self.desk.step_with(&mut self.sh, &mut self.vol, &mut self.mem, &Mono, scratch));
        let ops = self.vol.device().ops.clone();
        let name = kind.map_or("none", |k: Kind| KIND_NAMES[k as usize]);
        let m = self.most.entry(name).or_default();
        type Ops = Vec<(bool, u32, u32)>;
        let (r, w): (Ops, Ops) = ops.iter().partition(|o| !o.0);
        m.steps += 1;
        m.reads = m.reads.max(r.len());
        m.read_sectors = m.read_sectors.max(r.iter().map(|o| o.2).sum());
        m.writes = m.writes.max(w.len());
        m.write_sectors = m.write_sectors.max(w.iter().map(|o| o.2).sum());
        m.writing += u32::from(!w.is_empty());
        m.all_writes += w.len();
        self.unforetold += u32::from(kind.is_none() && more);
        more
    }

    /// Steps until nothing is left.
    fn idle(&mut self, mut scratch: Option<&mut [u8]>) {
        for _ in 0..2_000_000 {
            if !self.step(scratch.as_deref_mut()) {
                return;
            }
        }
        panic!("never idle");
    }

    fn report(&mut self, what: &str) {
        eprintln!(
            "--- {what} (unforetold {}, changed sectors left {})",
            self.unforetold,
            self.vol.dirty_sectors()
        );
        for (k, m) in &self.most {
            eprintln!(
                "{k:7} steps {:6} | reads {:3} cmd {:3} sect | writes {:3} cmd {:3} sect | steps writing {:5}, {:6} cmd in all",
                m.steps, m.reads, m.read_sectors, m.writes, m.write_sectors, m.writing, m.all_writes
            );
        }
        self.bounded(what);
    }

    /// No step wrote more than allowed, none under a reading kind.
    fn bounded(&mut self, what: &str) {
        for (k, m) in &self.most {
            assert!(m.writes <= STEP_WRITES as usize, "{what}: a step of {k} writes {} times", m.writes);
            assert!(m.writes == 0 || !["bread", "blay"].contains(k), "{what}: {k} writes");
            // (Many of them the chain of a file in 512-byte clusters.)
            assert!(m.reads <= 32, "{what}: a step of {k} reads {} times", m.reads);
        }
        assert_eq!(self.unforetold, 0, "{what}: steps no kind was said for");
        self.most.clear();
    }

    fn writes(&self) -> usize {
        self.most.values().map(|m| m.all_writes).sum()
    }
}

const PARA: &str = "It was the best of times, it was the worst of times, it was the age of wisdom,\r\nit was the age of foolishness, it was the epoch of belief, it was the epoch\r\nof incredulity, it was the season of Light, it was the season of Darkness.\r\n\r\n";

fn long_text(bytes: usize) -> Vec<u8> {
    let mut s = String::from("Title: A Long Book\r\nAuthor: Nobody\r\n\r\nCHAPTER I.\r\n\r\n");
    while s.len() < bytes {
        s.push_str(PARA);
    }
    s.into_bytes()
}

/// An EPUB of `n` chapters of `paras` paragraphs each.
fn epub(n: usize, paras: usize) -> Vec<u8> {
    use kit::Part;
    let mut parts = vec![
        Part::new("mimetype", b"application/epub+zip", false),
        Part::new(
            "META-INF/container.xml",
            br#"<?xml version="1.0"?><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OEBPS/book.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            true,
        ),
    ];
    let (mut man, mut spine, mut nav) = (String::new(), String::new(), String::new());
    for i in 0..n {
        man.push_str(&format!(
            "<item id=\"c{i}\" href=\"text/c{i}.xhtml\" media-type=\"application/xhtml+xml\"/>"
        ));
        spine.push_str(&format!("<itemref idref=\"c{i}\"/>"));
        nav.push_str(&format!("<li><a href=\"text/c{i}.xhtml#s\">Chapter {i}</a></li>"));
    }
    let opf = format!(
        "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Many Parts</dc:title><dc:creator>Nobody</dc:creator><dc:language>en</dc:language></metadata><manifest><item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>{man}</manifest><spine>{spine}</spine></package>"
    );
    parts.push(Part::new("OEBPS/book.opf", opf.as_bytes(), true));
    let nav = format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><body><nav epub:type=\"toc\"><ol>{nav}</ol></nav></body></html>"
    );
    parts.push(Part::new("OEBPS/nav.xhtml", nav.as_bytes(), true));
    for i in 0..n {
        let mut x = format!("<html><body><h1 id=\"s\">Chapter {i}</h1>");
        for k in 0..paras {
            x.push_str(&format!("<p>{}</p>", kit::sentence(i * 1000 + k, 40)));
        }
        x.push_str("</body></html>");
        parts.push(Part::new(&format!("OEBPS/text/c{i}.xhtml"), x.as_bytes(), true));
    }
    kit::zip(&parts, b"")
}

fn row(r: &Rig<'_>, title: &str) -> u16 {
    (0..r.sh.lib.count).find(|&i| r.sh.lib.row(i).is_some_and(|b| b.title.as_str() == title)).unwrap()
}

/// BOOK-GAP (2026-12-26): one step of a book job could write the card up to
/// fifteen times (the reading state's), a conversion's nine: each write may
/// keep a card busy for 200 ms, and the music stopped. Every step of every
/// kind, for the worst books (one huge chapter, 300 small files, 900 KB of
/// plain text in a long folder), first opened and opened again over the
/// files of the last time.
#[test]
fn regress_book_steps_wrote_the_card_many_times() {
    let one = epub(1, 4000);
    let many = epub(300, 6);
    let text = long_text(900_000);
    for card in CARDS {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let Some((mut r, img)) = Rig::new(card, &mut cache) else { continue };
        let mut scratch = vec![0u8; orpheus_books::inflate::SCRATCH];
        r.put("/Books/a1.txt", &text);
        r.put("/Books/a2.epub", &one);
        r.put("/Books/a3.epub", &many);
        // A long folder.
        for i in 0..150 {
            r.put(
                &format!("/Books/zz a book with quite a long file name {i:03}.txt"),
                b"Title: Small\r\n\r\nx\r\n",
            );
        }
        block_on(r.vol.flush()).unwrap();
        r.vol.set_write_prefix(Some("/.orpheus"));
        eprintln!("===== {card:?}");
        r.sh.request(Req::Library(Scope::BooksFolder));
        r.sh.request(Req::Params(P));
        r.idle(None);
        assert_eq!(r.sh.lib.phase, LibPhase::Ready);
        r.report("search, without the scratch");
        for (title, what) in [("a2", "EPUB, one huge chapter"), ("a3", "EPUB, 300 parts")] {
            // First opened while music plays: no scratch.
            r.desk.mkdir = false;
            let n = row(&r, title);
            r.sh.request(Req::Open(n));
            r.idle(None);
            assert!(r.sh.book.waiting, "it waits for the scratch");
            assert_eq!(r.writes(), 0, "{what}: nothing to write before it has the scratch");
            r.report(&format!("{what}: first opening while music plays"));
            r.desk.mkdir = true;
            r.idle(Some(&mut scratch));
            assert!(r.sh.book.phase == Phase::Ready && r.sh.book.complete);
            r.report(&format!("{what}: the rest with the scratch"));
        }
        r.sh.request(Req::Rows(0));
        r.idle(None);
        let n = row(&r, "A Long Book");
        r.sh.request(Req::Open(n));
        r.idle(None);
        assert!(r.sh.book.phase == Phase::Ready && r.sh.book.complete);
        r.report("plain text");
        // Read here and there, bookmarks, the position saved.
        for i in 0..40 {
            r.sh.request(Req::Permille((i * 379 % 1000) as u16));
            r.idle(None);
            r.sh.request(Req::Seen(r.sh.book.top));
            r.idle(None);
        }
        r.sh.request(Req::Close);
        r.idle(None);
        r.report("reading and closing");
        // The book changed: converted and laid out again over its old files.
        r.vol.set_write_prefix(None);
        r.put("/Books/a1.txt", &text[..500_000]);
        r.put("/Books/a2.epub", &many);
        block_on(r.vol.flush()).unwrap();
        r.vol.set_write_prefix(Some("/.orpheus"));
        r.sh.request(Req::Rescan(Scope::BooksFolder));
        r.idle(None);
        r.report("search again");
        for i in 0..2 {
            r.sh.request(Req::Rows(0));
            r.idle(None);
            r.sh.request(Req::Open(i));
            r.idle(Some(&mut scratch));
            assert!(r.sh.book.phase == Phase::Ready && r.sh.book.complete);
            r.report("a changed book");
        }
        drop(r);
        let _ = std::fs::remove_file(img);
    }
}

/// BOOK-GAP (2026-12-26): music started into an EPUB's conversion lost 17
/// halves of the DAC ring, about 14 and 17 s later: the conversion, its
/// scratch gone, began again at once, truncating and making its files
/// anew with up to four card writes in one step (ten on a card with small
/// clusters), to wait for the scratch after all. Now it writes out what it
/// has, a sector a step, and waits; the rest comes with the scratch.
#[test]
fn regress_music_into_a_conversion_began_it_again() {
    let one = epub(4, 900);
    for card in CARDS {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let Some((mut r, img)) = Rig::new(card, &mut cache) else { continue };
        let mut scratch = vec![0u8; orpheus_books::inflate::SCRATCH];
        r.put("/Books/a2.epub", &one);
        block_on(r.vol.flush()).unwrap();
        r.vol.set_write_prefix(Some("/.orpheus"));
        r.sh.request(Req::Library(Scope::BooksFolder));
        r.sh.request(Req::Params(P));
        r.idle(None);
        r.sh.request(Req::Open(0));
        while r.sh.book.permille < 300 {
            assert!(r.step(Some(&mut scratch)));
        }
        // Into the middle of a chapter.
        for _ in 0..60 {
            assert!(r.step(Some(&mut scratch)));
        }
        r.bounded("converting");
        r.desk.mkdir = false;
        let mut steps = 0;
        while r.step(None) {
            steps += 1;
            assert!(steps <= 12, "it goes on without the scratch");
        }
        assert!(r.sh.book.waiting);
        assert_eq!(r.vol.dirty_sectors(), 0, "left for the next flush of somebody else");
        eprintln!("{card:?}: {steps} steps, {} writes after the music started", r.writes());
        assert!(r.writes() <= 12);
        r.bounded("music starts");
        r.desk.mkdir = true;
        r.idle(Some(&mut scratch));
        assert!(r.sh.book.phase == Phase::Ready && r.sh.book.complete);
        r.bounded("the rest");
        drop(r);
        let _ = std::fs::remove_file(img);
    }
}

/// Found on the player, 2026-12-26 (885c9252): an EPUB opened, or being
/// converted, beside a playing track stood at "Preparing the book 32 %" and
/// never said that it waits for the music to stop. The step that set
/// `waiting` said "nothing changed" (the page is drawn again only after a
/// change), and after one step without the scratch no more work was
/// reported, so a track started later got no step that could notice.
#[test]
fn regress_waiting_epub_did_not_say_so() {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let Some((mut r, img)) = Rig::new(Card::Fat32Big, &mut cache) else { return };
    let mut scratch = vec![0u8; orpheus_books::inflate::SCRATCH];
    r.put("/Books/a2.epub", &epub(4, 900));
    block_on(r.vol.flush()).unwrap();
    r.vol.set_write_prefix(Some("/.orpheus"));
    r.sh.request(Req::Library(Scope::BooksFolder));
    r.sh.request(Req::Params(P));
    r.idle(None);
    // Every step that turns `waiting` says that something changed.
    let told = |r: &mut Rig<'_>, scratch: Option<&mut [u8]>| {
        let was = r.sh.book.waiting;
        let changed = r.step(scratch);
        assert!(changed || r.sh.book.waiting == was, "turned to {} unsaid", !was);
        assert_eq!(r.desk.left(&r.sh, changed).0, changed);
        changed
    };
    // Opened beside a track.
    r.sh.request(Req::Open(0));
    while told(&mut r, None) {}
    assert!(r.sh.book.waiting);
    assert!(r.desk.left(&r.sh, false).1, "the idle loop is to go on with it");
    // The track is stopped.
    while r.sh.book.permille < 300 {
        assert!(told(&mut r, Some(&mut scratch)));
        assert!(!r.sh.book.waiting);
    }
    // The idle loop gave the arena away and has it again: one step without
    // the scratch, no music, nothing to tell.
    assert!(told(&mut r, None));
    while r.vol.dirty_sectors() > 0 && !r.sh.book.waiting && r.desk.next_kind(&r.sh) == Some(Kind::Write) {
        assert!(told(&mut r, Some(&mut scratch)));
    }
    assert!(!r.sh.book.waiting, "said for one step of the idle loop");
    for _ in 0..20 {
        assert!(told(&mut r, Some(&mut scratch)));
        assert!(!r.sh.book.waiting);
    }
    // A track started into the conversion.
    let mut n = 0;
    while told(&mut r, None) {
        n += 1;
        assert!(n <= 14);
    }
    assert!(r.sh.book.waiting);
    r.idle(Some(&mut scratch));
    assert!(r.sh.book.phase == Phase::Ready && r.sh.book.complete);
    drop(r);
    let _ = std::fs::remove_file(img);
}

/// BOOK-GAP (2026-12-26): the kind said after the last step was used for the
/// next one although the reader had been closed since: a `job:blay` step,
/// which never writes, wrote the reading state, 13 card writes.
#[test]
fn regress_kind_said_before_a_request_was_used_after_it() {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let Some((mut r, img)) = Rig::new(Card::Fat32Big, &mut cache) else { return };
    r.put("/Books/a1.txt", &long_text(300_000));
    block_on(r.vol.flush()).unwrap();
    r.vol.set_write_prefix(Some("/.orpheus"));
    r.sh.request(Req::Library(Scope::BooksFolder));
    r.sh.request(Req::Params(P));
    r.idle(None);
    r.sh.request(Req::Open(0));
    while !(r.sh.book.pages > 20 && r.sh.book.window().is_some()) {
        assert!(r.step(None));
    }
    r.sh.request(Req::Seen(orpheus_books::layout::Mark { offset: 100, ..r.sh.book.top }));
    while r.desk.next_kind(&r.sh) != Some(Kind::Layout) {
        assert!(r.step(None));
    }
    r.sh.request(Req::Close);
    let now = r.desk.kind_now(&r.sh, &r.vol);
    assert!(now.is_some() && now != Some(Kind::Layout), "{now:?}");
    // And with changed sectors of any task in the cache: a write.
    r.idle(None);
    r.bounded("closing");
    drop(r);
    let _ = std::fs::remove_file(img);
}

/// Fonts that count how often they are asked.
struct Asked(std::cell::Cell<u32>);
impl Metrics for Asked {
    fn advance(&self, c: char, style: u8) -> u16 {
        self.0.set(self.0.get() + 1);
        Mono.advance(c, style)
    }
}

/// BOOK-GAP (2026-12-26): a `job:blay` step of 210-215 ms in every start of
/// an Opus file beside a half laid out book, 7 halves of the DAC ring lost.
/// It asked the fonts for every character; in that image two functions on
/// the way shared a line of the code cache, 1,000 line loads a step. Now a
/// character met before is not asked for again, and a step that meets many
/// new ones ends early.
#[test]
fn regress_layout_asked_the_fonts_for_every_character() {
    let mut han = String::from("Title: Han\r\n\r\n");
    for i in 0..60_000u32 {
        han.push(char::from_u32(0x4E00 + i.wrapping_mul(7919) % 20_000).unwrap());
        if i % 200 == 199 {
            han.push_str("\r\n\r\n");
        }
    }
    let most = u32::from(COLD) + 31;
    for (name, text, all) in [("letters", long_text(300_000), 300), ("Han", han.into_bytes(), 70_000)] {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let Some((mut r, img)) = Rig::new(Card::Fat32Big, &mut cache) else { return };
        r.put("/Books/a1.txt", &text);
        block_on(r.vol.flush()).unwrap();
        r.vol.set_write_prefix(Some("/.orpheus"));
        r.sh.request(Req::Library(Scope::BooksFolder));
        r.sh.request(Req::Params(P));
        r.idle(None);
        r.sh.request(Req::Open(0));
        let (mut worst, mut sum, mut steps) = (0, 0, 0);
        loop {
            let m = Asked(std::cell::Cell::new(0));
            let layout = r.desk.next_kind(&r.sh) == Some(Kind::Layout);
            let more = block_on(r.desk.step_with(&mut r.sh, &mut r.vol, &mut r.mem, &m, None));
            worst = worst.max(m.0.get());
            sum += m.0.get();
            steps += u32::from(layout);
            if !more {
                break;
            }
        }
        assert!(r.sh.book.complete);
        eprintln!("{name}: {steps} layout steps, at most {worst} characters asked in one, {sum} in all");
        assert!(worst <= most, "{name}: {worst} asked in one step");
        assert!(sum <= all, "{name}: {sum} asked");
        drop(r);
        let _ = std::fs::remove_file(img);
    }
}
