//! Firmware slot header `"YFW1"` (docs/plan/02-architecture.md §2.3).
//!
//! The first 4 KiB sector of a slot. Stage 2 reads the first 64 bytes; the
//! rest is for the firmware and the host.
//!
//! | Offset | Field |
//! |---|---|
//! | `+0x00` | magic `"YFW1"` |
//! | `+0x04` | format version (1) |
//! | `+0x08` | layout id (1 = dual, 2 = full) |
//! | `+0x0C` | header crc32 over `0x00..0x7C` with this field … see [`HEADER_CRC_SPAN`] |
//! | `+0x10` | resident: offset in slot |
//! | `+0x14` | resident: length |
//! | `+0x18` | resident: load address |
//! | `+0x1C` | resident: entry (Thumb bit set) |
//! | `+0x20` | resident: sum32 |
//! | `+0x24` | pages: offset in slot |
//! | `+0x28` | pages: code page count |
//! | `+0x2C` | pages: rodata page count |
//! | `+0x30` | pages: crc32 |
//! | `+0x34` | resources: directory offset |
//! | `+0x38` | resources: directory length |
//! | `+0x3C` | verified: `0xFFFF_FFFF` until the firmware checked the pages, then 0 |
//! | `+0x40` | build id (16 bytes) |
//! | `+0x50` | pages: how many of the rodata pages (the last ones) hold code (PG-2; 0 before) |
//! | `+0x54` | code banks (PG-4; 0: none): first code page of the window, its pages (one byte each) |
//! | `+0x58..0x67` | pages of each code bank (15 bytes); in the page store they follow the rodata pages |
//! | `+0x68` | overlay (02 §3.8; 0: none): the address its code runs at |
//! | `+0x6C` | overlay: length in bytes; stored in the page after the page store ([`SlotHeader::overlay_off`]) |
//! | `+0x70` | overlay: crc32 over exactly that length |
//! | `+0x56, 0x57, 0x67, 0x74..0x7C` | reserved (0) |
//! | `+0x7C` | header crc32 over `0x00..0x7C` with `verified` (+0x3C) read as `0xFFFF_FFFF` |

use crate::hash::crc32_update;
use crate::{magic, rd32, wr32};

pub const MAGIC: u32 = magic(b"YFW1");
/// Magic word of a slot an update superseded (bits cleared, no erase; the
/// rest of the header and the image intact). Stage 2 starts such a slot
/// only as a fallback once another slot tripped the boot counter
/// ([`crate::boot`]).
pub const SUPERSEDED: u32 = 0;
pub const VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 0x80;
pub const HEADER_CRC_SPAN: usize = 0x7C;
pub const PAGE_SIZE: u32 = 8 * 1024;

pub const LAYOUT_DUAL: u32 = 1;
pub const LAYOUT_FULL: u32 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotHeader {
    pub layout: u32,
    pub resident_off: u32,
    pub resident_len: u32,
    pub load_addr: u32,
    pub entry: u32,
    pub resident_sum: u32,
    pub pages_off: u32,
    pub code_pages: u32,
    pub rodata_pages: u32,
    pub pages_crc: u32,
    pub res_off: u32,
    pub res_len: u32,
    pub verified: u32,
    pub build_id: [u8; 16],
    /// The last `rodata_code_pages` of the rodata pages hold cold code
    /// (executable; PG-2). 0 in headers written before.
    pub rodata_code_pages: u32,
    /// Code banks (02 §3.7; PG-4): the window's first code page, its pages,
    /// and the pages of each bank. All 0 in headers written before.
    pub bank_first: u8,
    pub bank_window: u8,
    pub bank_pages: [u8; BANKS],
    /// Code that lies in lent RAM while a mode lasts (02 §3.8): where it
    /// runs, its bytes and their CRC-32. All 0: none, as in headers written
    /// before.
    pub overlay_addr: u32,
    pub overlay_len: u32,
    pub overlay_crc: u32,
}

/// Code banks a header can describe.
pub const BANKS: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    Short,
    Magic,
    Version,
    Crc,
}

fn header_crc(b: &[u8; HEADER_SIZE]) -> u32 {
    let mut tmp = [0u8; HEADER_CRC_SPAN];
    tmp.copy_from_slice(&b[..HEADER_CRC_SPAN]);
    wr32(&mut tmp, 0x3C, 0xFFFF_FFFF);
    crc32_update(0xFFFF_FFFF, &tmp) ^ 0xFFFF_FFFF
}

