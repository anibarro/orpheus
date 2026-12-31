//! Books on a card that fails for a moment or for good, whose power goes, or
//! on which the player saves other files meanwhile: never a short text taken
//! for the whole book, never a lost place (2026-12-30).

#[path = "common/epubkit.rs"]
#[allow(dead_code)]
mod epubkit;

use orpheus_books::files::{self, BOOKS_DIR, BookState, CACHE_DIR, NORM_HEADER, NormHeader, STATE_BYTES};
use orpheus_books::layout::{Metrics, Params};
use orpheus_books::shelf::{Books, LibPhase, Phase, Req, Scope};
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, MountOptions, OpenMode, Sector, Volume};

/// A RAM disk that fails on demand.
struct Card {
    disk: RamDisk,
    /// So many reads inside the sectors `of` fail.
    reads: u32,
    of: core::ops::Range<u32>,
    /// Sector writes still taken.
    writes: u64,
    /// So many write commands fail first.
    refuse: u32,
}

#[derive(Debug)]
struct Refused;

impl BlockDevice for Card {
    type Error = Refused;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), Refused> {
        if self.reads > 0 && lba < self.of.end && lba + buf.len() as u32 > self.of.start {
            self.reads -= 1;
            return Err(Refused);
        }
        self.disk.read(lba, buf).await.map_err(|_| Refused)
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), Refused> {
        if self.refuse > 0 {
            self.refuse -= 1;
            return Err(Refused);
        }
        for (i, s) in buf.iter().enumerate() {
            self.writes = self.writes.checked_sub(1).ok_or(Refused)?;
            self.disk.write(lba + i as u32, core::slice::from_ref(s)).await.map_err(|_| Refused)?;
        }
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        self.disk.sector_count()
    }
}

type Vol<'c> = Volume<'c, Card>;

struct Mono;
impl Metrics for Mono {
    fn advance(&self, _: char, _: u8) -> u16 {
        6
    }
}

const P: Params =
    Params { width: 110, height: 100, line: 16, gap: 3, indent: 8, inset: 8, justify: false, font: 0 };

fn mount(disk: RamDisk, cache: &mut [CacheSlot]) -> Vol<'_> {
    let dev = Card { disk, reads: 0, of: 0..u32::MAX, writes: u64::MAX, refuse: 0 };
    let mut vol = block_on(Volume::mount(dev, cache, MountOptions::default())).unwrap();
    vol.set_write_prefix(Some("/.orpheus"));
    vol
}

/// A card with one book.
fn card(name: &str, book: &[u8]) -> RamDisk {
    let mut disk = RamDisk::new(1 << 14);
    let mut buf = vec![[0u8; 512]; 64];
    block_on(orpheus_fs::format::format(&mut disk, None, 1, &mut buf)).unwrap();
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(disk, &mut cache);
    vol.set_write_prefix(None);
    block_on(async {
        vol.create_dir("/Books").await.unwrap();
        let mut f = vol.open(&format!("/Books/{name}"), OpenMode::Create).await.unwrap();
        vol.write(&mut f, book).await.unwrap();
        vol.close(f).await.unwrap();
        vol.flush().await.unwrap();
        vol.unmount().await.0.disk
    })
}

fn step(b: &mut Books, vol: &mut Vol<'_>) -> bool {
    thread_local!(static SCRATCH: core::cell::RefCell<Vec<u8>> =
        core::cell::RefCell::new(vec![0; orpheus_books::inflate::SCRATCH]));
    SCRATCH.with_borrow_mut(|m| block_on(b.step_with(vol, &Mono, Some(m))))
}

fn idle(b: &mut Books, vol: &mut Vol<'_>) {
    for _ in 0..200_000 {
        if !step(b, vol) {
            return;
        }
    }
    panic!("never idle");
}

/// The library searched, the book asked for.
fn open(vol: &mut Vol<'_>) -> Books {
    let mut b = Books::new();
    b.request(Req::Params(P));
    b.request(Req::Library(Scope::BooksFolder));
    idle(&mut b, vol);
    assert!(b.lib.phase == LibPhase::Ready && b.lib.count == 1);
    b.request(Req::Rows(0));
    idle(&mut b, vol);
    b.request(Req::Open(0));
    b
}

