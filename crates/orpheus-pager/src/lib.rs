//! Demand-pager policy for the ATJ2157 (docs/plan/02-architecture.md §3).
//!
//! The SoC has 320 KiB of RAM and a SPI NOR that is not memory-mapped. Code
//! and constants that do not fit the resident image live in a NOR page store
//! and are fetched on demand, one 1 KiB *line* per MemManage fault:
//!
//! * SRAM2 and SRAM3 (32 KiB each) ignore address bits above bit 14, so each
//!   appears 32 times in its 1 MiB window. `xtask pagelink` gives every 8 KiB
//!   page of paged code or rodata its own alias ([`code_page_va`],
//!   [`ro_page_va`]); the alias decides the physical 8 KiB *slot*.
//! * MPU region 0 denies both windows; region 7 grants SRAM3's RAM half
//!   (`0x304000–0x307FFF`, [`mpu::RAM_REGION`]). Pool regions 1–6 each map
//!   one page with only its loaded lines enabled (sub-region disable bits).
//! * Cold code may live in the rodata window too ([`PagerCore::init_with`]:
//!   the last rodata pages are executable). It shares the two SRAM3 slots
//!   with the constants, so an instruction there can need a data line that
//!   physically holds the instruction itself; the handler then runs that
//!   instruction from a trampoline ([`bounce`], [`Action::Load`]'s
//!   `bounce`) instead of giving up.
//! * Code banks ([`PagerCore::set_banks`], 02 §3.7): the end of the code
//!   window is shared by up to [`MAX_BANKS`] groups of code. Each is linked
//!   at addresses of its own above the windows ([`FAR`]), where nothing is
//!   ever mapped, so every call from outside and every function pointer
//!   faults there; [`PagerCore::jump`] makes the bank current and sends the
//!   call to the window, and brings the bank of before back when it returns.
//! * A physical line keeps the data of the last page loaded into it even
//!   when that page's region is reused, so a page coming back gets its intact
//!   lines without a NOR read.
//!
//! This crate is the policy only: [`PagerCore`] turns a fault address into
//! an [`Action`] that the resident MemManage handler carries out (MPU writes,
//! one NOR read). It is allocation-free, panic-free by construction (all
//! table indices are masked or checked), has no recursion and no
//! formatting, so it can run inside the fault handler; the same code runs on
//! the host against a simulated MPU ([`sim`], feature `sim`).
//!
//! The algorithm follows the pager proven on this hardware by the Rockbox
//! port (`pager-atj2157.c`): region allocation by least-recent fault, never
//! evicting the region that holds the faulting PC, line reuse across region
//! reuse, and the *straddle* rule (an access that crosses into the next line
//! reports its first address; when that line is already mapped the fault
//! belongs to the next line). Deliberate differences, each covered by tests:
//!
//! * six pool regions instead of seven (region 7 is the stack guard);
//! * a straddle out of the last line of a page continues into line 0 of the
//!   next page when that page is VA-contiguous (code: always; rodata: the
//!   second page of a 16 KiB group), instead of being fatal: pagelink lets
//!   code sections cross page boundaries;
//! * rodata addresses in the upper 16 KiB of an alias block (physically the
//!   SRAM3 RAM half) are fatal instead of being mapped onto the wrong slot;
//! * a load that would take the physical line holding the faulting
//!   instruction is fatal ([`Fatal::LineConflict`]) instead of livelocking,
//!   unless the instruction is in the rodata window (cold code), where it is
//!   bounced through a trampoline;
//! * pool regions are read-only Normal memory (writes into a paged area
//!   fault; unaligned reads are architecturally defined), see [`mpu`].

#![no_std]
#![forbid(unsafe_code)]

pub mod bounce;
pub mod bus;
pub mod overlay;
#[cfg(feature = "sim")]
pub mod sim;

/// Page size: one MPU pool region.
pub const PAGE_SIZE: u32 = 0x2000;
/// Line size: one MPU sub-region, the unit of a NOR read.
pub const LINE_SIZE: u32 = 0x400;
/// Lines per page.
pub const LINES_PER_PAGE: u32 = 8;

/// Code window (SRAM2 aliases). Code page `p` is at `CODE_WIN + p * 8 KiB`.
pub const CODE_WIN: u32 = 0x0020_0000;
pub const CODE_WIN_END: u32 = 0x0030_0000;
/// Rodata window: the low half of every SRAM3 alias block (the high half
/// is SRAM3's RAM half, granted as plain RAM at its first alias only).
/// Until PG-2 (2026-11-27) the first 256 KiB were plain RAM and the window
/// began at `0x340000` (48 pages).
pub const RO_WIN: u32 = 0x0030_0000;
pub const RO_WIN_END: u32 = 0x0040_0000;
/// Physical slots: SRAM2 holds four code slots, SRAM3's low half two rodata
/// slots.
pub const CODE_SLOTS: u32 = 4;
pub const RO_SLOTS: u32 = 2;
/// Base of the physical slots in the CPU address space (the first alias).
pub const SRAM2_BASE: u32 = 0x0020_0000;
pub const SRAM3_BASE: u32 = 0x0030_0000;
/// Largest page counts the windows can address.
pub const MAX_CODE_PAGES: u32 = 128;
pub const MAX_RO_PAGES: u32 = 64;
/// A rodata group: two VA-contiguous pages at the start of a 32 KiB alias
/// block. Code pages are VA-contiguous over the whole code window.
pub const RO_GROUP_SIZE: u32 = 0x4000;
pub const ALIAS_BLOCK: u32 = 0x8000;

