//! The player's files (`orpheus_player::card`) and the step counter's, with
//! the power cut after every sector write of a save, on FAT32 and exFAT: the
//! old values or the new ones, never none.

use orpheus_fs::host::{CowDisk, FaultyDisk, RamDisk, block_on};
use orpheus_fs::{CacheSlot, FsKind, Locator, MountOptions, OpenMode, Volume};
use orpheus_player::card::{PLAYER_FILE, QUEUE_FILE, Saved, save_queue, save_store};
use orpheus_player::image::{IMAGE_LEN, StoreImage, decode_queue, queue_file_len};
use orpheus_player::store::{AutoMarks, Bookmark, Key, PlayerStore, ResumeRecord, load_resume};
use orpheus_player::{Config, Player, TrackRef};

type Vol<'c> = Volume<'c, FaultyDisk<CowDisk>>;

fn card(kind: FsKind) -> CowDisk {
    let mut d = RamDisk::new(300 * 2048);
    let mut buf = vec![[0u8; 512]; 64];
    block_on(orpheus_fs::format::format(&mut d, Some(kind), 7, &mut buf)).unwrap();
    CowDisk::new(d)
}

/// `f` on the card, which takes `writes` sectors: then the power is off.
fn mounted<R>(d: CowDisk, writes: Option<u64>, f: impl FnOnce(&mut Vol<'_>) -> R) -> (R, CowDisk) {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let opts = MountOptions { read_only: false, write_prefix: Some("/.orpheus"), partition: None };
    let mut vol = block_on(Volume::mount(FaultyDisk::new(d, writes), &mut cache, opts)).unwrap();
    let r = f(&mut vol);
    (r, vol.into_device().inner)
}

fn whole(vol: &mut Vol<'_>, path: &str) -> Vec<u8> {
    let Ok(mut f) = block_on(vol.open(path, OpenMode::Read)) else { return vec![] };
    let mut v = vec![0; f.size() as usize];
    block_on(vol.read_exact_or_eof(&mut f, &mut v)).unwrap();
    v
}

/// `old` is saved, then `new` with a cut at every write; `is` reads the
/// file as the firmware does: `Some(false)`: the old one, `Some(true)`: the
/// new one, `None`: neither.
fn every_cut(
    what: &str,
    mut old: impl FnMut(&mut Vol<'_>) -> bool,
    mut new: impl FnMut(&mut Vol<'_>) -> bool,
    is: impl Fn(&mut Vol<'_>) -> Option<bool>,
) {
    for kind in [FsKind::Fat32, FsKind::ExFat] {
        let (ok, base) = mounted(card(kind), None, &mut old);
        assert!(ok);
        let (mut olds, mut news) = (0, 0);
        for cut in 0.. {
            let (saved, disk) = mounted(base.clone(), Some(cut), &mut new);
            let got = mounted(disk, None, &is).0;
            let at = format!("{what}, {kind:?}, cut after {cut} writes");
            match got.unwrap_or_else(|| panic!("{at}: neither the old one nor the new one")) {
                true => news += 1,
                false => olds += 1,
            }
            if saved {
                assert_eq!(got, Some(true), "{at}: said to be saved");
                break;
            }
        }
        println!("{what}, {kind:?}: old after {olds} cuts, new after {news}");
        assert!(olds > 0 && news > 0);
    }
}

fn locs(seed: u32, n: usize) -> Vec<Locator> {
    (0..n as u32).map(|i| Locator { dir: seed + i / 9, index: 3 * i }).collect()
}

/// Bug (2026-12-26): the queue's file was emptied and written again: a power
/// cut in between left no queue (and the resume point without its list).
#[test]
fn regress_queue_lost_by_a_power_cut() {
    for (a, b) in [(10, 256), (256, 10), (20, 20), (256, 256)] {
        let (old, new) = (locs(100, a), locs(900, b));
        let save = |l: Vec<Locator>| {
            move |v: &mut Vol<'_>| block_on(save_queue(v, &l, &mut vec![0; queue_file_len(256)]))
        };
        every_cut(&format!("queue of {a}, then {b}"), save(old.clone()), save(new.clone()), |v| {
            let mut out = vec![Locator { dir: 0, index: 0 }; 256];
            let n = decode_queue(&whole(v, QUEUE_FILE), &mut out)?.len as usize;
            [&old, &new].iter().position(|l| l[..] == out[..n]).map(|i| i == 1)
        });
    }
}

fn mark(i: u32) -> Bookmark {
    let track = TrackRef { serial: 1, dir: i, index: i, name_hash: i };
    Bookmark { track, frame: u64::from(i) * 1000, rate: 44_100 }
}

/// Bug (2026-12-26): the bookmarks lie across the first two sectors of
/// `player.bin` and were written in place: a power cut between the two left
/// both halves with a checksum that is neither's, and all bookmarks were
/// gone.
#[test]
fn regress_bookmarks_lost_by_a_power_cut() {
    let old: Vec<Bookmark> = (1..13).map(mark).collect();
    let new: Vec<Bookmark> = (5..21).map(mark).collect();
    let resume = |n| ResumeRecord { frame: n, queue_len: 2, ..ResumeRecord::default() };
    let save = |bm: Vec<Bookmark>, n: u32| {
        move |v: &mut Vol<'_>| {
            let mut store = StoreImage::new();
            let _ = store.load(&whole(v, PLAYER_FILE));
            let key = if n % 2 == 0 { Key::ResumeA } else { Key::ResumeB };
            store.write(key, &resume(u64::from(n)).encode(n));
            store.write(Key::Bookmarks, &[]);
            let img = &mut [0; IMAGE_LEN];
            block_on(save_store(v, &mut store, &bm, &AutoMarks::default(), img)) == Saved::Yes
        }
    };
    every_cut("bookmarks", save(old.clone(), 1), save(new.clone(), 2), |v| {
        let mut store = StoreImage::new();
        let file = whole(v, PLAYER_FILE);
        let p = Player::new(Config::default(), &mut store.load(&file));
        let is = [&old, &new].iter().position(|b| b[..] == *p.bookmarks())? == 1;
        // The resume point goes with them.
        assert_eq!(load_resume(&mut store).unwrap().1, 1 + u32::from(is));
        Some(is)
    });
}

/// Bug (2026-12-26): the step history's file was emptied and written again:
/// a power cut in between lost the week.
#[test]
fn regress_step_history_lost_by_a_power_cut() {
    use orpheus_steps::history::{FILE, History};
    let week = |n: u32| {
        let mut h = History::new();
        for d in 0..7 {
            h.roll(1000 + d);
            h.add(n + d);
        }
        h.encode()
    };
    let save = |n| move |v: &mut Vol<'_>| block_on(v.save(FILE, &week(n))).is_ok();
    every_cut("step history", save(500), save(900), |v| {
        let h = History::decode(&whole(v, FILE))?;
        Some(h.today() == 906 && h.steps_ago(6) == 900)
    });
}

/// A full card: said once for the bookmarks, the old ones stay, and with
/// room again they are saved.
#[test]
fn a_full_card_is_told_once() {
    mounted(card(FsKind::Fat32), None, |v| {
        let mut store = StoreImage::new();
        let save = |v: &mut Vol<'_>, store: &mut StoreImage, bm: &[Bookmark], new: bool| {
            if new {
                store.write(Key::Bookmarks, &[]);
            }
            block_on(save_store(v, store, bm, &AutoMarks::default(), &mut [0; IMAGE_LEN]))
        };
        let read = |v: &mut Vol<'_>| {
            let file = whole(v, PLAYER_FILE);
            Player::new(Config::default(), &mut StoreImage::new().load(&file)).bookmarks().to_vec()
        };
        assert_eq!(save(v, &mut store, &[mark(1)], true), Saved::Yes);
        let free = u64::from(block_on(v.free_clusters()).unwrap()) * u64::from(v.cluster_size());
        let mut f = block_on(v.open("/.orpheus/fill", OpenMode::Create)).unwrap();
        block_on(v.reserve(&mut f, free)).unwrap();
        let two = [mark(1), mark(2)];
        assert_eq!(save(v, &mut store, &two, true), Saved::Tell);
        assert_eq!(save(v, &mut store, &two, false), Saved::No);
        assert_eq!(read(v), [mark(1)]);
        // The resume slot alone needs no room.
        let mut other = StoreImage::new();
        other.write(Key::ResumeA, &ResumeRecord::default().encode(1));
        assert_eq!(save(v, &mut other, &[mark(1)], false), Saved::Yes);
        // Another bookmark is another word.
        assert_eq!(save(v, &mut store, &[mark(3)], true), Saved::Tell);
        block_on(v.set_len(&mut f, 0)).unwrap();
        block_on(v.close(f)).unwrap();
        assert_eq!(save(v, &mut store, &two, false), Saved::Yes);
        assert_eq!(read(v), two);
    });
}