fn file(vol: &mut Vol<'_>, path: &str) -> Option<Vec<u8>> {
    block_on(async {
        let mut f = vol.open(path, OpenMode::Read).await.ok()?;
        let mut v = vec![0; f.size() as usize];
        let n = vol.read_exact_or_eof(&mut f, &mut v).await.unwrap();
        assert_eq!(n, v.len());
        Some(v)
    })
}

fn path(name: &str, dir: &str, ext: &str) -> String {
    files::PathBuf::new().file(dir, files::book_id(&format!("/Books/{name}")), ext).to_string()
}

/// The converted text, if its head says that it is whole.
fn text(vol: &mut Vol<'_>, name: &str) -> Option<Vec<u8>> {
    let t = file(vol, &path(name, CACHE_DIR, "txt"))?;
    let h = NormHeader::decode(&t).filter(|h| h.complete)?;
    Some(t.get(NORM_HEADER..NORM_HEADER + h.text_len as usize).expect("as long as its head says").to_vec())
}

/// A book of each format, 40 KB or more.
fn books() -> [(&'static str, Vec<u8>); 4] {
    let para = |i: usize| format!("Paragraph {i}: Привет, the lamp was lit and the ship came in.");
    let all = |f: &dyn Fn(usize) -> String| (0..500).map(f).collect::<String>();
    let fb2 = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><FictionBook xmlns=\"http://www.gribuser.ru/xml/fictionbook/2.0\"><description><title-info><book-title>F</book-title></title-info></description><body>{}</body></FictionBook>",
        all(&|i| format!("<section><title><p>Part {i}</p></title><p>{}</p></section>", para(i)))
    );
    [
        ("a.txt", all(&|i| format!("{}\r\n\r\n", para(i))).into_bytes()),
        ("b.md", all(&|i| format!("# Part {i}\n\n{}\n\n", para(i))).into_bytes()),
        ("c.fb2", fb2.into_bytes()),
        ("d.epub", epubkit::epub3()),
    ]
}

/// The text a healthy card gives, and the steps of its conversion.
fn healthy(name: &str, disk: RamDisk) -> (Vec<u8>, u32) {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(disk, &mut cache);
    let mut b = open(&mut vol);
    let mut n = 0;
    while b.book.phase != Phase::Ready {
        assert!(step(&mut b, &mut vol));
        n += u32::from(b.book.phase == Phase::Converting);
    }
    idle(&mut b, &mut vol);
    (text(&mut vol, name).unwrap(), n)
}

/// A new start of the player with the card as it is.
fn again(vol: Vol<'_>) -> RamDisk {
    block_on(vol.unmount()).0.disk
}

/// 2026-12-30 (found by reading): a read that failed while a text was
/// converted counted as the end of the book: a TXT, Markdown or FB2 file was
/// cut there, kept as the whole book and shown so from then on. A read is
/// tried again; if the card does not give the bytes, the book is not
/// converted, and is anew at its next opening.
#[test]
fn regress_a_failed_read_ended_the_book() {
    for (name, data) in books() {
        let disk = card(name, &data);
        let (want, steps) = healthy(name, RamDisk::from_bytes(disk.data.clone()));
        for at in [1, 4, steps / 2, steps - 6] {
            for fails in [1, 3, u32::MAX] {
                let mut cache = vec![CacheSlot::EMPTY; 8];
                let mut vol = mount(RamDisk::from_bytes(disk.data.clone()), &mut cache);
                let f = block_on(vol.open(&format!("/Books/{name}"), OpenMode::Read)).unwrap();
                let (lba, n) = block_on(vol.first_run(&f)).unwrap().unwrap();
                assert!(n as usize * 512 >= data.len());
                let mut b = open(&mut vol);
                let mut done = 0;
                while done < at {
                    assert!(step(&mut b, &mut vol));
                    done += u32::from(b.book.phase == Phase::Converting);
                }
                vol.device().of = lba..lba + n;
                vol.device().reads = fails;
                idle(&mut b, &mut vol);
                let what = format!("{name}, {fails} failed reads after step {at} of {steps}");
                if fails <= 3 {
                    assert_eq!(b.book.phase, Phase::Ready, "{what}");
                } else if b.book.phase == Phase::Ready {
                    // (Everything had been read.)
                    assert_eq!(vol.device().reads, u32::MAX, "{what}");
                } else {
                    assert_eq!(b.book.phase, Phase::Failed, "{what}");
                    assert_eq!(text(&mut vol, name), None, "{what}: said to be whole");
                    vol.device().reads = 0;
                    b.request(Req::Open(0));
                    idle(&mut b, &mut vol);
                }
                assert!(text(&mut vol, name) == Some(want.clone()), "{what}: another text");
            }
        }
    }
}

