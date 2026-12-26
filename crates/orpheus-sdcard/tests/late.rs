//! Late writes under the file system (BOOK-GAP, 2026-12-26): a device whose
//! `write` returns before the write is stored, as `atj2157_hal::sd` with a
//! late write, and what the file system may promise on it.

use orpheus_fs::host::{HostError, RamDisk, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, MountOptions, OpenMode, Sector, Volume};
use orpheus_sdcard::late::{BUSY_MS, Late};

/// The last write is held until the next command. `cut`: the power goes
/// after so many writes were taken, the held one lost. `bad`: this write
/// fails in the card.
struct LateDisk {
    disk: RamDisk,
    held: Option<(u32, Vec<Sector>)>,
    late: Late<HostError>,
    taken: u64,
    cut: Option<u64>,
    bad: Option<u64>,
    /// Writes that returned `Ok`.
    ok: u64,
}

impl LateDisk {
    fn new(disk: RamDisk, cut: Option<u64>, bad: Option<u64>) -> Self {
        LateDisk { disk, held: None, late: Late::new(), taken: 0, cut, bad, ok: 0 }
    }

    async fn settle(&mut self) {
        if let Some((lba, data)) = self.held.take() {
            let r = if self.bad == Some(self.taken) {
                Err(HostError::Io(std::io::ErrorKind::Other))
            } else {
                self.disk.write(lba, &data).await
            };
            self.late.settled(r);
        }
    }
}

impl BlockDevice for LateDisk {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        self.settle().await;
        self.disk.read(lba, buf).await
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        if self.cut == Some(self.taken) {
            // Off: what the card had not stored is lost.
            self.held = None;
            return Err(HostError::PowerCut);
        }
        self.settle().await;
        self.late.before_write().map_err(|f| f.why)?;
        self.held = Some((lba, buf.to_vec()));
        self.late.left(lba, buf.len() as u32, 0);
        self.taken += 1;
        self.ok += 1;
        Ok(())
    }
    async fn sync(&mut self) -> Result<(), HostError> {
        if self.cut == Some(self.taken) {
            self.held = None;
            return Err(HostError::PowerCut);
        }
        self.settle().await;
        self.late.sync().map_err(|f| f.why)
    }
    fn sector_count(&self) -> u32 {
        self.disk.sector_count()
    }
}

fn image(name: &str, fat: &str) -> RamDisk {
    let p = std::env::temp_dir().join(format!("orpheus-late-{}-{name}.img", std::process::id()));
    std::fs::File::create(&p).unwrap().set_len(if fat == "32" { 40 } else { 8 } << 20).unwrap();
    let ok = std::process::Command::new("mkfs.fat").args(["-F", fat, "-s", "1"]).arg(&p).output().unwrap();
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    let d = RamDisk::load(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    d
}

fn data(i: u32) -> Vec<u8> {
    (0..5_000 + i * 700).map(|k| (k * 7 + i * 13) as u8).collect()
}

const FILES: u32 = 5;

/// Files one after the other, each flushed; how many flushes returned `Ok`,
/// and whether anything failed.
async fn work(vol: &mut Volume<'_, LateDisk>) -> (u32, bool) {
    let mut stored = 0;
    let mut failed = false;
    for i in 0..FILES {
        let r = async {
            let mut f = vol.open(&format!("/f{i}.bin"), OpenMode::CreateNew).await?;
            vol.write(&mut f, &data(i)).await?;
            vol.close(f).await?;
            vol.flush().await
        }
        .await;
        match r {
            Ok(()) if !failed => stored = i + 1,
            Ok(()) => {}
            Err(_) => failed = true,
        }
    }
    (stored, failed)
}

fn intact(disk: RamDisk, files: u32) {
    let mut c = vec![CacheSlot::EMPTY; 4];
    let mut vol =
        block_on(Volume::mount(disk, &mut c, MountOptions::default())).expect("mounts after the cut");
    for i in 0..files {
        block_on(async {
            let mut f =
                vol.open(&format!("/f{i}.bin"), OpenMode::Read).await.expect("a flushed file is there");
            let mut got = vec![0u8; data(i).len()];
            assert_eq!(vol.read(&mut f, &mut got).await.unwrap(), got.len());
            assert!(got == data(i), "file {i} of {files} flushed ones differs");
        });
    }
}

/// The power cut at every write: what a flush returned `Ok` for is there,
/// although the last write before the cut returned `Ok` and is lost.
#[test]
fn a_cut_loses_the_last_write_but_nothing_flushed() {
    for fat in ["16", "32"] {
        let base = image(fat, fat);
        let mut n = 0;
        let mut lost = 0u64;
        loop {
            let mut c = vec![CacheSlot::EMPTY; 4];
            let dev = LateDisk::new(base.clone(), Some(n), None);
            let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
            let (stored, failed) = block_on(work(&mut vol));
            let d = vol.into_device();
            if !failed {
                break;
            }
            assert_eq!(d.ok, n);
            lost += u64::from(n > 0);
            intact(d.disk, stored);
            n += 1;
        }
        assert!(n > 30 && lost == n - 1, "{n} cuts");
    }
}

/// A write that fails in the card after it returned `Ok`: no flush after it
/// says `Ok` before one has said so, wherever it was.
#[test]
fn a_late_failure_is_never_flushed_away() {
    let base = image("bad", "32");
    let mut n = 1;
    loop {
        let mut c = vec![CacheSlot::EMPTY; 4];
        let dev = LateDisk::new(base.clone(), None, Some(n));
        let mut vol = block_on(Volume::mount(dev, &mut c, MountOptions::default())).unwrap();
        let (_, failed) = block_on(work(&mut vol));
        let d = vol.into_device();
        if d.taken < n {
            break;
        }
        assert!(failed, "the failure of write {n} of {} was not told", d.taken);
        n += 1;
    }
    assert!(n > 30, "{n} writes");
}

/// "Busy" is a hint with an end: a line that stays low (a card that needs a
/// clock to let go of it) does not hold the player for ever.
#[test]
fn busy_ends_and_a_failure_is_told_twice() {
    let mut l = Late::new();
    assert!(!l.busy(true, 0), "nothing written");
    l.left(100, 8, u32::MAX - 10);
    assert!(l.busy(true, u32::MAX - 5));
    assert!(!l.busy(false, u32::MAX - 5));
    assert!(l.busy(true, BUSY_MS - 12), "over the counter's end");
    assert!(!l.busy(true, BUSY_MS));
    l.settled(Err("worn"));
    assert!(!l.busy(true, 0));
    let f = l.before_write().unwrap_err();
    assert_eq!((f.lba, f.blocks, f.why), (100, 8, "worn"));
    assert!(l.before_write().is_ok(), "told once");
    l.left(200, 1, 0);
    l.settled(Err("again"));
    assert_eq!(l.sync().unwrap_err().lba, 100, "the first, until a sync has returned it");
    assert!(l.sync().is_ok());
}
