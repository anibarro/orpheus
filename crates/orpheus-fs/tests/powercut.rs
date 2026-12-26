//! Power-cut simulation: a workload runs on a device that stops accepting
//! writes after N sectors (multi-sector writes are torn). Afterwards the
//! volume must mount, every file must be readable, no two files may share a
//! cluster, and `fsck -n` may report at most leaked clusters / stale counts.
//! The one exception is the two names of a file whose rename was cut off:
//! they may share all of it (`regress_rename_cut_off_loses_the_file` shows
//! that either can go without harm to the other).

mod common;

use common::*;
use orpheus_fs::host::{CowDisk, FaultyDisk, HostError, RamDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, Volume};

/// The workload's rename.
const TAKE_1: [&str; 2] = ["take 1 – Ünïcødé.wav", "renamed.wav"];

static FULL: [u8; 1 << 20] = [0xAA; 1 << 20];

type FVol<'c> = Volume<'c, FaultyDisk<RamDisk>>;

async fn workload(vol: &mut FVol<'_>, seed: u64) -> Result<(), orpheus_fs::Error<HostError>> {
    let mut rng = Rng(seed);
    vol.create_dir("/.orpheus").await?;
    vol.create_dir("/.orpheus/rec").await?;
    for i in 0..6 {
        let p = format!("/.orpheus/rec/take {i} – Ünïcødé.wav");
        let mut f = vol.open(&p, OpenMode::CreateNew).await?;
        let n = 1000 + rng.below(40_000) as usize;
        let data = rng.bytes(n);
        let mut off = 0;
        // A recording: clusters ahead of the writes (AU-13c), the rest given
        // back before closing.
        if i % 2 == 1 {
            vol.reserve(&mut f, 60_000).await?;
        }
        while off < n {
            let k = (1 + rng.below(9000) as usize).min(n - off);
            vol.write(&mut f, &data[off..off + k]).await?;
            off += k;
            if rng.below(4) == 0 {
                vol.flush_file(&mut f).await?;
            }
        }
        vol.set_len(&mut f, n as u64).await?;
        vol.close(f).await?;
    }
    vol.rename("/.orpheus/rec/take 1 – Ünïcødé.wav", "/.orpheus/renamed.wav").await?;
    vol.remove("/.orpheus/rec/take 2 – Ünïcødé.wav").await?;
    let mut f = vol.open("/.orpheus/rec/take 3 – Ünïcødé.wav", OpenMode::ReadWrite).await?;
    vol.set_len(&mut f, 100).await?;
    f.set_position(50_000);
    vol.write(&mut f, b"after gap").await?;
    vol.close(f).await?;
    for i in 0..40 {
        let f = vol.open(&format!("/.orpheus/rec/many file name {i}.idx"), OpenMode::CreateNew).await?;
        vol.close(f).await?;
    }
    vol.flush().await
}