/// Link addresses of banked code (02 §3.7): bank `b` is linked at
/// [`bank_va`]`(b)` and runs in the bank window. Nothing is mapped here, ever.
pub const FAR: u32 = 0x0040_0000;
pub const FAR_END: u32 = 0x0080_0000;
/// Link address space of one bank: the largest bank window.
pub const BANK_STRIDE: u32 = 0x4_0000;
/// Largest window (128 KiB): the profiler's fault entry has 16 bits of a
/// bank's halfword (`orpheus_proto::prof`).
pub const MAX_BANK_PAGES: u32 = 16;
/// The last stride holds the return gates ([`GATE`]).
pub const MAX_BANKS: usize = ((FAR_END - FAR) / BANK_STRIDE) as usize - 1;
/// Return gates: a call that changed the bank returns to `GATE + 4 * n`,
/// `n` its place on the stack of such calls; branching there faults, and
/// the pager brings the caller's bank back ([`PagerCore::jump`]).
pub const GATE: u32 = FAR_END - BANK_STRIDE;
/// Nested calls that change the bank. `xtask stack --check` computes the
/// deepest chain of the image and fails when it does not fit; one more at
/// run time is [`Fatal::BankDepth`].
pub const BANK_DEPTH: usize = 16;

/// Link address of the first byte of bank `b` (`b < MAX_BANKS`).
#[must_use]
pub const fn bank_va(b: u32) -> u32 {
    FAR + b * BANK_STRIDE
}

/// Where the code banks run and how large they are (from the slot header).
/// In the page store they follow the rodata pages, bank after bank.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Banks {
    /// First code page of the window (a multiple of 4, so that a page's
    /// slot is the same at its link address) and its length in pages; 0
    /// pages: no banks.
    pub first: u8,
    pub pages: u8,
    /// Pages of each bank (0: no such bank).
    pub size: [u8; MAX_BANKS],
}

impl Banks {
    /// Whether the pager can use this map with `ncode` common code pages.
    #[must_use]
    pub fn valid(&self, ncode: u32) -> bool {
        let (first, pages) = (u32::from(self.first), u32::from(self.pages));
        pages == 0
            || (first.is_multiple_of(CODE_SLOTS)
                && ncode <= first
                && pages <= MAX_BANK_PAGES
                && first + pages <= MAX_CODE_PAGES
                && self.size.iter().all(|&s| s <= self.pages))
    }

    /// Pages of all banks in the page store.
    #[must_use]
    pub fn total(&self) -> u32 {
        if self.pages == 0 { 0 } else { self.size.iter().map(|&s| u32::from(s)).sum() }
    }
}

/// The bank window and the bank in it, in one word, for whoever has to name
/// a run address: the fault record and the PC sampler read it without the
/// pager's tables ([`PagerCore::link_map`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkMap(pub u32);

impl LinkMap {
    /// The link address of a run address: that of the current bank in the
    /// bank window, else `addr` itself.
    #[must_use]
    pub const fn link(self, addr: u32) -> u32 {
        let (first, pages, by) = (self.0 & 0xFF, (self.0 >> 8) & 0xFF, self.0 >> 16);
        if addr.wrapping_sub(code_page_va(first)) < pages * PAGE_SIZE { addr + by * PAGE_SIZE } else { addr }
    }
}

/// MPU pool regions used by the pager (`FIRST_POOL_REGION ..`).
pub const POOL_REGIONS: usize = 6;
pub const FIRST_POOL_REGION: u8 = 1;
/// The MPU region [`PagerCore::lend_region`] gives away: the last pool
/// region, so that the pager's tables need no change of order.
pub const LENT_REGION: u8 = FIRST_POOL_REGION + POOL_REGIONS as u8 - 1;
/// Physical slots tracked (four code, two rodata).
const SLOTS: usize = (CODE_SLOTS + RO_SLOTS) as usize;
const LINES: usize = SLOTS * LINES_PER_PAGE as usize;

/// Virtual address of code page `p` (`p < MAX_CODE_PAGES`).
#[must_use]
pub const fn code_page_va(p: u32) -> u32 {
    CODE_WIN + (p >> 2) * ALIAS_BLOCK + (p & 3) * PAGE_SIZE
}

/// Virtual address of rodata page `q` (`q < MAX_RO_PAGES`).
#[must_use]
pub const fn ro_page_va(q: u32) -> u32 {
    RO_WIN + (q >> 1) * ALIAS_BLOCK + (q & 1) * PAGE_SIZE
}

/// A page as the pager names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Page {
    Code(u16),
    Rodata(u16),
    /// A page of a code bank: `(bank, page in the bank)`.
    Bank(u8, u8),
}

impl Page {
    /// The page *linked* at `addr`, if `addr` lies in a page alias or in a
    /// bank's link addresses (whether or not the page exists in the current
    /// store). What an address in the bank window means at run time depends
    /// on the current bank: [`PagerCore::page_at`].
    #[must_use]
    pub const fn of(addr: u32) -> Option<Self> {
        if addr >= FAR && addr < GATE {
            let off = addr - FAR;
            Some(Self::Bank((off / BANK_STRIDE) as u8, (off % BANK_STRIDE / PAGE_SIZE) as u8))
        } else {
            Self::in_window(addr)
        }
    }

    /// As [`of`](Self::of), the code and the rodata window only.
    const fn in_window(addr: u32) -> Option<Self> {
        if addr >= CODE_WIN && addr < CODE_WIN_END {
            Some(Self::Code(((addr - CODE_WIN) / PAGE_SIZE) as u16))
        } else if addr >= RO_WIN && addr < RO_WIN_END {
            let off = addr - RO_WIN;
            if off & RO_GROUP_SIZE != 0 {
                // Upper half of an alias block: SRAM3's RAM half, not a page.
                return None;
            }
            Some(Self::Rodata((((off >> 15) << 1) | ((off >> 13) & 1)) as u16))
        } else {
            None
        }
    }

    /// Link address of the page: where it runs too, but for a bank's (the
    /// bank window).
    #[must_use]
    pub const fn va(self) -> u32 {
        match self {
            Self::Bank(b, p) => bank_va(b as u32) + p as u32 * PAGE_SIZE,
            Self::Code(p) => code_page_va(p as u32),
            Self::Rodata(q) => ro_page_va(q as u32),
        }
    }

