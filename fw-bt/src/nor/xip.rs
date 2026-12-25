//! Decode the NOR execution windows observed in the AGPTEK reference.

const MAP_BASE: u32 = 0xc00a_0090;
const MAP_SLOTS: u32 = 16;
const CPU_MASK: u32 = 0xfff0_0000;
const SEGMENT_MASK: u32 = 0x1fff_ffff;
const FLASH_MASK: u32 = 0x00ff_ffff;
const MAX_COMPARE_BYTES: u32 = 4096;
const COMPARE_BLOCK_BYTES: usize = 256;

#[repr(C)]
pub struct Request {
    pub cpu_address: u32,
    pub bytes: u32,
    pub flash_offset: u32,
    pub flash_bytes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mapping {
    pub slot: u32,
    pub window_base: u32,
    pub window_bytes: u32,
    pub mapped_flash_offset: u32,
    pub flash_offset: u32,
    pub flash_bytes: u32,
    pub interleaved: u32,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid = -1,
    Unmapped = -2,
    Split = -3,
    OutsideFlash = -4,
    Interleaved = -5,
    ArrayRead = -6,
    MappedRead = -7,
    Changed = -8,
    Mismatch = -9,
    AddressMode = -10,
}

fn window_address(address: u32) -> u32 {
    // The reference translates already-segmented addresses to their
    // low 29 bits. Low addresses use a separate window starting at 0x40000000.
    if address <= SEGMENT_MASK { address | 0x4000_0000 } else { address & SEGMENT_MASK }
}

/// Resolve a requested CPU span through one stable mapping and check it
/// against the flash range supplied by the board. In interleaved mode,
/// the physical span includes any gaps between its first and last data
/// bytes. A raw flat image uses the linear mode.
pub fn resolve(request: &Request, mut read_word: impl FnMut(u32) -> u32) -> Result<Mapping, Error> {
    if request.bytes == 0 || request.flash_bytes == 0 {
        return Err(Error::Invalid);
    }
    let last_address = request.cpu_address.checked_add(request.bytes - 1).ok_or(Error::Invalid)?;
    let allowed_end = request.flash_offset.checked_add(request.flash_bytes).ok_or(Error::Invalid)?;
    let first = window_address(request.cpu_address);
    let last = window_address(last_address);
    if last.checked_sub(first) != Some(request.bytes - 1) {
        return Err(Error::Invalid);
    }

    for slot in 0..MAP_SLOTS {
        let register = MAP_BASE + slot * 8;
        let control = read_word(register);
        if control == 0 {
            continue;
        }
        let base = control & CPU_MASK;
        let bytes = ((control & 0x0f) + 1) << 20;
        let Some(end) = base.checked_add(bytes) else { continue };
        if end <= first || last < base {
            continue;
        }
        // The first matching window has priority. A partial intersection
        // can shadow a later slot for part of the request.
        if first < base || last >= end {
            return Err(Error::Split);
        }

        let source = read_word(register + 4);
        let interleaved = source >> 31;
        let mapped_flash_offset = source & FLASH_MASK;
        let backing = |address| {
            let delta = address - base;
            mapped_flash_offset + delta + delta / 32 * 2 * interleaved
        };
        let flash_offset = backing(first);
        let flash_last = backing(last);
        if flash_offset < request.flash_offset || flash_last >= allowed_end {
            return Err(Error::OutsideFlash);
        }
        return Ok(Mapping {
            slot,
            window_base: base,
            window_bytes: bytes,
            mapped_flash_offset,
            flash_offset,
            flash_bytes: flash_last - flash_offset + 1,
            interleaved,
        });
    }
    Err(Error::Unmapped)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub mapping: Mapping,
    pub matched_bytes: u32,
    pub mapped_byte: u32,
    pub array_byte: u32,
}

pub trait CompareIo {
    fn register(&mut self, address: u32) -> u32;
    fn array(&mut self, offset: u32, data: &mut [u8]) -> bool;
    fn mapped(&mut self, address: u32, data: &mut [u8]) -> bool;
}

#[repr(align(32))]
struct Block([u8; COMPARE_BLOCK_BYTES]);

/// Compare one linear span using independently read array and mapped bytes.
/// The array callback returns after restoring array mapping access.
/// A short matched prefix reports the first differing byte in both views.
pub fn compare<I: CompareIo>(request: &Request, array_limit: u32, io: &mut I) -> Result<Comparison, Error> {
    if request.bytes > MAX_COMPARE_BYTES {
        return Err(Error::Invalid);
    }
    let mapping = resolve(request, |address| io.register(address))?;
    if mapping.interleaved != 0 {
        return Err(Error::Interleaved);
    }
    if mapping.flash_offset > array_limit || mapping.flash_bytes > array_limit - mapping.flash_offset {
        return Err(Error::OutsideFlash);
    }

    let check_mapping = |io: &mut I| resolve(request, |address| io.register(address));
    let mut array = Block([0; COMPARE_BLOCK_BYTES]);
    let mut mapped = Block([0; COMPARE_BLOCK_BYTES]);
    let mut matched_bytes = 0;
    while matched_bytes < request.bytes {
        let count = ((request.bytes - matched_bytes) as usize).min(COMPARE_BLOCK_BYTES);
        let array = &mut array.0[..count];
        let mapped = &mut mapped.0[..count];
        array.fill(0x5a);
        mapped.fill(0xa5);
        if !io.array(mapping.flash_offset + matched_bytes, array) {
            return Err(Error::ArrayRead);
        }
        if check_mapping(io) != Ok(mapping) {
            return Err(Error::Changed);
        }
        if !io.mapped(request.cpu_address + matched_bytes, mapped) {
            return Err(Error::MappedRead);
        }
        if check_mapping(io) != Ok(mapping) {
            return Err(Error::Changed);
        }
        for (&mapped, &array) in mapped.iter().zip(array.iter()) {
            if mapped != array {
                return Ok(Comparison {
                    mapping,
                    matched_bytes,
                    mapped_byte: u32::from(mapped),
                    array_byte: u32::from(array),
                });
            }
            matched_bytes += 1;
        }
    }
    Ok(Comparison { mapping, matched_bytes, mapped_byte: 0, array_byte: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_the_reference_system_tail_and_enforces_flash_bounds() {
        let mut request =
            Request { cpu_address: 0xbf0c_6000, bytes: 122632, flash_offset: 0x4000, flash_bytes: 0xe8000 };
        let words = |register: u32| match register - MAP_BASE {
            8 => 0x1f00_0001,
            12 => 0x4000,
            offset if offset.is_multiple_of(8) => 0,
            _ => panic!("read source for an unused slot"),
        };
        assert_eq!(
            resolve(&request, words),
            Ok(Mapping {
                slot: 1,
                window_base: 0x1f00_0000,
                window_bytes: 0x200000,
                mapped_flash_offset: 0x4000,
                flash_offset: 0xca000,
                flash_bytes: 122632,
                interleaved: 0,
            })
        );
        request.cpu_address = 0x9f0c_6000;
        assert_eq!(resolve(&request, words).unwrap().flash_offset, 0xca000);
        request.bytes = 0x22001;
        assert_eq!(resolve(&request, words), Err(Error::OutsideFlash));
    }

    #[test]
    fn handles_interleaving_and_prioritizes_the_first_matching_slot() {
        let mut request =
            Request { cpu_address: 0x1e00_001f, bytes: 2, flash_offset: 0, flash_bytes: 0x200000 };
        let words = |register| match register - MAP_BASE {
            0 => 0x5e10_0001,
            8 => 0x5e00_0001,
            12 => 0x8000_1000,
            _ => 0,
        };
        let result = resolve(&request, words).unwrap();
        assert_eq!(result.flash_offset, 0x101f);
        assert_eq!(result.flash_bytes, 4);
        assert_eq!(result.interleaved, 1);
        request.cpu_address = 0x1e0f_ffff;
        assert_eq!(resolve(&request, words), Err(Error::Split));
        request.cpu_address = 0x1fff_ffff;
        assert_eq!(resolve(&request, words), Err(Error::Invalid));
    }

    const COMPARE_REQUEST: Request =
        Request { cpu_address: 0xbf01_0011, bytes: 513, flash_offset: 0x4000, flash_bytes: 0x1fc000 };

    struct Model {
        control: u32,
        source: u32,
        mismatch_offset: Option<u32>,
        unmap_after_array: bool,
        unmap_after_mapped: bool,
        fail_array: bool,
        fail_mapped: bool,
        array_calls: u32,
        mapped_calls: u32,
    }

    impl Model {
        fn new() -> Self {
            Self {
                control: 0x1f00_0001,
                source: 0x4000,
                mismatch_offset: None,
                unmap_after_array: false,
                unmap_after_mapped: false,
                fail_array: false,
                fail_mapped: false,
                array_calls: 0,
                mapped_calls: 0,
            }
        }

        fn fill(offset: u32, data: &mut [u8]) {
            for (index, byte) in data.iter_mut().enumerate() {
                *byte = (offset + index as u32) as u8;
            }
        }
    }

    impl CompareIo for Model {
        fn register(&mut self, address: u32) -> u32 {
            match address - MAP_BASE {
                0 => self.control,
                4 => self.source,
                _ => 0,
            }
        }

        fn array(&mut self, offset: u32, data: &mut [u8]) -> bool {
            assert_eq!(offset, 0x14011 + self.array_calls * COMPARE_BLOCK_BYTES as u32);
            self.array_calls += 1;
            Self::fill(offset, data);
            if self.unmap_after_array {
                self.control = 0;
            }
            !self.fail_array
        }

        fn mapped(&mut self, address: u32, data: &mut [u8]) -> bool {
            assert_ne!(self.control, 0);
            let position = self.mapped_calls * COMPARE_BLOCK_BYTES as u32;
            assert_eq!(address, COMPARE_REQUEST.cpu_address + position);
            self.mapped_calls += 1;
            Self::fill(0x14011 + position, data);
            if let Some(index) = self.mismatch_offset.and_then(|offset| offset.checked_sub(position))
                && let Some(byte) = data.get_mut(index as usize)
            {
                *byte ^= 1;
            }
            if self.unmap_after_mapped {
                self.control = 0;
            }
            !self.fail_mapped
        }
    }

    #[test]
    fn compare_reports_the_first_mismatch_across_chunks() {
        let mut io = Model::new();
        let report = compare(&COMPARE_REQUEST, 0x200000, &mut io).unwrap();
        assert_eq!(report.mapping.flash_offset, 0x14011);
        assert_eq!(report.matched_bytes, 513);
        assert_eq!((io.array_calls, io.mapped_calls), (3, 3));

        let mut io = Model::new();
        io.mismatch_offset = Some(257);
        let report = compare(&COMPARE_REQUEST, 0x200000, &mut io).unwrap();
        assert_eq!(report.matched_bytes, 257);
        assert_eq!((report.mapped_byte, report.array_byte), (0x13, 0x12));
        assert_eq!((io.array_calls, io.mapped_calls), (2, 2));
    }

    /// 2026-11-30. Array access can leave the XIP window disabled. Validate
    /// the window again before any mapped read and before publishing a match.
    #[test]
    fn regress_comparison_rechecks_mapping_across_bus_access() {
        let mut io = Model::new();
        io.unmap_after_array = true;
        assert_eq!(compare(&COMPARE_REQUEST, 0x200000, &mut io), Err(Error::Changed));
        assert_eq!((io.array_calls, io.mapped_calls), (1, 0));

        let mut io = Model::new();
        io.unmap_after_mapped = true;
        assert_eq!(compare(&COMPARE_REQUEST, 0x200000, &mut io), Err(Error::Changed));
        assert_eq!((io.array_calls, io.mapped_calls), (1, 1));
    }

    #[test]
    fn compare_rejects_non_linear_or_oversized_requests_before_reading_data() {
        let mut io = Model::new();
        assert_eq!(compare(&COMPARE_REQUEST, 0x14011 + 512, &mut io), Err(Error::OutsideFlash));
        let request = Request { bytes: 4097, ..COMPARE_REQUEST };
        assert_eq!(compare(&request, 0x200000, &mut io), Err(Error::Invalid));
        io.source |= 1 << 31;
        assert_eq!(compare(&COMPARE_REQUEST, 0x200000, &mut io), Err(Error::Interleaved));
        assert_eq!((io.array_calls, io.mapped_calls), (0, 0));
    }

    #[test]
    fn compare_reports_which_read_failed() {
        let mut io = Model::new();
        io.fail_array = true;
        assert_eq!(compare(&COMPARE_REQUEST, 0x200000, &mut io), Err(Error::ArrayRead));
        assert_eq!((io.array_calls, io.mapped_calls), (1, 0));

        let mut io = Model::new();
        io.fail_mapped = true;
        assert_eq!(compare(&COMPARE_REQUEST, 0x200000, &mut io), Err(Error::MappedRead));
        assert_eq!((io.array_calls, io.mapped_calls), (1, 1));
    }
}
