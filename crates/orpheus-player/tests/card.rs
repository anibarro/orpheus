//! The player's files (`orpheus_player::card`) and the step counter's, with
//! the power cut after every sector write of a save, on FAT32 and exFAT: the
//! old values or the new ones, never none.

use orpheus_fs::host::{CowDisk, FaultyDisk, RamDisk, block_on};
use orpheus_fs::{CacheSlot, DirEntry, Error, FsKind, MountOptions, OpenMode, Volume};
use orpheus_player::card::{PLAYER_FILE, QUEUE_FILE, Saved, name_items, open_item, save_queue, save_store};
use orpheus_player::image::{IMAGE_LEN, StoreImage, decode_queue, queue_file_len, queue_id};
use orpheus_player::queue::{self, Item, put_in_order, queue_dir};
use orpheus_player::store::{AutoMarks, Bookmark, Key, PlayerStore, ResumeRecord, load_resume};
use orpheus_player::{Actions, Command, Config, Event, Player, TrackRef};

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

fn locs(seed: u32, n: usize) -> Vec<Item> {
    (0..n as u32).map(|i| Item { dir: seed + i / 9, index: 3 * i, name: (seed ^ i) as u16 }).collect()
}

/// Bug (2026-12-26): the queue's file was emptied and written again: a power
/// cut in between left no queue (and the resume point without its list).
#[test]
fn regress_queue_lost_by_a_power_cut() {
    for (a, b) in [(10, 256), (256, 10), (20, 20), (256, 256)] {
        let (old, new) = (locs(100, a), locs(900, b));
        let save = |l: Vec<Item>| {
            move |v: &mut Vol<'_>| block_on(save_queue(v, &l, &mut vec![0; queue_file_len(256)]))
        };
        every_cut(&format!("queue of {a}, then {b}"), save(old.clone()), save(new.clone()), |v| {
            let mut out = vec![Item::EMPTY; 256];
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

/// Bug (2026-12-31, on the player, 0.86 s at a card that stops now and then):
/// a resume point alone took six writes (the volume marked, the bytes, the
/// file's time, the mark taken back), with a long song's place a new copy of
/// the file. One write for each now, and a cut between the two leaves the
/// long song's new place with the resume point before it, not the reverse.
#[test]
fn regress_a_resume_point_took_six_writes() {
    let resume = |n| ResumeRecord { frame: n, queue_len: 2, ..ResumeRecord::default() };
    let marks = |frame| {
        let mut b = AutoMarks::default();
        b.set(mark(3).track, frame);
        b
    };
    // Save `n`: the resume point `n`, and with `long` the place `n`.
    let save = |v: &mut Vol<'_>, n: u32, long: bool| {
        let mut store = StoreImage::new();
        let _ = store.load(&whole(v, PLAYER_FILE));
        let m = marks(if long { n } else { 1 });
        store.write(if n % 2 == 0 { Key::ResumeA } else { Key::ResumeB }, &resume(u64::from(n)).encode(n));
        if long {
            store.write(Key::AutoMarks, &m.encode());
        }
        block_on(save_store(v, &mut store, &[mark(9)], &m, &mut [0; IMAGE_LEN])) == Saved::Yes
    };
    let read = |v: &mut Vol<'_>| {
        let file = whole(v, PLAYER_FILE);
        let mut store = StoreImage::new();
        let m = *Player::new(Config::default(), &mut store.load(&file)).auto_marks();
        (load_resume(&mut store).unwrap().1, (1..=2).find(|n| m == marks(*n)).expect("a place"))
    };
    for kind in [FsKind::Fat32, FsKind::ExFat] {
        let (ok, base) = mounted(card(kind), None, |v| save(v, 1, true));
        assert!(ok);
        // (The card refuses to sync after its last write: once more the new.)
        let short = [(1, 1), (2, 1), (2, 1)];
        let both = [(1, 1), (1, 2), (2, 2), (2, 2)];
        for (long, want) in [(false, &short[..]), (true, &both[..])] {
            let mut seen = Vec::new();
            for cut in 0.. {
                let (ok, disk) = mounted(base.clone(), Some(cut), |v| save(v, 2, long));
                seen.push(mounted(disk, None, read).0);
                if ok {
                    break;
                }
            }
            assert_eq!(seen, want, "{kind:?}");
        }
    }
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

fn queue_of(v: &mut Vol<'_>, dir: &str) -> Vec<Item> {
    let mut q = vec![];
    block_on(queue_dir(v, dir, |t| q.push(Item::from(t)))).unwrap();
    q
}

fn write(v: &mut Vol<'_>, path: &str) {
    let mut f = block_on(v.open(path, OpenMode::Create)).unwrap();
    block_on(v.write(&mut f, path.as_bytes())).unwrap();
    block_on(v.close(f)).unwrap();
}

/// What the queue item plays: its file's name.
fn plays(v: &mut Vol<'_>, i: Item) -> Option<String> {
    let mut e = DirEntry::new();
    match block_on(open_item(v, i, &mut e)) {
        Ok(()) => Some(e.name().to_owned()),
        Err(Error::NotFound) => None,
        Err(e) => panic!("{e:?}"),
    }
}

/// Bug (2026-12-26): a song in the queue was deleted (in Files, or on a
/// computer) and a new file, a tape or a recording for one, took its
/// directory entry: the queue played that file in its place, and Up next
/// showed its name. The item is passed over now; so it is after a restart,
/// with the queue from the card.
#[test]
fn regress_queue_played_the_file_that_took_a_deleted_songs_place() {
    for kind in [FsKind::Fat32, FsKind::ExFat] {
        mounted(card(kind), None, |v| {
            for d in ["/.orpheus", "/.orpheus/m"] {
                block_on(v.create_dir(d)).unwrap();
            }
            for n in ["one.mp3", "two.mp3", "six.mp3"] {
                write(v, &format!("/.orpheus/m/{n}"));
            }
            let q = queue_of(v, "/.orpheus/m");
            assert!(block_on(save_queue(v, &q, &mut [0; 256])));
            block_on(v.remove("/.orpheus/m/two.mp3")).unwrap();
            assert_eq!(plays(v, q[1]), None);
            write(v, "/.orpheus/m/new.mp3");
            // The new file has the old one's place, or this tests nothing.
            let now = queue_of(v, "/.orpheus/m");
            assert_eq!(now[1].locator(), q[1].locator(), "{kind:?}");
            assert_eq!(plays(v, now[1]).as_deref(), Some("new.mp3"));

            let mut back = [Item::EMPTY; 8];
            let n = decode_queue(&whole(v, QUEUE_FILE), &mut back).unwrap().len as usize;
            for q in [&q[..], &back[..n]] {
                let got: Vec<_> = q.iter().map(|&i| plays(v, i)).collect();
                assert_eq!(got, [Some("one.mp3".into()), None, Some("six.mp3".into())], "{kind:?}");
            }
        });
    }
}

/// A queue in the listing's order keeps the names the card gave; what has
/// none (a folder longer than the queue, a single file from a menu) gets it
/// from the card.
#[test]
fn queue_items_have_their_names() {
    mounted(card(FsKind::ExFat), None, |v| {
        for d in ["/.orpheus", "/.orpheus/m"] {
            block_on(v.create_dir(d)).unwrap();
        }
        for i in [5, 2, 4, 1, 3] {
            write(v, &format!("/.orpheus/m/{i}.mp3"));
        }
        let disk = queue_of(v, "/.orpheus/m");
        let mut sorted = disk.clone();
        sorted.sort_by_key(|&i| plays(v, i));
        for room in [5, 3] {
            let mut q = disk[..room].to_vec();
            for (n, i) in sorted.iter().take(room).enumerate() {
                put_in_order(&mut q, n, i.locator());
            }
            let unnamed = q.iter().filter(|i| i.name == Item::UNNAMED).count();
            assert_eq!(unnamed > 0, room == 3);
            block_on(name_items(v, &mut q));
            assert_eq!(q, sorted[..room]);
        }
    });
}

/// A card that counts the sectors read.
struct Counting(CowDisk, u32);

impl orpheus_fs::BlockDevice for Counting {
    type Error = <CowDisk as orpheus_fs::BlockDevice>::Error;
    async fn read(&mut self, lba: u32, buf: &mut [orpheus_fs::Sector]) -> Result<(), Self::Error> {
        self.1 += buf.len() as u32;
        self.0.read(lba, buf).await
    }
    async fn write(&mut self, lba: u32, buf: &[orpheus_fs::Sector]) -> Result<(), Self::Error> {
        self.0.write(lba, buf).await
    }
    fn sector_count(&self) -> u32 {
        self.0.sector_count()
    }
}

/// What the names of a queue cost before the first song (the coordinator's
/// question, 2026-12-26): a folder of more songs than the queue holds, in an
/// order that has nothing to do with the card's. Measured then on a card of
/// 32 GiB, sectors read on FAT32 and exFAT: 300 songs 102 and 81, 2,000 songs
/// 556 and 414. So the firmware reads them in a pause (`audio::name_queue`);
/// here 300 songs, that it does not get worse.
#[test]
fn what_the_names_of_a_long_folder_cost() {
    let songs = 300u32;
    for kind in [FsKind::Fat32, FsKind::ExFat] {
        let ((), disk) = mounted(card(kind), None, |v| {
            block_on(v.create_dir("/.orpheus")).unwrap();
            block_on(v.create_dir("/.orpheus/m")).unwrap();
            for i in 0..songs {
                // The order on the card: 0, 1, 2 …; by name another one.
                let name = i * 7919 % 10_007;
                write(v, &format!("/.orpheus/m/{name:05} Artist name - Title.mp3"));
            }
            block_on(v.flush()).unwrap();
        });
        let mut cache = vec![CacheSlot::EMPTY; 8];
        let vol = Volume::mount(Counting(disk, 0), &mut cache, MountOptions::default());
        let mut vol = block_on(vol).unwrap();
        let mut all = Vec::new();
        let mut cur = block_on(vol.open_dir("/.orpheus/m")).unwrap();
        let mut e = DirEntry::new();
        while block_on(vol.read_dir(&mut cur, &mut e)).unwrap() {
            all.push((e.name().to_string(), Item::new(e.locator(), e.name())));
        }
        assert_eq!(all.len(), songs as usize);
        let mut q: Vec<Item> = all.iter().take(256).map(|a| a.1).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        for (n, a) in all.iter().take(256).enumerate() {
            put_in_order(&mut q, n, a.1.locator());
        }
        let unnamed = q.iter().filter(|i| i.name == Item::UNNAMED).count();
        let (mut reads, mut hits) = (0, 0);
        for some in q.chunks_mut(1).filter(|i| i[0].name == Item::UNNAMED) {
            let before = vol.device().1;
            block_on(name_items(&mut vol, some));
            let n = vol.device().1 - before;
            reads += n;
            hits += u32::from(n == 0);
        }
        println!("{kind:?}: {unnamed} names, {reads} sectors read, {hits} from the cache alone");
        assert!(unnamed > 50 && reads <= 2 * unnamed as u32);
        assert!(q.iter().zip(&all).all(|(i, a)| *i == a.1));
    }
}

/// TXT-1: the file that plays is renamed. The queue, the current track,
/// bookmarks and the place to resume at follow, also after a restart, and
/// also when nothing plays since the last one.
#[test]
fn a_renamed_song_stays_what_it_was() {
    for (kind, playing) in [(FsKind::Fat32, true), (FsKind::ExFat, true), (FsKind::Fat32, false)] {
        mounted(card(kind), None, |v| {
            for d in ["/.orpheus", "/.orpheus/m"] {
                block_on(v.create_dir(d)).unwrap();
            }
            for n in ["one.mp3", "two.mp3", "six.mp3"] {
                write(v, &format!("/.orpheus/m/{n}"));
            }
            let serial = v.serial();
            let mut q = queue_of(v, "/.orpheus/m");
            let id = queue_id(serial, &q);
            let old = TrackRef::new(serial, q[1].locator(), "two.mp3");
            let other = TrackRef::new(serial, q[2].locator(), "six.mp3");
            let mut store = StoreImage::new();
            let mut p = Player::new(Config::default(), &mut store.load(&[]));
            let mut out = Actions::default();
            let mut ev = |p: &mut Player, s: &mut StoreImage, e| p.handle(e, s, &mut out);
            ev(&mut p, &mut store, Event::Command(Command::PlayQueue { id, len: 3, start: 1 }));
            ev(&mut p, &mut store, Event::Opened { track: old, rate: 48_000, frames: Some(48_000 * 3000) });
            ev(&mut p, &mut store, Event::Position { frame: 480_000 });
            ev(&mut p, &mut store, Event::Command(Command::AddBookmark));
            ev(&mut p, &mut store, Event::Command(Command::Pause));
            let restart = |v: &mut Vol<'_>, p: &Player, s: &mut StoreImage, q: &[Item]| {
                let img = &mut [0; IMAGE_LEN];
                assert!(block_on(save_queue(v, q, &mut [0; 256])));
                assert!(block_on(save_store(v, s, p.bookmarks(), p.auto_marks(), img)) == Saved::Yes);
                let mut s = StoreImage::new();
                let p = Player::new(Config::default(), &mut s.load(&whole(v, PLAYER_FILE)));
                (p, s)
            };
            if !playing {
                (p, store) = restart(v, &p, &mut store, &q);
            }

            block_on(v.rename("/.orpheus/m/two.mp3", "/.orpheus/m/A longer name.mp3")).unwrap();
            let mut e = DirEntry::new();
            block_on(v.stat("/.orpheus/m/A longer name.mp3", &mut e)).unwrap();
            let new = TrackRef::new(serial, e.locator(), e.name());
            assert_ne!(new.locator(), old.locator());
            assert!(queue::renamed(&mut q, old.into(), new.into()));
            assert!(!queue::renamed(&mut q, old.into(), new.into()));
            let now = queue_id(serial, &q);
            p.renamed(old, new, (id, now), &mut store);
            p.renamed(other, other, (0, 0), &mut store);
            // Another file takes the old place.
            write(v, "/.orpheus/m/tape.mp3");

            let (mut p, _) = restart(v, &p, &mut store, &q);
            let mut back = [Item::EMPTY; 3];
            let h = decode_queue(&whole(v, QUEUE_FILE), &mut back).unwrap();
            let names: Vec<_> = back.iter().map(|&i| plays(v, i).unwrap()).collect();
            assert_eq!(names, ["one.mp3", "A longer name.mp3", "six.mp3"]);
            assert_eq!(p.bookmarks().iter().map(|b| b.track).collect::<Vec<_>>(), [new]);
            let r = p.saved().unwrap();
            assert_eq!((r.track, r.frame, r.queue_id, r.pos), (Some(new), 480_000, h.id, 1));
            let mut out = Actions::default();
            assert!(p.resume(h.id, h.len, false, &mut out), "in its queue");
            assert_eq!(p.len(), 3);
        });
    }
}
