//! Is the song read ahead prepared when the join comes? The whole time
//! line: when the next track is asked for, the chores' rule with the needs
//! they learn, the looks into the file (`Ahead`) on a card as the player's,
//! and what each takes. The times are the player's (2026-12-31, 48b5ca9e);
//! the code's own cost is a figure here, not measured.

use orpheus_audio::chore::{self, Ask, Costs, Piece, Verdict};
use orpheus_codec_conformance::mp4gen::Mp4;
use orpheus_codec_conformance::rng::Rng;
use orpheus_codecs::ahead::Ahead;
use orpheus_fs::host::{RamDisk, TimedDisk, block_on};
use orpheus_fs::{CacheSlot, File, FsKind, MountOptions, OpenMode, Run, Volume};

const RATE: u32 = 44_100;
/// Frames of 1.5 halves of the PCM ring (`ROOMY` in the firmware).
const ROOMY: i32 = 2_304;

/// What is played before the join: bytes per second and seconds.
#[derive(Clone, Copy, Debug)]
struct Before {
    bytes_s: u64,
    s: u64,
    stretched: bool,
    /// One card command in so many takes 25 ms (0: none).
    stops: u32,
}

/// How the firmware goes about it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// Image 8a4c4e5b: asked for 256 KiB before the end, one kind of chore,
    /// a new handle for each look.
    Was,
    /// Image 50c96709: the last step of the way through the FAT reads the
    /// data as well, in the same chore as the steps before it, and one need
    /// stands for all looks and steps.
    Joined,
    /// Today's.
    Is,
}

/// What a look after the first takes without its card commands (µs): as in
/// short files on the player (8 to 18 ms in all), and as in one with large
/// tables (15 to 39 ms).
const SHORT: (u32, u32) = (6_000, 16_000);
const LONG: (u32, u32) = (13_000, 37_000);
/// And those into the tables of a 31 MB file: 26 ms (e715d4ed) less their 17
/// card commands (1.1 to 1.4 ms each, by the steps through the FAT).
const BOXES: (u32, u32) = (2_000, 6_000);
/// The one before it, at the file's start: at most 11 ms with its command.
const START_US: u32 = 8_000;

#[derive(Debug, Default)]
struct Went {
    /// Seconds before the join at which it was ready (`None`: it was not).
    ready: Option<f64>,
    looks: u32,
    /// Chores after which the DAC had less than 10 ms.
    pressed: u32,
    /// Chores that outlasted what the DAC had: the first look (36 ms, and
    /// one card command in 40 takes 25 ms here), and any other.
    lost_first: u32,
    lost: u32,
    /// The least it had left after one of the others (µs).
    least: i64,
}

fn song(packets: usize) -> Vec<u8> {
    let samples = (0..packets).map(|i| vec![0x21; 180 + i % 60]).collect();
    Mp4 { samples, moov_first: false, ..Mp4::default() }.write()
}

