//! Inspect Actions firmware packages, parameter records and NOR readbacks.

mod actions_dvb;
mod nor_hex;
mod params;

use std::error::Error;
use std::io::{Read, Write};
use std::ops::Range;
use std::path::Path;
use std::{env, fs, str};

use orpheus_proto::hash::crc32;

const HEADER_LEN: usize = 0x400;
const DIRECTORY: usize = 0x200;
const ENTRY_LEN: usize = 32;

struct Entry<'a> {
    name: &'a str,
    range: Range<usize>,
}

fn u16_at(bytes: &[u8], offset: usize) -> usize {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap()).into()
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn field(bytes: &[u8]) -> Result<&str, str::Utf8Error> {
    str::from_utf8(bytes.split(|&byte| byte == 0).next().unwrap_or_default())
}

fn inspect(image: &[u8]) -> Result<Vec<Entry<'_>>, Box<dyn Error>> {
    if image.len() < HEADER_LEN || &image[..4] != b"AOTA" {
        return Err("expected an AOTA header".into());
    }
    if u16_at(image, 0x08) != 0x100
        || u16_at(image, 0x0a) != HEADER_LEN
        || u16_at(image, 0x10) != DIRECTORY
        || u16_at(image, 0x12) != HEADER_LEN
        || u32_at(image, 0x14) as usize != image.len()
    {
        return Err("unsupported AOTA header or inconsistent image length".into());
    }
    if crc32(&image[8..HEADER_LEN]) != u32_at(image, 4) || crc32(&image[HEADER_LEN..]) != u32_at(image, 0x18)
    {
        return Err("AOTA header or data CRC32 mismatch".into());
    }

    let count = u16_at(image, 0x0c);
    if count > (HEADER_LEN - DIRECTORY) / ENTRY_LEN {
        return Err("AOTA directory extends past header".into());
    }
    let mut entries: Vec<Entry<'_>> = Vec::with_capacity(count);
    let (records, _) = image[DIRECTORY..DIRECTORY + count * ENTRY_LEN].as_chunks::<ENTRY_LEN>();
    for record in records {
        let name = field(&record[..12])?;
        let offset = u32_at(record, 16) as usize;
        let length = u32_at(record, 20) as usize;
        let end = offset.checked_add(length).ok_or("AOTA file range overflow")?;
        if name.is_empty()
            || name.starts_with('.')
            || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            || entries.iter().any(|entry| entry.name.eq_ignore_ascii_case(name))
        {
            return Err(format!("invalid or duplicate AOTA entry name {name:?}").into());
        }
        if offset < HEADER_LEN
            || end > image.len()
            || entries.iter().any(|entry| offset < entry.range.end && entry.range.start < end)
        {
            return Err(format!("invalid or overlapping AOTA range for {name}").into());
        }
        let range = offset..end;
        if crc32(&image[range.clone()]) != u32_at(record, 28) {
            return Err(format!("AOTA file CRC32 mismatch for {name}").into());
        }
        entries.push(Entry { name, range });
    }
    Ok(entries)
}

fn number(arg: &std::ffi::OsStr) -> Result<u64, Box<dyn Error>> {
    let arg = arg.to_str().ok_or("invalid numeric argument")?;
    Ok(match arg.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => arg.parse(),
    }?)
}

fn capacity(arg: &std::ffi::OsStr) -> Result<u64, Box<dyn Error>> {
    let bytes = number(arg)?;
    if bytes == 0 || !bytes.is_multiple_of(params::PARTITION_ALIGNMENT as u64) {
        return Err("expected a positive NOR capacity in bytes, aligned to 4 KiB".into());
    }
    Ok(bytes)
}

fn read_capture(file: fs::File, path: &Path, nor_bytes: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != nor_bytes {
        return Err(format!(
            "{}: capture needs exactly {nor_bytes} bytes, got {}",
            path.display(),
            meta.len()
        )
        .into());
    }
    let mut capture = Vec::new();
    file.take(nor_bytes.saturating_add(1)).read_to_end(&mut capture)?;
    if capture.len() as u64 != nor_bytes {
        return Err(format!("{}: capture length changed while reading", path.display()).into());
    }
    Ok(capture)
}

