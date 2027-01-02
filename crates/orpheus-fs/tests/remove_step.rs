//! `Volume::remove_step`: a file removed in steps leaves what
//! `Volume::remove` and `flush` leave, and no step writes more than one
//! sector of the FAT with its copies, or of the bitmap, or the entry.

mod common;

use common::*;
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{MountOptions, OpenMode, Removal, Volume};

type RamVol<'c> = Volume<'c, RamDisk>;

/// `/big.bin` (in pieces with `/other.bin` between them if `split`).
fn fill(vol: &mut RamVol<'_>, size: usize, split: bool) {
    block_on(async {
        let mut f = vol.open("/big.bin", OpenMode::Create).await.unwrap();
        let mut o = vol.open("/other.bin", OpenMode::Create).await.unwrap();
        let piece = vec![7u8; 64 * 1024];
        for _ in 0..size / piece.len() {
            vol.write(&mut f, &piece).await.unwrap();
            if split {
                vol.write(&mut o, &piece[..700]).await.unwrap();
            }
        }
        vol.close(f).await.unwrap();
        vol.close(o).await.unwrap();
        vol.flush().await.unwrap();
    });
}

fn scenario(fmt: Fmt, split: bool) {
    let dir = scratch(&format!("remove-step-{}-{split}", fmt.label()));
    let (empty, img) = (dir.join("empty.img"), dir.join("a.img"));
    make_image(&empty, fmt);
    let mut free = Vec::new();
    for steps in [false, true] {
        let mut c = cache();
        let disk = RamDisk::load(&empty).unwrap();
        let mut vol = block_on(Volume::mount(disk, &mut c, MountOptions::default())).expect("mount");
        let size = usize::try_from(block_on(vol.free_bytes()).unwrap() / 2).unwrap().min(24 << 20);
        fill(&mut vol, size, split);
        if steps {
            let (mut r, mut n, mut most) = (Removal::START, 0, 0);
            loop {
                let w0 = vol.device().writes;
                let done = block_on(vol.remove_step(&mut r, "/big.bin")).unwrap();
                most = most.max(vol.device().writes - w0);
                n += 1;
                if done {
                    break;
                }
                // Other work in between: it may take what is free already.
                if n == 2 {
                    block_on(async {
                        let mut f = vol.open("/new.bin", OpenMode::Create).await.unwrap();
                        vol.write(&mut f, &[9; 5000]).await.unwrap();
                        vol.close(f).await.unwrap();
                    });
                }
                assert!(n < 5000, "no end");
            }
            assert!(most <= 2, "{} {split}: {most} sectors in one step", fmt.label());
            assert_eq!(vol.dirty_sectors(), 0);
        } else {
            block_on(async {
                vol.remove("/big.bin").await.unwrap();
                let mut f = vol.open("/new.bin", OpenMode::Create).await.unwrap();
                vol.write(&mut f, &[9; 5000]).await.unwrap();
                vol.close(f).await.unwrap();
                vol.flush().await.unwrap();
            });
        }
        assert!(block_on(vol.stat("/big.bin", &mut orpheus_fs::DirEntry::new())).is_err());
        free.push(block_on(vol.free_clusters()).unwrap());
        vol.into_device().save(&img).unwrap();
        assert_fsck(&img, fmt.is_exfat());
    }
    assert_eq!(free[0], free[1], "{}", fmt.label());
}

/// Bug (2026-12-30, on the player): deleting a file of 105 MB in Files ended
/// in a watchdog reset. All its clusters were freed in one go: 26 sectors of
/// the FAT, each written twice, 0.2 s a write on that card, and thread mode
/// did not run meanwhile.
#[test]
fn regress_deleting_a_long_file_was_one_piece() {
    for fmt in matrix() {
        for split in [false, true] {
            scenario(fmt, split);
        }
    }
}

/// Bug (2026-12-30, by counting): the first step of a deletion marked the
/// volume and wrote the entry: three writes at once on FAT, four where the
/// entry lies across two sectors, 0.6 to 0.8 s on a card of 0.2 s a write.
/// Each step two at most now (`scenario` too).
#[test]
fn regress_a_deletion_marked_the_volume_and_wrote_the_entry_at_once() {
    let img = scratch("remove-step-first").join("a.img");
    for fmt in matrix() {
        make_image(&img, fmt);
        let mut c = cache();
        let mut vol =
            block_on(Volume::mount(RamDisk::load(&img).unwrap(), &mut c, MountOptions::default())).unwrap();
        fill(&mut vol, 64 * 1024, false);
        let (mut r, mut writes) = (Removal::START, Vec::new());
        loop {
            let w0 = vol.device().writes;
            let done = block_on(vol.remove_step(&mut r, "/big.bin")).unwrap();
            writes.push(vol.device().writes - w0);
            if done {
                break;
            }
        }
        assert!(writes.iter().all(|w| *w <= 2), "{}: {writes:?}", fmt.label());
    }
}

#[test]
fn small_empty_and_missing_files() {
    let img = scratch("remove-step-small").join("a.img");
    for fmt in matrix() {
        make_image(&img, fmt);
        let mut c = cache();
        let mut vol =
            block_on(Volume::mount(RamDisk::load(&img).unwrap(), &mut c, MountOptions::default())).unwrap();
        block_on(async {
            for (path, len) in [("/empty.txt", 0), ("/small.txt", 10)] {
                let mut f = vol.open(path, OpenMode::Create).await.unwrap();
                vol.write(&mut f, &[1; 10][..len]).await.unwrap();
                vol.close(f).await.unwrap();
                let mut r = Removal::START;
                while !vol.remove_step(&mut r, path).await.unwrap() {}
                assert!(vol.stat(path, &mut orpheus_fs::DirEntry::new()).await.is_err());
            }
            let mut r = Removal::START;
            assert!(vol.remove_step(&mut r, "/none.txt").await.is_err());
            assert_eq!(r, Removal::START);
            vol.flush().await.unwrap();
        });
        vol.into_device().save(&img).unwrap();
        assert_fsck(&img, fmt.is_exfat());
    }
}