/// The time line of the last seconds of `before`, block by block.
fn line(file: &[u8], before: Before, way: Way, later: (u32, u32), seed: u64) -> Went {
    // The player's card: 1.9 GB, FAT32, clusters of 16 KiB.
    let mut d = RamDisk::new(1_200 * 2048);
    let mut buf = vec![[0u8; 512]; 64];
    let made = block_on(orpheus_fs::format::format(&mut d, Some(FsKind::Fat32), 7, &mut buf)).unwrap();
    assert_eq!(made.cluster_bytes, 16_384);
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let disk = TimedDisk::new(d, TimedDisk::<RamDisk>::FAST_US);
    let mut vol = block_on(Volume::mount(disk, &mut cache, MountOptions::default())).unwrap();
    for (name, data) in [("/a.m4a", file), ("/b", &[1; 65_536][..])] {
        let mut f = block_on(vol.open(name, OpenMode::Create)).unwrap();
        block_on(vol.write(&mut f, data)).unwrap();
        block_on(vol.close(f)).unwrap();
    }
    let next: File = block_on(vol.open("/a.m4a", OpenMode::Read)).unwrap();
    let mut other = block_on(vol.open("/b", OpenMode::Read)).unwrap();

    let mut rng = Rng::new(seed);
    let mut ahead = Ahead::new();
    ahead.begin();
    let (mut run, mut costs) = (Run::NONE, Costs::<3>::new());
    let mut went = Went { least: i64::MAX, ..Went::default() };
    let end = before.s * 1_000_000;
    let speed = if before.stretched { 2 } else { 1 };
    let (mut now, mut since, mut asked) = (0u64, None, false);
    let mut window = vec![0u8; 8192];
    while now < end {
        // A block of 1,024 frames.
        now += 23_220 / speed;
        let left_bytes = (end - now.min(end)) * before.bytes_s / 1_000_000;
        asked |= left_bytes <= chore::AHEAD_BYTES
            || way != Way::Was
                && chore::ahead_by_time(
                    RATE.into(),
                    Some(end * u64::from(RATE) / 1_000_000),
                    now * u64::from(RATE) / 1_000_000,
                    before.stretched,
                );
        if !asked || ahead.next_read().is_none() {
            continue;
        }
        let far = |vol: &Volume<'_, _>, ahead: &Ahead, run| {
            let mut f = next.clone();
            f.go_on(run);
            f.set_position(ahead.next_read().unwrap_or(0));
            vol.far(&f)
        };
        let kind = match way {
            Way::Was => 0,
            _ if ahead.finding() => 1,
            Way::Is if far(&vol, &ahead, run) => 2,
            _ => 0,
        };
        let seed_us = if way == Way::Is { [20_000, 30_000, 10_000] } else { [10_000, 30_000, 0] }[kind];
        let since_us = *since.get_or_insert(now);
        // What the DAC has after a block: 48 to 57 ms (the budgets in the
        // player's log are 26 to 33 ms and more).
        let head_us = 48_000 + rng.below(9_000) as i64;
        let verdict = chore::decide(&Ask {
            head: (head_us * i64::from(RATE) / 1_000_000) as i32,
            rate: RATE,
            roomy: ROOMY,
            need_us: costs.need(kind, seed_us),
            waited_us: ((now - since_us) / speed) as u32,
            dec_us: 3_500,
            busy_us: 0,
        });
        let budget = match verdict {
            Verdict::Wait => continue,
            Verdict::Run { budget_us } | Verdict::Starved { budget_us } => budget_us,
        };
        since = None;
        // The music's own reads had the volume's cache since the last one.
        for i in 0..8 {
            other.set_position(i * 1_024);
            block_on(vol.read(&mut other, &mut [0; 32])).unwrap();
        }
        let mut t = 0u32;
        let first = ahead.finding();
        let mut piece = Piece::new(0, budget, costs.need(kind, seed_us));
        while let Some(at) = ahead.next_read() {
            if !piece.left(t) {
                break;
            }
            let finding = ahead.finding();
            let mut f = next.clone();
            f.set_position(at);
            let c = vol.device().commands;
            let got = if way != Way::Was {
                f.go_on(run);
                f.set_position(at);
                let mut got = block_on(vol.read_near(&mut f, &mut window, 1)).unwrap();
                if way == Way::Joined && got.is_none() && !vol.far(&f) {
                    got = block_on(vol.read_near(&mut f, &mut window, 1)).unwrap();
                }
                run = f.run();
                got
            } else {
                Some(block_on(vol.read_exact_or_eof(&mut f, &mut window)).unwrap())
            };
            // Before windows began with a sector: a command for each.
            let parts = got.filter(|_| way != Way::Is && at > 0).map_or(0, |n| n as u32 / 512);
            for _ in c..vol.device().commands + parts {
                t += if before.stops > 0 && rng.below(before.stops.into()) == 0 { 25_000 } else { 2_000 };
            }
            let Some(n) = got else {
                // There: the data is a chore of its own.
                if far(&vol, &ahead, run) { continue } else { break }
            };
            // (The first look: 36 ms in all. Those after it: `later`.)
            t += match at {
                _ if finding => 34_000,
                0 if later == BOXES => START_US,
                _ => later.0 + rng.below((later.1 - later.0).into()) as u32,
            };
            went.looks += 1;
            ahead.window(&window[..n], file.len() as u64, Some(b"m4a"));
            if way != Way::Was {
                break;
            }
        }
        costs.observe_piece(kind, piece.end(t).unit, seed_us, true);
        if way == Way::Is && kind == 0 {
            costs.at_least(kind, seed_us);
        }
        let rest = head_us - i64::from(t);
        went.pressed += u32::from(rest < 10_000);
        *(if first { &mut went.lost_first } else { &mut went.lost }) += u32::from(rest < 0);
        if !first {
            went.least = went.least.min(rest);
        }
        now += u64::from(t);
        if ahead.next_read().is_none() && now < end {
            assert!(ahead.ready().is_some() && ahead.start().is_some());
            went.ready = Some((end - now) as f64 / 1e6);
        }
    }
    went
}

