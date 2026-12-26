//! `Volume::save` beside the power cuts (`powercut_every.rs`): a card that
//! refuses a write, a full card, a file somebody has open, and what a save
//! costs (`-- --nocapture` prints the table of the README).

#[path = "common/check.rs"]
mod check;
mod common;

use check::check;
use common::*;
use orpheus_fs::host::{HostError, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, Error, MountOptions, OpenMode, Save, Sector, Volume};

/// A card that refuses writes: from number `from` on, `n` of them.
struct Refuses {
    img: Vec<u8>,
    writes: u64,
    sectors: u64,
    from: u64,
    n: u64,
}

impl Refuses {
    fn new(img: &[u8]) -> Refuses {
        Refuses { img: img.to_vec(), writes: 0, sectors: 0, from: u64::MAX, n: 0 }
    }
}

impl BlockDevice for Refuses {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        let o = lba as usize * 512;
        let n = buf.len() * 512;
        buf.as_flattened_mut().copy_from_slice(&self.img[o..o + n]);
        Ok(())
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        self.writes += 1;
        if self.writes > self.from && self.writes - self.from <= self.n {
            return Err(HostError::PowerCut);
        }
        self.sectors += buf.len() as u64;
        self.img[lba as usize * 512..][..buf.len() * 512].copy_from_slice(buf.as_flattened());
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        (self.img.len() / 512) as u32
    }
}

const FMTS: [Fmt; 5] =
    [Fmt::Fat(12, 1, 1), Fmt::Fat(16, 1, 4), Fmt::Fat(32, 1, 34), Fmt::ExFat(512, 4), Fmt::ExFat(4096, 24)];

fn text(seed: u64, n: usize) -> Vec<u8> {
    Rng(seed | 1).bytes(n)
}

