use core::mem::size_of;

const KSEG1_START: u32 = 0xa000_0000;
const KSEG1_END: u32 = 0xc000_0000;
const MAX_SAMPLES: usize = 29; // Anchor, 27 power-of-two offsets, and the last word.

const DATA: u32 = 1;
const ADDRESS: u32 = 2;
const RESTORE: u32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
struct Mismatch {
    phase: u32,
    offset: u32,
    expected: u32,
    observed: u32,
}

#[derive(Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Report {
    version: u32,
    sampled_words: u32,
    test: Mismatch,
    restore: Mismatch,
}

impl Report {
    fn status(&self) -> i32 {
        if self.restore.phase != 0 {
            3
        } else if self.test.phase != 0 {
            2
        } else {
            0
        }
    }
}

fn physical(address: u32) -> u32 {
    if (0x8000_0000..KSEG1_END).contains(&address) { address & 0x1fff_ffff } else { address }
}

fn valid_range(base: u32, bytes: u32, report: u32) -> bool {
    if !(KSEG1_START..KSEG1_END).contains(&base)
        || !base.is_multiple_of(4)
        || bytes < 4
        || !bytes.is_multiple_of(4)
        || bytes > KSEG1_END - base
        || report == 0
        || !report.is_multiple_of(4)
    {
        return false;
    }
    let Some(report_last) = report.checked_add(size_of::<Report>() as u32 - 1) else { return false };
    let start = physical(base);
    let report_start = physical(report);
    let report_last = physical(report_last);
    report_last.checked_sub(report_start) == Some(size_of::<Report>() as u32 - 1)
        && (report_last < start || report_start >= start + bytes)
}

trait Memory {
    fn read(&mut self, offset: u32) -> u32;
    fn write(&mut self, offset: u32, value: u32);
    fn finish_writes(&mut self);
}

fn check(memory: &mut impl Memory, phase: u32, offset: u32, expected: u32) -> Option<Mismatch> {
    let observed = memory.read(offset);
    (observed != expected).then_some(Mismatch { phase, offset, expected, observed })
}

fn test_data(memory: &mut impl Memory) -> Option<Mismatch> {
    for bit in 0..32 {
        let one = 1u32 << bit;
        for expected in [one, !one] {
            memory.write(0, expected);
            memory.finish_writes();
            if let Some(mismatch) = check(memory, DATA, 0, expected) {
                return Some(mismatch);
            }
        }
    }
    None
}

fn test_addresses(memory: &mut impl Memory, samples: &[(u32, u32)]) -> Option<Mismatch> {
    fn pattern(offset: u32) -> u32 {
        0xa55a_5aa5 ^ offset.rotate_left(16)
    }
    for &(offset, _) in samples {
        memory.write(offset, pattern(offset));
    }
    memory.finish_writes();
    samples.iter().find_map(|&(offset, _)| check(memory, ADDRESS, offset, pattern(offset)))
}

fn exercise(memory: &mut impl Memory, bytes: u32) -> Report {
    let mut originals = [(0, 0); MAX_SAMPLES];
    let mut count = 0;
    let mut offset = 0;
    let last = bytes - 4;
    loop {
        originals[count] = (offset, memory.read(offset));
        count += 1;
        if offset == last {
            break;
        }
        offset = if offset == 0 { 4 } else { offset * 2 }.min(last);
    }
    let samples = &originals[..count];
    let test = test_data(memory).or_else(|| test_addresses(memory, samples)).unwrap_or_default();

    for &(offset, value) in samples.iter().rev() {
        memory.write(offset, value);
    }
    memory.finish_writes();
    let restore = samples.iter().find_map(|&(offset, value)| check(memory, RESTORE, offset, value));
    Report { version: 1, sampled_words: count as u32, test, restore: restore.unwrap_or_default() }
}

#[cfg(target_arch = "mips")]
struct Uncached(u32);

#[cfg(target_arch = "mips")]
impl Memory for Uncached {
    fn read(&mut self, offset: u32) -> u32 {
        // SAFETY: the checked offset is in the loader-owned scratch range.
        unsafe { core::ptr::read_volatile((self.0 + offset) as *const u32) }
    }

    fn write(&mut self, offset: u32, value: u32) {
        // SAFETY: the checked offset is in the loader-owned scratch range.
        unsafe { core::ptr::write_volatile((self.0 + offset) as *mut u32, value) };
    }