impl SlotHeader {
    #[must_use]
    pub fn to_bytes(&self) -> [u8; HEADER_SIZE] {
        let mut b = [0u8; HEADER_SIZE];
        let w = [
            (0x00, MAGIC),
            (0x04, VERSION),
            (0x08, self.layout),
            (0x10, self.resident_off),
            (0x14, self.resident_len),
            (0x18, self.load_addr),
            (0x1C, self.entry),
            (0x20, self.resident_sum),
            (0x24, self.pages_off),
            (0x28, self.code_pages),
            (0x2C, self.rodata_pages),
            (0x30, self.pages_crc),
            (0x34, self.res_off),
            (0x38, self.res_len),
            (0x3C, self.verified),
            (0x50, self.rodata_code_pages),
            (0x68, self.overlay_addr),
            (0x6C, self.overlay_len),
            (0x70, self.overlay_crc),
        ];
        for (o, v) in w {
            wr32(&mut b, o, v);
        }
        b[0x40..0x50].copy_from_slice(&self.build_id);
        b[0x54] = self.bank_first;
        b[0x55] = self.bank_window;
        b[0x58..0x58 + BANKS].copy_from_slice(&self.bank_pages);
        let crc = header_crc(&b);
        wr32(&mut b, HEADER_CRC_SPAN, crc);
        b
    }