/// 2026-12-30 (found by reading): a write that failed while a book was
/// converted was not noticed; the text with a hole was kept as the whole
/// book. The card refuses one write, or all from then on, at every point of a
/// conversion: no head says that such a text is whole, and a new start of
/// the player converts it.
#[test]
fn regress_a_failed_write_kept_a_book_with_a_hole() {
    for (name, data) in books() {
        let disk = card(name, &data);
        let (want, steps) = healthy(name, RamDisk::from_bytes(disk.data.clone()));
        let mut failed = 0;
        // (Every step of the head and the end; between them one of eleven.)
        let at = (0..steps + 4).filter(|k| *k < 12 || *k + 12 > steps || k % 11 == 0);
        for (at, one) in at.flat_map(|k| [(k, true), (k, false)]) {
            // An older text of the book lies there, whole by its head.
            let mut cache = vec![CacheSlot::EMPTY; 8];
            let mut vol = mount(RamDisk::from_bytes(disk.data.clone()), &mut cache);
            let mut b = open(&mut vol);
            let mut done = 0;
            while done < at && b.book.phase != Phase::Ready {
                assert!(step(&mut b, &mut vol));
                done += 1;
            }
            if one {
                vol.device().refuse = 1;
            } else {
                vol.device().writes = 0;
            }
            for _ in 0..5_000 {
                if !step(&mut b, &mut vol) {
                    break;
                }
            }
            failed += u32::from(b.book.phase == Phase::Failed);
            let what = format!("{name}, step {at} of {steps}, one write refused: {one}");
            if one && b.book.phase == Phase::Ready {
                assert!(text(&mut vol, name).is_none_or(|t| t == want), "{what}: a text with a hole");
                block_on(vol.flush()).unwrap();
            }
            // What is on the card, without what the cache still has.
            let mut cache = vec![CacheSlot::EMPTY; 8];
            let raw = RamDisk::from_bytes(vol.device().disk.data.clone());
            let mut vol = mount(raw, &mut cache);
            if let Some(t) = text(&mut vol, name) {
                assert!(t == want, "{what}: a text with a hole is said to be whole");
            }
            let mut b = open(&mut vol);
            idle(&mut b, &mut vol);
            assert_eq!(b.book.phase, Phase::Ready, "{what}");
            assert!(text(&mut vol, name) == Some(want.clone()), "{what}: another text");
        }
        assert!(failed > 20, "{name}: {failed} conversions failed");
    }
}

/// 13 other files get new content (the volume remembers 12).
fn save_others(vol: &mut Vol<'_>, k: u32) {
    for i in 0..13 {
        block_on(vol.save(&format!("/.orpheus/other{i}.bin"), &[k as u8; 700])).unwrap();
    }
}

fn shown(b: &Books) -> Vec<u8> {
    let (at, w, _) = b.book.window().expect("a page is there");
    w[(b.book.top.offset - at) as usize..].to_vec()
}

