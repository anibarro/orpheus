//! Room found ahead of a recording, over a real FAT16 volume whose card is
//! waited for: how much of it goes without a wait, while the capture ring has
//! a half due every 35 ms.

use orpheus_fs::host::block_on;
use orpheus_fs::{BlockDevice, CacheSlot, FsKind, MountOptions, OpenMode, Volume};
use orpheus_rec::reserve::{PIECE, Reserve};
use std::cell::Cell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::task::{Context, Poll, Waker};

type Sector = [u8; 512];

/// A card of 1.9 GB, of which only what is written takes memory; each access
/// waits once, as the player's does for its DMA.
struct Slow(HashMap<u32, Sector>);

/// Pending once.
async fn wait() {
    let mut first = true;
    std::future::poll_fn(|_| if std::mem::take(&mut first) { Poll::Pending } else { Poll::Ready(()) }).await;
}

impl BlockDevice for Slow {
    type Error = Infallible;
    async fn read(&mut self, lba: u32, buf: &mut [Sector]) -> Result<(), Infallible> {
        wait().await;
        for (i, s) in buf.iter_mut().enumerate() {
            *s = self.0.get(&(lba + i as u32)).copied().unwrap_or([0; 512]);
        }
        Ok(())
    }
    async fn write(&mut self, lba: u32, buf: &[Sector]) -> Result<(), Infallible> {
        wait().await;
        self.0.extend(buf.iter().enumerate().map(|(i, s)| (lba + i as u32, *s)));
        Ok(())
    }
    fn sector_count(&self) -> u32 {
        SECTORS
    }
}

const SECTORS: u32 = 3_900_000;
const FAT: u32 = 239;

/// The boot sector of an empty FAT16 card, clusters of 32 KiB.
fn boot() -> Sector {
    let mut b = [0; 512];
    b[..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    b[3..11].copy_from_slice(b"MSDOS5.0");
    b[11..13].copy_from_slice(&512u16.to_le_bytes());
    b[13] = 64;
    b[14] = 1;
    b[16] = 2;
    b[17..19].copy_from_slice(&512u16.to_le_bytes());
    b[21] = 0xF8;
    b[22..24].copy_from_slice(&(FAT as u16).to_le_bytes());
    b[32..36].copy_from_slice(&SECTORS.to_le_bytes());
    b[38] = 0x29;
    b[54..62].copy_from_slice(b"FAT16   ");
    b[510..].copy_from_slice(&[0x55, 0xAA]);
    b
}

/// The first sector of its table.
fn fat() -> Sector {
    let mut s = [0; 512];
    s[..4].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
    s
}

/// The most clusters found in one stretch at the beginning of a WAV
/// recording, and all of them; `turn`: the capture's turn after each step.
fn longest(turn: bool) -> (u32, u32) {
    let card = Slow(HashMap::from([(0, boot()), (1, fat()), (1 + FAT, fat())]));
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(card, &mut cache, MountOptions::default())).unwrap();
    assert_eq!(vol.kind(), FsKind::Fat16);
    let mut f = block_on(vol.open("/REC.WAV", OpenMode::Truncate)).unwrap();
    let cluster = vol.cluster_size();
    let have = Cell::new(0);
    let mut work = std::pin::pin!(async {
        let mut room = Reserve::new(176_400, 1 << 30, cluster);
        while let Some(len) = room.due(0) {
            vol.reserve(&mut f, len).await.unwrap();
            room.done(len, true);
            have.set((len / u64::from(cluster)) as u32);
            if turn {
                wait().await;
            }
        }
    });
    let (mut had, mut most) = (0, 0);
    loop {
        let done = work.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready();
        most = most.max(have.get() - had);
        had = have.get();
        if done {
            return (most, had);
        }
    }
}

/// Found on the player (2026-12-30): every WAV recording lost one half of the
/// capture ring (1,536 frames, 35 ms) near its beginning, with the ring to the
/// card far from full: `rec: late 59 lost=1536 loads=308 writer=52/room`.
/// The writer went from one step of finding room to the next without a wait,
/// so one stretch lasted until the file system needed the next sector of the
/// card's table: up to 256 clusters.
#[test]
fn regress_finding_room_took_a_half_of_a_recording() {
    let (most, all) = longest(false);
    assert!(most >= 100 && all >= 200, "as it was: {most} of {all}");
    let (most, now) = longest(true);
    assert!(most <= PIECE && now == all, "{most} of {now}");
}
