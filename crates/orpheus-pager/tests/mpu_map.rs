//! The MPU's initial map before and after PG-4 widened region 0 from 2 MiB
//! at `0x200000` to 8 MiB from 0 (02 §3.7): every address of the 4 GiB
//! space, range by range, may do exactly what it could do before, except
//! `0x400000–0x7FFFFF`, where there is no memory (01 §9 U-MEM-4) and where
//! nothing may be done now.
//!
//! The evaluation is its own (ARMv7-M ARM B3.5: the highest-numbered
//! enabled region whose enabled sub-region holds the address decides;
//! else, with PRIVDEFENA, the default map), not the simulator's.

use orpheus_pager::overlay::{Access, RAM, RAM_END, Window};
use orpheus_pager::{CODE_WIN, FAR, FAR_END, LENT_REGION, LINE_SIZE, POOL_REGIONS, mpu};

type Map = [(u32, u32); 8];

/// What a privileged access may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rights {
    read: bool,
    write: bool,
    exec: bool,
    /// Memory type bits (TEX, S, C, B) of the deciding region; `None` for
    /// the default map or no access.
    attr: Option<u32>,
}

fn covers((rbar, rasr): (u32, u32), addr: u64) -> bool {
    let size = 1u64 << (((rasr >> 1) & 31) + 1);
    let base = u64::from(rbar & !31) & !(size - 1);
    rasr & 1 != 0 && (base..base + size).contains(&addr) && rasr >> (8 + (addr - base) / (size / 8)) & 1 == 0
}

fn rights(map: &Map, addr: u64) -> Rights {
    match map.iter().rev().find(|r| covers(**r, addr)) {
        Some((_, rasr)) => {
            let ap = (rasr >> 24) & 7;
            let (read, write) = (matches!(ap, 1..=3 | 5..=7), matches!(ap, 1..=3));
            Rights { read, write, exec: read && rasr >> 28 & 1 == 0, attr: read.then_some(rasr >> 16 & 0x3F) }
        }
        // The default map: execute-never from the peripherals on, but for
        // the external RAM.
        None => {
            let exec = matches!(addr, 0..0x4000_0000 | 0x6000_0000..0xA000_0000);
            Rights { read: true, write: true, exec, attr: None }
        }
    }
}

fn map_of(init: &[(u8, u32, u32)]) -> Map {
    let mut m = [(0, 0); 8];
    for &(n, rbar, rasr) in init {
        m[usize::from(n)] = (rbar, rasr);
    }
    m
}

/// Region 0 and 7 as PG-2 to PG-3 programmed them.
const BEFORE: [(u8, u32, u32); 2] = [(0, 0x0020_0000, 0x1000_0029), (7, 0x0030_4000, 0x1302_001B)];

/// Every address where any region or sub-region of `maps`, or the default
/// map, may change its answer.
fn edges(maps: &[Map]) -> Vec<u64> {
    let mut e = vec![0u64, 0x2000_0000, 0x4000_0000, 0x6000_0000, 0xA000_0000, 0xE000_0000, 1 << 32];
    e.extend([u64::from(CODE_WIN), u64::from(FAR), u64::from(FAR_END)]);
    for m in maps {
        for &(rbar, rasr) in m.iter().filter(|r| r.1 & 1 != 0) {
            let size = 1u64 << (((rasr >> 1) & 31) + 1);
            let base = u64::from(rbar) & !(size - 1);
            e.extend((0..=8).map(|i| base + i * size / 8));
        }
    }
    e.sort_unstable();
    e.dedup();
    e
}

#[test]
fn only_the_banks_link_addresses_lost_anything() {
    let (old, new) = (map_of(&BEFORE), map_of(&mpu::INITIAL));
    let mut seen = 0;
    for w in edges(&[old, new]).windows(2) {
        for addr in [w[0], (w[0] + w[1]) / 2, w[1] - 1] {
            let (a, b) = (rights(&old, addr), rights(&new, addr));
            if (u64::from(FAR)..u64::from(FAR_END)).contains(&addr) {
                assert_eq!(a.attr, None, "{addr:#x} was the default map's");
                assert!(a.read && !b.read && !b.write && !b.exec, "{addr:#x}: {b:?}");
            } else {
                assert_eq!(a, b, "{addr:#x}");
            }
            seen += 1;
        }
    }
    assert!(seen > 60, "{seen}");
}

/// The same with the pool regions in use: they, and region 7, win over
/// region 0 wherever they lie.
#[test]
fn pool_regions_win_over_the_wide_region_too() {
    let mut old = map_of(&BEFORE);
    let mut new = map_of(&mpu::INITIAL);
    let pages = [0x0020_0000, 0x002E_0000, 0x002F_E000, 0x0030_0000, 0x0032_8000, 0x003F_A000];
    assert_eq!(pages.len(), POOL_REGIONS);
    for (i, va) in pages.into_iter().enumerate() {
        let r = (va, mpu::pool_rasr(i % 2 == 1, 0x5A >> (i % 3)));
        old[1 + i] = r;
        new[1 + i] = r;
    }
    for w in edges(&[old, new]).windows(2) {
        if !(u64::from(FAR)..u64::from(FAR_END)).contains(&w[0]) {
            assert_eq!(rights(&old, w[0]), rights(&new, w[0]), "{:#x}", w[0]);
        }
    }
}