/// 2026-12-30: a page stayed open while the player saved 13 other files: the
/// volume refused the book's handles, and the next page was empty. At every
/// stage: converting, laying out, reading.
#[test]
fn regress_a_page_open_while_other_files_were_saved() {
    for (name, data) in books() {
        let disk = card(name, &data);
        let (want, steps) = healthy(name, RamDisk::from_bytes(disk.data.clone()));
        for at in [2, steps / 2, steps + 1, steps + 10, u32::MAX] {
            let mut cache = vec![CacheSlot::EMPTY; 8];
            let mut vol = mount(RamDisk::from_bytes(disk.data.clone()), &mut cache);
            save_others(&mut vol, 0);
            let mut b = open(&mut vol);
            let mut n = 0;
            while n < at && step(&mut b, &mut vol) {
                n += 1;
            }
            save_others(&mut vol, 1);
            idle(&mut b, &mut vol);
            assert!(b.book.phase == Phase::Ready && b.book.complete, "{name} {at}");
            assert!(text(&mut vol, name) == Some(want.clone()), "{name} {at}: another text");
            let pages = b.book.pages;
            for k in 1..5u16 {
                save_others(&mut vol, 2);
                b.request(Req::Permille(k * 200));
                idle(&mut b, &mut vol);
                let (page, top) = (b.book.page_no, b.book.top.offset as usize);
                assert!(page > Some(0) && page < Some(pages), "{name}: page {page:?} of {pages}");
                let s = shown(&b);
                assert!(!s.is_empty() && want[top..].starts_with(&s), "{name}: the page is empty");
            }
        }
    }
}

fn state(vol: &mut Vol<'_>, name: &str) -> Option<u32> {
    let s = file(vol, &path(name, BOOKS_DIR, "pos"))?;
    assert_eq!(s.len(), STATE_BYTES, "a part of the position");
    Some(BookState::decode(&s).expect("a damaged position").pos.offset)
}

/// The place read last is on the card whole or not at all, at whatever write
/// the power goes: the first one of a book, and one over an older one.
#[test]
fn the_position_is_the_old_one_or_the_new_one() {
    let (name, data) = books().into_iter().next().unwrap();
    let mut disk = card(name, &data);
    let mut before = None;
    for k in [300, 700] {
        let mut cuts = 0;
        let mut next = None;
        for writes in 0.. {
            let mut cache = vec![CacheSlot::EMPTY; 8];
            let mut vol = mount(RamDisk::from_bytes(disk.data.clone()), &mut cache);
            let mut b = open(&mut vol);
            idle(&mut b, &mut vol);
            b.request(Req::Permille(k));
            idle(&mut b, &mut vol);
            let top = b.book.top;
            b.request(Req::Seen(top));
            b.request(Req::Close);
            vol.device().writes = writes;
            for _ in 0..200 {
                if !step(&mut b, &mut vol) {
                    break;
                }
            }
            let whole = vol.device().writes > 0;
            let mut cache = vec![CacheSlot::EMPTY; 8];
            let raw = RamDisk::from_bytes(vol.device().disk.data.clone());
            let mut vol = mount(raw, &mut cache);
            let now = state(&mut vol, name);
            assert!(now == before || now == Some(top.offset), "cut after {writes}: {now:?}");
            if whole {
                assert_eq!(now, Some(top.offset));
                next = now;
                disk = again(vol);
                break;
            }
            cuts += 1;
        }
        assert!(cuts >= 2, "{cuts} cuts");
        assert!(next > before);
        before = next;
    }
}

/// The place and the bookmarks kept on the card.
fn places(vol: &mut Vol<'_>, name: &str) -> (u32, Vec<u32>, u32) {
    let raw = file(vol, &path(name, BOOKS_DIR, "pos")).unwrap();
    let s = BookState::decode(&raw).unwrap();
    (s.pos.offset, s.bookmarks().iter().map(|b| b.mark.offset).collect(), files::state_text_len(&raw))
}

