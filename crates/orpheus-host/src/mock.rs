//! A simulated player behind the [`Transport`] trait: the boot ROM's ADFU
//! mode, ymon, the NOR payloads and the running firmware's developer
//! channel (INFO, REBOOT and the update), over a simulated 8 MiB NOR
//! (`orpheus_update::sim::SimNor`). The host tests run every flow against
//! it; the browser installer's demo mode and its Node test suite use it
//! through WebUSB's shape.
//!
//! Payloads are recognised by a tag at their start ([`TAG_YMON`] …), so the
//! tests and the demo can pass small stand-ins for the real images.
//!
//! What it checks (and counts in [`MockPlayer::violations`]): an erase or
//! program of sector 0 by anything but the sector-0 payload, anything at
//! `0x7E0000` and above, and the sector-0 payload outside sector 0.

use std::collections::VecDeque;

use anyhow::{Result, anyhow, bail};
use orpheus_proto::devchan::{Info, REBOOT_ADFU, REQ_INFO, REQ_REBOOT, REQ_TEST, REQ_UPDATE, VERSION};
use orpheus_proto::layout::{NOR_SIZE, SECTOR, full, full_writable};
use orpheus_proto::mem::{YMON_ARGS, YMON_BASE, YMON_PAYLOAD};
use orpheus_proto::slot::{HEADER_SIZE, SlotHeader};
use orpheus_proto::{bootrec, monitor, norread, norwrite, ramtest};
use orpheus_update::install::{Flash, Installer, Phase};
use orpheus_update::sim::SimNor;
use orpheus_update::wire::{self, State, Status};
use orpheus_update::{Error as UpdError, slots};

use crate::adfu::{
    SUB_ABORT, SUB_EXEC, SUB_EXEC_STATE, SUB_FAULT, SUB_JUMP, SUB_PING, SUB_READ, SUB_RESULT_DATA,
    SUB_RESULT_SIZE, SUB_WRITE,
};
use crate::bot::{CBW_LEN, CBW_SIG, CSW_SIG};
use crate::nor::BUF;
use crate::transport::{Control, Transport};

pub const TAG_YMON: &[u8] = b"MOCK-YMON";
/// This repository's monitor (`fw/payloads/monitor`).
pub const TAG_MONITOR: &[u8] = b"MOCK-MONITOR";
pub const TAG_NORDUMP: &[u8] = b"MOCK-NORDUMP";
pub const TAG_NORPROG: &[u8] = b"MOCK-NORPROG";
/// The boot-ROM reader ([`crate::rombackup`]).
pub const TAG_NORREAD: &[u8] = b"MOCK-NORREAD";
/// The boot-ROM writers ([`crate::romflash`]).
pub const TAG_NORWRITE: &[u8] = b"MOCK-NORWRITE.";
pub const TAG_NORWRITE0: &[u8] = b"MOCK-NORWRITE0";
/// The RAM tests ([`crate::ramtest`]).
pub const TAG_RAMTEST: &[u8] = b"MOCK-RAMTEST..";
pub const TAG_NORPROG0: &[u8] = b"MOCK-NORPROG0";

/// Stand-ins for the payload images.
#[must_use]
pub fn payload(tag: &[u8]) -> Vec<u8> {
    let mut v = tag.to_vec();
    v.resize(64, 0);
    v
}

/// A stage 1 and a stage 2 that pass every check, for the simulated chip.
#[must_use]
pub fn stage1() -> Vec<u8> {
    bootrec::pack(&[0x11; 300]).map(|r| r.to_vec()).unwrap_or_default()
}
#[must_use]
pub fn stage2() -> Vec<u8> {
    let mut s = orpheus_proto::layout::STAGE2_MAGIC.to_le_bytes().to_vec();
    s.resize(700, 0x5A);
    bootrec::seal_stage2(&s).map(|r| r.to_vec()).unwrap_or_default()
}

const RAM_BASE: u32 = 0x0010_0000;
const RAM_SIZE: usize = 0x4_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The boot ROM's ADFU mode (ymon when `ymon`).
    Adfu,
    /// Orpheus runs (the developer channel answers).
    Firmware,
    /// Nothing starts (no valid slot and no recovery: never expected).
    Dead,
}

