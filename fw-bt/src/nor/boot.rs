//! Read-only snapshot of the AGPTEK reference NOR boot-service path.

// AGPTEK 0x00070700, xspi_nor initialization at 0xbf0191f8.
const BOOT_DESCRIPTOR: u32 = 0xc00a_0120;
const SERVICE_54: u32 = 0x54;
const SERVICE_58: u32 = 0x58;

// The relocated routine at 0xbfc23a48 reads these two registers.
const SPI_CONTROL: u32 = 0xc011_0000;
const SPI_STATUS: u32 = 0xc011_0004;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub base: u32,
    pub bytes: u32,
}

impl Range {
    pub(super) fn end(self) -> Option<u32> {
        if self.base == 0 || self.bytes < 4 {
            return None;
        }
        self.base.checked_add(self.bytes)
    }

    pub(super) fn contains(self, end: u32, address: u32, bytes: u32) -> bool {
        address.is_multiple_of(4) && address >= self.base && address <= end && bytes <= end - address
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub descriptor: Range,
    pub directory: Range,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub version: u32,
    pub descriptor: u32,
    pub directory: u32,
    pub service_54: u32,
    pub service_58: u32,
    pub spi_control: u32,
    pub spi_status: u32,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid = -1,
    Range = -2,
    Changed = -3,
}

/// Read the reference pointer chain and two SPI words. The board verifies
/// the fixed register addresses and supplies readable spans for both
/// pointers. Keep the path quiescent while capturing it.
pub fn snapshot(request: &Request, mut read_word: impl FnMut(u32) -> u32) -> Result<Report, Error> {
    let descriptor_end = request.descriptor.end().ok_or(Error::Invalid)?;
    let directory_end = request.directory.end().ok_or(Error::Invalid)?;
    let descriptor = read_word(BOOT_DESCRIPTOR);
    if !request.descriptor.contains(descriptor_end, descriptor, 4) {
        return Err(Error::Range);
    }
    let directory = read_word(descriptor);
    if !request.directory.contains(directory_end, directory, SERVICE_58 + 4) {
        return Err(Error::Range);
    }
    let service_54 = read_word(directory + SERVICE_54);
    let service_58 = read_word(directory + SERVICE_58);
    let spi_control = read_word(SPI_CONTROL);
    let spi_status = read_word(SPI_STATUS);
    if read_word(BOOT_DESCRIPTOR) != descriptor
        || read_word(descriptor) != directory
        || read_word(directory + SERVICE_54) != service_54
        || read_word(directory + SERVICE_58) != service_58
    {
        return Err(Error::Changed);
    }
    Ok(Report { version: 1, descriptor, directory, service_54, service_58, spi_control, spi_status })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESCRIPTOR: u32 = 0xbfc3_9100;
    const DIRECTORY: u32 = 0xbfc0_1000;
    const REQUEST: Request = Request {
        descriptor: Range { base: DESCRIPTOR, bytes: 4 },
        directory: Range { base: DIRECTORY, bytes: 0x5c },
    };

    const WORDS: [(u32, u32); 10] = [
        (BOOT_DESCRIPTOR, DESCRIPTOR),
        (DESCRIPTOR, DIRECTORY),
        (DIRECTORY + SERVICE_54, 0xbfc0_3001),
        (DIRECTORY + SERVICE_58, 0xbfc0_3080),
        (SPI_CONTROL, 0x111),
        (SPI_STATUS, 0x100),
        (BOOT_DESCRIPTOR, DESCRIPTOR),
        (DESCRIPTOR, DIRECTORY),
        (DIRECTORY + SERVICE_54, 0xbfc0_3001),
        (DIRECTORY + SERVICE_58, 0xbfc0_3080),
    ];

    #[test]
    fn snapshot_reports_raw_service_entries_including_instruction_mode() {
        let mut reads = WORDS.into_iter();
        assert_eq!(
            snapshot(&REQUEST, |address| {
                let (expected, value) = reads.next().unwrap();
                assert_eq!(address, expected);
                value
            }),
            Ok(Report {
                version: 1,
                descriptor: DESCRIPTOR,
                directory: DIRECTORY,
                service_54: 0xbfc0_3001,
                service_58: 0xbfc0_3080,
                spi_control: 0x111,
                spi_status: 0x100,
            })
        );
        assert_eq!(reads.next(), None);
    }

    /// 2026-11-30. A malformed or moving boot-service chain must not
    /// lead to a read through an unchecked address or publish a snapshot.
    #[test]
    fn regress_snapshot_bounds_indirect_reads_and_checks_for_changes() {
        for (mut words, count, status) in [
            (WORDS, 1, Error::Range),
            (WORDS, 2, Error::Range),
            (WORDS, 7, Error::Changed),
            (WORDS, 8, Error::Changed),
            (WORDS, 9, Error::Changed),
            (WORDS, 10, Error::Changed),
        ] {
            words[count - 1].1 ^= 1;
            let mut reads = words[..count].iter().copied();
            assert_eq!(
                snapshot(&REQUEST, |address| {
                    let (expected, value) = reads.next().unwrap();
                    assert_eq!(address, expected);
                    value
                }),
                Err(status)
            );
            assert_eq!(reads.next(), None);
        }
        let request = Request { descriptor: Range { base: 0xffff_fffc, bytes: 4 }, ..REQUEST };
        assert_eq!(snapshot(&request, |_| panic!("invalid extent")), Err(Error::Invalid));
        let request = Request { directory: Range { base: DIRECTORY, bytes: 0x58 }, ..REQUEST };
        assert_eq!(
            snapshot(&request, |address| match address {
                BOOT_DESCRIPTOR => DESCRIPTOR,
                DESCRIPTOR => DIRECTORY,
                _ => panic!("table outside readable extent"),
            }),
            Err(Error::Range)
        );
    }
}