/// Texts converted before 2026-12-30 may be short or damaged: they are made
/// once more ([`files::NORM_VERSION`]). The place in the book and its
/// bookmarks stay: at the same bytes if the text is as long as before, else
/// at the same share of the book, at a paragraph's or a word's start; never
/// outside it. Also if the state file is of that time and does not say how
/// long the text was, and if the power goes while the text is made again.
#[test]
fn an_older_text_is_made_again_and_the_places_kept() {
    for (name, data) in books() {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(card(name, &data), &mut cache);
        let mut b = open(&mut vol);
        idle(&mut b, &mut vol);
        for k in [100, 900, 500] {
            b.request(Req::Permille(k));
            idle(&mut b, &mut vol);
            let top = b.book.top;
            b.request(Req::Seen(top));
            if k != 500 {
                b.request(Req::AddBookmark(top));
            }
        }
        let top = b.book.top;
        b.request(Req::Close);
        idle(&mut b, &mut vol);
        let want = text(&mut vol, name).unwrap();
        let len = want.len() as u32;
        let (pos, marks, of) = places(&mut vol, name);
        assert_eq!((pos, marks.len(), of), (top.offset, 2, len), "{name}");
        let txt = path(name, CACHE_DIR, "txt");
        let state = path(name, BOOKS_DIR, "pos");
        let head = NormHeader::decode(&file(&mut vol, &txt).unwrap()).unwrap();
        let kept = file(&mut vol, &state).unwrap();
        // As version 1 left them: a text that was `k` thousandths as long,
        // the places in it, a state file without the length.
        for (k, cut) in [(1000, false), (500, false), (500, true), (1700, false), (1700, true), (3, false)] {
            let what = format!("{name}: {k} thousandths, cut {cut}");
            let was = |x: u32| (u64::from(x) * k / 1000) as u32;
            let mut h = NormHeader { text_len: was(len), ..head }.encode();
            h[4] = 1;
            let sum = h[..28].iter().fold(0u32, |a, &x| a.wrapping_mul(31).wrapping_add(u32::from(x)));
            h[28..].copy_from_slice(&sum.to_le_bytes());
            let mut old = h.to_vec();
            old.resize(NORM_HEADER + was(len) as usize, b'x');
            block_on(vol.save(&txt, &old)).unwrap();
            let mut st = BookState::decode(&kept).unwrap();
            if k != 1000 {
                st.pos.offset = was(st.pos.offset);
                for m in &mut st.marks {
                    m.mark.offset = was(m.mark.offset);
                }
            }
            block_on(vol.save(&state, &st.encode(0)[..files::STATE_OLD])).unwrap();
            let mut b = open(&mut vol);
            let mut converted = 0;
            while step(&mut b, &mut vol) {
                converted += u32::from(b.book.phase == Phase::Converting);
                if cut && converted == 60 {
                    // The power goes: the old text is lost already.
                    b = open(&mut vol);
                    converted += 1;
                }
            }
            assert!(converted > 10 && text(&mut vol, name) == Some(want.clone()), "{what}");
            // (At most a step of the old text's places, and the way back to
            // a paragraph's or a word's start.)
            let near = |at: u32, x: u32| at <= x && x - at <= 48 + 1000 / k as u32 + 1;
            let at = b.book.top.offset;
            if k == 1000 {
                assert_eq!(b.book.top, top, "{what}");
            } else if k > 3 {
                assert!(near(at, top.offset), "{what}: {at} for {}", top.offset);
            }
            for i in 0..2 {
                b.request(Req::Bookmark(i));
                idle(&mut b, &mut vol);
                let at = b.book.top.offset;
                assert!(at < len, "{what}");
                assert!(
                    k == 3 || near(at, marks[usize::from(i)]),
                    "{what}: {at} for {}",
                    marks[usize::from(i)]
                );
                let s = shown(&b);
                assert!(s[0] & 0xC0 != 0x80 && want[at as usize..].starts_with(&s), "{what}");
                assert!((0x10..0x20).contains(&s[0]) || want[at as usize - 1] == b' ' || k == 1000, "{what}");
            }
            b.request(Req::Close);
            idle(&mut b, &mut vol);
            let (p, m, of) = places(&mut vol, name);
            assert!(p < len && m.iter().all(|&x| x < len) && of == len, "{what}: {p} {m:?} {of}");
        }
    }
}

