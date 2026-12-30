//! The contract of `fw/payloads/monitor` (host: `orpheus_host::adfu`,
//! `rombackup`): a small program in the player's RAM that takes the USB
//! link over from the boot ROM and keeps it.
//!
//! A payload the ROM starts can only end by entering the ROM anew
//! (measured 2026-12-30: the ROM does not go on when it is returned to),
//! and then the player leaves the bus. A desktop program follows it; a web
//! page loses its permission for a device without a serial number. The
//! monitor calls the payload instead, and the connection stays.
//!
//! It speaks the ROM's own framing (CBW, data, CSW; the CDB is `0xCD`, then
//! sub-command, length and address as LE32). It has no flash code, and
//! writes, reads and starts nothing outside the places the payloads use.

use crate::mem::{PERSIST_BASE, SRAM0_BASE, SRAM0_END};

/// Where it is loaded and entered; it owns `BASE..END` (image, data, stack).
pub const BASE: u32 = crate::mem::YMON_BASE;
pub const END: u32 = crate::mem::YMON_END;
/// Its image ends below this.
pub const LOAD_END: u32 = BASE + 0x1000;

/// Words a payload finds when the monitor runs it: [`HOOK_MAGIC`], the
/// address to go to at its end, then the monitor's own. The host clears the
/// first before it lets the ROM start a payload directly.
pub const HOOK: u32 = END - 0x20;
pub const HOOK_MAGIC: u32 = crate::magic(b"OMRT");

/// First word of the [`SUB_PING`] answer, then [`VERSION`], then the fault
/// status register and address of the last payload that faulted.
pub const PING_MAGIC: u32 = crate::magic(b"OMON");
pub const VERSION: u32 = 1;
pub const PING_LEN: u32 = 16;

pub const SUB_WRITE: u32 = 0x13;
pub const SUB_READ: u32 = 0x93;
/// Run the payload at [`ENTRY`]; the status arrives when it has ended:
/// [`FAILED`] if it faulted.
pub const SUB_RUN: u32 = 0x31;
pub const SUB_PING: u32 = 0x7E;
/// CDB byte 0: the commands above; restart the player.
pub const CDB_CMD: u8 = 0xCD;
pub const CDB_RESET: u8 = 0xB0;

pub const OK: u8 = 0;
pub const FAILED: u8 = 1;
pub const UNKNOWN: u8 = 2;

/// The only place a payload is started from.
pub const ENTRY: u32 = crate::norread::LOAD;
/// Most bytes per command.
pub const MOST: u32 = 0x1_0000;

pub const CBW_LEN: usize = 31;
pub const CSW_LEN: usize = 13;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Ping,
    Write {
        addr: u32,
    },
    Read {
        addr: u32,
    },
    Run,
    Reset,
    /// Refused, with this status.
    No(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub cmd: Cmd,
    pub tag: u32,
    /// Length of the data stage the host has announced, and its direction.
    pub data: u32,
    pub to_host: bool,
}

const fn inside(addr: u32, len: u32, from: u32, to: u32) -> bool {
    addr >= from && addr < to && len <= to - addr
}

/// Whether the host may write here: SRAM0 without the monitor itself and
/// the persistent area.
#[must_use]
pub const fn writable(addr: u32, len: u32) -> bool {
    len != 0 && len <= MOST && (inside(addr, len, SRAM0_BASE, BASE) || inside(addr, len, END, PERSIST_BASE))
}

/// Whether the host may read here: SRAM0.
#[must_use]
pub const fn readable(addr: u32, len: u32) -> bool {
    len != 0 && len <= MOST && inside(addr, len, SRAM0_BASE, SRAM0_END)
}

