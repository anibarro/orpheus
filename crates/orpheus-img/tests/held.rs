//! How many sectors one step of storing a picture writes to a card
//! (REST-1): a card may take 0.2 s for each, and nothing rests inside a step.

use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{CacheSlot, File, FsKind, MountOptions, OpenMode, Volume};
use orpheus_img::thumb::{ART, ART_BIG, CacheFile, CacheKind, Storing, THUMBS, ThumbKey, ThumbMeta, VIEWS};

struct CardFile<'a, 'c> {
    vol: &'a mut Volume<'c, RamDisk>,
    f: &'a mut File,
}

impl CacheFile for CardFile<'_, '_> {
    type Error = ();
    fn read_at(&mut self, off: u32, buf: &mut [u8]) -> Result<usize, ()> {
        self.f.set_position(u64::from(off));
        block_on(self.vol.read_exact_or_eof(self.f, buf)).map_err(|_| ())
    }
    fn write_at(&mut self, off: u32, data: &[u8]) -> Result<(), ()> {
        self.f.set_position(u64::from(off));
        block_on(self.vol.write(self.f, data)).map(|_| ()).map_err(|_| ())
    }
}

/// The most sectors written in one step, storing two pictures, and all that
/// were written. `first`: what waits is written before each step.
fn most(fs: FsKind, kind: &CacheKind, first: bool) -> (u64, u64) {
    let mut d = RamDisk::new(300 * 2048);
    let mut buf = vec![[0u8; 512]; 64];
    block_on(orpheus_fs::format::format(&mut d, Some(fs), 7, &mut buf)).unwrap();
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let mut vol = block_on(Volume::mount(d, &mut cache, MountOptions::default())).unwrap();
    let mut most = 0;
    for i in 0..2u8 {
        let px = vec![u16::from(i); usize::from(kind.w) * usize::from(kind.h)];
        let mut key = ThumbKey { w: kind.w, h: kind.h, ..Default::default() };
        key.locator[0] = i;
        let mut f = block_on(vol.open("/bucket", OpenMode::Create)).unwrap();
        let mut st = Storing::new();
        loop {
            // (`pictures::store` awaits it, and rests.)
            if first {
                block_on(vol.ready_to_write(1)).unwrap();
            }
            let before = vol.device().writes;
            let c = &mut CardFile { vol: &mut vol, f: &mut f };
            let done = kind.store_step(c, &key, &ThumbMeta::default(), &px, &mut st).unwrap();
            most = most.max(vol.device().writes - before);
            if done {
                break;
            }
        }
        block_on(vol.close(f)).unwrap();
    }
    (most, vol.device().writes)
}

/// Bug (2026-12-30, by counting): a step of a cached picture wrote up to
/// nine sectors at once, 1.8 s on a card that takes 0.2 s for each: a slot
/// of the sector cache that is needed takes along what must be on the card
/// before it.
#[test]
fn regress_a_step_of_a_cached_picture_wrote_nine_sectors() {
    for fs in [FsKind::Fat32, FsKind::ExFat] {
        for (name, kind) in [("thumbs", &THUMBS), ("art", &ART), ("big", &ART_BIG), ("views", &VIEWS)] {
            let (at_once, was) = most(fs, kind, false);
            let (n, all) = most(fs, kind, true);
            println!("{fs:?} {name}: {at_once} in a step, {was} in all; {n}, {all}");
            assert!(n <= 1 && at_once > 2, "{fs:?}, {name}: {n} sectors in a step");
            assert!(all <= was + 8, "{fs:?}, {name}: {all} sectors, {was} before");
        }
    }
}
