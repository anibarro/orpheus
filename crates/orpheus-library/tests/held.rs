//! How long the background work on the card holds the CPU at a stretch
//! (REST-1): the library's update and a folder's index, in the firmware's
//! sessions, on a card that answers at once and on one that takes 0.2 s for
//! every write command.

mod common;

use std::task::Poll;

use orpheus_fs::host::{RamDisk, TimedDisk, block_on};
use orpheus_fs::{CacheSlot, DirEntry, MountOptions, Volume};
use orpheus_index::card::{CardIo, Handles, Mode, close, make_dirs, settle};
use orpheus_index::{Builder as Sorter, Spec};
use orpheus_library::card::{CardTags, TagState};
use orpheus_library::{Config, LIBRARY_DIR, Progress, Suspended};

type Disk = TimedDisk<RamDisk>;
type Vol<'c> = Volume<'c, Disk>;

/// The firmware's step (`library::BUDGET`, `SCRATCH`; `media::BUILD_BUDGET`,
/// `INDEX_SCRATCH`).
const BUDGET: u32 = 32;
const SCRATCH: usize = 20 * 1024;
const SORT_BUDGET: u32 = 64;
const SORT_SCRATCH: usize = 16 * 1024;

/// A card of `folders` folders with `files` songs each.
fn card(folders: usize, files: usize) -> RamDisk {
    let mut d = RamDisk::new(256 << 11);
    let mut buf = vec![[0u8; 512]; 64];
    block_on(orpheus_fs::format::format(&mut d, None, 77, &mut buf)).expect("format");
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(d, &mut cache, MountOptions::default())).expect("mount");
    block_on(async {
        for a in 0..folders {
            vol.create_dir(&format!("/Artist {a:03}")).await.unwrap();
            for t in 0..files {
                let p = format!("/Artist {a:03}/{t:03} A song with a longer name {}.wav", t * 7919 % 1000);
                let mut f = vol.open(&p, orpheus_fs::OpenMode::CreateNew).await.unwrap();
                vol.write(&mut f, b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x44\xac\0\0\x88\x58\x01\0\x02\0\x10\0data\0\0\0\0").await.unwrap();
                vol.close(f).await.unwrap();
            }
        }
    });
    let (d, r) = block_on(vol.unmount());
    r.unwrap();
    d
}

/// A "write time" above this: a quick card that stops at every so manyth
/// command.
const STOPS: u64 = 1_000_000;

fn mount(disk: RamDisk, write_us: u64, cache: &mut [CacheSlot]) -> Vol<'_> {
    let opts = MountOptions { read_only: false, write_prefix: Some("/.orpheus"), partition: None };
    let mut disk = TimedDisk::new(disk, write_us);
    if write_us > STOPS {
        disk = TimedDisk { write_us: Disk::FAST_US, stops: ((write_us - STOPS) as u32, 210_000), ..disk };
    }
    block_on(Volume::mount(disk, cache, opts)).expect("mount")
}

/// The library's update (`library::slot`): the longest stretch (µs).
fn library(disk: RamDisk, write_us: u64) -> u64 {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(disk, write_us, &mut cache);
    block_on(make_dirs(&mut vol, orpheus_library::journal::FILE, Some(LIBRARY_DIR)));
    let mut st = Suspended::new(SCRATCH, Config { serial: 77, ..Config::default() }).unwrap();
    let mut scratch = vec![0u8; SCRATCH];
    let (mut h, mut e, mut tags) = (Handles::settled(), DirEntry::new(), TagState::new());
    let mut all: Vec<(u64, String)> = Vec::new();
    loop {
        vol.device().rested();
        let mut at = String::new();
        let done = block_on(std::future::poll_fn(|cx| {
            let io = CardIo::new_in(&mut vol, cx, &mut h, Mode::Write { alt: false }, LIBRARY_DIR);
            let mut src = CardTags::new(&io, &mut tags, &mut e);
            let r = st.step_in(&mut scratch, &mut io.store(), &mut src, BUDGET).unwrap();
            at = format!("{r:?}");
            Poll::Ready(matches!(r, Progress::Done(_)))
        }));
        at.truncate(48);
        all.push((vol.device().held, at));
        block_on(settle(&mut vol, &mut h, Mode::Write { alt: false }, Some(LIBRARY_DIR))).unwrap();
        if done {
            block_on(close(&mut vol, &mut h, Mode::Write { alt: false }, Some(LIBRARY_DIR))).unwrap();
            break;
        }
    }
    tell("library", write_us, &all);
    all.into_iter().max().unwrap().0
}

/// A folder's index: in the background (`audio::build_slot`), or at once
/// for a small folder (`inline`: `audio::build_small`).
fn index(disk: RamDisk, write_us: u64, inline: bool) -> u64 {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(disk, write_us, &mut cache);
    let mut all = Vec::new();
    build(&mut vol, Handles::settled(), inline, &mut all);
    tell(if inline { "index, small" } else { "index" }, write_us, &all);
    all.into_iter().max().unwrap().0
}