fn with<R>(img: &[u8], slots: usize, f: impl AsyncFnOnce(&mut Volume<'_, Refuses>) -> R) -> (R, Vec<u8>) {
    let mut c = vec![CacheSlot::EMPTY; slots];
    block_on(async {
        let mut vol = Volume::mount(Refuses::new(img), &mut c, MountOptions::default()).await.unwrap();
        let r = f(&mut vol).await;
        (r, vol.into_device().img)
    })
}

async fn whole(vol: &mut Volume<'_, Refuses>, path: &str) -> Option<Vec<u8>> {
    let mut f = vol.open(path, OpenMode::Read).await.ok()?;
    let mut d = vec![0; f.size() as usize];
    assert_eq!(vol.read_exact_or_eof(&mut f, &mut d).await.unwrap(), d.len());
    Some(d)
}

fn card(fmt: Fmt, name: &str) -> Vec<u8> {
    let dir = scratch(&format!("replace-{name}-{}", fmt.label()));
    make_image(&dir.join("fs.img"), fmt);
    let base = std::fs::read(dir.join("fs.img")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    with(&base, 8, async |v| {
        v.create_dir("/d").await.unwrap();
        for (p, n) in [("/d/one.bin", 300), ("/d/some.bin", 2_068), ("/d/other.bin", 9_000)] {
            v.save(p, &text(n as u64, n)).await.unwrap();
        }
    })
    .1
}

fn look(img: &[u8]) -> check::Found {
    check(&|l| img[l as usize * 512..][..512].try_into().unwrap(), true)
}

/// Every single write of every kind of save refused, once or from there on:
/// the save says so (or it was one after which the file is the new one), the
/// file is the old one or the new one, whole, and no cluster is lost or in
/// two files; the next save, when the card takes writes again, is right.
#[test]
fn every_write_refused_once_or_for_good() {
    let (mut cases, mut lost) = (0, 0);
    for fmt in FMTS {
        let img = card(fmt, "refused");
        for (path, old_n, n) in [
            ("/d/one.bin", 300, 300),
            ("/d/one.bin", 300, 512),
            ("/d/one.bin", 300, 0),
            ("/d/some.bin", 2_068, 2_068),
            ("/d/some.bin", 2_068, 5_000),
            ("/d/a new file.bin", 0, 700),
        ] {
            let (old, new) = ((old_n > 0).then(|| text(old_n as u64, old_n)), text(77, n));
            for slots in [2, 3, 8] {
                let (all, _) = with(&img, slots, async |v| {
                    let before = v.device().writes;
                    v.save(path, &new).await.unwrap();
                    v.device().writes - before
                });
                // (FAT12 has no mark: the content and the entry.)
                assert!(all >= 2);
                for k in 0..all {
                    for times in [1, u64::MAX] {
                        cases += 1;
                        let at = format!("{} {path} to {n}, {slots} slots, write {k} x{times}", fmt.label());
                        let ((r, left), end) = with(&img, slots, async |v| {
                            let d = v.device();
                            (d.from, d.n) = (d.writes + k, times);
                            let r = v.save(path, &new).await;
                            if times == 1 {
                                // The card is right again; nobody saves again.
                                v.flush().await.unwrap();
                            }
                            (r, v.device().img.clone())
                        });
                        assert!(r.is_err(), "{at}: nothing said");
                        assert_eq!(end, left);
                        let f = look(&left);
                        let bad = f.problems.iter().filter(|p| !p.contains("still marked"));
                        assert_eq!(bad.collect::<Vec<_>>(), Vec::<&String>::new(), "{at}");
                        let got = f.nodes.get(path).map(|x| &x.data);
                        assert!(got == old.as_ref() || got == Some(&new), "{at}: neither");
                        assert_eq!(f.nodes["/d/other.bin"].data, text(9_000, 9_000), "{at}");
                        if times == 1 {
                            assert!(f.lost == 0, "{at}: {} clusters lost", f.lost);
                        } else {
                            lost += u32::from(f.lost > 0);
                        }
                        // And again, on this card.
                        let (_, end) = with(&left, slots, async |v| v.save(path, &new).await.unwrap());
                        assert_eq!(look(&end).nodes[path].data, new, "{at}");
                    }
                }
            }
        }
    }
    println!("{cases} cases; clusters lost in {lost} of those where the card took nothing more");
}

/// A card without room for both: the save says so, the old file is whole,
/// and nothing of the new one stays. In place it needs no room.
#[test]
fn a_full_card_keeps_the_old_file() {
    for fmt in FMTS {
        let img = card(fmt, "full");
        with(&img, 8, async |v| {
            let cl = v.cluster_size() as usize;
            let free = v.free_clusters().await.unwrap() as usize;
            for room in 0..2 {
                let mut f = v.open("/fill", OpenMode::Truncate).await.unwrap();
                v.write(&mut f, &vec![1; (free - room) * cl]).await.unwrap();
                v.close(f).await.unwrap();
                let new = text(5, (room + 1) * cl + 1);
                assert_eq!(v.save("/d/some.bin", &new).await, Err(Error::NoSpace), "{}", fmt.label());
                assert_eq!(v.free_clusters().await.unwrap() as usize, room);
                assert_eq!(whole(v, "/d/some.bin").await.unwrap(), text(2_068, 2_068));
                assert_eq!(v.save("/d/new.bin", &new).await, Err(Error::NoSpace));
                assert_eq!(whole(v, "/d/new.bin").await, None);
                v.save("/d/one.bin", &text(6, 300)).await.unwrap();
                v.flush().await.unwrap();
                assert_eq!(whole(v, "/d/one.bin").await.unwrap(), text(6, 300));
                let f = look(&v.device().img);
                assert_eq!((f.problems, f.lost), (vec![], 0));
                v.remove("/fill").await.unwrap();
            }
        });
    }
}

/// Somebody has the file open, reads, the file is saved, a third file takes
/// the clusters of before: the reader is told (`NotFound`) and never sees the
/// third file. Handles of other files read on, one that writes too.
#[test]
fn a_reader_of_a_replaced_file_never_sees_another_file() {
    for fmt in FMTS {
        let img = card(fmt, "reader");
        for n in [2_068, 100, 0] {
            with(&img, 8, async |v| {
                let mut f = v.open("/d/some.bin", OpenMode::Read).await.unwrap();
                let mut other = v.open("/d/other.bin", OpenMode::Read).await.unwrap();
                let mut log = v.open("/d/log", OpenMode::Create).await.unwrap();
                let mut b = [0; 700];
                assert_eq!(v.read_exact_or_eof(&mut f, &mut b).await.unwrap(), 700);
                assert_eq!(v.read_exact_or_eof(&mut other, &mut b).await.unwrap(), 700);
                v.write(&mut log, &[7; 900]).await.unwrap();
                let new = text(8, n);
                v.save("/d/some.bin", &new).await.unwrap();
                v.save("/third", &[0xEE; 40_000]).await.unwrap();
                assert_eq!(v.read(&mut f, &mut b).await, Err(Error::NotFound), "{} {n}", fmt.label());
                assert_eq!(v.read(&mut f, &mut b).await, Err(Error::NotFound));
                assert_eq!(whole(v, "/d/some.bin").await.unwrap(), new);
                assert_eq!(v.read_exact_or_eof(&mut other, &mut b).await.unwrap(), 700);
                assert_eq!(b[..], text(9_000, 9_000)[700..1400]);
                v.write(&mut log, &[8; 900]).await.unwrap();
                v.close(log).await.unwrap();
                assert_eq!(whole(v, "/d/log").await.unwrap(), [[7; 900], [8; 900]].concat());
                let f = look(&v.device().img);
                assert_eq!((f.problems, f.lost), (vec![], 0));
            });
        }
    }
}

/// Written over in place, a reader reads on.
#[test]
fn a_reader_of_a_file_saved_in_place_reads_on() {
    let img = card(FMTS[2], "in-place");
    with(&img, 8, async |v| {
        let mut f = v.open("/d/one.bin", OpenMode::Read).await.unwrap();
        v.save("/d/one.bin", &text(9, 300)).await.unwrap();
        let mut b = [0; 300];
        assert_eq!(v.read_exact_or_eof(&mut f, &mut b).await.unwrap(), 300);
        assert_eq!(b[..], text(9, 300));
    });
}

/// Folders, files marked read-only, a missing folder and the write prefix:
/// refused before anything is written.
#[test]
fn what_cannot_be_saved_writes_nothing() {
    let img = card(FMTS[3], "refusals");
    let mut c = vec![CacheSlot::EMPTY; 8];
    let opts = MountOptions { write_prefix: Some("/d"), ..MountOptions::default() };
    block_on(async {
        let mut v = Volume::mount(Refuses::new(&img), &mut c, opts).await.unwrap();
        for (p, e) in [
            ("/d/no/file", Error::NotFound),
            ("/third", Error::OutsidePrefix),
            ("/d/../third", Error::InvalidName),
        ] {
            assert_eq!(v.save(p, &[1; 700]).await, Err(e), "{p}");
        }
        assert_eq!(v.device().writes, 0);
        assert_eq!(v.save("/d", &[1; 700]).await, Err(Error::IsADirectory));
        assert_eq!(v.save("/d", &[1; 7]).await, Err(Error::IsADirectory));
    });
}

/// No step writes more than two sectors in a row (the FAT's two copies, the
/// entry and the mark), but the run of the content itself; and the costs.
#[test]
fn what_a_save_costs() {
    println!("card writes (sectors) of one save: truncated and written, and `save`; the most of one step");
    for (fmt, name) in
        [(Fmt::Fat(32, 8, 300), "FAT32, 4 KB clusters"), (Fmt::ExFat(32_768, 128), "exFAT, 32 KB clusters")]
    {
        let img = card(fmt, "cost");
        for (what, path, n) in [
            ("68 B as before", "/d/one.bin", 300),
            ("another length", "/d/one.bin", 412),
            ("2,068 B", "/d/some.bin", 2_068),
        ] {
            let data = text(3, n);
            let (old, _) = with(&img, 8, async |v| {
                let (w, s) = (v.device().writes, v.device().sectors);
                let mut f = v.open(path, OpenMode::Truncate).await.unwrap();
                v.write(&mut f, &data).await.unwrap();
                v.close(f).await.unwrap();
                v.flush().await.unwrap();
                (v.device().writes - w, v.device().sectors - s)
            });
            let ((new, most), _) = with(&img, 8, async |v| {
                let (w, s) = (v.device().writes, v.device().sectors);
                let (mut st, mut most, mut done) = (Save::Start, 0, false);
                while !done {
                    let was = v.device().writes;
                    done = v.save_step(&mut st, path, &data, 0..n).await.unwrap();
                    most = most.max(v.device().writes - was);
                }
                ((v.device().writes - w, v.device().sectors - s), most)
            });
            println!("{name}, {what}: {} ({}), {} ({}), {most}", old.0, old.1, new.0, new.1);
            assert!(most <= 2, "{name}, {what}: {most} writes in a step");
        }
    }
}