    /// Index of the page in the page store, given the number of code and
    /// rodata pages and the banks (code pages first, then rodata pages, then
    /// the banks).
    #[must_use]
    pub fn store_index(self, ncode: u32, nro: u32, banks: &Banks) -> u32 {
        match self {
            Self::Code(p) => u32::from(p),
            Self::Rodata(q) => ncode + u32::from(q),
            Self::Bank(b, p) => {
                let before: u32 = banks.size.iter().take(usize::from(b)).map(|&s| u32::from(s)).sum();
                ncode + nro + before + u32::from(p)
            }
        }
    }

    /// Physical slot index: 0–3 code (SRAM2), 4–5 rodata (SRAM3).
    #[must_use]
    pub const fn slot(self) -> u32 {
        match self {
            Self::Code(p) => (p as u32) & 3,
            Self::Bank(_, p) => (p as u32) & 3,
            Self::Rodata(q) => CODE_SLOTS + ((q as u32) & 1),
        }
    }

    /// CPU address of the start of the page's physical slot.
    #[must_use]
    pub const fn phys(self) -> u32 {
        match self {
            Self::Code(p) => SRAM2_BASE + ((p as u32) & 3) * PAGE_SIZE,
            Self::Bank(_, p) => SRAM2_BASE + ((p as u32) & 3) * PAGE_SIZE,
            Self::Rodata(q) => SRAM3_BASE + ((q as u32) & 1) * PAGE_SIZE,
        }
    }

    const fn id(self) -> u16 {
        match self {
            Self::Code(p) => p,
            Self::Rodata(q) => RO_TAG | q,
            Self::Bank(b, p) => BANK_TAG | (b as u16) << 5 | (p as u16 & 31),
        }
    }

    const fn from_id(id: u16) -> Self {
        if id & BANK_TAG != 0 {
            Self::Bank((id >> 5) as u8 & 15, id as u8 & 31)
        } else if id & RO_TAG != 0 {
            Self::Rodata(id & !RO_TAG)
        } else {
            Self::Code(id)
        }
    }
}

/// MPU register words (ARMv7-M PMSA).
pub mod mpu {
    /// `MPU_CTRL`: enable, default map for privileged accesses.
    pub const CTRL_ON: u32 = 0b101;
    pub const CTRL_OFF: u32 = 0;
    /// `CFSR.IACCVIOL`: an instruction fetch.
    pub const CFSR_IACCVIOL: u32 = 1;
    /// `CFSR.MMARVALID`: `MMFAR` holds the data address of the fault.
    pub const CFSR_MMARVALID: u32 = 1 << 7;
    /// Access permission: no access.
    pub const AP_NONE: u32 = 0b000;
    /// Access permission: read-only, privileged and unprivileged.
    pub const AP_RO: u32 = 0b110;
    /// Memory attributes of the pool regions: Normal, write-through
    /// (TEX=000, C=1, B=0), the same type the default memory map gives this
    /// address range. The Rockbox port used TEX/C/B = 0 (strongly ordered),
    /// where unaligned accesses are not architecturally defined.
    pub const POOL_ATTR: u32 = 1 << 17;

    /// Access permission: read/write, privileged and unprivileged.
    pub const AP_RW: u32 = 0b011;

    /// Region 0: deny the code and rodata windows and the banks' link
    /// addresses, `0x200000–0x7FFFFF`: 8 MiB from 0 with the first two
    /// 1 MiB sub-regions (ROM, SRAM0/1) disabled. Until PG-4 it was 2 MiB at
    /// `0x200000` (there is nothing at `0x400000` and above; reads returned
    /// garbage, now they fault). Until PG-2 its sub-region 4 (`0x300000–0x33FFFF`) was
    /// disabled so that SRAM3 was plain RAM there, which cost 16 rodata
    /// pages of the window; SRAM3's RAM half is now granted by
    /// [`RAM_REGION`] alone.
    pub const DENY_REGION: u8 = 0;
    pub const DENY_RBAR: u32 = 0;
    pub const DENY_RASR: u32 = rasr(23, AP_NONE, 0, true, 0b11);

    /// Region 7 (highest precedence): SRAM3's RAM half at its first alias,
    /// `0x304000–0x307FFF` (PCM ring, profiler block, shared flags), plain
    /// read/write memory, execute-never. No page alias lies in it (pages
    /// use the low half of each alias block). It was the stack guard until
    /// PG-2; the guard is a canary since (`atj2157_hal::rt`).
    pub const RAM_REGION: u8 = 7;
    pub const RAM_RBAR: u32 = super::SRAM3_BASE + super::RO_GROUP_SIZE;
    pub const RAM_RASR: u32 = rasr(14, AP_RW, POOL_ATTR, true, 0);

    /// A `RASR` word: region of `2^size_log2` bytes.
    #[must_use]
    pub const fn rasr(size_log2: u32, ap: u32, attr: u32, xn: bool, srd: u8) -> u32 {
        ((xn as u32) << 28) | (ap << 24) | attr | ((srd as u32) << 8) | ((size_log2 - 1) << 1) | 1
    }

    /// `RASR` of a pool region mapping one page with the given sub-region
    /// disable mask (bit set = line not mapped).
    #[must_use]
    pub const fn pool_rasr(xn: bool, srd: u8) -> u32 {
        rasr(13, AP_RO, POOL_ATTR, xn, srd)
    }

    /// The region set-up before the first fault: `(region, RBAR, RASR)` for
    /// regions 0–7 (pool regions disabled). Write with the MPU off, then
    /// `CTRL_ON`, and enable MemManage (`SHCSR.MEMFAULTENA`).
    pub const INITIAL: [(u8, u32, u32); 2 + super::POOL_REGIONS] = [
        (DENY_REGION, DENY_RBAR, DENY_RASR),
        (1, 0, 0),
        (2, 0, 0),
        (3, 0, 0),
        (4, 0, 0),
        (5, 0, 0),
        (6, 0, 0),
        (RAM_REGION, RAM_RBAR, RAM_RASR),
    ];