/// Bug (the player, 48b5ca9e, 2026-12-31): 3 of 3 joins into a 90-minute
/// M4A opened it in 144 to 154 ms and lost sound, and so did the chores
/// that prepared it. The next song was asked for 256 KiB before the end, 2
/// to 8 s of FLAC; its first look (36 ms) set the need of all others above
/// what the PCM ring can hide, so each of them waited 2 s; and an M4A needs
/// 7 to 10. An ordinary song of 4 minutes was no better off.
#[test]
fn regress_an_m4a_was_half_prepared_at_the_join() {
    // 13 s, 4 minutes, 90 minutes (as many packets as the player's file).
    let songs = [("short", song(600)), ("4 minutes", song(10_300)), ("90 minutes", song(63_282))];
    let flac = Before { bytes_s: 110_000, s: 240, stretched: false, stops: 40 };
    let cases = [
        ("the player's test", Before { bytes_s: 30_750, s: 12, stretched: false, stops: 40 }),
        ("after a FLAC", flac),
        ("after a FLAC, at 2x", Before { stretched: true, ..flac }),
        ("after an MP3", Before { bytes_s: 40_000, s: 200, stretched: false, stops: 40 }),
    ];
    let mut first = 0;
    for (what, file) in &songs {
        for (name, before) in cases {
            for seed in 1..=10 {
                let (was, is) =
                    (line(file, before, Way::Was, SHORT, seed), line(file, before, Way::Is, SHORT, seed));
                assert_eq!(is.lost, 0, "{what}, {name}: a look took longer than the DAC had");
                assert!(is.pressed <= 1, "{what}, {name}: {is:?}");
                first += is.lost_first;
                if before.s > 60 {
                    assert!(was.ready.is_none(), "{what}, {name}: the old way was in time: {was:?}");
                    let ready = is.ready.expect("prepared at the join");
                    assert!(ready > 20.0, "{what}, {name}: ready only {ready:.1} s before the join");
                }
            }
        }
    }
    // The first look is one piece still: a card that stops in it is heard.
    assert!(first <= 12, "{first} of 120");
}

/// With looks as long as the player's into a file with large tables, their
/// need stays above what the ring hides and each waits its 2 s: the 40 s are
/// enough for that after a song of minutes. (After one of 12 s they are not,
/// and a card that stops in such a look is heard: not cured.)
#[test]
fn long_looks_are_through_before_the_join() {
    let file = song(63_282);
    for stretched in [false, true] {
        let before = Before { bytes_s: 110_000, s: 240, stretched, stops: 40 };
        for seed in 1..=20 {
            assert!(line(&file, before, Way::Was, LONG, seed).ready.is_none());
            let ready = line(&file, before, Way::Is, LONG, seed).ready.expect("prepared at the join");
            assert!(ready > 10.0, "ready only {ready:.1} s before the join");
        }
    }
}

