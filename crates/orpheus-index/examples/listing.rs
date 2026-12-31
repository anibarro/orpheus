//! One piece of a folder's listing after the other, as the player makes
//! them beside music (`media::Server::step`), for `cargo xtask per-step`
//! (xtask/src/perstep.rs): each lies between two calls of
//! [`orpheus_step_mark`], and a line on stdout says what kind it was.
//!
//! `listing IMAGE`: IMAGE is a freshly formatted card.

use std::task::Poll;

use orpheus_fs::host::{FileDisk, block_on};
use orpheus_fs::{CacheSlot, DirCursor, DirEntry, MountOptions, OpenMode, PathWalk, Volume};
use orpheus_index::card::{CardIo, Handles, Lookup, Mode, Place, is_dot, spin, src_entry};
use orpheus_index::{
    Builder, EntryKind, FileName, Index, LetterTable, Locator, Progress, Row, Signature, SortBy, Spec,
};

/// Between two steps.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn orpheus_step_mark(n: u32) {
    std::hint::black_box(n);
}

type Vol<'c> = Volume<'c, FileDisk>;
type Io<'a, 'v, 'c> = CardIo<'a, 'v, 'c, FileDisk>;

/// `media`'s sizes: entries and rows of a piece, rows of the window, entry
/// sets of a stretch of the index file's path walk.
const PIECE_ENTRIES: usize = 32;
const PIECE_ROWS: u32 = 8;
const WINDOW: u32 = 32;
const FIND_SETS: u32 = 16;
const LETTER_RUNS: usize = 80;
const FILES: u32 = 100;

const SPEC: Spec = Spec { sort: SortBy::Name, show_hidden: false, audio_only: false, images_only: false };
const ROW0: Row = Row {
    loc: Locator { dir: 0, index: 0 },
    size: 0,
    mtime: 0,
    letter: None,
    kind: EntryKind::Other,
    hidden: false,
};

/// The steps, numbered.
struct Steps(u32);

impl Steps {
    fn step<R>(&mut self, kind: &str, f: impl FnOnce() -> R) -> R {
        println!("{} {kind}", self.0);
        orpheus_step_mark(self.0);
        self.0 += 1;
        let r = f();
        orpheus_step_mark(u32::MAX);
        r
    }
}

