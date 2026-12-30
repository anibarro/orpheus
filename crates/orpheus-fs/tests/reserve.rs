//! `Volume::reserve` (AU-13c: a recording's clusters ahead of its writes)
//! and giving back what was not used. Every image ends fsck-clean on
//! FAT16, FAT32 and exFAT; power cuts are in `powercut.rs`.

mod common;

use common::*;
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, Error, MountOptions, OpenMode, Volume};

const FMTS: [Fmt; 3] = [Fmt::Fat(16, 4, 32), Fmt::Fat(32, 1, 64), Fmt::ExFat(32_768, 64)];

fn with(name: &str, run: impl AsyncFn(&mut Volume<'_, RamDisk>, u32)) {
    for fmt in FMTS {
        if !have(if fmt.is_exfat() { "mkfs.exfat" } else { "mkfs.fat" }) {
            eprintln!("{}: mkfs missing, skipped", fmt.label());
            continue;
        }
        let img = scratch(&format!("reserve-{name}-{}", fmt.label())).join("fs.img");
        make_image(&img, fmt);
        let mut c = vec![CacheSlot::EMPTY; 8];
        let disk = RamDisk::load(&img).unwrap();
        let mut vol = block_on(Volume::mount(disk, &mut c, MountOptions::default())).unwrap();
        let cl = vol.cluster_size();
        block_on(run(&mut vol, cl));
        let (disk, r) = block_on(vol.unmount());
        r.unwrap();
        disk.save(&img).unwrap();
        assert_fsck(&img, fmt.is_exfat());
    }
}

/// The sectors of a reserved, still empty file: a measurement writes there
/// past the file system (`card bench paced`), so they must be the file's own.
#[test]
fn first_run_is_where_the_reserved_file_lies() {
    with("run", async |vol, cl| {
        let mut e = vol.open("/e.bin", OpenMode::CreateNew).await.unwrap();
        assert_eq!(vol.first_run(&e).await.unwrap(), None);
        vol.reserve(&mut e, u64::from(cl) * 5).await.unwrap();
        let (lba, n) = vol.first_run(&e).await.unwrap().unwrap();
        assert_eq!(n, cl / 512 * 5);
        let data: Vec<u8> = (0..cl * 5).map(|i| (i / 512) as u8).collect();
        vol.write(&mut e, &data).await.unwrap();
        vol.flush().await.unwrap();
        let mut got = vec![[0u8; 512]; n as usize];
        vol.device().read(lba, &mut got).await.unwrap();
        assert_eq!(got.as_flattened(), data);
        let [_, _, _, _, first, spc] = vol.layout();
        assert!(lba >= first && (lba - first).is_multiple_of(spc) && spc * 512 == cl);
        vol.close(e).await.unwrap();
    });
}

/// A recording beside another writer: in one piece with the reservation;
/// the rest goes back; the size was right throughout.
#[test]
fn a_reserved_file_stays_in_one_piece_and_gives_back_the_rest() {
    with("piece", async |vol, cl| {
        let free = vol.free_clusters().await.unwrap();
        let mut a = vol.open("/a.wav", OpenMode::CreateNew).await.unwrap();
        let mut b = vol.open("/b.txt", OpenMode::CreateNew).await.unwrap();
        let block = vec![7u8; cl as usize];
        vol.reserve(&mut a, u64::from(cl) * 20).await.unwrap();
        assert_eq!((a.size(), vol.free_clusters().await.unwrap()), (0, free - 20));
        for i in 0..12u32 {
            vol.write(&mut a, &block).await.unwrap();
            vol.write(&mut b, &block[..100]).await.unwrap();
            assert_eq!(a.size(), u64::from(cl) * u64::from(i + 1));
        }
        vol.write(&mut a, b"end").await.unwrap();
        // Less than it has already: nothing happens.
        vol.reserve(&mut a, 1).await.unwrap();
        assert!(vol.is_contiguous(&a).await.unwrap());
        let size = a.size();
        vol.set_len(&mut a, size).await.unwrap();
        vol.set_len(&mut a, size).await.unwrap();
        vol.close(a).await.unwrap();
        vol.close(b).await.unwrap();
        let used = 13 + 1200u32.div_ceil(cl);
        assert_eq!(vol.free_clusters().await.unwrap(), free - used);
        let mut a = vol.open("/a.wav", OpenMode::Read).await.unwrap();
        assert_eq!(a.size(), u64::from(cl) * 12 + 3);
        a.set_position(u64::from(cl) * 12);
        let mut t = [0u8; 9];
        assert_eq!(vol.read(&mut a, &mut t).await.unwrap(), 3);
        assert_eq!(&t[..3], b"end");
    });
}

/// Nothing written at all, and a card without that much room.
#[test]
fn an_empty_one_and_a_full_card() {
    with("full", async |vol, cl| {
        let free = vol.free_clusters().await.unwrap();
        let mut a = vol.open("/a.wav", OpenMode::CreateNew).await.unwrap();
        vol.reserve(&mut a, 5 * u64::from(cl)).await.unwrap();
        vol.set_len(&mut a, 0).await.unwrap();
        assert_eq!((vol.free_clusters().await.unwrap(), a.first_cluster()), (free, 0));
        let r = vol.reserve(&mut a, (u64::from(free) + 1) * u64::from(cl)).await;
        assert!(matches!(r, Err(Error::NoSpace)), "{r:?}");
        // What it got is usable.
        vol.write(&mut a, b"still works").await.unwrap();
        let n = a.size();
        vol.set_len(&mut a, n).await.unwrap();
        vol.close(a).await.unwrap();
        assert_eq!(vol.free_clusters().await.unwrap(), free - 1);
        let mut ro = vol.open("/a.wav", OpenMode::Read).await.unwrap();
        assert!(matches!(vol.reserve(&mut ro, 9).await, Err(Error::ReadOnly)));
    });
}