/// Read a command block wrapper; `None` if it is none.
#[must_use]
pub fn parse(b: &[u8]) -> Option<Request> {
    let b: &[u8; CBW_LEN] = b.try_into().ok()?;
    let w = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    if w(0) != crate::magic(b"USBC") {
        return None;
    }
    let (data, to_host) = (w(8), b[12] & 0x80 != 0);
    let (sub, len, addr) = (w(16), w(20), w(24));
    // The announced data stage must be the command's own.
    let fits = |want: u32, to: bool| data == want && (want == 0 || to_host == to);
    let cmd = match (b[15], sub) {
        (CDB_RESET, _) => Cmd::Reset,
        (CDB_CMD, SUB_PING) if fits(PING_LEN, true) => Cmd::Ping,
        (CDB_CMD, SUB_WRITE) if fits(len, false) && writable(addr, len) => Cmd::Write { addr },
        (CDB_CMD, SUB_READ) if fits(len, true) && readable(addr, len) => Cmd::Read { addr },
        (CDB_CMD, SUB_RUN) if fits(0, false) && addr & !1 == ENTRY => Cmd::Run,
        (CDB_CMD, SUB_PING | SUB_WRITE | SUB_READ | SUB_RUN) => Cmd::No(FAILED),
        _ => Cmd::No(UNKNOWN),
    };
    Some(Request { cmd, tag: w(4), data, to_host })
}

/// The status wrapper that ends a command.
#[must_use]
pub fn csw(tag: u32, status: u8) -> [u8; CSW_LEN] {
    let (s, t) = (*b"USBS", tag.to_le_bytes());
    [s[0], s[1], s[2], s[3], t[0], t[1], t[2], t[3], 0, 0, 0, 0, status]
}

/// What to do with a request on the control pipe. The device stays as the
/// ROM configured it; only what a host may ask of a running connection is
/// answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// Accept; start the data toggles of these endpoints again.
    Toggles {
        ep_in: bool,
        ep_out: bool,
    },
    /// Send two zero bytes (GET_STATUS).
    Zeros,
    Refuse,
}

/// The ROM's bulk endpoints.
pub const EP_IN: u8 = 0x81;
pub const EP_OUT: u8 = 0x02;

