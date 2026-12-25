//! Versioned bond table for caller-owned storage. CRC detects corruption.

use orpheus_bt::Addr;
use orpheus_proto::hash::crc32;

use super::{BONDS, LinkKey, NAME_BYTES, Name, StoredBond};

const MAGIC: &[u8; 4] = b"YB01";
const HEADER: usize = MAGIC.len() + 1;
const RECORD: usize = 6 + 1 + 16 + 1 + NAME_BYTES;
const BODY: usize = HEADER + RECORD * BONDS;
pub const BOND_IMAGE_LEN: usize = BODY + 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BondImageError {
    Busy,
    Length,
    Version,
    Checksum,
    Record,
}

pub(super) fn encode(bonds: &[Option<StoredBond>; BONDS], image: &mut [u8; BOND_IMAGE_LEN]) {
    let (body, checksum) = image.split_at_mut(BODY);
    body.fill(0);
    body[..MAGIC.len()].copy_from_slice(MAGIC);
    let count = bonds.iter().take_while(|bond| bond.is_some()).count();
    body[MAGIC.len()] = count as u8;
    for (entry, bond) in body[HEADER..].as_chunks_mut::<RECORD>().0.iter_mut().zip(bonds.iter().flatten()) {
        entry[..6].copy_from_slice(&bond.addr.0);
        entry[6] = bond.key.kind();
        entry[7..23].copy_from_slice(bond.key.bytes());
        entry[23] = bond.name.len;
        let name = bond.name.get();
        entry[24..24 + name.len()].copy_from_slice(name);
    }
    checksum.copy_from_slice(&crc32(body).to_le_bytes());
}

fn validated_entries(image: &[u8]) -> Result<&[[u8; RECORD]], BondImageError> {
    let image: &[u8; BOND_IMAGE_LEN] = image.try_into().map_err(|_| BondImageError::Length)?;
    let (body, checksum) = image.split_last_chunk::<4>().unwrap();
    if &body[..MAGIC.len()] != MAGIC {
        return Err(BondImageError::Version);
    }
    if crc32(body) != u32::from_le_bytes(*checksum) {
        return Err(BondImageError::Checksum);
    }
    let count = usize::from(body[MAGIC.len()]);
    if count > BONDS {
        return Err(BondImageError::Record);
    }
    let entries = &body[HEADER..].as_chunks::<RECORD>().0[..count];
    for (index, entry) in entries.iter().enumerate() {
        if !LinkKey::supports_kind(entry[6])
            || usize::from(entry[23]) > NAME_BYTES
            || entries[..index].iter().any(|previous| previous[..6] == entry[..6])
        {
            return Err(BondImageError::Record);
        }
    }
    Ok(entries)
}

pub(super) fn validate(image: &[u8]) -> Result<(), BondImageError> {
    validated_entries(image).map(|_| ())
}

pub(super) fn decode(image: &[u8], bonds: &mut [Option<StoredBond>; BONDS]) -> Result<(), BondImageError> {
    let entries = validated_entries(image)?;
    for (slot, entry) in bonds.iter_mut().zip(entries) {
        let addr = Addr(entry[..6].try_into().unwrap());
        let key = LinkKey::new(entry[7..23].try_into().unwrap(), entry[6]).expect("validated key kind");
        let name_len = usize::from(entry[23]);
        let name = &entry[24..24 + name_len];
        *slot = Some(StoredBond { addr, name: Name::new(name), key });
    }
    bonds[entries.len()..].fill(None);
    Ok(())
}