/// The blocks the firmware and the ROM use (02 §1.1, `atj2157-pac`), by name.
#[test]
fn memory_and_peripherals_by_name() {
    let new = map_of(&mpu::INITIAL);
    let all = Rights { read: true, write: true, exec: true, attr: None };
    for (what, a, b) in [
        ("mask ROM", 0x0000_0000u64, 0x0001_0000u64),
        ("SRAM0", 0x0010_0000, 0x0013_8000),
        ("SRAM1", 0x0015_8000, 0x0016_0000),
        ("SRAM2, DMA address", 0x1000_0000, 0x1000_8000),
        ("SRAM3, DMA address", 0x1800_0000, 0x1800_8000),
    ] {
        for addr in [a, b - 4] {
            assert_eq!(rights(&new, addr), all, "{what}");
        }
    }
    for addr in [0xC000_0000u64, 0xC01F_FFFC, 0xE000_ED94] {
        let r = rights(&new, addr);
        assert!(r.read && r.write && !r.exec, "{addr:#x}");
    }
    let ram3 = rights(&new, 0x0030_4000);
    assert!(ram3.read && ram3.write && !ram3.exec);
    for addr in [0x0020_0000u64, 0x002F_FFFC, 0x0030_0000, 0x0030_8000, 0x003F_FFFC, 0x0040_0000, 0x007F_FFFC]
    {
        let r = rights(&new, addr);
        assert!(!r.read && !r.write && !r.exec, "{addr:#x}");
    }
}

/// The overlay's region (02 §3.8) in its three states, for every place an
/// overlay can have in its 8 KiB: its own sub-regions allow what the state
/// says, and every other address of the 4 GiB space, the disabled
/// sub-regions and the bytes just outside included, what it allowed before.
#[test]
fn the_overlay_region_touches_nothing_but_the_overlay() {
    // The pool regions the pager keeps are in use, the highest last.
    let mut base = map_of(&mpu::INITIAL);
    for (i, va) in [0x0020_0000, 0x002E_0000, 0x002F_E000, 0x0030_0000, 0x0032_8000].into_iter().enumerate() {
        base[1 + i] = (va, mpu::pool_rasr(i % 2 == 1, 0x5A >> (i % 3)));
    }
    // Region 7 decides before the overlay's; it is SRAM3's RAM half, and no
    // byte of SRAM0 is in it.
    assert_eq!((usize::from(LENT_REGION), base[6]), (6, (0, 0)));
    assert!((RAM..RAM_END).step_by(32).all(|a| !covers(base[7], u64::from(a))));
    assert!(covers(base[7], 0x0030_4000) && covers(base[7], 0x0030_7FFF));

    let plain = Rights { read: true, write: true, exec: true, attr: None };
    let mut places = 0;
    for page in [RAM, 0x0011_2000, RAM_END - 0x2000] {
        for first in 0..8u32 {
            for lines in 1..=8 - first {
                // A last line that is not full counts whole.
                for len in [lines * LINE_SIZE, lines * LINE_SIZE - 1020] {
                    let w = Window::new(page + first * LINE_SIZE, len).unwrap();
                    places += 1;
                    let (from, to) = (u64::from(w.addr()), u64::from(w.addr() + lines * LINE_SIZE));
                    for state in [None, Some(Access::Loading), Some(Access::Live)] {
                        let mut map = base;
                        if let Some(a) = state {
                            map[usize::from(LENT_REGION)] = (w.rbar(), w.rasr(a));
                        }
                        let want = match state {
                            None => plain,
                            Some(a) => Rights {
                                read: true,
                                write: a == Access::Loading,
                                exec: a == Access::Live,
                                // Normal, write-through, as the default map.
                                attr: Some(mpu::POOL_ATTR >> 16),
                            },
                        };
                        for k in 0..8u64 {
                            let sub = u64::from(page) + k * u64::from(LINE_SIZE);
                            let last = sub + u64::from(LINE_SIZE) - 1;
                            for a in [sub, sub + 512, last] {
                                let inside = (from..to).contains(&a);
                                assert_eq!(rights(&map, a), if inside { want } else { plain }, "{a:#x}");
                            }
                        }
                        for a in [u64::from(page) - 1, u64::from(page) + 0x2000] {
                            assert_eq!(rights(&map, a), rights(&base, a), "{a:#x}");
                        }
                        for e in edges(&[base, map]).windows(2) {
                            for a in [e[0], e[1] - 1] {
                                if !(from..to).contains(&a) {
                                    assert_eq!(rights(&map, a), rights(&base, a), "{a:#x}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(places, 3 * 36 * 2);
}
