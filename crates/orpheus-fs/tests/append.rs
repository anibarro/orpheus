//! `Volume::open_append`: the player's own logs grow at the end of what was
//! written of them.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use orpheus_fs::format::format;
use orpheus_fs::host::{HostError, block_on};
use orpheus_fs::{BlockDevice, CacheSlot, FsKind, MountOptions, OpenMode, SECTOR_SIZE, Sector, Volume};

/// 8 GiB, only what is not zero kept; counts the sectors written.
#[derive(Clone, Default)]
struct Card {
    kept: HashMap<u32, Sector>,
    written: Rc<Cell<u64>>,
}

impl BlockDevice for Card {
    type Error = HostError;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), HostError> {
        for (lba, s) in (lba..).zip(buf) {
            *s = self.kept.get(&lba).copied().unwrap_or([0; SECTOR_SIZE]);
        }
        Ok(())
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), HostError> {
        self.written.set(self.written.get() + buf.len() as u64);
        for (lba, s) in (lba..).zip(buf) {
            if s.iter().all(|&b| b == 0) {
                self.kept.remove(&lba);
            } else {
                self.kept.insert(lba, *s);
            }
        }
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        8 << 21
    }
}

const LOG: &str = "/journal";

fn card(kind: FsKind) -> Card {
    let mut card = Card::default();
    let mut buf = vec![[0; SECTOR_SIZE]; 64];
    block_on(format(&mut card, Some(kind), 1, &mut buf)).unwrap();
    card
}

/// `test` on a volume with [`LOG`]: `valid` bytes of 7 written, then made
/// `size` long.
fn with_log(
    kind: FsKind,
    valid: usize,
    size: u64,
    test: impl AsyncFnOnce(&mut Volume<'_, Card>, Rc<Cell<u64>>),
) {
    let card = card(kind);
    let written = card.written.clone();
    let mut cache = vec![CacheSlot::EMPTY; 16];
    block_on(async {
        let mut vol = Volume::mount(card, &mut cache, MountOptions::default()).await.unwrap();
        let mut f = vol.open(LOG, OpenMode::CreateNew).await.unwrap();
        vol.write(&mut f, &vec![7; valid]).await.unwrap();
        vol.set_len(&mut f, size).await.unwrap();
        vol.close(f).await.unwrap();
        test(&mut vol, written).await;
    });
}

async fn add(vol: &mut Volume<'_, Card>, bytes: &[u8]) {
    let mut f = vol.open_append(LOG).await.unwrap();
    vol.write(&mut f, bytes).await.unwrap();
    vol.close(f).await.unwrap();
    vol.flush().await.unwrap();
}

/// The log's length, its valid length and its content.
async fn log(vol: &mut Volume<'_, Card>) -> (u64, u64, Vec<u8>) {
    let mut f = vol.open(LOG, OpenMode::Read).await.unwrap();
    let mut b = vec![0; 4096];
    let n = vol.read_exact_or_eof(&mut f, &mut b).await.unwrap();
    b.truncate(n);
    (f.size(), f.valid_length(), b)
}

/// VER-5, 2026-12-26, found by reading: a log of the player's on exFAT whose
/// (damaged) entry says that it is far longer than what is valid of it got
/// zeros in the whole gap before the first new byte: gigabytes, minutes in
/// which the card does nothing else.
#[test]
fn regress_an_append_filled_gigabytes_with_zeros() {
    for valid in [512, 100, 0] {
        with_log(FsKind::ExFat, valid, 3 << 30, async |vol, written| {
            let before = written.get();
            add(vol, b"new").await;
            let cost = written.get() - before;
            assert!(cost <= 12, "{cost} sectors written for 3 bytes behind {valid}");
            let (size, end, b) = log(vol).await;
            assert_eq!((size, end), (valid as u64 + 3, valid as u64 + 3));
            assert_eq!(b, [vec![7; valid], b"new".to_vec()].concat());
            // And on from there.
            add(vol, b"er").await;
            assert!(log(vol).await.2.ends_with(b"newer"));
        });
    }
}

/// The clusters a damaged length claims can be another file's: they are not
/// freed, or the next file written would be put over that one.
#[test]
fn an_append_frees_nothing_behind_the_valid_end() {
    with_log(FsKind::ExFat, 512, 3 << 30, async |vol, _| {
        let free = vol.free_clusters().await.unwrap();
        add(vol, b"new").await;
        assert_eq!(vol.free_clusters().await.unwrap(), free);
        // More than the first cluster holds: the next one is a new one.
        add(vol, &vec![8; vol.cluster_size() as usize]).await;
        assert_eq!(vol.free_clusters().await.unwrap(), free - 1);
        assert_eq!(log(vol).await.0, 515 + u64::from(vol.cluster_size()));
    });
}

/// A whole log, on both kinds of card, and a new one.
#[test]
fn appends_at_the_end() {
    for kind in [FsKind::Fat32, FsKind::ExFat] {
        with_log(kind, 700, 700, async |vol, _| {
            add(vol, b"new").await;
            assert_eq!(log(vol).await, (703, 703, [vec![7; 700], b"new".to_vec()].concat()));
            vol.remove(LOG).await.unwrap();
            add(vol, b"first").await;
            assert_eq!(log(vol).await, (5, 5, b"first".to_vec()));
        });
    }
}