/// Check the image after a cut; returns fsck output for reporting. `pair`:
/// the names of a rename that may have been cut off.
fn check_after(disk: RamDisk, exfat: bool, path: &std::path::Path, pair: &[&str]) -> String {
    let mut c = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(disk, &mut c, MountOptions::default())).expect("remount after cut");
    orpheus_fs::host::exercise(&mut vol, 100_000).expect("walk after cut");
    // No two files share a cluster (no cross-links).
    let mut runs: Vec<(u32, u32, String)> = Vec::new();
    block_on(async {
        let mut stack = vec![vol.root()];
        let mut e = orpheus_fs::DirEntry::new();
        while let Some(mut cur) = stack.pop() {
            while vol.read_dir(&mut cur, &mut e).await.unwrap() {
                if e.is_dir() {
                    stack.push(vol.dir_cursor(&e).unwrap());
                } else {
                    let f = vol.open_entry(&e).unwrap();
                    let mut it = vol.extents(&f);
                    while let Some(x) = vol.next_extent(&mut it).await.unwrap() {
                        runs.push((x.lba, x.lba + x.sectors, e.name().to_string()));
                    }
                }
            }
        }
    });
    runs.sort();
    let mut twins = false;
    for w in runs.windows(2) {
        let of_pair = |n: &str| pair.iter().any(|p| p.eq_ignore_ascii_case(n));
        if (w[0].0, w[0].1) == (w[1].0, w[1].1) && of_pair(&w[0].2) && of_pair(&w[1].2) {
            twins = true;
            continue;
        }
        assert!(w[0].1 <= w[1].0, "cross-linked: {:?} and {:?}", w[0], w[1]);
    }
    let disk = vol.into_device();
    disk.save(path).unwrap();
    let (ok, out) = fsck(path, exfat);
    if !ok {
        // Only leak-class findings are acceptable after a power cut.
        const ALLOWED: &[&str] = &[
            "Truncating file to",
            "File size is",
            "Reclaimed",
            "Free cluster summary wrong",
            "Auto-correcting",
            "FATs differ but appear to be intact",
            "Using first FAT",
            "Orphaned long file name part",
            "Auto-deleting",
            "Dirty bit is set",
            "Automatically removing dirty bit",
            "Leaving filesystem unchanged",
            "more clusters are allocated",
            "fsck.fat",
            "exfatprogs version",
            "cut.img",
        ];
        const TWINS: &[&str] =
            &["share clusters", "Truncating second to", "cluster is already allocated for the other file"];
        for l in out.lines() {
            let t = l.trim();
            if t.is_empty() || t.starts_with('/') || ALLOWED.iter().any(|a| t.contains(a)) {
                continue;
            }
            // The two names of one file.
            if twins && TWINS.iter().any(|a| t.contains(a)) {
                continue;
            }
            panic!("fsck after power cut: unexpected finding '{t}':\n{out}");
        }
    }
    out
}

fn scenario(fmt: Fmt, seed: u64, cuts: usize) {
    let dir = scratch(&format!("powercut-{}", fmt.label()));
    let img = dir.join("fs.img");
    make_image(&img, fmt);
    let base = RamDisk::load(&img).unwrap();
    // Total writes of an uninterrupted run.
    let total = {
        let mut c = vec![CacheSlot::EMPTY; 4];
        let dev = FaultyDisk::new(base.clone(), None);
        let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
        block_on(workload(&mut vol, seed)).unwrap();
        let d = vol.into_device();
        let total = d.writes_done;
        let out = check_after(d.inner, fmt.is_exfat(), &dir.join("full.img"), &[]);
        assert!(fsck(&dir.join("full.img"), fmt.is_exfat()).0, "uninterrupted run not clean:\n{out}");
        total
    };
    let mut rng = Rng(seed ^ 0xABCDEF);
    let mut points: Vec<u64> = (0..cuts).map(|_| rng.below(total)).collect();
    points.extend([0, 1, 2, 3, total - 1]);
    let mut seen = std::collections::BTreeSet::new();
    for &n in &points {
        let mut c = vec![CacheSlot::EMPTY; 4];
        let dev = FaultyDisk::new(base.clone(), Some(n));
        let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
        let r = block_on(workload(&mut vol, seed));
        assert!(r.is_err(), "cut at {n} of {total} not hit");
        let d = vol.into_device();
        let out = check_after(d.inner, fmt.is_exfat(), &dir.join("cut.img"), &TAKE_1);
        for l in out.lines() {
            if !l.contains("cut.img") && !l.contains("version") && !l.starts_with("fsck.fat") {
                seen.insert(l.to_string());
            }
        }
    }
    eprintln!("{}: fsck lines seen:", fmt.label());
    for l in &seen {
        eprintln!("  {l}");
    }
}

#[test]
fn powercut_fat12() {
    scenario(Fmt::Fat(12, 1, 2), 1, 40);
}

#[test]
fn powercut_fat16() {
    scenario(Fmt::Fat(16, 2, 32), 2, 40);
}

#[test]
fn powercut_fat32() {
    scenario(Fmt::Fat(32, 1, 64), 3, 60);
}

#[test]
fn powercut_exfat() {
    scenario(Fmt::ExFat(4096, 64), 4, 60);
}

#[test]
fn powercut_exfat_512() {
    scenario(Fmt::ExFat(512, 16), 5, 40);
}