    fn finish_writes(&mut self) {
        // SAFETY: drain stores before checking RAM through the uncached mapping.
        unsafe { core::arch::asm!("sync", options(nostack)) };
    }
}

/// Exercise a board-verified, disposable scratch range through kseg1.
///
/// # Safety
/// The loader owns the scratch region and the aligned output. Quiesce
/// other users and clear dirty cached aliases. Keep the probe, stack and
/// live data physically disjoint from scratch.
#[cfg(target_arch = "mips")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_sram(base: u32, bytes: u32, out: *mut Report) -> i32 {
    if !valid_range(base, bytes, out.addr() as u32) {
        return 1;
    }
    let report = exercise(&mut Uncached(base), bytes);
    let status = report.status();
    // SAFETY: the loader supplies a live output disjoint from scratch.
    unsafe { out.write(report) };
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram {
        words: [u32; 19],
        address_mask: usize,
        stuck_low: u32,
        lost_value: Option<u32>,
        touched: u32,
    }

    impl Ram {
        fn new() -> Self {
            Self {
                words: core::array::from_fn(|i| 0x12ab_0000 | i as u32),
                address_mask: usize::MAX,
                stuck_low: 0,
                lost_value: None,
                touched: 0,
            }
        }

        fn index(&self, offset: u32) -> usize {
            (offset / 4) as usize & self.address_mask
        }
    }

    impl Memory for Ram {
        fn read(&mut self, offset: u32) -> u32 {
            self.words[self.index(offset)]
        }

        fn write(&mut self, offset: u32, value: u32) {
            let index = self.index(offset);
            self.touched |= 1 << index;
            if self.lost_value != Some(value) {
                self.words[index] = value & !self.stuck_low;
            }
        }

        fn finish_writes(&mut self) {}
    }

    #[test]
    fn scratch_probe_samples_the_end_and_restores_words() {
        let mut ram = Ram::new();
        let original = ram.words;
        let result = exercise(&mut ram, 76);
        assert_eq!(result.status(), 0);
        assert_eq!(result.sampled_words, 7);
        assert_eq!(ram.words, original);
        assert_eq!(ram.touched, 0b101_0000_0001_0001_0111);
    }

    #[test]
    fn regress_sram_probe_reports_mirroring_and_restores_aliases() {
        let mut ram = Ram::new();
        let original = ram.words;
        ram.address_mask = !4;
        let result = exercise(&mut ram, 76);
        assert_eq!(result.status(), 2);
        assert_eq!((result.test.phase, result.test.offset), (ADDRESS, 0));
        assert_eq!(result.restore, Mismatch::default());
        assert_eq!(ram.words, original);
    }

    #[test]
    fn regress_sram_probe_distinguishes_a_lost_restore_from_a_stuck_bit() {
        let mut ram = Ram::new();
        ram.stuck_low = 1;
        let result = exercise(&mut ram, 4);
        assert_eq!(result.status(), 2);
        assert_eq!(result.test, Mismatch { phase: DATA, offset: 0, expected: 1, observed: 0 });

        let mut ram = Ram::new();
        ram.lost_value = Some(ram.words[2]);
        let result = exercise(&mut ram, 76);
        assert_eq!(result.status(), 3);
        assert_eq!(result.test, Mismatch::default());
        assert_eq!((result.restore.phase, result.restore.offset), (RESTORE, 8));
    }

    #[test]
    fn scratch_range_requires_kseg1_alignment_and_rejects_the_report_alias() {
        assert!(valid_range(0xa180_0000, 76, 0x8180_0100));
        assert!(valid_range(0xbfff_fffc, 4, 0x8180_0100));
        assert!(!valid_range(0x8180_0000, 76, 0x8180_0100));
        assert!(!valid_range(0xa180_0002, 76, 0x8180_0100));
        assert!(!valid_range(0xbfff_fffc, 8, 0x8180_0100));
        assert!(!valid_range(0xa180_0000, 3, 0x8180_0100));
        assert!(!valid_range(0xa180_0000, 76, 0x0180_0000));
        assert!(!valid_range(0xa180_0000, 76, 0x817f_fffc));
        assert!(!valid_range(0xa180_0000, 76, 0xa180_0048));
        assert!(!valid_range(0xa180_0000, 76, 0xffff_fffc));
    }
}
