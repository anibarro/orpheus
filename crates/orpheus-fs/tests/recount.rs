//! FAT32's free count after a power cut (REC-FIX): FSINFO is written by a
//! flush, which a recording makes only at its end, so the count on the card is
//! too high after a cut. The mount sees the missing clean mark, and
//! `Volume::count_step` counts again when there is time.

mod common;

use common::*;
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, Removal, Volume};

type RamVol<'c> = Volume<'c, RamDisk>;

const FMT: Fmt = Fmt::Fat(32, 1, 40);

fn mount(disk: RamDisk, slots: usize) -> RamVol<'static> {
    let c = Vec::leak(vec![CacheSlot::EMPTY; slots]);
    block_on(Volume::mount(disk, c, MountOptions::default())).expect("mount")
}

/// The free clusters by the FAT on the card, its count, and its clean mark.
fn on_card(disk: &RamDisk, clusters: u32) -> (u32, u32, bool) {
    let d = &disk.data;
    let le = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
    let fat = usize::from(u16::from_le_bytes([d[14], d[15]])) * 512;
    let free = (2..clusters + 2).filter(|c| le(fat + *c as usize * 4) & 0x0FFF_FFFF == 0).count();
    (free as u32, le(512 + 488), d[fat + 7] & 8 != 0)
}

/// A card cut off in the middle of a recording of 300 KB, all of it linked.
fn cut(name: &str) -> Option<(RamDisk, u32)> {
    if !have("mkfs.fat") {
        eprintln!("mkfs.fat missing, skipped");
        return None;
    }
    let img = scratch(&format!("recount-{name}")).join("fs.img");
    make_image(&img, FMT);
    let mut vol = mount(RamDisk::load(&img).unwrap(), 8);
    assert!(!vol.count_due(), "a clean card is believed");
    let clusters = vol.cluster_count();
    block_on(async {
        for i in 0..40 {
            let mut f = vol.open(&format!("/f{i}"), OpenMode::CreateNew).await.unwrap();
            vol.write(&mut f, &[1; 20_000]).await.unwrap();
            vol.close(f).await.unwrap();
        }
        vol.flush().await.unwrap();
        let mut f = vol.open("/rec.wav", OpenMode::CreateNew).await.unwrap();
        vol.write(&mut f, &[2; 300_000]).await.unwrap();
        vol.write_entry(&mut f).await.unwrap();
        while vol.write_back_one().await.unwrap() {}
    });
    // The power goes: no flush.
    let (disk, _) = vol.into_parts();
    let (free, said, clean) = on_card(&disk, clusters);
    assert!(said > free && !clean, "{said} {free} {clean}");
    Some((disk, clusters))
}

/// Regression (2026-12-26, found reading `Volume::flush` for REC-FIX): the
/// count stayed too high for good, since no mount looked at the mark.
#[test]
fn regress_free_space_too_high_after_a_cut() {
    let Some((disk, clusters)) = cut("plain") else { return };
    let (free, said, _) = on_card(&disk, clusters);
    let mut vol = mount(disk, 8);
    block_on(async {
        // Nobody waits for the count.
        let (r, w) = (vol.device().reads, vol.device().writes);
        assert_eq!(vol.free_clusters().await.unwrap(), said);
        assert!(vol.device().reads == r && vol.count_due());
        while !vol.count_step(1).await.unwrap() {
            assert_eq!(vol.device().writes, w);
        }
        assert_eq!(vol.free_clusters().await.unwrap(), free);
        assert!(!vol.count_due() && vol.count_step(1).await.unwrap());
        // Nothing was written: the flush still puts it right.
        vol.flush().await.unwrap();
    });
    let (disk, _) = vol.into_parts();
    assert_eq!(on_card(&disk, clusters), (free, free, true));
    assert!(!mount(disk, 8).count_due());
}

