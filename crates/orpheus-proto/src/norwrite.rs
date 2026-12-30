//! The contract between the flash writers the boot ROM starts
//! (`fw/payloads/norwrite`, `fw/payloads/norwrite0`) and the host
//! (`orpheus_host::romflash`).
//!
//! As [`crate::norread`]: the host loads a writer at [`LOAD`], puts the
//! data at [`BUF`] and [`Args`] at [`ARGS`], and jumps; the writer works,
//! writes a [`Report`] and gives the player back to the ROM. A writer
//! touches the flash only if everything arrived whole (a CRC over the
//! arguments and one over the data), the flash chip is the YM03's and the
//! range is its own:
//!
//! * `norwrite` ([`ARM`]): `0x1000..0x7E0000`, never sector 0 or the vendor
//!   data;
//! * `norwrite0` ([`ARM0`]): sector 0 and nothing else.

use crate::hash::{crc32, crc32_update};
use crate::layout::{PAGE, SECTOR, full_writable};

pub use crate::norread::{BUF_START as BUF, LOAD};

/// The argument and report words: above the reader's, because the writers
/// are longer than it.
pub const ARGS: u32 = 0x0012_1F00;
pub const REPORT: u32 = ARGS + 0x40;
/// A writer's image ends below this (then its `.bss`, then [`ARGS`]).
pub const LOAD_END: u32 = 0x0012_1000;

/// Most bytes per run.
pub const CHUNK: u32 = 0x1_0000;
/// JEDEC id of the YM03's NOR (`5E 40 17`); no other chip is written.
pub const JEDEC: u32 = 0x0017_405E;
/// First argument word: which writer the arguments are for. The writer
/// clears it, so a second jump does nothing.
pub const ARM: u32 = crate::magic(b"NRWR");
pub const ARM0: u32 = crate::magic(b"NRW0");
/// First report word of a finished run.
pub const DONE: u32 = crate::magic(b"NRWD");

/// `Args::op`: whole sectors; those that hold the data already are left.
pub const OP_WRITE: u32 = 1;
/// Erase whole sectors; blank ones are left.
pub const OP_ERASE: u32 = 2;
/// Clear bits inside one page, without erasing.
pub const OP_BITS: u32 = 3;
/// `norwrite0`: the player's own original sector 0 from its backup. Its
/// record is scrambled, so the writer cannot check it; [`OP_WRITE`] there
/// takes only a valid stage 1, and only over a stage 2 it would start.
pub const OP_RESTORE: u32 = 4;

pub const OK: u32 = 0;
/// The arguments were refused.
pub const REFUSED: u32 = 0xBAD;
/// The data did not arrive whole, or is no boot record.
pub const BAD_DATA: u32 = 0xBAD1;
/// Not the YM03's flash chip.
pub const WRONG_CHIP: u32 = 0xBAD2;
/// `norwrite0`: no stage 2 in the flash that the new stage 1 would start.
pub const NO_STAGE2: u32 = 0xBAD3;
/// The flash did not answer, or did not finish.
pub const FAILED: u32 = 0x7173;
/// The flash holds something else than was written.
pub const VERIFY: u32 = 0x7174;

/// Errors after which nothing had been written.
#[must_use]
pub const fn untouched(error: u32) -> bool {
    matches!(error, REFUSED | BAD_DATA | WRONG_CHIP | NO_STAGE2)
}

pub const ARG_WORDS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Args {
    pub arm: u32,
    pub op: u32,
    pub addr: u32,
    pub len: u32,
    /// [`crc32`] of the data ([`OP_ERASE`]: 0).
    pub crc: u32,
}

impl Args {
    fn check(&self) -> u32 {
        [self.arm, self.op, self.addr, self.len, self.crc]
            .iter()
            .fold(0xFFFF_FFFF, |c, w| crc32_update(c, &w.to_le_bytes()))
            ^ 0xFFFF_FFFF
    }
    #[must_use]
    pub fn words(&self) -> [u32; ARG_WORDS] {
        [self.arm, self.op, self.addr, self.len, self.crc, self.check()]
    }
    /// `None` unless the words arrived whole.
    #[must_use]
    pub fn from_words(w: &[u32; ARG_WORDS]) -> Option<Self> {
        let a = Self { arm: w[0], op: w[1], addr: w[2], len: w[3], crc: w[4] };
        (a.check() == w[5]).then_some(a)
    }
    /// Whether `norwrite` may carry this out.
    #[must_use]
    pub const fn valid(&self) -> bool {
        let sectors = self.addr % SECTOR == 0 && self.len % SECTOR == 0;
        self.arm == ARM
            && self.len <= CHUNK
            && full_writable(self.addr, self.len)
            && match self.op {
                OP_WRITE | OP_ERASE => sectors,
                OP_BITS => self.len <= PAGE && self.addr % PAGE + self.len <= PAGE,
                _ => false,
            }
    }
    /// Whether `norwrite0` may carry this out.
    #[must_use]
    pub const fn valid0(&self) -> bool {
        self.arm == ARM0
            && self.addr == 0
            && self.len == SECTOR
            && (self.op == OP_WRITE || self.op == OP_RESTORE)
    }
    /// Whether `data` is what the host sent.
    #[must_use]
    pub fn data_ok(&self, data: &[u8]) -> bool {
        data.len() == self.len as usize && crc32(data) == self.crc
    }
}

