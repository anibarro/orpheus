//! Power-loss recovery for a bond table in two independently erasable banks.

use orpheus_proto::hash::crc32;

use super::{BOND_IMAGE_LEN, BondImageError, Native, bond_image};

const MAGIC: &[u8; 4] = b"YBJ1";
const IMAGE_START: usize = 8;
const CHECKSUM_START: usize = IMAGE_START + BOND_IMAGE_LEN;
pub const BODY_LEN: usize = CHECKSUM_START + 4;
pub const MARKER_LEN: usize = 4;
const COMMITTED: [u8; MARKER_LEN] = *b"YCOM";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bank {
    A = 0,
    B = 1,
}

impl Bank {
    const fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

/// The board places each bank in its own erase unit. Its body and marker
/// must be separately programmable. Erase restores both to 0xff. Writes
/// return after they are durable. Interrupted operations may affect only
/// their addressed bank. Use one owner for the pair of banks.
pub trait Flash {
    type Error;

    fn read(
        &mut self,
        bank: Bank,
        body: &mut [u8; BODY_LEN],
        marker: &mut [u8; MARKER_LEN],
    ) -> Result<(), Self::Error>;
    fn erase(&mut self, bank: Bank) -> Result<(), Self::Error>;
    fn write_body(&mut self, bank: Bank, body: &[u8; BODY_LEN]) -> Result<(), Self::Error>;
    fn write_marker(&mut self, bank: Bank, marker: &[u8; MARKER_LEN]) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    Flash(E),
    Verify,
    Generations,
    Image(BondImageError),
}

struct Record {
    body: [u8; BODY_LEN],
    marker: [u8; MARKER_LEN],
}

impl Record {
    const fn empty() -> Self {
        Self { body: [0; BODY_LEN], marker: [0; MARKER_LEN] }
    }

    fn prepare(&mut self, generation: u32, radio: &Native) {
        self.body[..4].copy_from_slice(MAGIC);
        self.body[4..IMAGE_START].copy_from_slice(&generation.to_le_bytes());
        radio.save_bonds((&mut self.body[IMAGE_START..CHECKSUM_START]).try_into().unwrap());
        let checksum = crc32(&self.body[..CHECKSUM_START]);
        self.body[CHECKSUM_START..].copy_from_slice(&checksum.to_le_bytes());
    }

    fn read<F: Flash>(&mut self, flash: &mut F, bank: Bank) -> Result<(), Error<F::Error>> {
        self.body.fill(0);
        self.marker.fill(0);
        flash.read(bank, &mut self.body, &mut self.marker).map_err(Error::Flash)
    }

    fn is_erased(&self) -> bool {
        self.marker == [0xff; MARKER_LEN] && self.body.iter().all(|&byte| byte == 0xff)
    }

    fn valid_generation(&self) -> Option<u32> {
        if self.marker != COMMITTED || &self.body[..4] != MAGIC {
            return None;
        }
        let checksum = u32::from_le_bytes(self.body[CHECKSUM_START..].try_into().unwrap());
        if crc32(&self.body[..CHECKSUM_START]) != checksum || bond_image::validate(self.image()).is_err() {
            return None;
        }
        Some(u32::from_le_bytes(self.body[4..IMAGE_START].try_into().unwrap()))
    }

    fn image(&self) -> &[u8] {
        &self.body[IMAGE_START..CHECKSUM_START]
    }
}

struct Committed {
    bank: Bank,
    generation: u32,
}

fn latest<F: Flash>(flash: &mut F, records: &mut [Record; 2]) -> Result<Option<Committed>, Error<F::Error>> {
    let [a, b] = records;
    a.read(flash, Bank::A)?;
    let a = a.valid_generation().map(|generation| Committed { bank: Bank::A, generation });
    b.read(flash, Bank::B)?;
    let b = b.valid_generation().map(|generation| Committed { bank: Bank::B, generation });
    match (a, b) {
        (None, record) | (record, None) => Ok(record),
        (Some(a), Some(b)) if a.generation.wrapping_add(1) == b.generation => Ok(Some(b)),
        (Some(a), Some(b)) if b.generation.wrapping_add(1) == a.generation => Ok(Some(a)),
        (Some(_), Some(_)) => Err(Error::Generations),
    }
}

/// Restore the newest committed table at startup. If the banks have no
/// valid record, return false and leave the runtime's table untouched.
pub fn restore<F: Flash>(flash: &mut F, radio: &mut Native) -> Result<bool, Error<F::Error>> {
    let mut records = [const { Record::empty() }; 2];
    let Some(current) = latest(flash, &mut records)? else { return Ok(false) };
    radio.restore_bonds(records[current.bank as usize].image()).map_err(Error::Image)?;
    Ok(true)
}

/// Commit the current table. Returns false if it is already committed.
/// Rescan on every call so retry after a write error is safe even if the
/// final marker reached flash. Call from a board context that can wait for
/// flash. The previous bank is retained until it is needed for a later save.
pub fn save<F: Flash>(flash: &mut F, radio: &Native) -> Result<bool, Error<F::Error>> {
    let mut records = [const { Record::empty() }; 2];
    let current = latest(flash, &mut records)?;
    let (bank, generation) = current
        .as_ref()
        .map_or((Bank::A, 0), |current| (current.bank.other(), current.generation.wrapping_add(1)));
    // Reuse the destination bank's buffer for the new image. Keep the
    // other copy for the no-op comparison, then for write verification.
    let [a, b] = &mut records;
    let (next, observed) = match bank {
        Bank::A => (a, b),
        Bank::B => (b, a),
    };
    next.prepare(generation, radio);
    if current.is_some() && observed.image() == next.image() {
        radio.mark_bonds_saved();
        return Ok(false);
    }

    flash.erase(bank).map_err(Error::Flash)?;
    observed.read(flash, bank)?;
    if !observed.is_erased() {
        return Err(Error::Verify);
    }

    flash.write_body(bank, &next.body).map_err(Error::Flash)?;
    observed.read(flash, bank)?;
    if observed.body != next.body || observed.marker != [0xff; MARKER_LEN] {
        return Err(Error::Verify);
    }

    flash.write_marker(bank, &COMMITTED).map_err(Error::Flash)?;
    observed.read(flash, bank)?;
    if observed.body != next.body || observed.marker != COMMITTED {
        return Err(Error::Verify);
    }
    radio.mark_bonds_saved();
    Ok(true)
}