/// `media::with_index`: a session that reads, the file reopened where the
/// last one found it.
#[inline(never)]
fn session<R>(
    vol: &mut Vol<'_>,
    f: FileName,
    at: &mut Option<Place>,
    g: impl FnOnce(&Io<'_, '_, '_>) -> R,
) -> R {
    let mut h = Handles::new();
    let mut g = Some(g);
    block_on(std::future::poll_fn(|cx| {
        let io = CardIo::new(vol, cx, &mut h, Mode::Read);
        if let Some(a) = *at {
            io.reuse(&f, a);
        }
        let r = (g.take().unwrap())(&io);
        *at = io.place(&f);
        io.close_all().unwrap();
        Poll::Ready(r)
    }))
}

fn album(vol: &mut Vol<'_>) -> DirCursor {
    block_on(vol.open_dir("/Music/Album")).unwrap()
}

/// The index, made while nothing plays: not one of the steps.
fn build(vol: &mut Vol<'_>) {
    let start = album(vol);
    let (mut scratch, mut h, mut e) = (vec![0u8; 8192], Handles::new(), DirEntry::new());
    let mut cur = start;
    block_on(std::future::poll_fn(|cx| {
        let io = CardIo::new(vol, cx, &mut h, Mode::Write { alt: false });
        let mut b = Builder::new(&mut scratch, start.dir_cluster(), SPEC, 0).unwrap();
        let mut src = io.dir(start, &mut cur, &mut e);
        while !matches!(b.step(&mut io.store(), &mut src, 256).unwrap(), Progress::Done(_)) {}
        io.close_all().unwrap();
        Poll::Ready(())
    }));
}

/// A piece of `Job::Rows`; the letters with the window's last.
fn rows(io: &Io<'_, '_, '_>, ix: &Index, start: u32, mut n: u32, e: &mut DirEntry) -> (u32, bool) {
    let n0 = n;
    let mut rows = [ROW0; 4];
    while n < WINDOW {
        let got = ix.rows(&mut io.store(), start + n, &mut rows).unwrap();
        if got == 0 {
            break;
        }
        for r in &rows[..got] {
            if n - n0 >= PIECE_ROWS {
                return (n, false);
            }
            io.with_vol(|vol, cx| spin(cx, vol.open_locator(r.loc, e))).unwrap();
            std::hint::black_box((e.name(), e.size(), e.modified()));
            n += 1;
        }
    }
    let mut t = LetterTable::<LETTER_RUNS>::EMPTY;
    t.load(ix, &mut io.store()).unwrap();
    std::hint::black_box(&t);
    (n, true)
}

fn main() {
    let img = std::env::args().nth(1).expect("listing IMAGE");
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let dev = FileDisk::open(std::path::Path::new(&img)).unwrap();
    let mut vol = block_on(Volume::mount(dev, &mut cache, MountOptions::default())).unwrap();
    for d in ["/Music", "/Music/Album", "/.orpheus", "/.orpheus/index"] {
        block_on(vol.create_dir(d)).unwrap();
    }
    for i in 0..FILES {
        // In no order, letters outside ASCII among them.
        let k = i * 37 % FILES;
        let first = ["Ab", "\u{c9}t\u{e9}", "Zoo", "the"][k as usize % 4];
        let p = format!("/Music/Album/{first} {k:03} - Track Title Number {k}.mp3");
        let mut f = block_on(vol.open(&p, OpenMode::CreateNew)).unwrap();
        block_on(vol.write(&mut f, p.as_bytes())).unwrap();
        block_on(vol.close(f)).unwrap();
    }
    build(&mut vol);
    block_on(vol.flush()).unwrap();
    // Another start: nothing is known of the card.
    let (dev, r) = block_on(vol.unmount());
    r.unwrap();
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(dev, &mut cache, MountOptions::default())).unwrap();
    vol.set_write_prefix(Some("/.orpheus"));

    let mut s = Steps(0);
    let mut e = DirEntry::new();
    let start = album(&mut vol);
    let (mut cur, mut sig, mut end) = (start, Signature::default(), false);
    let mut focus = None;
    while !end {
        end = s.step("count", || {
            for _ in 0..PIECE_ENTRIES {
                if !block_on(vol.read_dir(&mut cur, &mut e)).unwrap() {
                    return true;
                }
                if !is_dot(&e) {
                    sig.add(&src_entry(&e), e.name());
                    focus = Some(e.locator());
                }
            }
            false
        });
    }
    let dircl = start.dir_cluster();
    let f = FileName::index(dircl, SPEC);
    let (mut walk, mut at) = (PathWalk::START, None);
    let ix = loop {
        let r = s.step("index", || {
            session(&mut vol, f, &mut at, |io| {
                let mut ops = 0;
                let left = || {
                    ops += 1;
                    ops <= 4
                };
                io.find_index(dircl, SPEC, &mut walk, FIND_SETS, left).unwrap()
            })
        });
        match r {
            Lookup::More => {}
            Lookup::Found(ix) => break ix,
            Lookup::Missing => panic!("no index"),
        }
    };
    assert!(ix.is_current(&sig), "the index is of another folder");
    let row = s.step("focus", || {
        session(&mut vol, f, &mut at, |io| ix.position_of(&mut io.store(), focus.unwrap()).unwrap())
    });
    let first = row.unwrap().saturating_sub(WINDOW / 4);
    let (mut n, mut done) = (0, false);
    while !done {
        (n, done) = s.step("rows", || session(&mut vol, f, &mut at, |io| rows(io, &ix, first, n, &mut e)));
    }
    // An unsorted folder's window further down: from a checkpoint on.
    let mut cur = start;
    let mut mark = start.index();
    for _ in 0..40 {
        block_on(vol.read_dir(&mut cur, &mut e)).unwrap();
        mark = cur.index();
    }
    s.step("win", || {
        let mut c = album(&mut vol);
        block_on(vol.seek_dir(&mut c, mark)).unwrap();
        for _ in 0..PIECE_ENTRIES {
            if !block_on(vol.read_dir(&mut c, &mut e)).unwrap() {
                break;
            }
            std::hint::black_box((e.name(), e.size(), e.modified()));
        }
    });
}