    /// The address a MemManage fault is about: `MMFAR` for data accesses,
    /// the stacked PC for instruction fetches.
    #[must_use]
    pub const fn fault_address(cfsr: u32, mmfar: u32, stacked_pc: u32) -> u32 {
        if cfsr & CFSR_MMARVALID != 0 { mmfar } else { stacked_pc }
    }
}

/// One MPU pool-region write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionMap {
    /// MPU region number (`FIRST_POOL_REGION ..`).
    pub region: u8,
    /// Region base (`RBAR` without the VALID bit): the page's VA.
    pub base: u32,
    /// Sub-region disable mask: bit `k` set = line `k` not mapped.
    pub srd: u8,
    /// Execute-never (rodata pages that hold constants).
    pub xn: bool,
}

impl RegionMap {
    #[must_use]
    pub const fn rbar(&self) -> u32 {
        self.base
    }

    #[must_use]
    pub const fn rasr(&self) -> u32 {
        mpu::pool_rasr(self.xn, self.srd)
    }
}

/// Why a fault is not a paging fault (the handler records it and goes to
/// the crash path).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fatal {
    /// `init` has not run or the store has no pages.
    Uninitialised,
    /// The address is not in a page alias.
    NotPaged,
    /// The address is in a page alias beyond the page store.
    NoSuchPage,
    /// The line (and, for a straddling access, the next line) is mapped:
    /// the fault is a permission fault (write, execute-never) or a bug.
    NotAPagingFault,
    /// The line to load physically holds the instruction that faulted; the
    /// access could never complete (code window), or the instruction could
    /// not be run from a trampoline ([`bounce`]).
    LineConflict,
    /// A call into a bank that the store does not have.
    NoSuchBank,
    /// More nested bank changes than [`BANK_DEPTH`].
    BankDepth,
    /// A return through a gate that is not the last call's, or a bank
    /// entered with something that is not a return address: the stack of
    /// calls is broken.
    BankReturn,
}

/// How a call into a bank, or the return from one, goes on
/// ([`PagerCore::jump`]): the handler writes the stacked PC and LR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Jump {
    /// Where to go on, without the Thumb bit (the stacked PC).
    pub pc: u32,
    /// The stacked LR.
    pub lr: u32,
    /// MPU pool regions to disable before returning: bit `i` = region
    /// [`FIRST_POOL_REGION`]` + i` (it maps a page of the bank that left).
    pub off: u8,
}

/// What the MemManage handler must do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The data is in place: write `map` (MPU off around the write) and
    /// return.
    Remap(RegionMap),
    /// Disable the MPU; write `unmap` if present (the line is taken from
    /// that region's page); read [`LINE_SIZE`] bytes at `nor_offset` from the
    /// start of the page store into `phys` (a CPU address inside the denied
    /// window, hence MPU off; DMA uses the SRAM2/3 DMA alias); write `map`;
    /// enable the MPU; return. If the read fails, call
    /// [`PagerCore::abort_load`] before taking the crash path.
    ///
    /// `bounce`: the line is taken from the faulting instruction itself
    /// (cold code in the rodata window reading a constant on the same
    /// physical line; `unmap` is the instruction's page). Before the read,
    /// build a trampoline from the instruction ([`bounce::build`], its
    /// bytes from the page store at [`PagerCore::store_offset`] of the
    /// PC); after it, return into the trampoline. The trampoline runs the
    /// access with the data line mapped and jumps back after the
    /// instruction, whose line then faults back in. A refused trampoline is
    /// [`Fatal::LineConflict`].
    Load {
        map: RegionMap,
        nor_offset: u32,
        phys: u32,
        unmap: Option<RegionMap>,
        bounce: bool,
    },
    Fatal(Fatal),
}

/// Fault statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Faults whose address lay in the code / rodata window.
    pub code_faults: u32,
    pub ro_faults: u32,
    /// NOR line reads requested.
    pub loads: u32,
    /// Faults served by re-mapping data already in place.
    pub remaps: u32,
    /// Faults resolved as straddling accesses (moved to the next line).
    pub straddles: u32,
    /// Pool regions taken from another page.
    pub evictions: u32,
    pub fatal: u32,
    /// Loads that took the faulting instruction's own line ([`Action::Load`]
    /// with `bounce`).
    pub bounces: u32,
    /// Calls into a bank through its link address, and changes of the
    /// current bank (a call and its return are two).
    pub bank_calls: u32,
    pub bank_switches: u32,
}

/// Whose fault it was, from the stacked xPSR: a step of card work beside
/// music shares its time (and the cache) with the other two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// Thread mode: UI, USB, sensor.
    Thread,
    /// The RT executor's interrupt, number `rt`: audio and card work.
    Rt,
    /// Another interrupt.
    Irq,
}

impl By {
    #[inline]
    pub const fn of(xpsr: u32, rt: u16) -> By {
        match xpsr & 0x1FF {
            0 => By::Thread,
            n if n == 16 + rt as u32 => By::Rt,
            _ => By::Irq,
        }
    }
}

const NO_PAGE: u16 = 0xFFFF;
const RO_TAG: u16 = 0x100;
const BANK_TAG: u16 = 0x200;
/// No bank is current (none was entered yet).
const NO_BANK: u8 = 0xFF;

/// The pager's tables: pool regions, physical line owners, counters.
/// About 200 bytes; lives in resident RAM.
#[derive(Clone, Debug)]
pub struct PagerCore {
    ncode: u16,
    nro: u16,
    /// First rodata page that holds code (`nro` when none does).
    ro_exec: u16,
    /// Per pool region: page id (`NO_PAGE` = free), VA, LRU stamp, mapped
    /// lines, physical slot.
    reg_page: [u16; POOL_REGIONS],
    reg_va: [u32; POOL_REGIONS],
    reg_lru: [u32; POOL_REGIONS],
    reg_mask: [u8; POOL_REGIONS],
    reg_slot: [u8; POOL_REGIONS],
    /// Per physical line (slot * 8 + line): the page whose data it holds.
    line_page: [u16; LINES],
    clock: u32,
    stats: Stats,
    /// Pool regions in use: all, or one less while the last one is lent
    /// ([`lend_region`](PagerCore::lend_region)).
    usable: u8,
    banks: Banks,
    /// The bank in the window, its pages and where they start in the page
    /// store ([`switch`](PagerCore::switch)); no pages: none is current.
    bank: u8,
    bank_size: u8,
    bank_store: u16,
    /// Calls that changed the bank and have not returned: where each
    /// returns to and the bank it left, `depth` of them. Calls nest on the
    /// one stack, those of interrupts too, so the last in is the first out.
    depth: u8,
    ret: [u32; BANK_DEPTH],
    left: [u8; BANK_DEPTH],
}

