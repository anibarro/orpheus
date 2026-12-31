//! The contract of `fw/payloads/ramtest` (host: `orpheus_host::ramtest`):
//! two tests on a player that write nothing to its flash.
//!
//! * [`OP_START`]: put the core in the state of a cold boot and start the
//!   boot record at [`RECORD`], the very bytes meant for NOR sector 0. With
//!   no stage 2 in the flash it must end in USB recovery.
//! * [`OP_RETURN`]: read a piece of the NOR and return to the ROM instead
//!   of restarting it. If the ROM goes on, a web page can keep its
//!   connection to the player.

pub use crate::norwrite::{ARGS, LOAD, REPORT};

/// The boot record.
pub const RECORD: u32 = crate::norwrite::BUF;
/// Where [`OP_RETURN`] puts NOR `0..PIECE`.
pub const DATA: u32 = RECORD + 0x1000;
pub const PIECE: u32 = 0x1000;

/// First argument word; cleared by the payload.
pub const ARM: u32 = crate::magic(b"RTST");
pub const DONE: u32 = crate::magic(b"RTOK");
pub const OP_START: u32 = 1;
pub const OP_RETURN: u32 = 2;

/// `[DONE, IPSR, LR at entry, SP at entry, JEDEC id, CRC-32 of the piece]`.
pub const REPORT_WORDS: usize = 6;
