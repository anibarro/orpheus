//! Read-only JEDEC identification and basic geometry over a board-owned SPI bus.

pub mod boot;
pub mod device;
pub mod xip;

pub const ADDRESS_24_END: u32 = 1 << 24;
const BASIC_TABLE: [u8; 2] = [0x00, 0xff];
const SECTOR_MAP_TABLE: [u8; 2] = [0x81, 0xff];

/// Drive the flash in single-lane SPI with one chip-select assertion for
/// the command bytes followed by exactly `data.len()` received bytes.
pub trait Transfer {
    type Error;

    fn read(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    Transfer(E),
    NoIdentification,
    NoSfdp,
    InvalidSfdp,
    AddressMode,
    Range,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum AddressMode {
    Three = 0,
    ThreeOrFour = 1,
    Four = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct EraseType {
    /// Zero denotes an unused entry.
    pub bytes: u32,
    pub opcode: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub capacity_bytes: u32,
    /// Zero if the basic table has no page size field.
    pub page_bytes: u32,
    pub address_mode: AddressMode,
    /// The erase types alone do not describe the regions they apply to.
    pub sector_map_present: bool,
    pub erase: [EraseType; 4],
}

impl Geometry {
    /// Exclusive limit for array reads in the board's three-byte mode.
    #[must_use]
    pub fn read_limit_24(&self) -> Option<u32> {
        (self.address_mode != AddressMode::Four).then_some(self.capacity_bytes.min(ADDRESS_24_END))
    }
}

pub fn identify<T: Transfer>(bus: &mut T) -> Result<[u8; 3], Error<T::Error>> {
    let mut id = [0; 3];
    bus.read(&[0x9f], &mut id).map_err(Error::Transfer)?;
    if matches!(id[0], 0 | 0xff) {
        return Err(Error::NoIdentification);
    }
    Ok(id)
}

fn read_sfdp<T: Transfer>(bus: &mut T, address: u32, data: &mut [u8]) -> Result<(), Error<T::Error>> {
    let [_, high, middle, low] = address.to_be_bytes();
    bus.read(&[0x5a, high, middle, low, 0], data).map_err(Error::Transfer)
}

pub fn geometry<T: Transfer>(bus: &mut T) -> Result<Geometry, Error<T::Error>> {
    let mut header = [0; 8];
    read_sfdp(bus, 0, &mut header)?;
    if &header[..4] != b"SFDP" {
        return Err(Error::NoSfdp);
    }
    if header[5] != 1 || header[7] != 0xff {
        return Err(Error::InvalidSfdp);
    }
    let count = u32::from(header[6]) + 1;
    let headers_end = 8 + count * 8;
    let mut best = None;
    let mut sector_map_present = false;
    for offset in (8..headers_end).step_by(8) {
        read_sfdp(bus, offset, &mut header)?;
        let [id_low, minor, major, words, low, mid, high, id_high] = header;
        let id = [id_low, id_high];
        if id == SECTOR_MAP_TABLE {
            sector_map_present = true;
        }
        if id != BASIC_TABLE || major != 1 || words < 9 {
            continue;
        }
        let address = u32::from_le_bytes([low, mid, high, 0]);
        if best.is_none_or(|(rev, len, _)| (minor, words) > (rev, len)) {
            best = Some((minor, words, address));
        }
    }
    let (minor, words, address) = best.ok_or(Error::InvalidSfdp)?;
    if !address.is_multiple_of(4) || address < headers_end || address + u32::from(words) * 4 > ADDRESS_24_END
    {
        return Err(Error::InvalidSfdp);
    }
    let mut table = [0; 44];
    let has_page_size = minor >= 5 && words >= 11;
    let len = if has_page_size { table.len() } else { 36 };
    read_sfdp(bus, address, &mut table[..len])?;
    parse_basic(&table, has_page_size, sector_map_present).ok_or(Error::InvalidSfdp)
}

fn parse_basic(table: &[u8; 44], has_page_size: bool, sector_map_present: bool) -> Option<Geometry> {
    let address_mode = match (table[2] >> 1) & 3 {
        0 => AddressMode::Three,
        1 => AddressMode::ThreeOrFour,
        2 => AddressMode::Four,
        _ => return None,
    };
    let density = u32::from_le_bytes(table[4..8].try_into().unwrap());
    let bits = if density & (1 << 31) != 0 {
        1u64.checked_shl(density & !(1 << 31))?
    } else {
        u64::from(density) + 1
    };
    if bits < 8 || !bits.is_multiple_of(8) {
        return None;
    }
    let capacity_bytes = u32::try_from(bits / 8).ok()?;
    let page_bytes = if has_page_size { 1 << (table[40] >> 4) } else { 0 };
    if page_bytes > capacity_bytes {
        return None;
    }
    let mut erase = [EraseType::default(); 4];
    for (unit, &[size, opcode]) in erase.iter_mut().zip(table[28..36].as_chunks::<2>().0) {
        if size == 0 {
            continue;
        }
        let bytes = 1u32.checked_shl(u32::from(size))?;
        if bytes > capacity_bytes || matches!(opcode, 0 | 0xff) {
            return None;
        }
        *unit = EraseType { bytes, opcode: u32::from(opcode) };
    }
    Some(Geometry { capacity_bytes, page_bytes, address_mode, sector_map_present, erase })
}

/// Read in the board's already configured three-byte address mode. Keep
/// each destination short enough for one transaction on the board's bus.
pub fn read_24<T: Transfer>(
    bus: &mut T,
    geometry: &Geometry,
    address: u32,
    data: &mut [u8],
) -> Result<(), Error<T::Error>> {
    let limit = geometry.read_limit_24().ok_or(Error::AddressMode)?;
    if address > limit || data.len() > (limit - address) as usize {
        return Err(Error::Range);
    }
    if data.is_empty() {
        return Ok(());
    }
    let [_, high, middle, low] = address.to_be_bytes();
    bus.read(&[0x03, high, middle, low], data).map_err(Error::Transfer)
}