/// Whether `norwrite0` accepts `data` as sector 0 for `op`: a stage 1, or
/// something with a head that is neither blank nor a stage 1.
#[must_use]
pub fn sector0_data_ok(op: u32, data: &[u8]) -> bool {
    let Some(rec) = data.get(..crate::bootrec::LEN) else { return false };
    match op {
        OP_WRITE => crate::bootrec::valid(rec),
        OP_RESTORE => rec.iter().any(|b| *b != rec[0]) && rec[2] != crate::bootrec::TYPE_512,
        _ => false,
    }
}

pub const REPORT_WORDS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub error: u32,
    pub addr: u32,
    pub len: u32,
    pub jedec: u32,
    /// [`crc32`] of the range as read back from the flash ([`OK`] only).
    pub crc: u32,
    pub erased: u32,
    pub programmed: u32,
}

impl Report {
    #[must_use]
    pub const fn words(&self) -> [u32; REPORT_WORDS] {
        [DONE, self.error, self.addr, self.len, self.jedec, self.crc, self.erased, self.programmed]
    }
    /// `None` until the writer has finished.
    #[must_use]
    pub const fn from_words(w: &[u32; REPORT_WORDS]) -> Option<Self> {
        if w[0] != DONE {
            return None;
        }
        Some(Self {
            error: w[1],
            addr: w[2],
            len: w[3],
            jedec: w[4],
            crc: w[5],
            erased: w[6],
            programmed: w[7],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writers_stay_in_their_ranges() {
        let a = Args { arm: ARM, op: OP_WRITE, addr: 0x1000, len: 0x1000, crc: 0 };
        assert!(a.valid() && !a.valid0());
        assert!(Args { addr: 0x7D_0000, len: CHUNK, op: OP_ERASE, ..a }.valid());
        assert!(Args { addr: 0x1FF0, len: 16, op: OP_BITS, ..a }.valid());
        for bad in [
            Args { addr: 0, ..a },
            Args { addr: 0x7E_0000, ..a },
            Args { addr: 0x7D_F000, len: 0x2000, ..a },
            Args { addr: 0x1100, ..a },
            Args { len: 0, ..a },
            Args { len: 0x800, ..a },
            Args { len: CHUNK + 0x1000, ..a },
            Args { addr: u32::MAX - 0xFFF, ..a },
            Args { op: OP_BITS, len: 0x200, ..a },
            Args { op: OP_BITS, addr: 0x1FF8, len: 16, ..a },
            Args { op: OP_RESTORE, ..a },
            Args { op: 0, ..a },
            Args { arm: ARM0, ..a },
            Args { arm: 0, ..a },
        ] {
            assert!(!bad.valid(), "{bad:x?}");
        }
        let z = Args { arm: ARM0, addr: 0, ..a };
        assert!(z.valid0() && !z.valid() && Args { op: OP_RESTORE, ..z }.valid0());
        for bad in [
            Args { addr: 0x1000, ..z },
            Args { len: 0x2000, ..z },
            Args { len: 0x200, ..z },
            Args { op: OP_ERASE, ..z },
            Args { arm: ARM, ..z },
        ] {
            assert!(!bad.valid0(), "{bad:x?}");
        }
    }

    #[test]
    fn damaged_arguments_are_noticed() {
        let a = Args { arm: ARM, op: OP_WRITE, addr: 0x1000, len: 0x1000, crc: crc32(&[7; 0x1000]) };
        assert_eq!(Args::from_words(&a.words()), Some(a));
        assert!(a.data_ok(&[7; 0x1000]) && !a.data_ok(&[7; 0xFFF]) && !a.data_ok(&[8; 0x1000]));
        for i in 0..ARG_WORDS * 32 {
            let mut w = a.words();
            w[i / 32] ^= 1 << (i % 32);
            assert_eq!(Args::from_words(&w), None, "bit {i}");
        }
        const { assert!(ARGS + 4 * ARG_WORDS as u32 <= REPORT) };
        const { assert!(REPORT + 4 * REPORT_WORDS as u32 <= BUF) };
        const { assert!(BUF + CHUNK <= crate::norread::BUF_END) };
    }

    #[test]
    fn sector0_takes_a_stage_1_or_the_original() {
        let mut s = [0u8; 0x1000];
        s[..0x200].copy_from_slice(&crate::bootrec::pack(&[1; 100]).unwrap());
        assert!(sector0_data_ok(OP_WRITE, &s) && !sector0_data_ok(OP_RESTORE, &s));
        s[..4].copy_from_slice(&[0x76, 0x22, 0x6F, 0x23]);
        assert!(!sector0_data_ok(OP_WRITE, &s) && sector0_data_ok(OP_RESTORE, &s));
        assert!(!sector0_data_ok(OP_RESTORE, &[0xFF; 0x1000]) && !sector0_data_ok(OP_RESTORE, &[]));
    }

    #[test]
    fn report_round_trip() {
        let r = Report { error: 1, addr: 2, len: 3, jedec: 4, crc: 5, erased: 6, programmed: 7 };
        assert_eq!(Report::from_words(&r.words()), Some(r));
        assert_eq!(Report::from_words(&[0; REPORT_WORDS]), None);
        assert!(untouched(REFUSED) && untouched(NO_STAGE2) && !untouched(VERIFY) && !untouched(FAILED));
    }
}
