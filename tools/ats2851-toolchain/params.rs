//! Inspect the ATS2851 reference's ACPT partition table and FVER record.

use std::error::Error;
use std::ops::Range;

use orpheus_proto::hash::crc32;

use super::{field, u16_at, u32_at};

const HEADER_BYTES: usize = 16;
const TABLE_BYTES: usize = 0x180;
const ENTRY_BYTES: usize = 24;
const VERSION_BYTES: usize = 0x80;
const PARAM_BYTES: usize = TABLE_BYTES + VERSION_BYTES;
const SYSTEM: u8 = 2;
const SYS_PARAM: u8 = 6;
const NOR_STORAGE: u8 = 0;
pub const PARTITION_ALIGNMENT: usize = 0x1000;

#[derive(PartialEq, Eq)]
struct Partition<'a> {
    name: &'a str,
    kind: u8,
    file_id: u8,
    storage: u8,
    mirror: u8,
    flags: u8,
    range: Range<u64>,
    payload_offset: u64,
}

struct Parameters<'a> {
    version_code: u32,
    version_name: &'a str,
    board_name: &'a str,
    partitions: Vec<Partition<'a>>,
}

fn parse(bytes: &[u8], nor_bytes: u64) -> Result<Parameters<'_>, Box<dyn Error>> {
    let Some(table) = bytes.get(..TABLE_BYTES) else { return Err("truncated ACPT table".into()) };
    if &table[..4] != b"ACPT" {
        return Err("expected an ACPT table".into());
    }
    if u16_at(table, 4) != 0 || u16_at(table, 6) != TABLE_BYTES || u16_at(table, 10) != ENTRY_BYTES {
        return Err("unsupported ACPT layout".into());
    }
    if crc32(&table[..TABLE_BYTES - 4]) != u32_at(table, TABLE_BYTES - 4) {
        return Err("ACPT checksum mismatch".into());
    }
    let count = u16_at(table, 8);
    let entries_end = HEADER_BYTES + count * ENTRY_BYTES;
    if count == 0 || entries_end > TABLE_BYTES - 4 {
        return Err("invalid ACPT partition count".into());
    }

    let mut partitions: Vec<Partition<'_>> = Vec::with_capacity(count);
    let (entries, _) = table[HEADER_BYTES..entries_end].as_chunks::<ENTRY_BYTES>();
    for (index, entry) in entries.iter().enumerate() {
        let storage = entry[10] >> 4;
        let flags = entry[11];
        if flags & 8 != 0 {
            return Err(format!("ACPT entry {index} uses unsupported sector addresses").into());
        }
        let start = u64::from(u32_at(entry, 12));
        let end = start + u64::from(u32_at(entry, 16));
        let payload_offset = u64::from(u32_at(entry, 20));
        let range = start..end;
        if !range.contains(&payload_offset) || (storage == NOR_STORAGE && end > nor_bytes) {
            return Err(format!("ACPT entry {index} has an invalid range or payload address").into());
        }
        if partitions
            .iter()
            .any(|part| part.storage == storage && start < part.range.end && part.range.start < end)
        {
            return Err(format!("ACPT entry {index} overlaps another partition on storage {storage}").into());
        }
        partitions.push(Partition {
            name: field(&entry[..8])?,
            kind: entry[8],
            file_id: entry[9],
            storage,
            mirror: entry[10] & 15,
            flags,
            range,
            payload_offset,
        });
    }

    let Some(version) = bytes.get(TABLE_BYTES..PARAM_BYTES) else {
        return Err("truncated FVER record".into());
    };
    if &version[..4] != b"FVER" {
        return Err("expected an FVER record after the ACPT table".into());
    }
    if crc32(&version[..VERSION_BYTES - 4]) != u32_at(version, VERSION_BYTES - 4) {
        return Err("FVER checksum mismatch".into());
    }
    Ok(Parameters {
        version_code: u32_at(version, 4),
        version_name: field(&version[12..76])?,
        board_name: field(&version[76..108])?,
        partitions,
    })
}

fn print(parameters: &Parameters<'_>) {
    println!(
        "board {:?} version {:?} ({:#010x})",
        parameters.board_name, parameters.version_name, parameters.version_code
    );
    println!("storage   mirror   type   file   flags   start      end        payload    name");
    for part in &parameters.partitions {
        println!(
            "{:<9} {:<8} {:<6} {:<6} {:#04x}    {:#08x}   {:#08x}   {:#08x}   {:?}",
            part.storage,
            part.mirror,
            part.kind,
            part.file_id,
            part.flags,
            part.range.start,
            part.range.end,
            part.payload_offset,
            part.name,
        );
    }
}

pub fn inspect(bytes: &[u8], nor_bytes: u64) -> Result<(), Box<dyn Error>> {
    print(&parse(bytes, nor_bytes)?);
    Ok(())
}

pub fn scan_nor(bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    scan_tables(bytes).map(|_| ())
}