pub struct MockPlayer {
    pub nor: SimNor,
    pub mode: Mode,
    pub ymon: bool,
    /// This repository's monitor runs.
    pub monitor: bool,
    /// A payload went back to the ROM: off the bus until it is followed.
    away: bool,
    ram: Vec<u8>,
    /// A bulk OUT CBW waiting for its data stage.
    pending: Option<([u8; 16], usize)>,
    replies: VecDeque<Vec<u8>>,
    result: Vec<u8>,
    exec_state: u32,
    /// Payload calls so far, and the one that fails (an unplugged cable).
    pub calls: usize,
    pub fail_call: Option<usize>,
    /// Flip a bit in the next `nordump` result (an unreliable read).
    pub flaky_read: bool,
    /// The ROM goes on when a payload returns to it.
    pub returns: bool,
    /// The flash chip's status registers, as the reader reports them.
    pub status: u32,
    /// Damage the next piece of data a boot-ROM writer gets.
    pub flaky_write: bool,
    /// Times the player left the bus and came back.
    pub reattached: usize,
    /// After this many returns one bit at the address changes.
    pub flip_after: Option<(usize, usize)>,
    /// Forbidden writes attempted (see the module documentation).
    pub violations: usize,
    /// Sector-0 writes by the sector-0 payload.
    pub sector0_writes: usize,
    /// The firmware's update over the developer channel.
    inst: Option<Installer>,
    commit: bool,
    upd_error: u8,
    clock: u64,
    /// The chunk of an update that it refuses, every time.
    pub refuse_chunk: Option<u16>,
    /// A byte of the image changes in the flash before it is read back.
    pub spoil_update: bool,
    /// What an update's chunk takes (ms). Not 0: the player of 2026-12-31,
    /// whose tasks get a turn only while the host pauses ([`Self::LOOP_MS`]
    /// at least); after [`Self::WATCHDOG_MS`] without one it restarts.
    pub chunk_ms: u64,
    /// The time and the chunks since the last turn, and the longest such
    /// stretch.
    held: (u64, u32),
    pub most_held: (u64, u32),
    /// It restarted by its watchdog: off the bus.
    gone: bool,
    /// The clock at the last start, for the uptime.
    booted_at: u64,
}

impl Default for MockPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl MockPlayer {
    /// The firmware's watchdog.
    pub const WATCHDOG_MS: u64 = 5_600;
    /// The USB loop's way round to where it waits, at the slow flash clock:
    /// four lines of code of 693 µs each.
    const LOOP_MS: u32 = 3;

    #[must_use]
    pub fn new() -> Self {
        Self {
            nor: SimNor::new(),
            mode: Mode::Adfu,
            ymon: false,
            monitor: false,
            away: false,
            ram: vec![0; RAM_SIZE],
            pending: None,
            replies: VecDeque::new(),
            result: Vec::new(),
            exec_state: 0,
            calls: 0,
            fail_call: None,
            flaky_read: false,
            returns: true,
            status: 0x0002, // as a stock player's (2026-12-30)
            flaky_write: false,
            reattached: 0,
            flip_after: None,
            violations: 0,
            sector0_writes: 0,
            inst: None,
            commit: false,
            upd_error: 0,
            clock: 0,
            refuse_chunk: None,
            spoil_update: false,
            chunk_ms: 0,
            held: (0, 0),
            most_held: (0, 0),
            gone: false,
            booted_at: 0,
        }
    }

