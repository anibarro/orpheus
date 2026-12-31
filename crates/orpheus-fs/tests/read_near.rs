//! `Volume::read_near`: a place far in a file found in bounded steps, the
//! run of clusters found carried from one copy of the handle to the next.

mod common;

use common::*;
use orpheus_fs::host::{RamDisk, TimedDisk, block_on, near_as_read};
use orpheus_fs::{CacheSlot, DirEntry, MountOptions, OpenMode, Run, Volume};

type Timed<'c> = Volume<'c, TimedDisk<RamDisk>>;

/// A volume of `fmt` with `/a`, `clusters` long, laid out in pieces of
/// `piece` clusters (0: in one).
fn with_file<'c>(
    name: &str,
    fmt: Fmt,
    clusters: usize,
    piece: usize,
    cache: &'c mut [CacheSlot],
) -> (Timed<'c>, Vec<u8>) {
    let img = scratch(name).join("fs.img");
    make_image(&img, fmt);
    let disk = TimedDisk::new(RamDisk::load(&img).unwrap(), TimedDisk::<RamDisk>::FAST_US);
    std::fs::remove_file(&img).unwrap();
    let mut vol = block_on(Volume::mount(disk, cache, MountOptions::default())).unwrap();
    let cs = vol.cluster_size() as usize;
    let data = Rng(7).bytes(clusters * cs - cs / 3);
    block_on(async {
        let mut a = vol.open("/a", OpenMode::CreateNew).await.unwrap();
        let mut b = vol.open("/b", OpenMode::CreateNew).await.unwrap();
        for d in data.chunks(if piece == 0 { data.len() } else { piece * cs }) {
            vol.write(&mut a, d).await.unwrap();
            if piece > 0 {
                vol.write(&mut b, &vec![1; cs]).await.unwrap();
            }
        }
        vol.close(a).await.unwrap();
        vol.close(b).await.unwrap();
        vol.flush().await.unwrap();
    });
    (vol, data)
}

#[test]
fn the_same_bytes_as_read_everywhere() {
    for fmt in matrix() {
        for piece in [0, 1, 7] {
            let mut c = cache();
            let (mut vol, _) = with_file(&format!("near-{}-{piece}", fmt.label()), fmt, 300, piece, &mut c);
            block_on(async {
                let (mut cur, mut e) = (vol.root(), DirEntry::new());
                while vol.read_dir(&mut cur, &mut e).await.unwrap() {
                    for n in [1, 700, 8192] {
                        near_as_read(&mut vol, &e, &mut vec![0; n]).await.unwrap();
                    }
                }
            });
        }
    }
}

/// Bug (the player, 48b5ca9e, 2026-12-31): 3 of 3 joins into a 90-minute
/// M4A lost sound. Every look at the file read ahead took a fresh handle,
/// and the first read of one walks the FAT over the file's whole run of
/// clusters, wherever it reads: up to 29 card commands for one window with
/// 4 KiB clusters, more in a longer file. Now one step looks at one sector
/// of the FAT, and what it found is kept.
#[test]
fn regress_every_look_at_a_long_file_walked_its_whole_chain() {
    // 20,000 clusters of 4 KiB: 157 sectors of a FAT32.
    let mut c = vec![CacheSlot::EMPTY; 8];
    let (mut vol, data) = with_file("near-long", Fmt::Fat(32, 8, 300), 20_000, 0, &mut c);
    let next = block_on(vol.open("/a", OpenMode::Read)).unwrap();
    let mut buf = vec![0u8; 8192];
    let far = (data.len() - 100_000) & !511;
    let places = [0, 0, far, far + 512, far + 20_480, far + 1_024];

    // As it was: a copy of the handle for each look.
    let mut most = 0;
    for at in places {
        let mut f = next.clone();
        f.set_position(at as u64);
        let c = vol.device().commands;
        block_on(vol.read_exact_or_eof(&mut f, &mut buf)).unwrap();
        most = most.max(vol.device().commands - c);
    }
    assert!(most > 150, "{most}");

    let (mut run, mut steps, mut sum) = (Run::NONE, 0, 0);
    for at in places {
        loop {
            let mut f = next.clone();
            f.go_on(run);
            f.set_position(at as u64);
            let c = vol.device().commands;
            let got = block_on(vol.read_near(&mut f, &mut buf, 1)).unwrap();
            let c = vol.device().commands - c;
            run = f.run();
            steps += 1;
            sum += c;
            // One of the FAT, or the parts of 8 KiB.
            assert!(c <= if got.is_some() { 2 } else { 1 }, "{c} commands in a step");
            if let Some(n) = got {
                assert!(n == 8192 && buf[..] == data[at..at + n]);
                break;
            }
        }
    }
    assert!(sum < 175 && steps < 170, "{sum} commands in {steps} steps");
}

/// Bug (the player, 50c96709, 2026-12-31): the look that came to the tables
/// of a 31 MB M4A took 45 and 52 ms beside an ALAC and 76 and 588 frames of
/// it were lost: the step that found the place in the FAT read the data as
/// well, behind the steps before it. Now a step reads the FAT or the data,
/// and `far` says before it which.
#[test]
fn regress_the_way_to_a_place_and_its_data_were_one_step() {
    for piece in [0, 1, 7] {
        let mut c = vec![CacheSlot::EMPTY; 8];
        let (mut vol, data) =
            with_file(&format!("near-way-{piece}"), Fmt::Fat(32, 8, 300), 3_000, piece, &mut c);
        let next = block_on(vol.open("/a", OpenMode::Read)).unwrap();
        // Whole sectors: one command, but at the file's end and at a break.
        let mut buf = vec![0u8; 8192];
        let (mut run, mut ways) = (Run::NONE, 0);
        for at in [0, 512, data.len() / 1024 * 512, (data.len() - 20_000) & !511] {
            for asks in 0.. {
                assert!(asks < 200, "no way there");
                let mut f = next.clone();
                f.go_on(run);
                f.set_position(at as u64);
                let (far, c) = (vol.far(&f), vol.device().commands);
                let got = block_on(vol.read_near(&mut f, &mut buf, 1)).unwrap();
                let c = vol.device().commands - c;
                run = f.run();
                ways += u32::from(far);
                assert_eq!(got.is_none(), far, "{piece}: at {at}");
                if let Some(n) = got {
                    assert!(n == 8192 && buf[..] == data[at..at + n]);
                    assert!(piece != 0 || c == 1, "{c} commands for the data");
                    break;
                }
            }
        }
        assert!(ways >= 2, "{piece}: {ways}");
    }
}

/// A run of another file, or one that does not fit, is not taken.
#[test]
fn a_run_that_cannot_be_the_files_is_not_taken() {
    let mut c = cache();
    let (mut vol, data) = with_file("near-other", Fmt::Fat(16, 1, 16), 300, 0, &mut c);
    let mut a = block_on(vol.open("/a", OpenMode::Read)).unwrap();
    let mut b = block_on(vol.open("/b", OpenMode::ReadWrite)).unwrap();
    block_on(vol.write(&mut b, &[9; 5000])).unwrap();
    let mut buf = [0u8; 600];
    block_on(vol.read_near(&mut a, &mut buf, 1)).unwrap();
    b.go_on(a.run());
    b.set_position(0);
    assert_eq!(block_on(vol.read(&mut b, &mut buf)).unwrap(), 600);
    assert!(buf == [9; 600]);
    a.go_on(b.run());
    a.set_position(0);
    assert_eq!(block_on(vol.read(&mut a, &mut buf)).unwrap(), 600);
    assert!(buf[..] == data[..600]);
}
