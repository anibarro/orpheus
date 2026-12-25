//! Read-only inspection of the AGPTEK controller's ABTCROM dependencies.

const BASE: u32 = 0xbfc8_0000;
const HEADER_BYTES: usize = 44;
const MAX_API_COPY: u32 = 2048;
const VECTOR_OFFSETS: [u32; 3] = [216, 252, 288];

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RomReport {
    pub first_index: u16,
    pub patch_slots: u16,
    pub api_address: u32,
    pub copy_bytes: u32,
    pub vector_words: [u32; 3],
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomError {
    MissingHeader = -2,
    BadSignature = -3,
    CopyTooLarge = -4,
    Range = -5,
}

/// Decode the header and the three raw ROM words used by the patch setup.
/// The capture begins at the reference ROM base and has no leading header.
/// Report the reference's inputs without installing or calling any entry.
pub fn inspect(capture: &[u8]) -> Result<RomReport, RomError> {
    let header = capture.first_chunk::<HEADER_BYTES>().ok_or(RomError::MissingHeader)?;
    if &header[..7] != b"ABTCROM" {
        return Err(RomError::BadSignature);
    }
    let first_index = u16::from_le_bytes([header[32], header[33]]);
    let patch_slots = u16::from_le_bytes([header[34], header[35]]);
    let api_address = word(&header[36..40]);
    let copy_bytes = word(&header[40..44]);
    if copy_bytes > MAX_API_COPY {
        return Err(RomError::CopyTooLarge);
    }
    let start = api_address.checked_sub(BASE).ok_or(RomError::Range)? as usize;
    let end = start.checked_add(copy_bytes as usize).ok_or(RomError::Range)?;
    capture.get(start..end).ok_or(RomError::Range)?;

    let mut vector_words = [0; 3];
    for (out, offset) in vector_words.iter_mut().zip(VECTOR_OFFSETS) {
        let address = (u64::from(api_address) + u64::from(offset))
            .checked_sub(u64::from(first_index) * 4)
            .and_then(|address| u32::try_from(address).ok())
            .ok_or(RomError::Range)?;
        let start = address.checked_sub(BASE).ok_or(RomError::Range)? as usize;
        let end = start.checked_add(4).ok_or(RomError::Range)?;
        *out = word(capture.get(start..end).ok_or(RomError::Range)?);
    }
    Ok(RomReport { first_index, patch_slots, api_address, copy_bytes, vector_words })
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_api_copy_and_vector_reads_independently() {
        let mut capture = [0; 0x300];
        capture[..7].copy_from_slice(b"ABTCROM");
        capture[32..34].copy_from_slice(&60u16.to_le_bytes());
        capture[34..36].copy_from_slice(&505u16.to_le_bytes());
        capture[36..40].copy_from_slice(&(BASE + 0x100).to_le_bytes());
        capture[40..44].copy_from_slice(&40u32.to_le_bytes());
        for (offset, value) in [(0xe8, BASE + 0x200), (0x10c, BASE + 0x220), (0x130, BASE + 0x240)] {
            capture[offset..offset + 4].copy_from_slice(&(value | 1).to_le_bytes());
        }
        assert_eq!(
            inspect(&capture),
            Ok(RomReport {
                first_index: 60,
                patch_slots: 505,
                api_address: BASE + 0x100,
                copy_bytes: 40,
                vector_words: [BASE + 0x201, BASE + 0x221, BASE + 0x241],
            })
        );
        assert_eq!(inspect(&capture[..0x133]), Err(RomError::Range));
        capture[40..44].copy_from_slice(&2049u32.to_le_bytes());
        assert_eq!(inspect(&capture), Err(RomError::CopyTooLarge));
        capture[40..44].copy_from_slice(&2048u32.to_le_bytes());
        assert_eq!(inspect(&capture), Err(RomError::Range));
        capture[1] = b'-';
        assert_eq!(inspect(&capture), Err(RomError::BadSignature));
        assert_eq!(inspect(&capture[..43]), Err(RomError::MissingHeader));
    }
}
