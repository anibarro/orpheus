//! The boot record in NOR sector 0 and the sum over stage 2.
//!
//! The mask ROM copies the first 512 bytes of the NOR to [`LOAD`] and
//! enters it at [`ENTRY_OFFSET`] if its header fits: a 16-bit sum, the type
//! byte for a 512-byte record and `0x01` (01-hardware §9). There is no
//! signature. The original firmware's record is scrambled in the chip (the
//! ROM tries the descrambled bytes first, then the plain ones); a plain
//! record is a stage 1.

use crate::layout::{STAGE2_MAGIC, dual};
use crate::rd32;

/// Bytes of a stage-1 record.
pub const LEN: usize = 0x200;
/// Where the ROM puts it.
pub const LOAD: u32 = 0x0010_1000;
/// Offset of its first instruction (entered with the Thumb bit set).
pub const ENTRY_OFFSET: u32 = 0x10;
/// Where our stage 1 moves itself: outside the RAM the ROM works in, below
/// stage 2.
pub const RUN: u32 = 0x0010_2000;
/// Header byte 2 of a 512-byte record, and byte 3.
pub const TYPE_512: u8 = 0xA5;
pub const BYTE3: u8 = 0x01;
/// Stage 2's record as stage 1 reads it.
pub const STAGE2_LEN: usize = dual::STAGE2_MAX as usize;

/// The header's sum over a [`LEN`]-byte record.
fn checksum(rec: &[u8]) -> u16 {
    rec[2..LEN].chunks_exact(2).fold(0x1234u16, |s, h| s.wrapping_add(u16::from_le_bytes([h[0], h[1]])))
}

/// Whether the ROM starts the plain record at the start of `rec`.
#[must_use]
pub fn valid(rec: &[u8]) -> bool {
    rec.len() >= LEN
        && rec[2] == TYPE_512
        && rec[3] == BYTE3
        && u16::from_le_bytes([rec[0], rec[1]]) == checksum(rec)
}

/// Make a record of a linked stage 1 (its first four bytes are the
/// header's place). `None` if it is too long or empty.
#[must_use]
pub fn pack(raw: &[u8]) -> Option<[u8; LEN]> {
    if raw.len() > LEN || raw.len() <= ENTRY_OFFSET as usize {
        return None;
    }
    let mut rec = [0u8; LEN];
    rec[..raw.len()].copy_from_slice(raw);
    rec[2] = TYPE_512;
    rec[3] = BYTE3;
    let sum = checksum(&rec).to_le_bytes();
    rec[..2].copy_from_slice(&sum);
    Some(rec)
}

fn word_sum(rec: &[u8]) -> u32 {
    rec.chunks_exact(4).fold(0u32, |s, w| s.wrapping_add(u32::from_le_bytes([w[0], w[1], w[2], w[3]])))
}

/// Stage 2 padded to its whole record, header word 1 set so that all its
/// words add up to zero: stage 1 then starts no damaged copy.
#[must_use]
pub fn seal_stage2(raw: &[u8]) -> Option<[u8; STAGE2_LEN]> {
    if raw.len() > STAGE2_LEN || rd32(raw, 0) != Some(STAGE2_MAGIC) || raw.len() <= 16 {
        return None;
    }
    let mut rec = [0xFFu8; STAGE2_LEN];
    rec[..raw.len()].copy_from_slice(raw);
    rec[4..8].fill(0);
    let sum = word_sum(&rec).wrapping_neg().to_le_bytes();
    rec[4..8].copy_from_slice(&sum);
    Some(rec)
}

/// Whether stage 1 starts this stage 2 (the whole [`STAGE2_LEN`] record as
/// read from the NOR). A zero in word 1 means a stage 2 without a sum, as
/// built before 2026-12-30.
#[must_use]
pub fn stage2_ok(rec: &[u8]) -> bool {
    rec.len() == STAGE2_LEN
        && rd32(rec, 0) == Some(STAGE2_MAGIC)
        && (rd32(rec, 4) == Some(0) || word_sum(rec) == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn a_packed_record_is_valid_and_any_changed_byte_is_not() {
        let raw: Vec<u8> = (0..300u32).map(|i| (i * 7) as u8).collect();
        let rec = pack(&raw).unwrap();
        assert!(valid(&rec));
        assert_eq!(rec[4..300], raw[4..]);
        assert_eq!((rec[2], rec[3]), (0xA5, 1));
        for i in 0..LEN {
            let mut r = rec;
            r[i] ^= 0x10;
            assert!(!valid(&r), "byte {i}");
        }
        assert!(!valid(&rec[..LEN - 1]));
        assert!(!valid(&[0xFF; LEN]) && !valid(&[0; LEN]));
        assert!(pack(&[0; LEN + 1]).is_none() && pack(&[0; 16]).is_none());
    }

    #[test]
    fn the_checksum_is_the_roms() {
        // All-zero code: only the type halfword and the seed count.
        let rec = pack(&[0; 17]).unwrap();
        assert_eq!(u16::from_le_bytes([rec[0], rec[1]]), 0x1234 + 0x01A5);
    }

    #[test]
    fn stage2_with_and_without_a_sum() {
        let mut raw = STAGE2_MAGIC.to_le_bytes().to_vec();
        raw.resize(700, 0x5A);
        let rec = seal_stage2(&raw).unwrap();
        assert!(stage2_ok(&rec));
        for i in 0..STAGE2_LEN {
            let mut r = rec;
            r[i] ^= 1;
            assert!(!stage2_ok(&r), "byte {i}");
        }
        let mut old = rec;
        old[4..8].fill(0);
        assert!(stage2_ok(&old));
        assert!(!stage2_ok(&[0xFF; STAGE2_LEN]) && !stage2_ok(&rec[..700]));
        assert!(seal_stage2(&raw[..16]).is_none() && seal_stage2(&[0; 700]).is_none());
    }
}