fn matching_readbacks(first: &Path, second: &Path, nor_bytes: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    if fs::canonicalize(first)? == fs::canonicalize(second)? {
        return Err("supply two independently captured NOR files".into());
    }
    let initial = fs::File::open(first)?;
    let repeat = fs::File::open(second)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = initial.metadata()?;
        let b = repeat.metadata()?;
        if a.dev() == b.dev() && a.ino() == b.ino() {
            return Err("supply two independently captured NOR files".into());
        }
    }
    let initial = read_capture(initial, first, nor_bytes)?;
    let repeat = read_capture(repeat, second, nor_bytes)?;
    if let Some(offset) = initial.iter().zip(&repeat).position(|(a, b)| a != b) {
        return Err(format!("NOR captures differ at byte {offset:#x}").into());
    }
    if initial.iter().all(|&byte| byte == initial[0]) {
        return Err("matching NOR captures are uniform across the whole device".into());
    }
    println!("NOR captures match byte for byte across {nor_bytes} bytes");
    Ok(initial)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let usage = "usage: inspect-aota INPUT [NEW_OUTPUT_DIRECTORY]\n       \
                 inspect-aota --decode-reference INPUT NEW_OUTPUT_DIRECTORY\n       \
                 inspect-aota --inspect-params NOR_BYTES PARAM_BIN\n       \
                 inspect-aota --decode-nor-hex OFFSET BYTES SERIAL_LOG NEW_DUMP\n       \
                 inspect-aota --resume-nor-hex OFFSET BYTES SERIAL_LOG...\n       \
                 inspect-aota --assemble-nor-hex OFFSET BYTES NEW_DUMP SERIAL_LOG...\n       \
                 inspect-aota --check-nor-readback NOR_BYTES FIRST_DUMP SECOND_DUMP\n       \
                 inspect-aota --check-xip-range NOR_BYTES FIRST_DUMP SECOND_DUMP FLASH_OFFSET IMAGE_BYTES ERASE_BYTES";
    let first = args.next().ok_or(usage)?;
    if first == "--decode-nor-hex" {
        let offset = number(&args.next().ok_or(usage)?)?;
        let bytes = number(&args.next().ok_or(usage)?)?;
        let input = args.next().ok_or(usage)?;
        let output = args.next().ok_or(usage)?;
        if args.next().is_some() {
            return Err(usage.into());
        }
        let data = nor_hex::decode(std::io::BufReader::new(fs::File::open(input)?), offset, bytes)?;
        fs::File::create_new(output)?.write_all(&data)?;
        println!("Decoded {bytes} NOR bytes starting at {offset:#x}");
        return Ok(());
    }
    if first == "--resume-nor-hex" || first == "--assemble-nor-hex" {
        let offset = number(&args.next().ok_or(usage)?)?;
        let bytes = number(&args.next().ok_or(usage)?)?;
        let output = if first == "--assemble-nor-hex" { Some(args.next().ok_or(usage)?) } else { None };
        let initial = args.next().ok_or(usage)?;
        let mut capture = nor_hex::Capture::new(offset, bytes)?;
        for log in std::iter::once(initial).chain(args) {
            let path = Path::new(&log);
            let input = std::io::BufReader::new(fs::File::open(path)?);
            capture = capture.append_log(input).map_err(|error| format!("{}: {error}", path.display()))?;
        }
        if let Some(output) = output {
            let data = capture.finish()?;
            fs::File::create_new(output)?.write_all(&data)?;
            println!("Assembled {bytes} NOR bytes starting at {offset:#x}");
        } else {
            println!("Verified through offset {:#x} (exclusive)", capture.verified_end());
            if let Some((start, remaining)) = capture.resume_range() {
                println!("Resume at offset {start:#x} for {remaining:#x} bytes");
            } else {
                println!("Capture complete");
            }
        }
        return Ok(());
    }
    if first == "--inspect-params" || first == "--check-nor-readback" || first == "--check-xip-range" {
        let nor_bytes = capacity(&args.next().ok_or(usage)?)?;
        let input = args.next().ok_or(usage)?;
        if first == "--inspect-params" {
            if args.next().is_some() {
                return Err(usage.into());
            }
            return params::inspect(&fs::read(input)?, nor_bytes);
        }
        let second = args.next().ok_or(usage)?;
        let span = if first == "--check-xip-range" {
            let offset = number(&args.next().ok_or(usage)?)?;
            let bytes = number(&args.next().ok_or(usage)?)?;
            let erase = number(&args.next().ok_or(usage)?)?;
            Some((offset, bytes, erase))
        } else {
            None
        };
        if args.next().is_some() {
            return Err(usage.into());
        }
        let capture = matching_readbacks(Path::new(&input), Path::new(&second), nor_bytes)?;
        return match span {
            Some((offset, bytes, erase)) => params::check_xip_range(&capture, offset, bytes, erase),
            None => params::scan_nor(&capture),
        };
    }
    let decode = first == "--decode-reference";
    let input = if decode { args.next().ok_or(usage)? } else { first };
    let output = args.next().map(std::path::PathBuf::from);
    if args.next().is_some() || (decode && output.is_none()) {
        return Err(usage.into());
    }

    let image = fs::read(input)?;
    let entries = inspect(&image)?;
    let decoded = if decode { Some(actions_dvb::decode_reference(&image, &entries)?) } else { None };
    println!(
        "board {} version {} ({:#x})",
        field(&image[0x60..0x80])?,
        field(&image[0x40..0x60])?,
        u32_at(&image, 0x7c)
    );
    if let Some(directory) = &output {
        fs::create_dir(directory)?;
    }
    for (index, entry) in entries.into_iter().enumerate() {
        let data = &image[entry.range.clone()];
        println!(
            "{:12} {:#08x} {:8} bytes  CRC32 {:08x}",
            entry.name,
            entry.range.start,
            data.len(),
            crc32(data)
        );
        if let Some(directory) = &output {
            let contents = decoded.as_ref().map_or(data, |partitions| &partitions[index]);
            fs::File::create_new(directory.join(entry.name))?.write_all(contents)?;
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Two paths to the same inode passed the readback comparison before 2026-11-29.
    #[test]
    fn regress_hardlinked_nor_readbacks() {
        let directory = env::temp_dir().join(format!("ats2851-readback-test-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let first = directory.join("first");
        let second = directory.join("second");
        let mut data = [0xff; params::PARTITION_ALIGNMENT];
        data[0] = 0;
        fs::write(&first, data).unwrap();
        fs::hard_link(&first, &second).unwrap();
        let result = matching_readbacks(&first, &second, data.len() as u64);
        fs::remove_dir_all(directory).unwrap();
        assert_eq!(result.unwrap_err().to_string(), "supply two independently captured NOR files");
    }
}