impl Default for PagerCore {
    fn default() -> Self {
        Self::new()
    }
}

/// The page a fault resolves to.
#[derive(Clone, Copy)]
struct Target {
    id: u16,
    va: u32,
    slot: u8,
    store: u32,
    phys: u32,
    /// The next page is VA-contiguous and exists (straddle target).
    has_next: bool,
}

impl PagerCore {
    /// Empty tables; every fault is fatal until [`init`](Self::init).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ncode: 0,
            nro: 0,
            ro_exec: 0,
            reg_page: [NO_PAGE; POOL_REGIONS],
            reg_va: [0; POOL_REGIONS],
            reg_lru: [0; POOL_REGIONS],
            reg_mask: [0; POOL_REGIONS],
            reg_slot: [0; POOL_REGIONS],
            line_page: [NO_PAGE; LINES],
            clock: 0,
            stats: Stats {
                code_faults: 0,
                ro_faults: 0,
                loads: 0,
                remaps: 0,
                straddles: 0,
                evictions: 0,
                fatal: 0,
                bounces: 0,
                bank_calls: 0,
                bank_switches: 0,
            },
            usable: POOL_REGIONS as u8,
            banks: Banks { first: 0, pages: 0, size: [0; MAX_BANKS] },
            bank: NO_BANK,
            bank_size: 0,
            bank_store: 0,
            depth: 0,
            ret: [0; BANK_DEPTH],
            left: [0; BANK_DEPTH],
        }
    }

    /// Reset the tables for a page store of `ncode` code pages followed by
    /// `nro` rodata pages (counts beyond the window limits are clamped).
    /// The MPU must be in its [`mpu::INITIAL`] state.
    pub fn init(&mut self, ncode: u32, nro: u32) {
        self.init_with(ncode, nro, 0);
    }

    /// As [`init`](Self::init), with the last `ro_code` of the `nro`
    /// rodata pages holding code (cold code in the rodata window: mapped
    /// without execute-never).
    pub fn init_with(&mut self, ncode: u32, nro: u32, ro_code: u32) {
        *self = Self::new();
        self.ncode = ncode.min(MAX_CODE_PAGES) as u16;
        self.nro = nro.min(MAX_RO_PAGES) as u16;
        self.ro_exec = self.nro - ro_code.min(u32::from(self.nro)) as u16;
    }

    /// Code banks, after [`init_with`](Self::init_with). False (and no
    /// banks) when the map cannot be used.
    pub fn set_banks(&mut self, banks: Banks) -> bool {
        let ok = banks.valid(u32::from(self.ncode));
        if ok {
            self.banks = banks;
        }
        ok
    }

    /// The bank in the window.
    #[must_use]
    pub fn bank(&self) -> Option<u8> {
        (self.bank != NO_BANK).then_some(self.bank)
    }

    /// First address of the bank window.
    const fn window(&self) -> u32 {
        code_page_va(self.banks.first as u32)
    }

    /// How run addresses translate now.
    #[must_use]
    pub const fn link_map(&self) -> LinkMap {
        if self.bank == NO_BANK {
            return LinkMap(0);
        }
        let by = (bank_va(self.bank as u32) - self.window()) / PAGE_SIZE;
        LinkMap(self.banks.first as u32 | (self.banks.pages as u32) << 8 | by << 16)
    }

    /// The page a run address means now: a page of the current bank in the
    /// bank window. Link addresses of banks are never mapped: none.
    #[must_use]
    pub fn page_at(&self, addr: u32) -> Option<Page> {
        let p = addr.wrapping_sub(self.window()) / PAGE_SIZE;
        if p < u32::from(self.bank_size) {
            Some(Page::Bank(self.bank, p as u8))
        } else {
            Page::in_window(addr)
        }
    }

    /// Whether a page is one of the current bank's (after a change of bank
    /// none of them is mapped).
    #[must_use]
    pub const fn is_banked(page: Option<Page>) -> bool {
        matches!(page, Some(Page::Bank(..)))
    }

    /// Whether an instruction fetch at `pc` is for [`jump`](Self::jump)
    /// and not for [`fault`](Self::fault).
    #[must_use]
    pub const fn is_far(pc: u32) -> bool {
        pc >= FAR && pc < FAR_END
    }

    /// An instruction fetch faulted at the link address of a bank or at a
    /// return gate (`pc`, [`is_far`](Self::is_far)), with the stacked `lr`.
    ///
    /// The only way to a link address is a call, a tail call or a branch
    /// through a function pointer, all of which arrive at a function's first
    /// instruction with its return address in LR; the only way to a gate is
    /// that function's return. In between the bank stays, so whatever runs
    /// in the window, or returns into it, finds the bank it was called in:
    ///
    /// * a call that changes the bank gets a gate for its return address;
    ///   the real one waits here with the bank that left;
    /// * a tail call out of such a call finds the gate in LR already. The
    ///   function that made it is over, so its bank need not come back: no
    ///   new entry;
    /// * a call into the current bank only continues at the run address.
    pub fn jump(&mut self, pc: u32, lr: u32) -> Result<Jump, Fatal> {
        let depth = usize::from(self.depth);
        let gate = GATE + 4 * u32::from(self.depth.wrapping_sub(1));
        if pc >= GATE {
            // The return of the last call that changed the bank.
            let top = depth.wrapping_sub(1);
            let (Some(&ret), Some(&left)) = (self.ret.get(top), self.left.get(top)) else {
                return Err(self.refuse(Fatal::BankReturn));
            };
            if pc != gate {
                return Err(self.refuse(Fatal::BankReturn));
            }
            self.depth -= 1;
            return Ok(Jump { pc: ret & !1, lr, off: self.switch(left) });
        }
        let off = pc.wrapping_sub(FAR);
        let bank = (off / BANK_STRIDE) as u8;
        let size = self.banks.size.get(usize::from(bank)).copied().unwrap_or(0);
        if self.banks.pages == 0 || off % BANK_STRIDE >= u32::from(size) * PAGE_SIZE {
            return Err(self.refuse(Fatal::NoSuchBank));
        }
        self.stats.bank_calls = self.stats.bank_calls.wrapping_add(1);
        let pc = self.window() + off % BANK_STRIDE;
        if bank == self.bank {
            return Ok(Jump { pc, lr, off: 0 });
        }
        if lr & 1 == 0 || lr >= FAR_END || (lr >= GATE && lr != gate | 1) {
            // Not a Thumb return address (`EXC_RETURN`: a handler, which
            // cannot return through a gate), or a gate of another call.
            return Err(self.refuse(Fatal::BankReturn));
        }
        let mut back = lr;
        if lr < GATE {
            let (Some(ret), Some(left)) = (self.ret.get_mut(depth), self.left.get_mut(depth)) else {
                return Err(self.refuse(Fatal::BankDepth));
            };
            *ret = lr;
            *left = self.bank;
            self.depth += 1;
            back = GATE + 4 * depth as u32 + 1;
        }
        Ok(Jump { pc, lr: back, off: self.switch(bank) })
    }

    fn refuse(&mut self, f: Fatal) -> Fatal {
        self.stats.fatal += 1;
        f
    }

    /// Make `bank` current; the pool regions that map the other's pages are
    /// free (their physical lines keep their data and their owner, so the
    /// bank finds them again when it comes back).
    #[inline(never)]
    fn switch(&mut self, bank: u8) -> u8 {
        self.bank = bank;
        // `NO_BANK` (back to before the first call): past the end, 0 pages.
        self.bank_size = self.banks.size.get(usize::from(bank)).copied().unwrap_or(0);
        let before: u16 = self.banks.size.iter().take(usize::from(bank)).map(|&n| u16::from(n)).sum();
        self.bank_store = self.ncode + self.nro + before;
        self.stats.bank_switches = self.stats.bank_switches.wrapping_add(1);
        let mut off = 0;
        for (i, p) in self.reg_page.iter_mut().enumerate() {
            if *p != NO_PAGE && *p & BANK_TAG != 0 {
                *p = NO_PAGE;
                off |= 1 << i;
            }
        }
        off
    }

    /// Whether `page` is mapped execute-never: rodata pages that hold
    /// constants.
    #[must_use]
    pub const fn xn(&self, page: Page) -> bool {
        match page {
            Page::Code(_) | Page::Bank(..) => false,
            Page::Rodata(q) => q < self.ro_exec,
        }
    }

    /// Offset in the page store of the byte at `addr`, if `addr` is in a
    /// page of the store (the handler reads a bounced instruction there).
    #[must_use]
    pub fn store_offset(&self, addr: u32) -> Option<u32> {
        self.target(addr).ok().map(|t| t.store * PAGE_SIZE + (addr - t.va))
    }

    #[must_use]
    pub const fn stats(&self) -> Stats {
        self.stats
    }

    #[must_use]
    pub const fn pages(&self) -> (u32, u32) {
        (self.ncode as u32, self.nro as u32)
    }

    /// The page and mapped-line mask of pool region `i` (`0..POOL_REGIONS`,
    /// MPU region `FIRST_POOL_REGION + i`).
    #[must_use]
    pub fn region(&self, i: usize) -> Option<(Page, u8)> {
        let id = *self.reg_page.get(i)?;
        if id == NO_PAGE {
            None
        } else {
            Some((Page::from_id(id), self.reg_mask.get(i).copied().unwrap_or(0)))
        }
    }

    /// The page whose data physical line `slot * 8 + line` holds.
    #[must_use]
    pub fn line_owner(&self, slot: usize, line: usize) -> Option<Page> {
        let id = *self.line_page.get(slot * LINES_PER_PAGE as usize + line)?;
        if id == NO_PAGE { None } else { Some(Page::from_id(id)) }
    }

    fn target(&self, addr: u32) -> Result<Target, Fatal> {
        if self.ncode == 0 && self.nro == 0 {
            return Err(Fatal::Uninitialised);
        }
        let page = self.page_at(addr).ok_or(Fatal::NotPaged)?;
        let (n, pages, store) = match page {
            Page::Code(p) => (p, self.ncode, 0),
            Page::Rodata(q) => (q, self.nro, self.ncode),
            Page::Bank(_, p) => (u16::from(p), u16::from(self.bank_size), self.bank_store),
        };
        if n >= pages {
            return Err(Fatal::NoSuchPage);
        }
        // Rodata pages come in pairs with SRAM3's RAM half between them.
        let pair_end = matches!(page, Page::Rodata(q) if q & 1 != 0);
        Ok(Target {
            id: page.id(),
            // A page starts at a multiple of its size in every window.
            va: addr & !(PAGE_SIZE - 1),
            slot: page.slot() as u8,
            store: u32::from(store) + u32::from(n),
            phys: page.phys(),
            has_next: n + 1 < pages && !pair_end,
        })
    }

    fn map(&self, r: usize) -> RegionMap {
        let r = r % POOL_REGIONS;
        let id = self.reg_page[r];
        RegionMap {
            region: FIRST_POOL_REGION + r as u8,
            base: self.reg_va[r],
            srd: !self.reg_mask[r],
            xn: id != NO_PAGE && self.xn(Page::from_id(id)),
        }
    }

    fn touch(&mut self, r: usize) {
        if self.clock == u32::MAX {
            // Renumber by rank so the order survives the wrap.
            let old = self.reg_lru;
            for (stamp, mine) in self.reg_lru.iter_mut().zip(old) {
                *stamp = old.iter().filter(|&&o| o < mine).count() as u32 + 1;
            }
            self.clock = POOL_REGIONS as u32 + 1;
        }
        self.clock += 1;
        self.reg_lru[r % POOL_REGIONS] = self.clock;
    }

    /// Give the last pool region ([`LENT_REGION`]) to something else: the
    /// pager goes on with one less. The page it mapped is not mapped any
    /// more; its physical lines keep their data and their owner, so it comes
    /// back with a remap. False: it is lent already.
    ///
    /// The caller writes the MPU region before the next fault, in one piece
    /// with this call: until then the region still maps the page.
    // Inlined into the resident function that does (as `return_region`).
    #[inline(always)]
    pub fn lend_region(&mut self) -> bool {
        if usize::from(self.usable) != POOL_REGIONS {
            return false;
        }
        self.usable -= 1;
        self.reg_page[POOL_REGIONS - 1] = NO_PAGE;
        self.reg_mask[POOL_REGIONS - 1] = 0;
        true
    }

    /// The lent region is the pager's again. The caller has disabled it.
    #[inline(always)]
    pub fn return_region(&mut self) {
        self.usable = POOL_REGIONS as u8;
    }

    /// Whether the last pool region is lent.
    #[must_use]
    #[inline(always)]
    pub const fn region_lent(&self) -> bool {
        (self.usable as usize) < POOL_REGIONS
    }

    /// Find the region mapping `t`, or take one: a free region, else the
    /// least recently faulted one that does not map the faulting code.
    fn region_for(&mut self, t: &Target, pc: u32) -> (usize, bool) {
        // Indices are reduced modulo the table size throughout: the bound is
        // then visible to the compiler and no bounds-check panic is linked
        // into the fault path (`check-resident` lists reachable panics).
        if let Some(r) = self.reg_page.iter().position(|&p| p == t.id) {
            return (r % POOL_REGIONS, false);
        }
        // Code runs from both windows (cold code in the rodata window).
        let pc_page = match self.page_at(pc) {
            Some(p) => p.id(),
            None => NO_PAGE,
        };
        let usable = usize::from(self.usable).min(POOL_REGIONS);
        let r = if let Some(free) = self.reg_page.iter().take(usable).position(|&p| p == NO_PAGE) {
            free
        } else {
            let mut best = u32::MAX;
            let mut r = 0;
            for i in 0..usable {
                if self.reg_page[i] != pc_page && self.reg_lru[i] < best {
                    best = self.reg_lru[i];
                    r = i;
                }
            }
            self.stats.evictions += 1;
            r
        } % POOL_REGIONS;
        self.reg_page[r] = t.id;
        self.reg_va[r] = t.va;
        self.reg_slot[r] = t.slot;
        // Lines still holding this page's data come back as they are.
        let mut mask = 0u8;
        for k in 0..LINES_PER_PAGE as usize {
            if self.line_page[(usize::from(t.slot) * 8 + k) % LINES] == t.id {
                mask |= 1 << k;
            }
        }
        self.reg_mask[r] = mask;
        (r, true)
    }

    fn fatal(&mut self, f: Fatal) -> Action {
        self.stats.fatal += 1;
        Action::Fatal(f)
    }

    /// Resolve a MemManage fault at `addr` ([`mpu::fault_address`]) taken
    /// with the stacked PC `pc`.
    pub fn fault(&mut self, addr: u32, pc: u32) -> Action {
        let mut addr = addr;
        // Set once a straddle moved on to the next page.
        let mut hopped = false;
        loop {
            let t = match self.target(addr) {
                Ok(t) => t,
                Err(f) => return self.fatal(f),
            };
            if !hopped {
                if t.id & RO_TAG != 0 {
                    self.stats.ro_faults += 1;
                } else {
                    self.stats.code_faults += 1;
                }
            }
            let mut sub = (addr >> 10) & 7;
            let (r, fresh) = self.region_for(&t, pc);
            let r = r % POOL_REGIONS;
            if self.reg_mask[r] & (1 << sub) != 0 {
                if !fresh {
                    // The line is mapped, so the access straddles into the
                    // next line and reported its start.
                    if hopped {
                        return self.fatal(Fatal::NotAPagingFault);
                    }
                    if sub == 7 {
                        // Into line 0 of the next page, if VA-contiguous.
                        if !t.has_next {
                            return self.fatal(Fatal::NotAPagingFault);
                        }
                        self.stats.straddles += 1;
                        addr = t.va + PAGE_SIZE;
                        hopped = true;
                        continue;
                    }
                    if self.reg_mask[r] & (2 << sub) != 0 {
                        return self.fatal(Fatal::NotAPagingFault);
                    }
                    self.stats.straddles += 1;
                    sub += 1;
                    if self.line_page[(usize::from(t.slot) * 8 + sub as usize) % LINES] == t.id {
                        self.reg_mask[r] |= 1 << sub;
                    }
                }
                if self.reg_mask[r] & (1 << sub) != 0 {
                    self.stats.remaps += 1;
                    self.touch(r);
                    return Action::Remap(self.map(r));
                }
            }
            return self.load(r, &t, sub, pc);
        }
    }

    fn load(&mut self, r: usize, t: &Target, sub: u32, pc: u32) -> Action {
        let r = r % POOL_REGIONS;
        let sub = sub & 7;
        let line = (usize::from(t.slot) * 8 + sub as usize) % LINES;
        let prev = self.line_page[line];
        let mut bounce = false;
        if prev != NO_PAGE
            && let Some(pc_page) = self.page_at(pc)
            && pc_page.id() == prev
            && (pc_page.slot() * 8 + ((pc >> 10) & 7)) as usize == line
        {
            // Code and the constants it reads share the rodata slots only:
            // there the instruction can run elsewhere (`bounce`). In the code
            // window this cannot happen to a data access (no constants
            // there); it would be a wild access.
            if !matches!(pc_page, Page::Rodata(_)) || self.xn(pc_page) {
                return self.fatal(Fatal::LineConflict);
            }
            bounce = true;
            self.stats.bounces += 1;
        }
        // Take the line from the page that has it; unmap it there.
        let mut unmap = None;
        if prev != NO_PAGE {
            for o in 0..POOL_REGIONS {
                if o != r && self.reg_page[o] == prev && self.reg_mask[o] & (1 << sub) != 0 {
                    self.reg_mask[o] &= !(1 << sub);
                    unmap = Some(self.map(o));
                }
            }
        }
        self.line_page[line] = t.id;
        self.reg_mask[r] |= 1 << sub;
        self.touch(r);
        self.stats.loads += 1;
        Action::Load {
            map: self.map(r),
            nor_offset: t.store * PAGE_SIZE + sub * LINE_SIZE,
            phys: t.phys + sub * LINE_SIZE,
            unmap,
            bounce,
        }
    }

    /// Undo the table update of a [`Action::Load`] whose NOR read failed:
    /// the line holds no page's data and is not mapped. Write the returned
    /// region (if any) to the MPU.
    pub fn abort_load(&mut self, phys: u32) -> Option<RegionMap> {
        let slot = match phys {
            a if (SRAM2_BASE..SRAM2_BASE + CODE_SLOTS * PAGE_SIZE).contains(&a) => {
                (a - SRAM2_BASE) / PAGE_SIZE
            }
            a if (SRAM3_BASE..SRAM3_BASE + RO_SLOTS * PAGE_SIZE).contains(&a) => {
                CODE_SLOTS + (a - SRAM3_BASE) / PAGE_SIZE
            }
            _ => return None,
        };
        let sub = (phys >> 10) & 7;
        let line = (slot * 8 + sub) as usize % LINES;
        let id = self.line_page[line];
        self.line_page[line] = NO_PAGE;
        let r = self.reg_page.iter().position(|&p| p == id && id != NO_PAGE)? % POOL_REGIONS;
        self.reg_mask[r] &= !(1 << sub);
        Some(self.map(r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn va_formulas() {
        // Code pages are VA-contiguous over the whole window.
        for p in 0..MAX_CODE_PAGES {
            assert_eq!(code_page_va(p), CODE_WIN + p * PAGE_SIZE);
            assert_eq!(Page::of(code_page_va(p) + 0x1FFF), Some(Page::Code(p as u16)));
            assert_eq!(Page::Code(p as u16).slot(), p & 3);
        }
        assert_eq!(code_page_va(MAX_CODE_PAGES), CODE_WIN_END);
        for q in 0..MAX_RO_PAGES {
            let va = ro_page_va(q);
            assert_eq!(Page::of(va), Some(Page::Rodata(q as u16)));
            assert_eq!((va >> 13) & 3, q & 1, "slot follows the alias bits");
        }
        assert_eq!(ro_page_va(MAX_RO_PAGES - 1) + PAGE_SIZE, RO_WIN_END - RO_GROUP_SIZE);
        assert_eq!(Page::of(RO_WIN + RO_GROUP_SIZE), None, "SRAM3 RAM half");
        assert_eq!(Page::of(mpu::RAM_RBAR + 0x3FFF), None, "SRAM3 RAM half");
        assert_eq!(Page::of(0x30_0000), Some(Page::Rodata(0)), "the window starts at SRAM3 (PG-2)");
        assert_eq!(Page::of(0x30_8000), Some(Page::Rodata(2)));
        assert_eq!(Page::of(0x1F_FFFF), None);
    }

    #[test]
    fn rasr_words() {
        // Deny region: 8 MiB from 0, no access, XN, the first two 1 MiB
        // sub-regions (ROM, SRAM0/1) disabled.
        assert_eq!((mpu::DENY_RBAR, mpu::DENY_RASR), (0, 0x1000_032D));
        // SRAM3's RAM half: 16 KiB at 0x304000, read/write, XN, Normal WT.
        assert_eq!((mpu::RAM_RBAR, mpu::RAM_RASR), (0x30_4000, 0x1302_001B));
        let m = RegionMap { region: 1, base: 0x20_2000, srd: 0xFE, xn: false };
        assert_eq!(m.rasr(), 0x0602_FE19);
        assert_eq!(mpu::fault_address(0x82, 0x34_0010, 0x20_0000), 0x34_0010);
        assert_eq!(mpu::fault_address(0x01, 0x34_0010, 0x20_0000), 0x20_0000);
    }

    #[test]
    fn lru_wrap_keeps_order() {
        let mut c = PagerCore::new();
        c.init(32, 0);
        for p in 0..POOL_REGIONS as u32 {
            assert!(matches!(c.fault(code_page_va(p), 0), Action::Load { .. }));
        }
        c.clock = u32::MAX - 2;
        // Touch regions 3, 4, 5 again, crossing the wrap.
        for p in 3..6 {
            assert!(matches!(c.fault(code_page_va(p) + LINE_SIZE, 0), Action::Load { .. }));
        }
        // The next eviction takes page 0's region (oldest), then page 1's.
        let Action::Load { map, .. } = c.fault(code_page_va(20), 0) else { panic!() };
        assert_eq!(map.region, FIRST_POOL_REGION);
        let Action::Load { map, .. } = c.fault(code_page_va(21), 0) else { panic!() };
        assert_eq!(map.region, FIRST_POOL_REGION + 1);
    }

    /// The interrupted code's exception number; flags and the IT bits
    /// above it do not count.
    #[test]
    fn whose_fault() {
        assert_eq!(By::of(0x6100_0000, 7), By::Thread);
        assert_eq!(By::of(0x2100_0017, 7), By::Rt);
        assert_eq!(By::of(0x2100_0018, 7), By::Irq);
        assert_eq!(By::of(0x0700_FC00, 7), By::Thread);
    }
}
