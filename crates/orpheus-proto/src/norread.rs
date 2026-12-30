//! The contract between the backup reader (`fw/payloads/norread`) and the
//! host (`orpheus_host::rombackup`).
//!
//! The boot ROM's ADFU mode can write RAM, read RAM and jump; it cannot
//! read the NOR. The host loads the reader at [`LOAD`], writes [`Args`] and
//! jumps. The reader copies a piece of the NOR to RAM, writes a [`Report`]
//! and gives the player back to the ROM, whose RAM read fetches the piece.
//! The reader has no code that erases or programs.

/// Where the reader is loaded and entered.
pub const LOAD: u32 = crate::mem::YMON_PAYLOAD;
/// The argument words.
pub const ARGS: u32 = crate::mem::YMON_ARGS;
/// The report words.
pub const REPORT: u32 = ARGS + 0x40;
/// RAM the piece may use: above the reader's own, below the persistent area.
pub const BUF_START: u32 = 0x0012_2000;
pub const BUF_END: u32 = crate::mem::PERSIST_BASE;
/// Bytes per run.
pub const CHUNK: u32 = 0x1_0000;
/// First report word of a finished run.
pub const DONE: u32 = 0x4452_524E; // "NRRD"

/// `Report::error`: the piece was read.
pub const OK: u32 = 0;
/// The arguments were refused (nothing was read).
pub const REFUSED: u32 = 0xBAD;
/// The NOR did not answer.
pub const READ_FAILED: u32 = 0x7173;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Args {
    /// NOR address and length.
    pub addr: u32,
    pub len: u32,
    /// Where in RAM the piece goes.
    pub dst: u32,
}

impl Args {
    /// Whether the piece lies inside the chip and the buffer.
    #[must_use]
    pub const fn valid(&self) -> bool {
        let nor = crate::layout::NOR_SIZE;
        self.len != 0
            && self.len <= nor
            && self.addr <= nor - self.len
            && self.dst >= BUF_START
            && self.dst < BUF_END
            && self.len <= BUF_END - self.dst
    }
    #[must_use]
    pub const fn words(&self) -> [u32; 3] {
        [self.addr, self.len, self.dst]
    }
}

/// Number of report words.
pub const REPORT_WORDS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub error: u32,
    pub addr: u32,
    pub len: u32,
    pub jedec: u32,
    /// [`crate::hash::crc32`] of the piece as read from the NOR.
    pub crc: u32,
    /// The exception number the ROM ran the reader in (0: thread mode).
    pub ipsr: u32,
    /// The chip's status registers: 1 in bits 0–7, 2 in bits 8–15.
    pub status: u32,
}

impl Report {
    /// Whether the chip protects blocks against writing (BP0–BP2, TB, SEC in
    /// register 1, CMP in register 2; ZB25VQ64 data sheet, as W25Q64).
    #[must_use]
    pub const fn protected(&self) -> bool {
        self.status & 0x407C != 0
    }
    #[must_use]
    pub const fn words(&self) -> [u32; REPORT_WORDS] {
        [DONE, self.error, self.addr, self.len, self.jedec, self.crc, self.ipsr, self.status]
    }
    /// `None` until the reader has finished.
    #[must_use]
    pub const fn from_words(w: &[u32; REPORT_WORDS]) -> Option<Self> {
        if w[0] != DONE {
            return None;
        }
        Some(Self { error: w[1], addr: w[2], len: w[3], jedec: w[4], crc: w[5], ipsr: w[6], status: w[7] })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_stay_inside_the_chip_and_the_buffer() {
        let ok = Args { addr: 0x7F_0000, len: CHUNK, dst: BUF_START };
        assert!(ok.valid());
        for bad in [
            Args { len: 0, ..ok },
            Args { addr: 0x7F_0001, ..ok },
            Args { addr: u32::MAX, ..ok },
            Args { len: u32::MAX, ..ok },
            Args { dst: LOAD, ..ok },
            Args { dst: BUF_END - CHUNK + 1, ..ok },
            Args { dst: u32::MAX, ..ok },
        ] {
            assert!(!bad.valid(), "{bad:x?}");
        }
        const { assert!(REPORT + 4 * REPORT_WORDS as u32 <= 0x0012_0000) };
    }

    #[test]
    fn report_round_trip() {
        let r = Report { error: 0, addr: 1, len: 2, jedec: 3, crc: 4, ipsr: 5, status: 0x0200 };
        assert!(
            !r.protected()
                && Report { status: 4, ..r }.protected()
                && Report { status: 0x4000, ..r }.protected()
        );
        assert_eq!(Report::from_words(&r.words()), Some(r));
        assert_eq!(Report::from_words(&[0; REPORT_WORDS]), None);
    }
}