/// 2026-12-30 (found by reading): a failed read of the position file counted
/// as "never read before": the book opened at its start, and its bookmarks
/// were gone with the next page turned. The card fails for a moment, or until
/// the reader gives up, at every step of an opening: the place and the
/// bookmark are still there.
#[test]
fn regress_a_failed_read_lost_the_place() {
    let (name, data) = books().into_iter().next().unwrap();
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(card(name, &data), &mut cache);
    let mut b = open(&mut vol);
    idle(&mut b, &mut vol);
    b.request(Req::Permille(500));
    idle(&mut b, &mut vol);
    let top = b.book.top;
    b.request(Req::Seen(top));
    b.request(Req::AddBookmark(top));
    b.request(Req::Close);
    idle(&mut b, &mut vol);
    let disk = again(vol);
    let mut failed = 0;
    for at in 0..30 {
        for fails in [1, 5, 100] {
            let what = format!("{fails} failed reads from step {at}");
            let mut cache = vec![CacheSlot::EMPTY; 8];
            let mut vol = mount(RamDisk::from_bytes(disk.data.clone()), &mut cache);
            let mut b = open(&mut vol);
            for _ in 0..at {
                step(&mut b, &mut vol);
            }
            vol.device().reads = fails;
            for _ in 0..2_000 {
                if !step(&mut b, &mut vol) {
                    break;
                }
            }
            vol.device().reads = 0;
            if b.book.phase == Phase::Ready {
                assert_eq!(b.book.top, top, "{what}");
                // The next line, as the screen tells it.
                b.request(Req::Seen(top));
                b.request(Req::Said(Some(top.offset + 1)));
            } else {
                assert_eq!(b.book.phase, Phase::Failed, "{what}");
                failed += 1;
            }
            b.request(Req::Close);
            idle(&mut b, &mut vol);
            let (pos, marks, _) = places(&mut vol, name);
            assert_eq!((pos, marks), (top.offset, vec![top.offset]), "{what}");
        }
    }
    assert!(failed > 5, "{failed}");
}

/// 2026-12-30 (found by reading): a folder that could not be read while the
/// library was searched counted as read to its end, and a record that could
/// not be written was left out; the list was kept as whole and the books in
/// it were missing until the owner searched again. The card fails at every
/// step of a search: a list that is not whole is made again at the next
/// start.
#[test]
fn regress_a_failed_search_left_books_out() {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(card("a.txt", b"One book.\n"), &mut cache);
    vol.set_write_prefix(None);
    for d in 0..3 {
        block_on(vol.create_dir(&format!("/Books/{d}"))).unwrap();
        for k in 0..8 {
            let name = format!("/Books/{d}/Book number {k} of folder {d}.txt");
            block_on(vol.save(&name, format!("Title: B{d}{k}\n\nText.\n").as_bytes())).unwrap();
        }
    }
    let disk = again(vol);
    let titles = |disk: RamDisk, fail: Option<(u32, u32, u32)>| {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(disk, &mut cache);
        let mut b = Books::new();
        b.request(Req::Params(P));
        b.request(Req::Library(Scope::BooksFolder));
        let mut n = 0;
        for _ in 0..20_000 {
            if let Some((_, reads, writes)) = fail.filter(|f| f.0 == n) {
                vol.device().reads = reads;
                vol.device().refuse = writes;
            }
            if !step(&mut b, &mut vol) {
                break;
            }
            n += 1;
        }
        assert!(n < 20_000, "never idle: {fail:?}");
        vol.device().reads = 0;
        vol.device().refuse = 0;
        let mut v = Vec::new();
        if fail.is_none() {
            for row in 0..b.lib.count {
                b.request(Req::Rows(row));
                idle(&mut b, &mut vol);
                v.push(b.lib.row(row).unwrap().title.as_str().to_string());
            }
        }
        (v, n, RamDisk::from_bytes(vol.device().disk.data.clone()))
    };
    let (want, steps, _) = titles(RamDisk::from_bytes(disk.data.clone()), None);
    assert_eq!(want.len(), 25);
    for at in 0..steps {
        for (reads, writes) in [(1, 0), (4, 0), (1_000_000, 0), (0, 1), (0, 1_000_000)] {
            let (_, _, disk) = titles(RamDisk::from_bytes(disk.data.clone()), Some((at, reads, writes)));
            let (got, _, _) = titles(disk, None);
            // (A book whose head could not be read goes by its file's name.)
            let named = got.iter().filter(|t| !want.contains(t)).count();
            let what = format!("step {at}, {reads} reads and {writes} writes failed");
            assert!(
                got.len() == want.len() && named <= 1,
                "{what}: {} books, {named} by file name",
                got.len()
            );
        }
    }
}