/// The index of the first folder; every step's stretch into `all`.
fn build(
    vol: &mut Vol<'_>,
    mut h: Handles,
    inline: bool,
    all: &mut Vec<(u64, String)>,
) -> orpheus_index::FileName {
    let mut e = DirEntry::new();
    let start = block_on(vol.open_dir("/Artist 000")).unwrap();
    let mut cur = start;
    let mut scratch = vec![0u8; SORT_SCRATCH];
    let mut b = Sorter::new(&mut scratch, start.dir_cluster(), Spec::default(), 0).unwrap();
    block_on(make_dirs(vol, b.file(), None));
    let mode = Mode::Write { alt: inline };
    loop {
        vol.device().rested();
        let mut at = String::new();
        let done = block_on(std::future::poll_fn(|cx| {
            let io = CardIo::new(vol, cx, &mut h, mode);
            let mut src = io.dir(start, &mut cur, &mut e);
            let r = b.step(&mut io.store(), &mut src, SORT_BUDGET).unwrap();
            at = format!("{r:?}");
            Poll::Ready(matches!(r, orpheus_index::Progress::Done(_)))
        }));
        at.truncate(48);
        all.push((vol.device().held, at));
        block_on(settle(vol, &mut h, mode, None)).unwrap();
        if done {
            block_on(close(vol, &mut h, mode, None)).unwrap();
            return b.file();
        }
    }
}

/// The longest steps, for `--nocapture`.
fn tell(what: &str, write_us: u64, all: &[(u64, String)]) {
    let mut v = all.to_vec();
    v.sort_unstable_by(|a, b| b.cmp(a));
    v.truncate(4);
    println!("{what}, a write {write_us} us: {} steps, longest {v:?}", all.len());
}

/// The most write commands in one stretch: a new cluster's FAT sector in both
/// copies, and the data.
const MOST: u64 = 3;

/// Bug (2026-12-30, found by this count after the player's third watchdog
/// reset in a week): on a card that takes 0.2 s for a write command, one step
/// of the library's update held the CPU for 9 s and the index of a small
/// folder for 11 s; the watchdog waits 5.6 s. A step now ends at the next
/// place it can after a write (`Storage::tired`).
///
/// Bug (2026-12-31, the suite on the player): steps of several commands were
/// left, a file closed, made or deleted and the volume's flag set, up to 17
/// in one session. On a card whose writes stop for 0.2 s the screen waited
/// 0.84 s for a folder's index and 1.05 s for the library's update. They are
/// done between the sessions now (`card::settle`).
#[test]
fn regress_the_library_update_held_a_slow_card_for_9_seconds() {
    let (few, many) = (card(12, 90), card(1, 3000));
    for (w, most) in [(Disk::FAST_US, 30_000), (Disk::SLOW_US, MOST * Disk::SLOW_US + 30_000)] {
        for d in [&few, &many] {
            assert!(library(d.clone(), w) <= most);
            assert!(index(d.clone(), w, false) <= most);
        }
        assert!(index(few.clone(), w, true) <= most);
    }
}

/// The same on a card like the player's of 2026-12-31: quick, but it stops
/// for 0.21 s at every so manyth command, read or write. No more than two
/// stops fall into one stretch.
#[test]
fn regress_a_card_that_stops_now_and_then_held_the_screen_for_a_second() {
    let (few, many) = (card(12, 90), card(1, 3000));
    const TWO: u64 = 2 * 210_000 + 40_000;
    for every in [8, 20] {
        for d in [&few, &many] {
            assert!(library(d.clone(), STOPS + every) <= TWO);
            assert!(index(d.clone(), STOPS + every, false) <= TWO);
        }
        assert!(index(few.clone(), STOPS + every, true) <= TWO);
    }
}

/// What is done between the sessions gives the same index as done in them.
#[test]
fn an_index_is_the_same_settled_or_not() {
    let read = |d: RamDisk, h: Handles| {
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let mut vol = mount(d, 0, &mut cache);
        let name = build(&mut vol, h, false, &mut Vec::new());
        let digit = &name.as_str()[7..8];
        let path = format!("/.orpheus/index/{digit}/{}", name.as_str());
        let mut f = block_on(vol.open(&path, orpheus_fs::OpenMode::Read)).unwrap();
        let mut b = vec![0u8; f.size() as usize];
        assert_eq!(block_on(vol.read(&mut f, &mut b)).unwrap(), b.len());
        b
    };
    for n in [1, 90, 3000] {
        let d = card(1, n);
        let a = read(d.clone(), Handles::new());
        assert!(a.len() > n * 32);
        assert!(a == read(d, Handles::settled()), "{n} files");
    }
}
