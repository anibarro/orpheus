//! Read-only discovery of the reference Zephyr xspi_nor device.

use super::boot::Range;

// AGPTEK 0x00070700. Device lookup walks 12 bytes per entry at 0xbf073cf0.
const DEVICE_BYTES: u32 = 12;
const MAX_DEVICES: u32 = 128;
const NAME: &[u8; 9] = b"xspi_nor\0";
const PUBLIC_READ: u32 = 4;
const STATE_OPERATIONS: u32 = 0x38;
const BACKEND_READ: u32 = 0x14;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub registry: Range,
    pub image: Range,
    pub state: Range,
    pub operations: Range,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub version: u32,
    pub device: u32,
    pub config: u32,
    pub name: u32,
    pub api: u32,
    pub read: u32,
    pub state: u32,
    pub operations: u32,
    pub backend_read: u32,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid = -1,
    Range = -2,
    Changed = -3,
    NotFound = -4,
    Ambiguous = -5,
}

#[derive(Clone, Copy)]
struct Span {
    range: Range,
    end: u32,
}

impl Span {
    fn new(range: Range) -> Result<Self, Error> {
        Ok(Self { range, end: range.end().ok_or(Error::Invalid)? })
    }

    fn covers(self, base: u32, bytes: u32) -> Result<(), Error> {
        self.range.contains(self.end, base, bytes).then_some(()).ok_or(Error::Range)
    }

    fn word(self, read: &mut impl FnMut(u32) -> u32, address: u32) -> Result<u32, Error> {
        self.covers(address, 4)?;
        Ok(read(address))
    }
}

fn name_matches(image: Span, read: &mut impl FnMut(u32) -> u32, address: u32) -> Result<bool, Error> {
    let mut aligned = address & !3;
    let mut index = (address & 3) as usize;
    let mut word = image.word(read, aligned)?.to_le_bytes();
    for &expected in NAME {
        if index == 4 {
            aligned = aligned.checked_add(4).ok_or(Error::Range)?;
            word = image.word(read, aligned)?.to_le_bytes();
            index = 0;
        }
        if word[index] != expected {
            return Ok(false);
        }
        index += 1;
    }
    Ok(true)
}

fn is_entry(address: u32) -> bool {
    address & !1 != 0 && address & 3 != 2
}

/// Find one initialized xspi_nor record. The board provides the reference
/// registry bounds and readable spans. Keep the table and device
/// quiescent throughout the snapshot.
pub fn resolve(request: &Request, mut read: impl FnMut(u32) -> u32) -> Result<Report, Error> {
    let registry = Span::new(request.registry)?;
    let image = Span::new(request.image)?;
    let state = Span::new(request.state)?;
    let operations = Span::new(request.operations)?;
    if !request.registry.base.is_multiple_of(4)
        || !request.registry.bytes.is_multiple_of(DEVICE_BYTES)
        || request.registry.bytes > MAX_DEVICES * DEVICE_BYTES
    {
        return Err(Error::Invalid);
    }

    let mut candidate = None;
    for device in (request.registry.base..registry.end).step_by(DEVICE_BYTES as usize) {
        let api = read(device + 4);
        if api == 0 {
            continue;
        }
        let config = read(device);
        let name = image.word(&mut read, config)?;
        if name_matches(image, &mut read, name)? {
            if candidate.is_some() {
                return Err(Error::Ambiguous);
            }
            candidate = Some((device, config, name, api));
        }
    }
    let (device, config, name, api) = candidate.ok_or(Error::NotFound)?;
    image.covers(api, PUBLIC_READ + 4)?;
    let entry = read(api + PUBLIC_READ);
    if !is_entry(entry) {
        return Err(Error::Range);
    }
    image.covers(entry & !3, 4)?;
    let context = read(device + 8);
    state.covers(context, STATE_OPERATIONS + 4)?;
    let table = read(context + STATE_OPERATIONS);
    operations.covers(table, BACKEND_READ + 4)?;
    let backend_read = read(table + BACKEND_READ);
    if !is_entry(backend_read) {
        return Err(Error::Range);
    }
    if read(device) != config
        || read(device + 4) != api
        || read(config) != name
        || !name_matches(image, &mut read, name)?
        || read(api + PUBLIC_READ) != entry
        || read(device + 8) != context
        || read(context + STATE_OPERATIONS) != table
        || read(table + BACKEND_READ) != backend_read
    {
        return Err(Error::Changed);
    }
    Ok(Report {
        version: 1,
        device,
        config,
        name,
        api,
        read: entry,
        state: context,
        operations: table,
        backend_read,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: Request = Request {
        registry: Range { base: 0x2000, bytes: 36 },
        image: Range { base: 0x1000, bytes: 0x1000 },
        state: Range { base: 0x3000, bytes: 0x3c },
        operations: Range { base: 0x4000, bytes: 0x18 },
    };

    fn word(address: u32) -> u32 {
        match address {
            0x2004 => 0,
            0x200c => 0x1000,
            0x2010 => 0x1600,
            0x1000 => 0x1080,
            0x1080 => u32::from_le_bytes(*b"uart"),
            0x2018 => 0x1004,
            0x201c => 0x1680,
            0x2020 => 0x3000,
            0x1004 => 0x1103,
            0x1100 => u32::from_le_bytes(*b"---x"),
            0x1104 => u32::from_le_bytes(*b"spi_"),
            0x1108 => u32::from_le_bytes(*b"nor\0"),
            0x1684 => 0x1f03, // Halfword-aligned MIPS16e entry with its mode bit.
            0x3038 => 0x4000,
            0x4014 => 0xbfc0_2040,
            _ => panic!("unexpected read at {address:#x}"),
        }
    }

    #[test]
    fn finds_initialized_device_by_its_full_unaligned_name() {
        assert_eq!(
            resolve(&REQUEST, word),
            Ok(Report {
                version: 1,
                device: 0x2018,
                config: 0x1004,
                name: 0x1103,
                api: 0x1680,
                read: 0x1f03,
                state: 0x3000,
                operations: 0x4000,
                backend_read: 0xbfc0_2040,
            })
        );
        assert_eq!(
            resolve(&REQUEST, |address| if address == 0x201c { 0 } else { word(address) }),
            Err(Error::NotFound)
        );
        assert_eq!(
            resolve(&REQUEST, |address| if address == 0x1108 {
                u32::from_le_bytes(*b"nor1")
            } else {
                word(address)
            }),
            Err(Error::NotFound)
        );
    }

    /// 2026-11-30. A malformed, duplicate or moving device must not
    /// produce a binding that might refer to a different driver.
    #[test]
    fn regress_reference_device_rejects_truncated_ambiguous_or_changed_binding() {
        assert_eq!(
            resolve(&REQUEST, |address| if address == 0x3038 { 0x4004 } else { word(address) }),
            Err(Error::Range)
        );
        assert_eq!(
            resolve(&REQUEST, |address| match address {
                0x2000 => 0x1004,
                0x2004 => 0x1680,
                _ => word(address),
            }),
            Err(Error::Ambiguous)
        );
        let mut state_reads = 0;
        assert_eq!(
            resolve(&REQUEST, |address| {
                if address == 0x2020 {
                    state_reads += 1;
                    if state_reads == 2 {
                        return 0x3100;
                    }
                }
                word(address)
            }),
            Err(Error::Changed)
        );
        let request = Request { registry: Range { bytes: 35, ..REQUEST.registry }, ..REQUEST };
        assert_eq!(resolve(&request, |_| panic!("invalid registry")), Err(Error::Invalid));
    }
}