/// `change` on a file `/a.bin` cut short after each number of sectors: the
/// volume stays without a chain into a free cluster (the only kind of
/// finding `check_after` does not accept that this can cause).
/// `prepare` makes the file; `change` gets it open.
fn every_cut(
    name: &str,
    prepare: impl AsyncFn(&mut FVol<'_>),
    change: impl AsyncFn(&mut FVol<'_>, orpheus_fs::File) -> Result<(), orpheus_fs::Error<HostError>>,
) {
    let dir = scratch(name);
    let img = dir.join("fs.img");
    make_image(&img, Fmt::Fat(32, 1, 64));
    let mut c = vec![CacheSlot::EMPTY; 8];
    let dev = FaultyDisk::new(RamDisk::load(&img).unwrap(), None);
    let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
    block_on(prepare(&mut vol));
    let (dev, r) = block_on(vol.unmount());
    r.unwrap();
    for cut in 0..1000 {
        let mut c = vec![CacheSlot::EMPTY; 8];
        let dev = FaultyDisk::new(dev.inner.clone(), Some(cut));
        let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
        let f = block_on(vol.open("/a.bin", OpenMode::ReadWrite)).unwrap();
        let done = block_on(change(&mut vol, f));
        check_after(vol.into_device().inner, false, &dir.join("cut.img"), &[]);
        if done.is_ok() {
            assert!(cut > 4);
            return;
        }
    }
    panic!("never finished");
}

async fn put(vol: &mut FVol<'_>, path: &str, clusters: usize) {
    let mode = if vol.exists(path).await.unwrap() { OpenMode::ReadWrite } else { OpenMode::CreateNew };
    let mut f = vol.open(path, mode).await.unwrap();
    f.set_position(f.size());
    vol.write(&mut f, &vec![1; clusters * 512]).await.unwrap();
    vol.close(f).await.unwrap();
}

/// Found on 2026-12-25 by the recordings' reserved clusters: a file that grew
/// from one FAT sector into the next had the link to its new cluster written
/// before that cluster's own entry (lowest sector first). A power cut in
/// between left the chain pointing at a free cluster, which the next file
/// could be given.
#[test]
fn regress_growth_cut_left_a_link_to_a_free_cluster() {
    every_cut(
        "powercut-grow",
        async |vol| put(vol, "/a.bin", 60).await,
        async |vol, mut f| {
            f.set_position(f.size());
            vol.write(&mut f, &[2; 200 * 512]).await?;
            vol.close(f).await?;
            vol.flush().await
        },
    );
}

/// The same when a file shrinks whose chain runs back to a lower FAT sector:
/// the freed tail was written before the new end.
#[test]
fn regress_truncation_cut_left_a_link_to_a_free_cluster() {
    every_cut(
        "powercut-shrink",
        async |vol| {
            put(vol, "/low.bin", 300).await;
            put(vol, "/a.bin", 10).await;
            put(vol, "/after.bin", 1).await;
            vol.remove("/low.bin").await.unwrap();
            // Its next clusters are the ones just freed.
            put(vol, "/a.bin", 40).await;
        },
        async |vol, mut f| {
            vol.set_len(&mut f, 10 * 512).await?;
            vol.close(f).await?;
            vol.flush().await
        },
    );
}

/// AU-14b, Pictures' Delete: a power cut at every write of it leaves the
/// file whole or gone, and every other file as it was.
#[test]
fn powercut_delete_a_picture() {
    use orpheus_fs::{DirEntry, Error};
    let name = |i: usize| format!("IMG {i} – a photo.jpg");
    let data = |i: usize| Rng(i as u64 + 9).bytes(9_000 + 700 * i);
    for fmt in [Fmt::Fat(16, 2, 32), Fmt::Fat(32, 1, 64), Fmt::ExFat(4096, 64)] {
        let dir = scratch(&format!("powercut-delete-{}", fmt.label()));
        make_image(&dir.join("fs.img"), fmt);
        let mut c = vec![CacheSlot::EMPTY; 4];
        let base = RamDisk::load(&dir.join("fs.img")).unwrap();
        let mut vol = block_on(Volume::mount(base, &mut c, MountOptions::default())).unwrap();
        let loc = block_on(async {
            vol.create_dir("/DCIM").await?;
            for i in 0..5 {
                let mut f = vol.open(&format!("/DCIM/{}", name(i)), OpenMode::CreateNew).await?;
                vol.write(&mut f, &data(i)).await?;
                vol.close(f).await?;
            }
            let mut e = DirEntry::new();
            vol.stat(&format!("/DCIM/{}", name(2)), &mut e).await?;
            vol.flush().await?;
            Ok::<_, Error<HostError>>(e.locator())
        })
        .unwrap();
        let base = vol.into_device();
        let run = |cut: Option<u64>| {
            let mut c = vec![CacheSlot::EMPTY; 4];
            let dev = FaultyDisk::new(base.clone(), cut);
            let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
            // Another name, a folder, a write prefix: nothing is written.
            assert!(block_on(vol.remove_file_at(loc, &name(3))).is_err());
            vol.set_write_prefix(Some("/.orpheus"));
            assert!(matches!(block_on(vol.remove_file_at(loc, &name(2))), Err(Error::OutsidePrefix)));
            vol.set_write_prefix(None);
            let r = block_on(async {
                vol.remove_file_at(loc, &name(2)).await?;
                vol.flush().await
            });
            let d = vol.into_device();
            (r.is_ok(), d.writes_done, d.inner)
        };
        let (ok, total, _) = run(None);
        assert!(ok && total > 1);
        let mut gone = 0;
        for n in 0..total {
            let (ok, _, disk) = run(Some(n));
            assert!(!ok);
            check_after(disk.clone(), fmt.is_exfat(), &dir.join("cut.img"), &[]);
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = block_on(Volume::mount(disk, &mut c, MountOptions::default())).unwrap();
            for i in 0..5 {
                let r = block_on(async {
                    let mut f = vol.open(&format!("/DCIM/{}", name(i)), OpenMode::Read).await?;
                    let mut b = vec![0; f.size() as usize];
                    vol.read_exact_or_eof(&mut f, &mut b).await?;
                    Ok::<_, Error<HostError>>(b)
                });
                match r {
                    Ok(b) => assert!(b == data(i), "{} cut at {n}: {i}", fmt.label()),
                    Err(Error::NotFound) if i == 2 => gone += 1,
                    Err(e) => panic!("{} cut at {n}: {i}: {e:?}", fmt.label()),
                }
            }
        }
        assert!(gone > 0 && gone < total, "{gone} of {total}");
    }
}

/// Bug (2026-12-26, found with the Sequencer's saves): `rename` deleted the
/// old name before it wrote the new one, and a power cut in between left the
/// file under neither: 2 of the 27 places a save can be cut on FAT32, 1 of 19
/// on exFAT. A song re-extracted from a tape over the one before and the IR
/// remote's favourites went the same way.
///
/// At every write of a rename: the file is whole under one of its names; one
/// that is replaced is whole as it was or as the new one (but for an exFAT
/// entry set across a sector: then the new one is whole under its old name).
/// Then the left-over name is removed, or truncated, and the card written
/// full: the other name's file is still whole.
#[test]
fn regress_rename_cut_off_loses_the_file() {
    use orpheus_fs::{DirEntry, Error};
    // (from, to, `to` exists)
    let cases: &[(&str, &str, bool)] = &[
        ("/a/SEQ01.NEW", "/a/SEQ01.OSQ", false),
        ("/a/SEQ01.NEW", "/a/SEQ01.OSQ", true),
        ("/a/Take 7 – a song.wav.part", "/a/Take 7 – a song.wav", false),
        ("/a/Take 7 – a song.wav.part", "/a/Take 7 – a song.wav", true),
        ("/a/moved.bin", "/b/a longer name than before.bin", false),
        ("/a/moved.bin", "/b/a longer name than before.bin", true),
        ("/a/case.txt", "/a/Case.TXT", false),
    ];
    let (new, old) = (Rng(5).bytes(9_001), Rng(6).bytes(5_003));
    let read = |vol: &mut Volume<'_, CowDisk>, p: &str| {
        block_on(async {
            let mut f = vol.open(p, OpenMode::Read).await?;
            let mut b = vec![0; f.size() as usize];
            vol.read_exact_or_eof(&mut f, &mut b).await?;
            Ok::<_, Error<HostError>>(b)
        })
    };
    let (mut both, mut without_to, mut cuts) = (0, 0, 0);
    for fmt in [Fmt::Fat(16, 2, 32), Fmt::Fat(32, 1, 64), Fmt::ExFat(512, 16)] {
        let dir = scratch(&format!("powercut-rename-{}", fmt.label()));
        make_image(&dir.join("fs.img"), fmt);
        let empty = CowDisk::new(RamDisk::load(&dir.join("fs.img")).unwrap());
        for &(from, to, replaces) in cases {
            // Other files before them: the entries at every place in a sector.
            for before in 0..if fmt.is_exfat() { 6 } else { 2 } {
                let mut c = vec![CacheSlot::EMPTY; 4];
                let mut vol =
                    block_on(Volume::mount(empty.clone(), &mut c, MountOptions::default())).unwrap();
                block_on(async {
                    vol.create_dir("/a").await?;
                    vol.create_dir("/b").await?;
                    let mut put = vec![];
                    for i in 0..before {
                        put.push((format!("/a/F{i}"), &old[..100]));
                        put.push((format!("/b/F{i}"), &old[..100]));
                    }
                    if replaces {
                        put.push((to.into(), &old[..]));
                    }
                    put.push((from.into(), &new[..]));
                    for (p, d) in put {
                        let mut f = vol.open(&p, OpenMode::CreateNew).await?;
                        vol.write(&mut f, d).await?;
                        vol.close(f).await?;
                    }
                    vol.flush().await
                })
                .unwrap();
                let base = vol.into_device();
                let run = |cut: Option<u64>| {
                    let mut c = vec![CacheSlot::EMPTY; 4];
                    let dev = FaultyDisk::new(base.clone(), cut);
                    let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
                    let r = block_on(async {
                        vol.rename(from, to).await?;
                        vol.flush().await
                    });
                    let d = vol.into_device();
                    (r.is_ok(), d.writes_done, d.inner)
                };
                let (ok, total, disk) = run(None);
                assert!(ok);
                let names = [from, to].map(|p| p.rsplit('/').next().unwrap());
                check_after(disk.image(), fmt.is_exfat(), &dir.join("full.img"), &[]);
                assert!(fsck(&dir.join("full.img"), fmt.is_exfat()).0, "{fmt:?} {to}: not clean");
                let same = from.eq_ignore_ascii_case(to);
                let mut c = vec![CacheSlot::EMPTY; 4];
                let mut vol = block_on(Volume::mount(disk, &mut c, MountOptions::default())).unwrap();
                assert!(read(&mut vol, to).unwrap() == new);
                assert!(same || matches!(read(&mut vol, from), Err(Error::NotFound)));
                for n in 0..total {
                    let what =
                        format!("{} {from} -> {to} ({replaces}), {before} before, cut at {n}", fmt.label());
                    let (ok, _, disk) = run(Some(n));
                    assert!(!ok);
                    cuts += 1;
                    if before == 0 {
                        check_after(disk.image(), fmt.is_exfat(), &dir.join("cut.img"), &names);
                    }
                    for truncate in [false, true] {
                        let mut c = vec![CacheSlot::EMPTY; 4];
                        let mut vol =
                            block_on(Volume::mount(disk.clone(), &mut c, MountOptions::default())).unwrap();
                        let (a, b) = (read(&mut vol, from), read(&mut vol, to));
                        let whole = |r: &Result<Vec<u8>, _>| r.as_ref().is_ok_and(|d| *d == new);
                        assert!(whole(&a) || whole(&b), "{what}: lost");
                        if replaces {
                            match &b {
                                Ok(d) => assert!(*d == new || *d == old, "{what}: replaced by neither"),
                                Err(_) => {
                                    assert!(fmt.is_exfat() && whole(&a), "{what}: nothing at its name");
                                    without_to += 1;
                                }
                            }
                        }
                        if same || !(a.is_ok() && b.is_ok()) {
                            continue;
                        }
                        both += u32::from(whole(&b));
                        let (gone, stays) = if n % 2 == 0 { (from, to) } else { (to, from) };
                        let want = read(&mut vol, stays).unwrap();
                        let twins = whole(&a) && whole(&b);
                        let free = block_on(vol.free_clusters()).unwrap();
                        block_on(async {
                            if truncate {
                                let f = vol.open(gone, OpenMode::Truncate).await?;
                                vol.close(f).await?;
                            } else {
                                vol.remove(gone).await?;
                            }
                            vol.flush().await
                        })
                        .unwrap();
                        assert!(
                            !twins || block_on(vol.free_clusters()).unwrap() == free,
                            "{what}: {stays} lies in free clusters"
                        );
                        if before == 0 && !matches!(fmt, Fmt::Fat(32, ..)) {
                            // Every free cluster written.
                            block_on(async {
                                let mut f = vol.open("/full.bin", OpenMode::CreateNew).await?;
                                while vol.write(&mut f, &FULL).await.is_ok_and(|n| n > 0) {}
                                Ok::<_, Error<HostError>>(())
                            })
                            .unwrap();
                        }
                        assert!(read(&mut vol, stays).unwrap() == want, "{what}: {stays} harmed");
                    }
                }
            }
        }
        // A folder: its files are there under one name or the other.
        let mut c = vec![CacheSlot::EMPTY; 4];
        let mut vol = block_on(Volume::mount(empty.clone(), &mut c, MountOptions::default())).unwrap();
        block_on(async {
            vol.create_dir("/one").await?;
            let mut f = vol.open("/one/x.bin", OpenMode::CreateNew).await?;
            vol.write(&mut f, &new).await?;
            vol.close(f).await
        })
        .unwrap();
        let base = vol.into_device();
        for n in 0.. {
            let mut c = vec![CacheSlot::EMPTY; 4];
            let dev = FaultyDisk::new(base.clone(), Some(n));
            let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
            let ok = block_on(async {
                vol.rename("/one", "/another folder").await?;
                vol.flush().await
            })
            .is_ok();
            let disk = vol.into_device().inner;
            let mut c = vec![CacheSlot::EMPTY; 4];
            let mut vol = block_on(Volume::mount(disk, &mut c, MountOptions::default())).unwrap();
            let is = |r: Result<Vec<u8>, _>| r.is_ok_and(|d| d == new);
            assert!(
                is(read(&mut vol, "/one/x.bin")) || is(read(&mut vol, "/another folder/x.bin")),
                "{}: the folder is lost, cut at {n}",
                fmt.label()
            );
            if ok {
                let mut e = DirEntry::new();
                assert!(block_on(vol.stat("/one", &mut e)).is_err());
                break;
            }
        }
    }
    println!("{cuts} cuts; both names after {both}, the replaced name missing after {without_to}");
    assert!(both > 0);
}

/// Bug (2026-12-26, in every release before): a folder that grew by a cluster
/// whose link lies in another sector of the FAT than the last one's could be
/// cut off with the first of the two sectors written: its chain then led into
/// a cluster still marked free, which the next new file would take.
#[test]
fn regress_a_folder_grown_into_a_free_cluster() {
    let fmt = Fmt::Fat(32, 1, 64);
    let dir = scratch("powercut-grow-folder");
    make_image(&dir.join("fs.img"), fmt);
    let files = |vol: &mut FVol<'_>, r: std::ops::Range<u32>| {
        block_on(async {
            for i in r {
                let f = vol.open(&format!("/d/{i}"), OpenMode::CreateNew).await?;
                vol.close(f).await?;
            }
            vol.flush().await
        })
    };
    // 16 names a cluster from cluster 3 on, 128 links a sector of the FAT:
    // the 1,999th name needs cluster 128.
    let base = RamDisk::load(&dir.join("fs.img")).unwrap();
    let mut c = vec![CacheSlot::EMPTY; 8];
    let dev = FaultyDisk::new(base, None);
    let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
    block_on(vol.create_dir("/d")).unwrap();
    files(&mut vol, 0..1990).unwrap();
    let base = vol.into_device().inner;
    for n in 0.. {
        let mut c = vec![CacheSlot::EMPTY; 8];
        let dev = FaultyDisk::new(base.clone(), Some(n));
        let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
        let ok = files(&mut vol, 1990..2006).is_ok();
        // (`fsck`: "Contains a free cluster".)
        check_after(vol.into_device().inner, false, &dir.join("cut.img"), &[]);
        if ok {
            assert!(n > 16);
            break;
        }
    }
}