/// Look for plaintext records at aligned partition boundaries. A raw NOR
/// read can carry encoded parameters, so the absence of a marker is a
/// separate result from a visible but corrupt parameter block.
fn scan_tables(bytes: &[u8]) -> Result<Vec<Parameters<'_>>, Box<dyn Error>> {
    let mut tables = Vec::new();
    let mut failed = false;
    for (sector, block) in bytes.chunks(PARTITION_ALIGNMENT).enumerate() {
        if !block.starts_with(b"ACPT") {
            continue;
        }
        let offset = (sector * PARTITION_ALIGNMENT) as u64;
        match parse(block, bytes.len() as u64) {
            Ok(parameters)
                if parameters.partitions.iter().any(|part| {
                    part.kind == SYS_PARAM
                        && part.storage == NOR_STORAGE
                        && part.payload_offset == offset
                        && part.range.end - offset >= PARAM_BYTES as u64
                }) =>
            {
                println!("ACPT and FVER at NOR offset {offset:#08x}");
                print(&parameters);
                tables.push(parameters);
            }
            Ok(_) => {
                eprintln!("ACPT at {offset:#08x} does not identify its own system parameter partition");
                failed = true;
            }
            Err(error) => {
                eprintln!("ACPT at {offset:#08x}: {error}");
                failed = true;
            }
        }
    }
    if failed {
        return Err("invalid NOR parameter record".into());
    }
    if tables.is_empty() {
        println!("No plaintext ACPT at a 4 KiB boundary. Parameter validation remains open.");
    }
    Ok(tables)
}

pub fn check_xip_range(
    capture: &[u8],
    offset: u64,
    image_bytes: u64,
    erase_bytes: u64,
) -> Result<(), Box<dyn Error>> {
    if image_bytes == 0 || !erase_bytes.is_power_of_two() {
        return Err("supply a positive image size and a power-of-two erase size in bytes".into());
    }
    let end = offset.checked_add(image_bytes).ok_or("XIP image range overflow")?;
    let start_sector = offset & !(erase_bytes - 1);
    let end_sector = end.checked_next_multiple_of(erase_bytes).ok_or("XIP erase range overflow")?;
    if end_sector > capture.len() as u64 {
        return Err("XIP erase range exceeds the captured NOR capacity".into());
    }

    let tables = scan_tables(capture)?;
    let first = tables.first().ok_or("XIP range check requires plaintext ACPT and FVER")?;
    let find_system = |table: &Parameters<'_>| {
        table.partitions.iter().position(|part| {
            part.storage == NOR_STORAGE
                && part.kind == SYSTEM
                && part.flags & 1 == 0
                && start_sector >= part.payload_offset
                && end_sector <= part.range.end
        })
    };
    let index = find_system(first).ok_or("XIP erase range must fit in one linear NOR SYSTEM payload")?;
    let partition = &first.partitions[index];
    if tables.iter().skip(1).any(|table| {
        table.board_name != first.board_name
            || find_system(table).is_none_or(|index| &table.partitions[index] != partition)
    }) {
        return Err("ACPT copies disagree about the board or XIP partition".into());
    }
    if let Some(index) =
        capture[start_sector as usize..end_sector as usize].iter().position(|&byte| byte != 0xff)
    {
        let occupied = start_sector + index as u64;
        return Err(format!("XIP erase range contains a programmed byte at {occupied:#08x}").into());
    }
    println!("SYSTEM {:?}: image {offset:#08x}..{end:#08x} fits", partition.name);
    println!("Erase range {start_sector:#08x}..{end_sector:#08x} reads as all 0xff");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_programmed_bytes_past_image_end_inside_the_last_erase_block() {
        let mut nor = [0xff; 0x4000];
        let mut table = [0; TABLE_BYTES];
        table[..4].copy_from_slice(b"ACPT");
        table[6..8].copy_from_slice(&(TABLE_BYTES as u16).to_le_bytes());
        table[8..10].copy_from_slice(&2u16.to_le_bytes());
        table[10..12].copy_from_slice(&(ENTRY_BYTES as u16).to_le_bytes());
        for (index, (name, kind, start, length)) in [
            (b"params".as_slice(), SYS_PARAM, 0x1000u32, 0x1000u32),
            (b"system".as_slice(), SYSTEM, 0x2000, 0x2000),
        ]
        .into_iter()
        .enumerate()
        {
            let base = HEADER_BYTES + index * ENTRY_BYTES;
            let entry = &mut table[base..base + ENTRY_BYTES];
            entry[..name.len()].copy_from_slice(name);
            entry[8] = kind;
            entry[12..16].copy_from_slice(&start.to_le_bytes());
            entry[16..20].copy_from_slice(&length.to_le_bytes());
            entry[20..24].copy_from_slice(&start.to_le_bytes());
        }
        let mut version = [0; VERSION_BYTES];
        version[..4].copy_from_slice(b"FVER");
        let table_crc = crc32(&table[..TABLE_BYTES - 4]);
        table[TABLE_BYTES - 4..].copy_from_slice(&table_crc.to_le_bytes());
        let version_crc = crc32(&version[..VERSION_BYTES - 4]);
        version[VERSION_BYTES - 4..].copy_from_slice(&version_crc.to_le_bytes());
        nor[0x1000..0x1000 + TABLE_BYTES].copy_from_slice(&table);
        nor[0x1000 + TABLE_BYTES..0x1000 + PARAM_BYTES].copy_from_slice(&version);

        assert!(check_xip_range(&nor, 0x2000, 0x1200, 0x1000).is_ok());
        nor[0x3fff] = 0xfe;
        let error = check_xip_range(&nor, 0x2000, 0x1200, 0x1000).unwrap_err();
        assert_eq!(error.to_string(), "XIP erase range contains a programmed byte at 0x003fff");
    }
}