    /// A player with the original firmware: scrambled data everywhere
    /// (`seed`), the boot record included, stage 2's sector erased, vendor
    /// data at the top (as a real one reads, 2026-12-30).
    #[must_use]
    pub fn stock(seed: u8) -> Self {
        let mut m = Self::new();
        let mut x = u32::from(seed) | 0x100;
        for b in &mut m.nor.data {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        // Erased stretches, as a real chip has.
        m.nor.data[0x76_2000..0x7E_0000].fill(0xFF);
        m.nor.data[..4].copy_from_slice(&[0x76, 0x22, 0x6F, 0x23]);
        m.nor.data[0x7E_0000..0x7E_0002].copy_from_slice(&[0xAA, 0x55]);
        m
    }

    /// Stage 2's choice on this chip, then that mode (a reset).
    pub fn boot(&mut self) {
        let pick = {
            let mut r = self.nor.reader();
            slots::stage2_pick(&mut r)
        };
        self.ymon = false;
        self.monitor = false;
        self.away = false;
        self.inst = None;
        self.gone = false;
        self.booted_at = self.clock;
        self.held = (0, 0);
        self.commit = false;
        self.mode = if pick.is_some() { Mode::Firmware } else { Mode::Adfu };
        if bootrec::valid(&self.nor.data) {
            let rec = self.nor.data[..bootrec::LEN].to_vec();
            self.stage1_ran(&rec);
        }
    }

    /// The slot stage 2 starts (index in `layout::SLOTS`).
    #[must_use]
    pub fn booted(&self) -> Option<usize> {
        let mut r = self.nor.reader();
        slots::stage2_pick(&mut r)
    }

    fn ram(&mut self, addr: u32, n: usize) -> Result<&mut [u8]> {
        let o = addr.checked_sub(RAM_BASE).ok_or_else(|| anyhow!("RAM address {addr:#x}"))? as usize;
        self.ram.get_mut(o..o + n).ok_or_else(|| anyhow!("RAM range {addr:#x}+{n:#x}"))
    }

    fn word(&mut self, addr: u32) -> u32 {
        self.ram(addr, 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn csw(status: u8) -> Vec<u8> {
        let mut c = vec![0u8; 13];
        c[..4].copy_from_slice(&CSW_SIG.to_le_bytes());
        c[12] = status;
        c
    }

    /// One ADFU/ymon command.
    fn command(&mut self, cdb: [u8; 16], out: &[u8]) {
        if cdb[0] == crate::adfu::CDB_RESET {
            self.boot();
            return;
        }
        let w = |o: usize| u32::from_le_bytes([cdb[o], cdb[o + 1], cdb[o + 2], cdb[o + 3]]);
        let (sub, len, addr) = (w(1), w(5) as usize, w(9));
        let (data, status) = match sub {
            SUB_PING if self.ymon => {
                let mut d = b"YMON".to_vec();
                d.resize(16, 0);
                (d, 0)
            }
            SUB_PING if self.monitor => {
                let w = [monitor::PING_MAGIC, monitor::VERSION, 0, 0];
                (w.iter().flat_map(|w| w.to_le_bytes()).collect(), 0)
            }
            SUB_PING => (Vec::new(), 1),
            SUB_WRITE if self.monitor && !monitor::writable(addr, out.len() as u32) => (Vec::new(), 1),
            SUB_WRITE => match self.ram(addr, out.len()) {
                Ok(s) => {
                    s.copy_from_slice(out);
                    (Vec::new(), 0)
                }
                Err(_) => (Vec::new(), 1),
            },
            SUB_READ => match self.ram(addr, len) {
                Ok(s) => (s.to_vec(), 0),
                Err(_) => (Vec::new(), 1),
            },
            monitor::SUB_RUN if self.monitor => {
                self.calls += 1;
                if self.fail_call == Some(self.calls) {
                    (Vec::new(), monitor::FAILED)
                } else {
                    self.start_payload();
                    // It came back to the monitor.
                    self.away = false;
                    (Vec::new(), monitor::OK)
                }
            }
            SUB_JUMP if self.monitor => (Vec::new(), monitor::UNKNOWN),
            SUB_JUMP => {
                if addr & !1 == monitor::BASE
                    && self.ram(monitor::BASE, TAG_MONITOR.len()).is_ok_and(|s| s == TAG_MONITOR)
                {
                    self.monitor = true;
                } else if addr & !1 == YMON_BASE
                    && self.ram(YMON_BASE, TAG_YMON.len()).is_ok_and(|s| s == TAG_YMON)
                {
                    self.ymon = true;
                } else if addr & !1 == norread::LOAD {
                    self.start_payload();
                }
                (Vec::new(), 0)
            }
            SUB_EXEC if self.ymon => {
                self.exec(addr & !1);
                (Vec::new(), 0)
            }
            SUB_EXEC_STATE if self.ymon => (self.exec_state.to_le_bytes().to_vec(), 0),
            SUB_RESULT_SIZE if self.ymon => ((self.result.len() as u32).to_le_bytes().to_vec(), 0),
            SUB_RESULT_DATA if self.ymon => (self.result.clone(), 0),
            SUB_FAULT if self.ymon => (vec![0; 32], 0),
            SUB_ABORT if self.ymon => (Vec::new(), 0),
            _ => (Vec::new(), 1),
        };
        if !data.is_empty() {
            self.replies.push_back(data);
        }
        self.replies.push_back(Self::csw(status));
    }

    /// Run what lies at the payloads' address.
    fn start_payload(&mut self) {
        let tag = self.ram(norwrite::LOAD, TAG_NORWRITE0.len()).map(|s| s.to_vec()).unwrap_or_default();
        self.away = true;
        if tag.starts_with(TAG_NORREAD) {
            self.rom_reader();
        } else if tag == TAG_NORWRITE {
            self.rom_writer(false);
        } else if tag == TAG_NORWRITE0 {
            self.rom_writer(true);
        } else if tag == TAG_RAMTEST {
            self.ram_test();
        }
    }

    /// What `fw/payloads/norread` does before it goes back to the ROM.
    fn rom_reader(&mut self) {
        let a = norread::Args {
            addr: self.word(norread::ARGS),
            len: self.word(norread::ARGS + 4),
            dst: self.word(norread::ARGS + 8),
        };
        let mut r = norread::Report {
            error: norread::REFUSED,
            addr: a.addr,
            len: a.len,
            jedec: crate::flows::JEDEC,
            crc: 0,
            ipsr: 0,
            status: self.status,
        };
        if a.valid() {
            let mut d = self.nor.data[a.addr as usize..(a.addr + a.len) as usize].to_vec();
            r.error = norread::OK;
            r.crc = orpheus_proto::hash::crc32(&d);
            if self.flaky_read {
                self.flaky_read = false;
                d[a.len as usize / 2] ^= 0x10;
            }
            if let Ok(s) = self.ram(a.dst, d.len()) {
                s.copy_from_slice(&d);
            }
        }
        let w: Vec<u8> = r.words().iter().flat_map(|w| w.to_le_bytes()).collect();
        if let Ok(s) = self.ram(norread::REPORT, w.len()) {
            s.copy_from_slice(&w);
        }
    }

    /// What the boot record `rec` leaves in RAM: its copy, stage 2, and
    /// stage 2's answer where there is one and no slot.
    fn stage1_ran(&mut self, rec: &[u8]) {
        let at = orpheus_proto::layout::dual::STAGE2 as usize;
        let s2 = self.nor.data[at..at + bootrec::STAGE2_LEN].to_vec();
        let mut copy = |at: u32, d: &[u8]| {
            if let Ok(s) = self.ram(at, d.len()) {
                s.copy_from_slice(d);
            }
        };
        copy(bootrec::RUN, rec);
        copy(orpheus_proto::layout::STAGE2_LOAD, &s2);
        if bootrec::stage2_ok(&s2) {
            copy(bootrec::RUN, &[0xFF; 128]);
            let d = orpheus_proto::boot::decide(0, |_, _| false);
            copy(0x13_7FF8, &[d.count, d.info].map(u32::to_le_bytes).concat());
        }
    }

    /// What `fw/payloads/ramtest` does on a player without a stage 2.
    fn ram_test(&mut self) {
        let copy = |m: &mut Self, at: u32, d: &[u8]| {
            if let Ok(s) = m.ram(at, d.len()) {
                s.copy_from_slice(d);
            }
        };
        if self.word(ramtest::ARGS + 4) == ramtest::OP_START {
            let rec = self.ram(ramtest::RECORD, bootrec::LEN).map(|s| s.to_vec()).unwrap_or_default();
            self.stage1_ran(&rec);
        } else if self.returns {
            self.away = false;
            let d = self.nor.data[..ramtest::PIECE as usize].to_vec();
            copy(self, ramtest::DATA, &d);
            let r = [ramtest::DONE, 0, 0, 0, norwrite::JEDEC, orpheus_proto::hash::crc32(&d)];
            let r: Vec<u8> = r.iter().flat_map(|w| w.to_le_bytes()).collect();
            copy(self, ramtest::REPORT, &r);
        } else {
            self.nor.dead = true; // the ROM hangs: nothing answers
        }
    }

    /// What `fw/payloads/norwrite` and `norwrite0` do before they go back to
    /// the ROM; the chip can lose power in every step (`nor.cut_after`).
    fn rom_writer(&mut self, zero: bool) {
        let mut words = [0u32; norwrite::ARG_WORDS];
        for (i, w) in words.iter_mut().enumerate() {
            *w = self.word(norwrite::ARGS + 4 * i as u32);
        }
        if let Ok(s) = self.ram(norwrite::ARGS, 4) {
            s.fill(0);
        }
        let mut r = norwrite::Report {
            error: norwrite::REFUSED,
            addr: 0,
            len: 0,
            jedec: norwrite::JEDEC,
            crc: 0,
            erased: 0,
            programmed: 0,
        };
        if let Some(a) = norwrite::Args::from_words(&words) {
            (r.addr, r.len) = (a.addr, a.len);
            r.error = self.rom_write(&a, zero, &mut r).err().unwrap_or(norwrite::OK);
        }
        if self.nor.dead {
            return; // no power: no report
        }
        let w: Vec<u8> = r.words().iter().flat_map(|w| w.to_le_bytes()).collect();
        if let Ok(s) = self.ram(norwrite::REPORT, w.len()) {
            s.copy_from_slice(&w);
        }
    }

    fn rom_write(
        &mut self,
        a: &norwrite::Args,
        zero: bool,
        r: &mut norwrite::Report,
    ) -> std::result::Result<(), u32> {
        if !(if zero { a.valid0() } else { a.valid() }) {
            return Err(norwrite::REFUSED);
        }
        let len = if a.op == norwrite::OP_ERASE { 0 } else { a.len as usize };
        let mut data = self.ram(norwrite::BUF, len).map_err(|_| norwrite::REFUSED)?.to_vec();
        if self.flaky_write && !data.is_empty() {
            self.flaky_write = false;
            data[len / 2] ^= 0x10;
        }
        if len > 0 && !a.data_ok(&data) || zero && !norwrite::sector0_data_ok(a.op, &data) {
            return Err(norwrite::BAD_DATA);
        }
        let s2 = orpheus_proto::layout::dual::STAGE2 as usize;
        if zero
            && a.op == norwrite::OP_WRITE
            && !bootrec::stage2_ok(&self.nor.data[s2..s2 + bootrec::STAGE2_LEN])
        {
            return Err(norwrite::NO_STAGE2);
        }
        let failed = |_| norwrite::FAILED;
        self.nor.sector0 = zero;
        let at = a.addr as usize;
        let done = if a.op == norwrite::OP_BITS {
            r.programmed += 1;
            self.nor.program(a.addr, &data).map_err(failed)
        } else {
            (0..a.len / SECTOR).try_for_each(|i| {
                let (sa, o) = (a.addr + i * SECTOR, (i * SECTOR) as usize);
                let blank = vec![0xFF; SECTOR as usize];
                let want = if len > 0 { &data[o..o + SECTOR as usize] } else { &blank[..] };
                let cur = &self.nor.data[sa as usize..(sa + SECTOR) as usize];
                if cur == want {
                    return Ok(());
                }
                if cur != blank {
                    self.nor.erase_sector(sa).map_err(failed)?;
                    r.erased += 1;
                }
                let mut pages: Vec<_> = want.chunks(256).enumerate().collect();
                if zero {
                    pages.reverse(); // the record's own page last
                }
                for (p, page) in pages {
                    if page.iter().any(|b| *b != 0xFF) {
                        self.nor.program(sa + p as u32 * 256, page).map_err(failed)?;
                        r.programmed += 1;
                    }
                }
                Ok(())
            })
        };
        self.nor.sector0 = false;
        self.violations += std::mem::take(&mut self.nor.forbidden);
        self.sector0_writes += usize::from(zero);
        done?;
        r.crc = orpheus_proto::hash::crc32(&self.nor.data[at..at + a.len as usize]);
        Ok(())
    }

    fn exec(&mut self, at: u32) {
        self.calls += 1;
        self.result.clear();
        if self.fail_call == Some(self.calls) {
            self.exec_state = 3; // faulted: the flow stops here
            return;
        }
        self.exec_state = 2;
        if at != YMON_PAYLOAD {
            self.exec_state = 3;
            return;
        }
        let tag = self.ram(YMON_PAYLOAD, 16).map(|s| s.to_vec()).unwrap_or_default();
        let a = [self.word(YMON_ARGS), self.word(YMON_ARGS + 4), self.word(YMON_ARGS + 8)];
        if tag.starts_with(TAG_NORDUMP) {
            let (addr, n) = (a[0] as usize, a[1] as usize);
            let mut d = self.nor.data.get(addr..addr + n).map(<[u8]>::to_vec).unwrap_or_default();
            if self.flaky_read && !d.is_empty() {
                self.flaky_read = false;
                d[n / 2] ^= 0x10;
            }
            self.result = d;
            if let Ok(s) = self.ram(YMON_ARGS + 12, 4) {
                s.copy_from_slice(&crate::flows::JEDEC.to_le_bytes());
            }
            return;
        }
        let sector0 = tag.starts_with(TAG_NORPROG0);
        let status: u32 = if sector0 || tag.starts_with(TAG_NORPROG) {
            let (op, addr, len) = (a[0], a[1], a[2]);
            let span = if op == 1 { SECTOR } else { len };
            let allowed = if sector0 { addr + span <= SECTOR } else { full_writable(addr, span) };
            if !allowed || op == 0 || op > 2 {
                self.violations += usize::from(op == 1 || op == 2);
                0xBAD
            } else if sector0 {
                self.sector0_writes += 1;
                let d = &mut self.nor.data;
                if op == 1 {
                    d[..SECTOR as usize].fill(0xFF);
                } else {
                    let src = self.ram[(BUF - RAM_BASE) as usize..(BUF - RAM_BASE) as usize + len as usize]
                        .to_vec();
                    for (i, b) in src.iter().enumerate() {
                        d[addr as usize + i] &= b;
                    }
                }
                0
            } else {
                let r = if op == 1 {
                    self.nor.erase_sector(addr)
                } else {
                    let src = self.ram[(BUF - RAM_BASE) as usize..(BUF - RAM_BASE) as usize + len as usize]
                        .to_vec();
                    self.nor.program(addr, &src)
                };
                if r.is_ok() { 0 } else { 0x7173 }
            }
        } else {
            0xFFFF
        };
        if self.nor.forbidden > 0 {
            self.violations += self.nor.forbidden;
            self.nor.forbidden = 0;
        }
        self.result = [status, 0, a[0], crate::flows::JEDEC].iter().flat_map(|w| w.to_le_bytes()).collect();
    }

    // -------------------------------------------------- the firmware side

    fn booted_build(&self) -> [u8; 16] {
        let Some(i) = self.booted() else { return [0; 16] };
        let b = orpheus_proto::layout::SLOTS[i] as usize;
        SlotHeader::from_bytes(&self.nor.data[b..b + HEADER_SIZE]).map(|h| h.build_id).unwrap_or([0; 16])
    }

    fn update_out(&mut self, op: u16, index: u16, data: &[u8]) -> bool {
        let r: Result<(), UpdError> = match op {
            wire::OP_BEGIN => (|| {
                if data.len() != wire::BEGIN_LEN {
                    return Err(UpdError::Short);
                }
                let booted = self.booted().map(|i| i as u8);
                let t = slots::choose(true, booted)?;
                let ofw = orpheus_update::ofw::HEADER_SIZE;
                let mut inst = Installer::new(&data[..ofw], &data[ofw..], t)?;
                inst.start(&mut self.nor)?;
                self.inst = Some(inst);
                self.commit = false;
                Ok(())
            })(),
            wire::OP_DATA if self.refuse_chunk == Some(index) => Err(UpdError::State),
            wire::OP_DATA => match self.inst.as_mut() {
                Some(i) => i.write(&mut self.nor, u32::from(index) * wire::CHUNK as u32, data),
                None => Err(UpdError::State),
            },
            wire::OP_COMMIT => match self.inst.as_ref() {
                Some(i) if i.phase() == Phase::Verifying => {
                    if self.spoil_update {
                        let at = orpheus_proto::layout::SLOTS[usize::from(i.target().index)] as usize;
                        self.nor.data[at + 0x1234] ^= 1;
                    }
                    self.commit = true;
                    Ok(())
                }
                _ => Err(UpdError::State),
            },
            wire::OP_ABORT => {
                self.inst = None;
                Ok(())
            }
            _ => Err(UpdError::State),
        };
        self.upd_error = r.err().map_or(0, |e| e as u8);
        r.is_ok()
    }

    /// The installer belongs to an update over USB: the player's own Update
    /// screen says "Another update is running".
    #[must_use]
    pub fn update_held(&self) -> bool {
        self.inst.is_some()
    }

    /// The firmware's background read-back (its USB supervisor).
    fn update_poll(&mut self) {
        let Some(inst) = self.inst.as_mut() else { return };
        if !self.commit {
            return;
        }
        let mut buf = [0u8; 4096];
        if inst.phase() == Phase::Verifying
            && let Err(e) = inst.verify_step(&mut self.nor, &mut buf)
        {
            self.upd_error = e as u8;
        }
        if inst.phase() == Phase::Commit
            && let Err(e) = inst.commit(&mut self.nor)
        {
            self.upd_error = e as u8;
        }
    }

    fn update_status(&self) -> Status {
        let mut s = Status {
            state: State::Idle,
            error: self.upd_error,
            slot: 0xFF,
            received: 0,
            verified: 0,
            image_len: 0,
        };
        if let Some(i) = &self.inst {
            s.state = match i.phase() {
                Phase::Ready | Phase::Writing => State::Writing,
                Phase::Verifying if self.commit => State::Verifying,
                Phase::Verifying => State::Writing,
                Phase::Commit => State::Committing,
                Phase::Done => State::Done,
                Phase::Failed(e) => {
                    s.error = e as u8;
                    State::Failed
                }
            };
            s.slot = i.target().index;
            s.received = i.received();
            s.verified = i.verified();
            s.image_len = i.image_len();
        } else if s.error != 0 {
            s.state = State::Failed;
        }
        s
    }
}

impl Transport for MockPlayer {
    async fn bulk_out(&mut self, data: &[u8], _timeout_ms: u32) -> Result<()> {
        if self.mode != Mode::Adfu || self.nor.dead {
            bail!("bulk OUT: no ADFU device");
        }
        if self.away {
            bail!("bulk OUT: the player left the bus");
        }
        if let Some((cdb, n)) = self.pending.take() {
            if data.len() != n {
                bail!("data stage {} bytes, CBW said {n}", data.len());
            }
            self.command(cdb, data);
            return Ok(());
        }
        if data.len() != CBW_LEN || data[..4] != CBW_SIG.to_le_bytes() {
            bail!("not a CBW");
        }
        let n = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        let mut cdb = [0u8; 16];
        cdb.copy_from_slice(&data[15..31]);
        if data[12] & 0x80 == 0 && n > 0 {
            self.pending = Some((cdb, n));
        } else {
            self.command(cdb, &[]);
        }
        Ok(())
    }

    async fn bulk_in(&mut self, len: usize, _timeout_ms: u32) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        // The device sends data and CSW as separate transfers, or together
        // when the data ends on a packet boundary.
        while let Some(front) = self.replies.front_mut() {
            let room = len - out.len();
            if room == 0 {
                break;
            }
            if front.len() <= room {
                let f = self.replies.pop_front().unwrap_or_default();
                let short = f.len() % 512 != 0;
                out.extend_from_slice(&f);
                if short {
                    break;
                }
            } else {
                out.extend(front.drain(..room));
                break;
            }
        }
        if out.is_empty() {
            bail!("bulk IN: nothing to send");
        }
        Ok(out)
    }

    fn packet_size(&self) -> usize {
        512
    }

    async fn control_in(&mut self, c: Control, len: u16, _timeout_ms: u32) -> Result<Vec<u8>> {
        if self.mode != Mode::Firmware {
            bail!("control IN: the developer channel is not running");
        }
        if self.gone {
            bail!("control IN {:#x}: Disconnected", c.request);
        }
        self.update_poll();
        let mut v = match c.request {
            REQ_INFO => Info {
                version: VERSION,
                layout: 2,
                build_id: self.booted_build(),
                uptime_ms: (self.clock - self.booted_at) as u32,
                ..Info::default()
            }
            .to_bytes()
            .to_vec(),
            REQ_UPDATE => self.update_status().to_bytes().to_vec(),
            REQ_TEST => b"mock".to_vec(),
            r => bail!("control IN {r:#x}: stalled"),
        };
        v.truncate(usize::from(len));
        Ok(v)
    }

    async fn control_out(&mut self, c: Control, data: &[u8], _timeout_ms: u32) -> Result<()> {
        if self.mode != Mode::Firmware {
            bail!("control OUT: the developer channel is not running");
        }
        if self.gone {
            bail!("control OUT {:#x}: Disconnected", c.request);
        }
        if c.request == REQ_UPDATE && c.value == wire::OP_DATA && self.chunk_ms > 0 {
            self.clock += self.chunk_ms;
            self.held = (self.held.0 + self.chunk_ms, self.held.1 + 1);
            self.most_held = (self.most_held.0.max(self.held.0), self.most_held.1.max(self.held.1));
            if self.held.0 >= Self::WATCHDOG_MS {
                self.inst = None;
                self.gone = true;
                bail!("control OUT {:#x}: Disconnected", c.request);
            }
        }
        match c.request {
            REQ_UPDATE => {
                if self.update_out(c.value, c.index, data) {
                    Ok(())
                } else {
                    bail!("control OUT UPDATE: stalled")
                }
            }
            REQ_REBOOT => {
                if c.value == REBOOT_ADFU {
                    self.mode = Mode::Adfu;
                    self.ymon = false;
                    self.monitor = false;
                } else {
                    self.boot();
                }
                Ok(())
            }
            REQ_TEST => Ok(()),
            r => bail!("control OUT {r:#x}: stalled"),
        }
    }

    async fn reattach(&mut self) -> Result<()> {
        self.replies.clear();
        self.pending = None;
        self.away = false;
        self.monitor = false;
        self.reattached += 1;
        if let Some((n, at)) = self.flip_after
            && n == self.reattached
        {
            self.nor.data[at] ^= 1;
        }
        if self.nor.dead {
            bail!("the player did not come back on USB");
        }
        Ok(())
    }

    async fn sleep_ms(&mut self, ms: u32) {
        self.clock += u64::from(ms);
        if ms > Self::LOOP_MS {
            self.held = (0, 0);
        }
        if self.mode == Mode::Firmware {
            self.update_poll();
        }
    }

    fn now_ms(&self) -> u64 {
        self.clock
    }
}

impl MockPlayer {
    /// The whole chip as a backup file would hold it.
    #[must_use]
    pub fn chip(&self) -> Vec<u8> {
        self.nor.data[..NOR_SIZE as usize].to_vec()
    }

    /// Install a slot image directly (test set-up), with both boot stages.
    pub fn with_orpheus(mut self, image: &[u8]) -> Self {
        self.nor.load(full::SLOT_A, image);
        let s2 = orpheus_proto::layout::dual::STAGE2 as usize;
        self.nor.data[s2..s2 + bootrec::STAGE2_LEN].copy_from_slice(&stage2());
        self.nor.data[..bootrec::LEN].copy_from_slice(&stage1());
        self.boot();
        self
    }
}