/// Bug (the player, 50c96709, 2026-12-31): two of five joins into a 31 MB
/// M4A lost 76 and 588 frames some 78 s before the join. The look into its
/// boxes was let in on what the look before it had cost (11 ms), behind the
/// steps through the FAT, whose last one read the data as well: 45 and
/// 52 ms at budgets of 26 and 29.
#[test]
fn regress_the_look_into_the_boxes_ran_behind_the_way_there() {
    // As many clusters of 16 KiB as in the player's file, and more.
    let song = |n: usize| {
        let samples = (0..n).map(|i| vec![0x21; 5_000 + i % 60]).collect();
        Mp4 { samples, moov_first: false, ..Mp4::default() }.write()
    };
    let before = Before { bytes_s: 110_000, s: 240, stretched: false, stops: 0 };
    let (mut was, mut is) = (i64::MAX, i64::MAX);
    for file in [song(6_000), song(12_000)] {
        for seed in (1..80).step_by(2) {
            was = was.min(line(&file, before, Way::Joined, BOXES, seed).least);
            let i = line(&file, before, Way::Is, BOXES, seed);
            is = is.min(i.least);
            let ready = i.ready.expect("prepared at the join");
            assert!(ready > 25.0, "ready only {ready:.1} s before the join");
        }
    }
    assert!(was < 10_000, "the old way left {was} us at the least");
    assert!(is > 15_000, "{is} us left");
}

/// Bug (the player, 4a418d32, 2026-12-31): a look into the boxes of an M4A
/// was one stretch of 26 ms. It was read from the byte a box starts at: its
/// first and last sector went through the cache, and the 15 between them to
/// a place in memory the card's DMA does not take, so they were read one by
/// one. 17 card commands for 8 KiB. Now a window starts with a sector: one.
#[test]
fn regress_a_window_began_in_the_middle_of_a_sector() {
    let file = song(10_300);
    let mut d = RamDisk::new(100 * 2048);
    block_on(orpheus_fs::format::format(&mut d, Some(FsKind::Fat32), 7, &mut vec![[0; 512]; 64])).unwrap();
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let disk = TimedDisk::new(d, TimedDisk::<RamDisk>::FAST_US);
    let mut vol = block_on(Volume::mount(disk, &mut cache, MountOptions::default())).unwrap();
    let mut f = block_on(vol.open("/a.m4a", OpenMode::Create)).unwrap();
    block_on(vol.write(&mut f, &file)).unwrap();
    block_on(vol.close(f)).unwrap();
    let mut f = block_on(vol.open("/a.m4a", OpenMode::Read)).unwrap();
    // (Words: as the memory the player lends is aligned.)
    let mut words = vec![0u32; 2048];
    let mut commands = |at: u64| {
        let window: &mut [u8] = bytemuck::cast_slice_mut(&mut words);
        f.set_position(at);
        while vol.far(&f) {
            assert_eq!(block_on(vol.read_near(&mut f, window, 1)).unwrap(), None);
        }
        let c = vol.device().commands;
        block_on(vol.read_near(&mut f, window, 1)).unwrap().unwrap();
        vol.device().commands - c
    };
    // As it was, in the middle of the file.
    assert!(commands(200_001) >= 17);
    let (mut a, mut mid) = (Ahead::new(), 0);
    a.begin();
    while let Some(at) = a.next_read() {
        assert_eq!(at % 512, 0);
        // Two where the window ends with the file or a run of clusters.
        assert!(commands(at) <= 2, "{} commands at {at}", commands(at));
        // A read that fails there: given up at once, not asked for again.
        let mut b = Ahead::new();
        b.begin();
        while b.next_read().is_some_and(|x| x != at) {
            let x = b.next_read().unwrap() as usize;
            b.window(&file[x..file.len().min(x + 8192)], file.len() as u64, Some(b"m4a"));
        }
        for _ in 0..2 {
            b.window(&[], file.len() as u64, Some(b"m4a"));
        }
        assert!(b.next_read().is_none(), "asked again at {at}");
        let at = at as usize;
        a.window(&file[at..file.len().min(at + 8192)], file.len() as u64, Some(b"m4a"));
        mid += 1;
    }
    assert!(mid > 5 && a.ready().is_some() && a.start().is_some());
}
