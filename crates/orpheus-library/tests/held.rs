//! How long the background work on the card holds the CPU at a stretch
//! (REST-1): the library's update and a folder's index, in the firmware's
//! sessions, on a card that answers at once and on one that takes 0.2 s for
//! every write command.

mod common;

use std::task::Poll;

use orpheus_fs::host::{RamDisk, TimedDisk, block_on};
use orpheus_fs::{CacheSlot, DirEntry, MountOptions, Volume};
use orpheus_index::card::{CardIo, Handles, Mode, make_dirs};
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

fn mount(disk: RamDisk, write_us: u64, cache: &mut [CacheSlot]) -> Vol<'_> {
    let opts = MountOptions { read_only: false, write_prefix: Some("/.orpheus"), partition: None };
    block_on(Volume::mount(TimedDisk::new(disk, write_us), cache, opts)).expect("mount")
}

/// The library's update (`library::slot`): the longest stretch (µs).
fn library(disk: RamDisk, write_us: u64) -> u64 {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(disk, write_us, &mut cache);
    block_on(make_dirs(&mut vol, orpheus_library::journal::FILE, Some(LIBRARY_DIR)));
    let mut st = Suspended::new(SCRATCH, Config { serial: 77, ..Config::default() }).unwrap();
    let mut scratch = vec![0u8; SCRATCH];
    let (mut h, mut e, mut tags) = (Handles::new(), DirEntry::new(), TagState::new());
    let mut all: Vec<(u64, String)> = Vec::new();
    loop {
        vol.device().rested();
        let mut at = String::new();
        let done = block_on(std::future::poll_fn(|cx| {
            let io = CardIo::new_in(&mut vol, cx, &mut h, Mode::Write { alt: false }, LIBRARY_DIR);
            let mut src = CardTags::new(&io, &mut tags, &mut e);
            let r = st.step_in(&mut scratch, &mut io.store(), &mut src, BUDGET).unwrap();
            at = format!("{r:?}");
            let done = matches!(r, Progress::Done(_));
            if done {
                io.close_all().unwrap();
            }
            Poll::Ready(done)
        }));
        at.truncate(48);
        all.push((vol.device().held, at));
        if done {
            break;
        }
    }
    tell("library", write_us, &all);
    all.into_iter().max().unwrap().0
}

/// A folder's index: in the background (`audio::build_slot`), or at once
/// for a small folder (`inline`: `Server::index_now`).
fn index(disk: RamDisk, write_us: u64, inline: bool) -> u64 {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = mount(disk, write_us, &mut cache);
    let mut e = DirEntry::new();
    let start = block_on(vol.open_dir("/Artist 000")).unwrap();
    let mut cur = start;
    let mut scratch = vec![0u8; SORT_SCRATCH];
    let mut b = Sorter::new(&mut scratch, start.dir_cluster(), Spec::default(), 0).unwrap();
    block_on(make_dirs(&mut vol, b.file(), None));
    let mut h = Handles::new();
    let mut all: Vec<(u64, String)> = Vec::new();
    loop {
        vol.device().rested();
        let mut at = String::new();
        let done = block_on(std::future::poll_fn(|cx| {
            let io = CardIo::new(&mut vol, cx, &mut h, Mode::Write { alt: inline });
            let mut src = io.dir(start, &mut cur, &mut e);
            let budget = if inline { 256 } else { SORT_BUDGET };
            let r = b.step(&mut io.store(), &mut src, budget).unwrap();
            at = format!("{r:?}");
            let done = matches!(r, orpheus_index::Progress::Done(_));
            if done {
                io.close_all().unwrap();
            }
            Poll::Ready(done)
        }));
        at.truncate(48);
        all.push((vol.device().held, at));
        if done {
            break;
        }
    }
    tell(if inline { "index, whole" } else { "index, steps" }, write_us, &all);
    all.into_iter().max().unwrap().0
}

/// The longest steps, for `--nocapture`.
fn tell(what: &str, write_us: u64, all: &[(u64, String)]) {
    let mut v = all.to_vec();
    v.sort_unstable_by(|a, b| b.cmp(a));
    v.truncate(4);
    println!("{what}, a write {write_us} us: {} steps, longest {v:?}", all.len());
}

/// Bug (2026-12-30, found by this count after the player's third watchdog
/// reset in a week): on a card that takes 0.2 s for a write command, one step
/// of the library's update held the CPU for 9 s and the index of a small
/// folder for 11 s; the watchdog waits 5.6 s. A step now ends at the next
/// place it can after two writes (`Storage::tired`). What is left is one
/// file closed and another one made.
#[test]
fn regress_the_library_update_held_a_slow_card_for_9_seconds() {
    let (few, many) = (card(12, 90), card(1, 3000));
    for (w, most) in [(Disk::FAST_US, 60_000), (Disk::SLOW_US, 3_600_000)] {
        for d in [&few, &many] {
            assert!(library(d.clone(), w) <= most);
            assert!(index(d.clone(), w, false) <= most);
        }
        assert!(index(few.clone(), w, true) <= most);
    }
}