    /// As [`Self::from_bytes`], but a superseded header (magic word
    /// [`SUPERSEDED`]) is read as if its magic word were intact, so the
    /// CRC proves it is the old header. The firmware uses this for the slot
    /// stage 2 recorded (it may have started a superseded slot as a
    /// fallback).
    pub fn from_bytes_or_superseded(b: &[u8]) -> Result<Self, HeaderError> {
        let mut c = [0u8; HEADER_SIZE];
        c.copy_from_slice(b.get(..HEADER_SIZE).ok_or(HeaderError::Short)?);
        if rd32(&c, 0) == Some(SUPERSEDED) {
            wr32(&mut c, 0, MAGIC);
        }
        Self::from_bytes(&c)
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, HeaderError> {
        let b: &[u8; HEADER_SIZE] =
            b.get(..HEADER_SIZE).and_then(|s| s.try_into().ok()).ok_or(HeaderError::Short)?;
        let r = |o| rd32(b, o).unwrap_or(0);
        if r(0) != MAGIC {
            return Err(HeaderError::Magic);
        }
        if r(4) != VERSION {
            return Err(HeaderError::Version);
        }
        if r(HEADER_CRC_SPAN) != header_crc(b) {
            return Err(HeaderError::Crc);
        }
        let mut build_id = [0u8; 16];
        build_id.copy_from_slice(&b[0x40..0x50]);
        let mut bank_pages = [0u8; BANKS];
        bank_pages.copy_from_slice(&b[0x58..0x58 + BANKS]);
        Ok(Self {
            layout: r(0x08),
            resident_off: r(0x10),
            resident_len: r(0x14),
            load_addr: r(0x18),
            entry: r(0x1C),
            resident_sum: r(0x20),
            pages_off: r(0x24),
            code_pages: r(0x28),
            rodata_pages: r(0x2C),
            pages_crc: r(0x30),
            res_off: r(0x34),
            res_len: r(0x38),
            verified: r(0x3C),
            build_id,
            rodata_code_pages: r(0x50),
            bank_first: b[0x54],
            bank_window: b[0x55],
            bank_pages,
            overlay_addr: r(0x68),
            overlay_len: r(0x6C),
            overlay_crc: r(0x70),
        })
    }

    /// Pages of the page store: code, rodata, then the banks. `None`: more
    /// than a `u32` can count.
    #[must_use]
    pub fn store_pages(&self) -> Option<u32> {
        let banks: u32 = self.bank_pages.iter().map(|&p| u32::from(p)).sum();
        self.code_pages.checked_add(self.rodata_pages)?.checked_add(banks)
    }

    /// Where the overlay's page begins in the slot: after the page store,
    /// which does not count it ([`Self::store_pages`], `pages_crc`). `None`:
    /// there is no overlay, or the header's numbers are absurd.
    #[must_use]
    pub fn overlay_off(&self) -> Option<u32> {
        if self.overlay_len == 0 {
            return None;
        }
        self.store_pages()?.checked_mul(PAGE_SIZE)?.checked_add(self.pages_off)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Firmware and installers from before the code banks (PG-4) must accept
    /// a header that has them: they check the CRC and the fields they know,
    /// and ignore the rest. So the banks may use only bytes that were
    /// reserved (`0x54..0x7C`).
    #[test]
    fn banks_use_reserved_bytes_only() {
        let h = SlotHeader { code_pages: 111, rodata_pages: 42, entry: 1, ..Default::default() };
        let with = SlotHeader {
            bank_first: 112,
            bank_window: 16,
            bank_pages: [7; BANKS],
            overlay_addr: 0x0011_2400,
            overlay_len: 4_312,
            overlay_crc: 0xDEAD_BEEF,
            ..h
        };
        let (a, b) = (h.to_bytes(), with.to_bytes());
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert!(x == y || (0x54..0x7C).contains(&i) || i >= HEADER_CRC_SPAN, "byte {i:#x}");
        }
        assert!(a[0x54..0x7C].iter().all(|&x| x == 0));
    }

    /// What reads a header with an overlay and does not know of it finds
    /// what it looks for: the shipped stage 2 (words `0x00..0x24`) and the
    /// firmware's older versions (every field up to the banks, the CRC).
    #[test]
    fn stage_2_and_older_images_do_not_see_the_overlay() {
        let h = SlotHeader { code_pages: 111, rodata_pages: 42, entry: 1, ..Default::default() };
        let with =
            SlotHeader { overlay_addr: 0x0011_2400, overlay_len: 4_312, overlay_crc: 0xDEAD_BEEF, ..h };
        assert_eq!(h.to_bytes()[..0x68], with.to_bytes()[..0x68]);
        let back = SlotHeader::from_bytes(&with.to_bytes()).unwrap();
        assert_eq!(SlotHeader { overlay_addr: 0, overlay_len: 0, overlay_crc: 0, ..back }, h);
        // Stage 2 reads the header's words by `w(offset)`.
        let stage2 = include_str!("../../../fw/boot/stage2/src/main.rs");
        let mut words = 0;
        for at in stage2.split("w(0x").skip(1) {
            if let Ok(o) = u32::from_str_radix(at.split(')').next().unwrap_or(""), 16) {
                assert!(o < 0x24, "stage 2 reads the header at {o:#x}");
                words += 1;
            }
        }
        assert!(words >= 5, "{words}");
    }

    /// The overlay (02 §3.8) lies after the page store: neither the store's
    /// size nor its CRC, which older firmware and the installers check, know
    /// of it.
    #[test]
    fn the_overlay_lies_after_the_page_store() {
        let h = SlotHeader {
            pages_off: 0x10000,
            code_pages: 3,
            rodata_pages: 2,
            bank_pages: [1, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            ..Default::default()
        };
        assert_eq!((h.store_pages(), h.overlay_off()), (Some(10), None));
        let o = SlotHeader { overlay_addr: 0x0011_2400, overlay_len: 4, overlay_crc: 5, ..h };
        assert_eq!((o.store_pages(), o.overlay_off()), (Some(10), Some(0x10000 + 10 * PAGE_SIZE)));
        assert_eq!(SlotHeader::from_bytes(&o.to_bytes()), Ok(o));
        assert_eq!(SlotHeader { pages_off: u32::MAX, ..o }.overlay_off(), None);
    }

    #[test]
    fn roundtrip_and_verified_flag_outside_crc() {
        let h = SlotHeader {
            layout: LAYOUT_DUAL,
            resident_off: 0x1000,
            resident_len: 0x8000,
            load_addr: 0x100000,
            entry: 0x100001,
            verified: 0xFFFF_FFFF,
            rodata_code_pages: 5,
            bank_first: 112,
            bank_window: 16,
            bank_pages: [16, 3, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
            ..Default::default()
        };
        let mut b = h.to_bytes();
        assert_eq!(SlotHeader::from_bytes(&b), Ok(h));
        assert_eq!(h.store_pages(), Some(29));
        assert_eq!(SlotHeader { code_pages: u32::MAX, ..h }.store_pages(), None);
        // The firmware clears `verified` in place without rewriting the CRC.
        wr32(&mut b, 0x3C, 0);
        assert_eq!(SlotHeader::from_bytes(&b).map(|x| x.verified), Ok(0));
        b[0x14] ^= 1;
        assert_eq!(SlotHeader::from_bytes(&b), Err(HeaderError::Crc));
    }

    #[test]
    fn superseded_header() {
        let h = SlotHeader { layout: LAYOUT_FULL, resident_len: 0x100, ..Default::default() };
        let mut b = h.to_bytes();
        assert_eq!(SlotHeader::from_bytes_or_superseded(&b), Ok(h));
        wr32(&mut b, 0, SUPERSEDED);
        assert_eq!(SlotHeader::from_bytes(&b), Err(HeaderError::Magic));
        assert_eq!(SlotHeader::from_bytes_or_superseded(&b), Ok(h));
        // Erased, or any other magic word, stays invalid.
        wr32(&mut b, 0, 0xFFFF_FFFF);
        assert_eq!(SlotHeader::from_bytes_or_superseded(&b), Err(HeaderError::Magic));
        assert_eq!(SlotHeader::from_bytes_or_superseded(&b[..4]), Err(HeaderError::Short));
        // A superseded header that was changed fails its CRC.
        wr32(&mut b, 0, SUPERSEDED);
        b[0x14] ^= 1;
        assert_eq!(SlotHeader::from_bytes_or_superseded(&b), Err(HeaderError::Crc));
    }
}
