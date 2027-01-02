//! Decode the recorded AGPTEK ats2851_dvb reference package.

use std::borrow::Cow;
use std::error::Error;

use orpheus_proto::hash::crc32;

use super::{Entry, u32_at};

const BLOCK_LEN: usize = 32;
const BOOT_PADDING: usize = 0xc80;
const OUTPUT_TAPS: [u32; 8] =
    [0x8210_8421, 0x0841_1043, 0x1080_2084, 0x2100_4108, 0x8200_8210, 0x0400_0420, 0x1000_1020, 0x2000_21cc];

fn mask(state: u32) -> u8 {
    OUTPUT_TAPS
        .iter()
        .enumerate()
        .fold(0, |byte, (bit, taps)| byte | (((state & taps).count_ones() as u8 & 1) << bit))
}

fn advance(state: u32, plain: u8) -> u32 {
    let low = (state & 0x8260_8edb).count_ones() & 1;
    let high = (state ^ (plain & 0x3c).count_ones()) & 1;
    ((state << 1) & !3) | (high << 1) | low
}

fn zero_prefix(mut state: u32) -> u64 {
    let bytes = std::array::from_fn(|_| {
        let byte = mask(state);
        state = advance(state, 0);
        byte
    });
    u64::from_le_bytes(bytes)
}

fn recover_seed(prefix: [u8; 8]) -> Result<u32, Box<dyn Error>> {
    // Each state bit contributes a linear column to the output for zero bytes.
    // Reduce the observed output against that basis to recover the block seed.
    let mut basis = [(0, 0); 64];
    for bit in 0..32 {
        let mut contribution = 1u32 << bit;
        let mut column = zero_prefix(contribution);
        while column != 0 {
            let row = &mut basis[column.trailing_zeros() as usize];
            if row.0 == 0 {
                *row = (column, contribution);
                break;
            }
            column ^= row.0;
            contribution ^= row.1;
        }
    }
    let mut target = u64::from_le_bytes(prefix);
    let mut seed = 0;
    while target != 0 {
        let (column, contribution) = basis[target.trailing_zeros() as usize];
        if column == 0 {
            return Err("boot padding does not fit the Actions DVB transform".into());
        }
        target ^= column;
        seed ^= contribution;
    }
    Ok(seed)
}

fn decode(stored: &[u8], seed: u32) -> Vec<u8> {
    let mut decoded = stored.to_vec();
    for block in decoded.chunks_mut(BLOCK_LEN) {
        let mut state = seed;
        for byte in block {
            *byte ^= mask(state);
            state = advance(state, *byte);
        }
    }
    decoded
}

pub fn decode_reference<'a>(
    image: &'a [u8],
    entries: &[Entry<'_>],
) -> Result<Vec<Cow<'a, [u8]>>, Box<dyn Error>> {
    if image.len() != 888_832 || u32_at(image, 4) != 0xe627_210f || u32_at(image, 0x18) != 0xbd22_eb3d {
        return Err("decoding requires the AGPTEK 2022-12-21 ATS2851 reference package".into());
    }
    let boot = entries.iter().find(|entry| entry.name == "mbrec.bin").ok_or("missing boot image")?;
    let padding = image[boot.range.clone()]
        .get(BOOT_PADDING..BOOT_PADDING + BLOCK_LEN)
        .ok_or("missing boot padding")?;
    let seed = recover_seed(padding[..8].try_into()?)?;
    if decode(padding, seed) != [0; BLOCK_LEN] {
        return Err("decoded boot padding contains nonzero bytes".into());
    }

    entries
        .iter()
        .map(|entry| {
            let stored = &image[entry.range.clone()];
            let expected_crc = match entry.name {
                "ota.xml" => return Ok(Cow::Borrowed(stored)),
                "mbrec.bin" => 0xd620_841e,
                "param.bin" => 0x2665_a09f,
                "sdfs.bin" => 0xe245_701c,
                "zephyr.bin" => 0x012e_65b6,
                name => return Err(format!("unexpected reference partition {name}").into()),
            };
            let decoded = decode(stored, seed);
            if crc32(&decoded) != expected_crc {
                return Err(format!("decoded CRC32 mismatch for {}", entry.name).into());
            }
            Ok(Cow::Owned(decoded))
        })
        .collect()
}