#[must_use]
pub fn control(s: &[u8; 8]) -> Control {
    let (value, index, len) = (
        u16::from_le_bytes([s[2], s[3]]),
        u16::from_le_bytes([s[4], s[5]]),
        u16::from_le_bytes([s[6], s[7]]),
    );
    match (s[0], s[1]) {
        // CLEAR_FEATURE(ENDPOINT_HALT)
        (0x02, 1) if value == 0 && len == 0 && index == u16::from(EP_IN) => {
            Control::Toggles { ep_in: true, ep_out: false }
        }
        (0x02, 1) if value == 0 && len == 0 && index == u16::from(EP_OUT) => {
            Control::Toggles { ep_in: false, ep_out: true }
        }
        // SET_CONFIGURATION(1), SET_INTERFACE(0, 0)
        (0x00, 9) if value == 1 && len == 0 => Control::Toggles { ep_in: true, ep_out: true },
        (0x01, 11) if value == 0 && index == 0 && len == 0 => Control::Toggles { ep_in: true, ep_out: true },
        (0x80..=0x82, 0) if len == 2 => Control::Zeros,
        _ => Control::Refuse,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{norread, norwrite};

    fn cbw(cdb0: u8, sub: u32, len: u32, addr: u32, data: u32, to_host: bool) -> [u8; CBW_LEN] {
        let mut b = [0; CBW_LEN];
        b[..4].copy_from_slice(b"USBC");
        b[4..8].copy_from_slice(&7u32.to_le_bytes());
        b[8..12].copy_from_slice(&data.to_le_bytes());
        b[12] = u8::from(to_host) << 7;
        b[14] = 16;
        b[15] = cdb0;
        b[16..20].copy_from_slice(&sub.to_le_bytes());
        b[20..24].copy_from_slice(&len.to_le_bytes());
        b[24..28].copy_from_slice(&addr.to_le_bytes());
        b
    }

    #[test]
    fn commands_and_refusals() {
        let cmd = |sub, len, addr, data, to| parse(&cbw(CDB_CMD, sub, len, addr, data, to)).unwrap().cmd;
        assert_eq!(cmd(SUB_PING, 16, 0, 16, true), Cmd::Ping);
        assert_eq!(cmd(SUB_WRITE, 512, norwrite::BUF, 512, false), Cmd::Write { addr: norwrite::BUF });
        assert_eq!(cmd(SUB_READ, MOST, norwrite::BUF, MOST, true), Cmd::Read { addr: norwrite::BUF });
        assert_eq!(cmd(SUB_RUN, 0, ENTRY | 1, 0, false), Cmd::Run);
        assert_eq!(parse(&cbw(CDB_RESET, 0, 0, 0, 0, false)).unwrap().cmd, Cmd::Reset);
        for no in [
            cmd(SUB_PING, 16, 0, 0, false),
            cmd(SUB_WRITE, 512, norwrite::BUF, 511, false),
            cmd(SUB_WRITE, 512, norwrite::BUF, 512, true),
            cmd(SUB_WRITE, 0, norwrite::BUF, 0, false),
            cmd(SUB_WRITE, 4, 0xC00A_0000, 4, false),
            cmd(SUB_READ, 4, 0, 4, true),
            cmd(SUB_READ, u32::MAX, norwrite::BUF, u32::MAX, true),
            cmd(SUB_RUN, 0, BASE, 0, false),
        ] {
            assert_eq!(no, Cmd::No(FAILED));
        }
        // The ROM's jump, ymon's commands: not this program's.
        assert_eq!(cmd(0x20, 0, ENTRY, 0, false), Cmd::No(UNKNOWN));
        assert_eq!(cmd(0x21, 0, ENTRY, 0, false), Cmd::No(UNKNOWN));
        let good = cbw(CDB_CMD, SUB_PING, 16, 0, 16, true);
        assert!(parse(&good[..30]).is_none() && parse(&[0; CBW_LEN]).is_none());
        assert_eq!(csw(7, 1), *b"USBS\x07\0\0\0\0\0\0\0\x01");
    }

    #[test]
    fn its_own_memory_is_not_written() {
        for (a, n, ok) in [
            (SRAM0_BASE, 4, true),
            (BASE - 4, 4, true),
            (BASE - 4, 5, false),
            (BASE, 4, false),
            (HOOK, 4, false),
            (END - 1, 2, false),
            (END, 4, true),
            (PERSIST_BASE - 4, 4, true),
            (PERSIST_BASE - 4, 8, false),
            (u32::MAX, 4, false),
            (SRAM0_BASE - 1, 4, false),
        ] {
            assert_eq!(writable(a, n), ok, "{a:#x}+{n}");
        }
        assert!(readable(HOOK, 4) && !readable(SRAM0_END - 4, 8));
        // Everything the host loads for a payload is outside it.
        const {
            assert!(END <= norread::LOAD && writable(norwrite::BUF, norwrite::CHUNK));
            assert!(writable(norread::LOAD, norwrite::LOAD_END - norread::LOAD));
        }
    }

    #[test]
    fn control_requests() {
        let c = |a: [u8; 8]| control(&a);
        assert_eq!(c([2, 1, 0, 0, 0x81, 0, 0, 0]), Control::Toggles { ep_in: true, ep_out: false });
        assert_eq!(c([2, 1, 0, 0, 2, 0, 0, 0]), Control::Toggles { ep_in: false, ep_out: true });
        assert_eq!(c([0, 9, 1, 0, 0, 0, 0, 0]), Control::Toggles { ep_in: true, ep_out: true });
        assert_eq!(c([1, 11, 0, 0, 0, 0, 0, 0]), Control::Toggles { ep_in: true, ep_out: true });
        assert_eq!(c([0x80, 0, 0, 0, 0, 0, 2, 0]), Control::Zeros);
        for no in [[0x80, 6, 0, 1, 0, 0, 18, 0], [0, 5, 9, 0, 0, 0, 0, 0], [2, 1, 0, 0, 1, 0, 0, 0]] {
            assert_eq!(c(no), Control::Refuse);
        }
    }
}