/// The card fails while a book is laid out and read, at any step, for good:
/// the reader says so or shows the text, and comes to rest. With the card
/// back it opens at a page with the right text, and all its pages are there.
#[test]
fn a_card_that_fails_while_reading() {
    for (name, data) in books() {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(card(name, &data), &mut cache);
        let mut b = open(&mut vol);
        while b.book.phase != Phase::Ready {
            assert!(step(&mut b, &mut vol));
        }
        b.request(Req::Close);
        idle(&mut b, &mut vol);
        let want = text(&mut vol, name).unwrap();
        let disk = again(vol);
        let run = |fail: Option<u32>| {
            let what = format!("{name}, from step {fail:?}");
            let mut cache = vec![CacheSlot::EMPTY; 8];
            let mut vol = mount(RamDisk::from_bytes(disk.data.clone()), &mut cache);
            let mut b = open(&mut vol);
            let (mut n, mut rest) = (0, 0);
            for r in [Req::Permille(700), Req::PrevPage, Req::Chapter(true), Req::Toc(1), Req::LineUp] {
                for _ in 0..20_000 {
                    if fail == Some(n) {
                        vol.device().reads = u32::MAX;
                    }
                    n += 1;
                    rest += 1;
                    if !step(&mut b, &mut vol) {
                        rest = 0;
                        break;
                    }
                }
                assert_eq!(rest, 0, "{what}: never idle");
                if b.book.phase == Phase::Ready && b.book.window().is_some() {
                    let s = shown(&b);
                    assert!(want[b.book.top.offset as usize..].starts_with(&s), "{what}: another text");
                }
                b.request(r);
            }
            vol.device().reads = 0;
            b.request(Req::Open(0));
            idle(&mut b, &mut vol);
            assert!(b.book.phase == Phase::Ready && b.book.complete, "{what}");
            assert!(want[b.book.top.offset as usize..].starts_with(&shown(&b)), "{what}");
            (b.book.pages, n)
        };
        let (pages, steps) = run(None);
        for at in (0..steps).filter(|k| *k < 20 || k % 7 == 0) {
            assert_eq!(run(Some(at)).0, pages, "{name}, from step {at}: pages");
        }
    }
}

/// The card goes to the computer (USB) at any step of a conversion and of the
/// layout, and comes back: the book opens again at its place, whole, with
/// all its pages; also when the card takes no more writes as it goes.
#[test]
fn the_card_goes_and_comes_back() {
    for (name, data) in books() {
        let disk = card(name, &data);
        let (want, steps) = healthy(name, RamDisk::from_bytes(disk.data.clone()));
        for at in (0..steps + 60).filter(|k| *k < 8 || k % 13 == 0) {
            for writes in [u64::MAX, 0] {
                let what = format!("{name}, step {at}, {writes} writes");
                let mut cache = vec![CacheSlot::EMPTY; 8];
                let mut vol = mount(RamDisk::from_bytes(disk.data.clone()), &mut cache);
                let mut b = open(&mut vol);
                for _ in 0..at {
                    step(&mut b, &mut vol);
                }
                let top = (b.book.phase == Phase::Ready).then_some(b.book.top);
                if let Some(top) = top {
                    b.request(Req::AddBookmark(top));
                }
                vol.device().writes = writes;
                block_on(b.suspend(&mut vol, 1_000));
                let raw = RamDisk::from_bytes(vol.device().disk.data.clone());
                let mut cache = vec![CacheSlot::EMPTY; 8];
                let mut vol = mount(raw, &mut cache);
                idle(&mut b, &mut vol);
                assert!(b.book.phase == Phase::Ready && b.book.complete && b.book.pages > 0, "{what}");
                assert!(text(&mut vol, name) == Some(want.clone()), "{what}: another text");
                if top.is_some() && writes > 0 {
                    assert_eq!(b.book.state.bookmarks().len(), 1, "{what}");
                    b.request(Req::DeleteBookmark(0));
                    assert!(b.book.state.bookmarks().is_empty());
                }
            }
        }
    }
}
