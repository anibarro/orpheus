//! The Jack tools' presets on the card.
#![cfg(feature = "jack")]

use orpheus_apps::jack::{PRESET_FILE, save_presets};
use orpheus_fs::host::{CowDisk, FaultyDisk, RamDisk, block_on};
use orpheus_fs::{CacheSlot, FsKind, MountOptions, OpenMode, Volume};
use orpheus_jack::generator::Config;
use orpheus_jack::preset::{self, Slots};

type Vol<'c> = Volume<'c, FaultyDisk<CowDisk>>;

fn mounted<R>(d: CowDisk, writes: Option<u64>, f: impl FnOnce(&mut Vol<'_>) -> R) -> (R, CowDisk) {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let opts = MountOptions { read_only: false, write_prefix: Some("/.orpheus"), partition: None };
    let mut vol = block_on(Volume::mount(FaultyDisk::new(d, writes), &mut cache, opts)).unwrap();
    let r = f(&mut vol);
    (r, vol.into_device().inner)
}

/// Bug (2026-12-26): the presets' file was emptied and written again: a
/// power cut in between left none of the user's presets. The card stops
/// taking writes at every point.
#[test]
fn regress_jack_presets_lost_by_a_power_cut() {
    let c = Config::DEFAULT;
    let old: Slots = core::array::from_fn(|i| (i == 0).then_some(c));
    let new: Slots = core::array::from_fn(|_| Some(c));
    for kind in [FsKind::Fat32, FsKind::ExFat] {
        let mut d = RamDisk::new(300 * 2048);
        let mut buf = vec![[0u8; 512]; 64];
        block_on(orpheus_fs::format::format(&mut d, Some(kind), 7, &mut buf)).unwrap();
        let empty = CowDisk::new(d);
        let (ok, base) = mounted(empty, None, |v| block_on(save_presets(v, &old)));
        assert!(ok);
        for cut in 0.. {
            let (saved, disk) = mounted(base.clone(), Some(cut), |v| block_on(save_presets(v, &new)));
            let is = mounted(disk, None, |v| {
                let mut b = [0u8; preset::FILE];
                let mut f = block_on(v.open(PRESET_FILE, OpenMode::Read)).unwrap();
                let n = block_on(v.read_exact_or_eof(&mut f, &mut b)).unwrap();
                preset::read(&b[..n])
            })
            .0;
            assert!(is == new || is == old && !saved, "{kind:?}, cut at {cut}: {is:?}");
            if saved {
                break;
            }
        }
    }
}