/// Files come, grow and go between the steps, below and above where the
/// count is; a cut in between starts it again.
#[test]
fn writes_between_the_steps_are_counted() {
    let Some((mut disk, clusters)) = cut("busy") else { return };
    for (round, whole) in [(0u32, false), (1, false), (2, true)] {
        let mut vol = mount(disk, 5);
        assert!(vol.count_due(), "round {round}");
        block_on(async {
            let mut k = round * 7;
            while !vol.count_step(1).await.unwrap() {
                k += 1;
                if !whole && k > round * 7 + 200 {
                    break;
                }
                if k % 3 == 0 {
                    let mut f = vol.open(&format!("/n{k}"), OpenMode::Truncate).await.unwrap();
                    vol.write(&mut f, &vec![3; 5_000 + k as usize * 100]).await.unwrap();
                    vol.close(f).await.unwrap();
                    vol.flush().await.unwrap();
                } else if k % 7 == 1 && k / 7 < 40 {
                    vol.remove(&format!("/f{}", k / 7)).await.ok();
                }
            }
            if whole {
                let n = vol.free_clusters().await.unwrap();
                vol.flush().await.unwrap();
                assert_eq!(n, on_card(vol.device(), clusters).0);
            }
        });
        // (A flush in the middle leaves the mark as it is.)
        disk = vol.into_parts().0;
        let (free, said, clean) = on_card(&disk, clusters);
        assert_eq!(clean, whole);
        assert!(!whole || free == said, "{free} {said}");
    }
}

/// A long file goes in steps while the count is under way: what is freed
/// behind the count and before it counts once.
#[test]
fn a_removal_in_steps_during_the_count() {
    for lead in [0, 1, 3, 6] {
        let Some((disk, clusters)) = cut("steps") else { return };
        let mut vol = mount(disk, 5);
        block_on(async {
            for _ in 0..lead {
                vol.count_step(1).await.unwrap();
            }
            let mut r = Removal::START;
            while !vol.remove_step(&mut r, "/rec.wav").await.unwrap() {
                vol.count_step(1).await.unwrap();
            }
            while !vol.count_step(1).await.unwrap() {}
            let n = vol.free_clusters().await.unwrap();
            vol.flush().await.unwrap();
            assert_eq!(n, on_card(vol.device(), clusters).0, "{lead} steps before");
        });
        let (free, said, clean) = on_card(vol.device(), clusters);
        assert!(free == said && clean, "{free} {said}");
    }
}

/// The card is full before the count is through: that is a count too.
#[test]
fn a_full_card_ends_the_count() {
    let Some((disk, clusters)) = cut("full") else { return };
    let mut vol = mount(disk, 8);
    block_on(async {
        vol.count_step(3).await.unwrap();
        let mut f = vol.open("/all", OpenMode::CreateNew).await.unwrap();
        assert!(vol.reserve(&mut f, 1 << 30).await.is_err());
        assert_eq!((vol.free_clusters().await.unwrap(), vol.count_due()), (0, false));
        vol.set_len(&mut f, 0).await.unwrap();
        vol.close(f).await.unwrap();
        vol.flush().await.unwrap();
    });
    let (free, said, clean) = on_card(vol.device(), clusters);
    assert!(free == said && clean, "{free} {said}");
}

/// Regression (2026-12-26, read by SAFE-SAVE in `free_chain_inner`): a chain
/// that runs into a free cluster (a damaged card) counted that one as freed
/// once more.
#[test]
fn regress_a_broken_chain_counted_a_free_cluster_twice() {
    let Some((mut disk, clusters)) = cut("broken") else { return };
    let mut vol = mount(disk, 8);
    let first = block_on(vol.open("/f3", OpenMode::Read)).unwrap().first_cluster();
    disk = vol.into_parts().0;
    // The chain's fourth cluster is free in the FAT.
    let fat = usize::from(u16::from_le_bytes([disk.data[14], disk.data[15]])) * 512;
    disk.data[fat + (first as usize + 3) * 4..][..4].fill(0);
    let mut vol = mount(disk, 8);
    block_on(async {
        while !vol.count_step(64).await.unwrap() {}
        vol.remove("/f3").await.ok();
        let n = vol.free_clusters().await.unwrap();
        vol.flush().await.unwrap();
        assert_eq!(n, on_card(vol.device(), clusters).0);
    });
}
