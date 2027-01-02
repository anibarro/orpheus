//! Demand pager, device side (docs/plan/02-architecture.md §3). The policy
//! is `orpheus_pager::PagerCore` (host-tested); this module owns the MPU, the
//! MemManage entry and the NOR line reads. **Resident**, like the NOR
//! driver: nothing here may reach paged code.
//!
//! MemManage arrives at priority 0, above everything BASEPRI can mask, so a
//! fault inside a critical section or an interrupt handler is served too
//! (it stalls everything for one line read, ~175 µs).

#[cfg(feature = "paging")]
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(feature = "cold-code")]
use orpheus_pager::bounce::{self, FETCH_HALFWORDS, SLOT_HALFWORDS};
#[cfg(feature = "paging")]
use orpheus_pager::{Action, Banks, By, PagerCore, RegionMap};
#[cfg(feature = "code-banks")]
use orpheus_pager::{FIRST_POOL_REGION, POOL_REGIONS};
use orpheus_pager::{LinkMap, mpu};
use orpheus_proto::fault::MemStatus;

#[cfg(feature = "paging")]
struct Shared(UnsafeCell<PagerCore>);
// SAFETY: touched only from the MemManage handler (priority 0, never
// preempted by anything that uses it), from `init` before the MPU is on, and
// from `lend_region` and its two companions, which cannot fault.
#[cfg(feature = "paging")]
unsafe impl Sync for Shared {}

#[cfg(feature = "paging")]
static CORE: Shared = Shared(UnsafeCell::new(PagerCore::new()));
/// NOR address of the page store (slot base + `pages_off`).
#[cfg(feature = "paging")]
static STORE: AtomicU32 = AtomicU32::new(0);
pub static LOAD_ERRORS: AtomicU32 = AtomicU32::new(0);
/// Cycles of T0 (µs) spent loading lines, and the worst single load.
pub static LOAD_US: AtomicU32 = AtomicU32::new(0);
pub static LOAD_MAX_US: AtomicU32 = AtomicU32::new(0);
/// Lines loaded for thread mode and for interrupts other than the RT
/// executor's; the rest of [`stats`]' `loads` is the RT executor's.
#[cfg(feature = "paging")]
static LOADS_THREAD: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "paging")]
static LOADS_IRQ: AtomicU32 = AtomicU32::new(0);
/// Set by [`arm_deny`]: region 7 is SRAM3's RAM half, not the stack guard
/// (`rt::enable_stack_guard` then uses the DWT and the canary).
static ARMED: AtomicBool = AtomicBool::new(false);

/// Nesting depths a faulting context can have: thread mode and interrupt
/// levels 3, 2, 1 (four levels, MemManage at 0 preempts no level-0
/// handler), one spare. Deeper is impossible; it would share the last slot.
#[cfg(feature = "cold-code")]
const DEPTHS: usize = 5;
/// Trampolines for bounced instructions (`orpheus_pager::bounce`), one per
/// exception nesting depth: a trampoline in use belongs to a context that
/// only something deeper can preempt. Plain SRAM0, executable by the
/// default memory map.
#[cfg(feature = "cold-code")]
#[repr(C, align(4))]
struct Trampolines(UnsafeCell<[[u16; SLOT_HALFWORDS]; DEPTHS]>);
// SAFETY: written only by the MemManage handler (priority 0), each slot
// only for the context at its depth, which is not running while written.
#[cfg(feature = "cold-code")]
unsafe impl Sync for Trampolines {}
// Not zeroed (`.uninit`): a slot is written before it is entered, and an
// image that never pages keeps it out of its loaded RAM (payloads).
#[cfg(feature = "cold-code")]
#[unsafe(link_section = ".uninit.pager_trampolines")]
static TRAMPOLINES: Trampolines = Trampolines(UnsafeCell::new([[0; SLOT_HALFWORDS]; DEPTHS]));
/// The bounced instruction's halfwords, read from the page store.
#[cfg(feature = "cold-code")]
#[repr(C, align(4))]
struct Fetch(UnsafeCell<[u16; FETCH_HALFWORDS]>);
// SAFETY: as `Trampolines` (MemManage only).
#[cfg(feature = "cold-code")]
unsafe impl Sync for Fetch {}
#[cfg(feature = "cold-code")]
#[unsafe(link_section = ".uninit.pager_fetch")]
static FETCH: Fetch = Fetch(UnsafeCell::new([0; FETCH_HALFWORDS]));

/// What the last fault at a bank's link address or a gate found (the image
/// `bankjump`): stacked PC, LR, xPSR, `CFSR`, `MMFAR`, EXC_RETURN.
#[cfg(feature = "bank-probe")]
pub static PROBE: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];

/// One line of the page store into `phys`.
///
/// # Safety
/// As [`crate::nor::read_dma`]: `phys` is a line nobody uses, the MPU off.
#[cfg(feature = "paging")]
#[inline(always)]
unsafe fn read_line(from: u32, phys: u32) -> bool {
    #[cfg(not(feature = "bank-probe"))]
    // SAFETY: the caller's; DMA channel 0 is the pager's.
    let ok = unsafe { crate::nor::read_dma(from, phys, orpheus_pager::LINE_SIZE, None) }.is_ok();
    #[cfg(feature = "bank-probe")]
    let ok = {
        // SAFETY: the caller's; `from` is the image's own store in SRAM0.
        unsafe {
            core::ptr::copy_nonoverlapping(
                from as *const u32,
                phys as *mut u32,
                orpheus_pager::LINE_SIZE as usize / 4,
            );
        }
        true
    };
    ok
}

const MPU_CTRL: usize = 0xE000_ED94;
const MPU_RNR: usize = 0xE000_ED98;
const MPU_RBAR: usize = 0xE000_ED9C;
const MPU_RASR: usize = 0xE000_EDA0;
#[cfg(feature = "cold-code")]
const SCB_SHCSR: usize = 0xE000_ED24;
#[cfg(feature = "cold-code")]
const NVIC_IABR0: usize = 0xE000_E300;
#[cfg(feature = "cold-code")]
const NVIC_IABR1: usize = 0xE000_E304;
/// `SHCSR` active bits of the exceptions other than MemManage that it can
/// preempt: BusFault, UsageFault, SVCall, DebugMonitor, PendSV, SysTick.
#[cfg(feature = "cold-code")]
const SHCSR_OTHER_ACTIVE: u32 = 0xD8A;

#[inline(always)]
fn w(a: usize, v: u32) {
    // SAFETY: core MPU/SCB registers.
    unsafe { core::ptr::write_volatile(a as *mut u32, v) }
}
#[inline(always)]
fn r(a: usize) -> u32 {
    // SAFETY: core SCB registers.
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
#[inline(always)]
fn barrier() {
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}

fn set_region(n: u8, rbar: u32, rasr: u32) {
    w(MPU_RNR, u32::from(n));
    w(MPU_RBAR, rbar);
    w(MPU_RASR, rasr);
}

#[cfg(feature = "paging")]
fn map(m: RegionMap) {
    set_region(m.region, m.rbar(), m.rasr());
}

/// First thing after reset in a paged image: deny the paging windows so an
/// access to paged code or data before [`init`] faults (and is recorded)
/// instead of executing whatever SRAM2/3 hold. Never inlined: it is a
/// `check-resident` root (`resident.toml`).
#[inline(never)]
pub fn arm_deny() {
    w(MPU_CTRL, mpu::CTRL_OFF);
    barrier();
    // The windows denied, SRAM3's RAM half granted (PG-2: no longer a
    // hole in the deny region).
    for i in [usize::from(mpu::DENY_REGION), usize::from(mpu::RAM_REGION)] {
        if let Some(&(n, rbar, rasr)) = mpu::INITIAL.get(i) {
            set_region(n, rbar, rasr);
        }
    }
    ARMED.store(true, Ordering::Relaxed);
    w(MPU_CTRL, mpu::CTRL_ON);
    barrier();
}

/// Whether [`arm_deny`] ran (a paged image: MPU region 7 is taken).
#[must_use]
pub fn armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

/// Start paging: `store` is the NOR address of page 0, with `ncode` code
/// and `nro` rodata pages, the last `ro_code` of which hold cold code, then
/// the code banks. Call before anything paged runs (from `main`, which is
/// resident).
#[cfg(feature = "paging")]
pub fn init(store: u32, ncode: u32, nro: u32, ro_code: u32, banks: Banks) {
    STORE.store(store, Ordering::Relaxed);
    ARMED.store(true, Ordering::Relaxed);
    // SAFETY: the MPU is about to be reprogrammed; no fault can use the
    // core concurrently (nothing paged has run yet).
    unsafe {
        (*CORE.0.get()).init_with(ncode, nro, ro_code);
        // A map the pager cannot use leaves no banks: the first call into
        // one is then a fatal fault with its address.
        (*CORE.0.get()).set_banks(banks);
    }
    w(MPU_CTRL, mpu::CTRL_OFF);
    barrier();
    for (n, rbar, rasr) in mpu::INITIAL {
        set_region(n, rbar, rasr);
    }
    w(MPU_CTRL, mpu::CTRL_ON);
    barrier();
}

/// Lend the pager's last pool region ([`orpheus_pager::LENT_REGION`], 6) and
/// program it with `rbar` and `rasr` (`crate::overlay`). False, and nothing
/// changed: it is lent already.
///
/// What decides about an address then: the highest-numbered region whose
/// enabled sub-region holds it. Region 7 is SRAM3's RAM half
/// ([`mpu::RAM_REGION`], `0x304000–0x307FFF`) and never overlaps SRAM0, where
/// the overlay's 8 KiB lie; a disabled sub-region of region 6 falls through
/// to regions 5–1 (page aliases, `0x200000` and up), to region 0 (its
/// sub-region over SRAM0 is disabled) and so to the default map.
///
/// The critical section keeps the executors out; MemManage, which nothing
/// masks, cannot come between the table's change and the region's: this
/// function, all it calls and all it touches are resident (a root in
/// resident.toml).
#[cfg(feature = "overlay")]
#[inline(never)]
#[unsafe(link_section = ".text.resident.pager_lend")]
pub fn lend_region(rbar: u32, rasr: u32) -> bool {
    critical_section::with(|_| {
        // SAFETY: MemManage is the only other user, and does not come here
        // (above).
        let ok = unsafe { &mut *CORE.0.get() }.lend_region();
        if ok {
            write_lent(rbar, rasr);
        }
        ok
    })
}

/// The lent region with other rights.
#[cfg(feature = "overlay")]
#[inline(never)]
#[unsafe(link_section = ".text.resident.pager_lend")]
pub fn set_lent_region(rbar: u32, rasr: u32) {
    critical_section::with(|_| {
        // SAFETY: as in `lend_region`.
        if unsafe { &*CORE.0.get() }.region_lent() {
            write_lent(rbar, rasr);
        }
    });
}

/// Disable the lent region; the pager has it again.
#[cfg(feature = "overlay")]
#[inline(never)]
#[unsafe(link_section = ".text.resident.pager_lend")]
pub fn return_region() {
    critical_section::with(|_| {
        // SAFETY: as in `lend_region`.
        let core = unsafe { &mut *CORE.0.get() };
        if core.region_lent() {
            write_lent(0, 0);
            core.return_region();
        }
    });
}

#[cfg(feature = "overlay")]
#[inline(always)]
fn write_lent(rbar: u32, rasr: u32) {
    w(MPU_CTRL, mpu::CTRL_OFF);
    barrier();
    set_region(orpheus_pager::LENT_REGION, rbar, rasr);
    w(MPU_CTRL, mpu::CTRL_ON);
    barrier();
}

/// Statistics of the core (faults, loads, remaps…).
#[cfg(feature = "paging")]
#[must_use]
pub fn stats() -> orpheus_pager::Stats {
    // SAFETY: a plain read of counters; a torn read only skews statistics.
    unsafe { (*CORE.0.get()).stats() }
}

/// Lines loaded: all, for thread mode, for interrupts other than the RT
/// executor's.
#[cfg(feature = "paging")]
#[must_use]
pub fn loads_by() -> [u32; 3] {
    [stats().loads, LOADS_THREAD.load(Ordering::Relaxed), LOADS_IRQ.load(Ordering::Relaxed)]
}

/// The fault log keeps link addresses in 22 bits: it must mean the same
/// banks as the pager.
const _: () = {
    use orpheus_pager::{BANK_STRIDE, FAR, MAX_BANK_PAGES, MAX_BANKS, PAGE_SIZE};
    use orpheus_proto::prof;
    assert!(prof::BANK_FAR == FAR && prof::BANK_STRIDE == BANK_STRIDE && prof::BANKS as usize == MAX_BANKS);
    assert!(prof::BANK_BYTES == MAX_BANK_PAGES * PAGE_SIZE);
};

/// The bank window and what runs in it (`orpheus_pager::LinkMap`): a word of
/// its own, so that the fault record does not keep the pager's tables in
/// an image without the pager. Written by MemManage when the bank changes.
static LINK: AtomicU32 = AtomicU32::new(0);

/// The link address of a run address: a function in the bank window is
/// named by the bank that runs there now, other addresses are what they are.
#[cfg_attr(feature = "code-banks", inline(never))]
#[must_use]
pub fn link_addr(addr: u32) -> u32 {
    if cfg!(feature = "code-banks") { LinkMap(LINK.load(Ordering::Relaxed)).link(addr) } else { addr }
}

/// The bank in the window (statistics; `bankjump`).
#[cfg(feature = "paging")]
#[must_use]
pub fn bank() -> Option<u8> {
    // SAFETY: a plain read of one byte.
    unsafe { (*CORE.0.get()).bank() }
}

/// Exceptions active below this MemManage: the nesting depth of the
/// context that faulted (0 = thread mode).
#[cfg(feature = "cold-code")]
fn depth() -> usize {
    ((r(SCB_SHCSR) & SHCSR_OTHER_ACTIVE).count_ones()
        + r(NVIC_IABR0).count_ones()
        + r(NVIC_IABR1).count_ones()) as usize
}

/// Without the feature: no trampoline (a bounce is fatal, as before PG-2).
#[cfg(all(feature = "paging", not(feature = "cold-code")))]
fn prepare_bounce(_core: &PagerCore, _pc: u32, _xpsr: u32) -> Option<(u32, u32)> {
    None
}

/// Build the trampoline for the instruction at `pc` (the stacked frame's)
/// in this depth's slot. Returns its address and the xPSR to return with,
/// or `None` when the instruction cannot be bounced or its bytes cannot be
/// read.
// Out of line: its locals are not in the frame of every fault (`xtask
// stack`, the pager context).
#[cfg(feature = "cold-code")]
#[inline(never)]
#[unsafe(link_section = ".text.resident.pager_bounce")]
fn prepare_bounce(core: &PagerCore, pc: u32, xpsr: u32) -> Option<(u32, u32)> {
    let off = core.store_offset(pc)?;
    let fetch = FETCH.0.get();
    let store = STORE.load(Ordering::Relaxed);
    // SAFETY: `FETCH` is the handler's own buffer in SRAM0; DMA channel 0
    // is the pager's.
    unsafe { crate::nor::read_dma(store + off, fetch as u32, 2 * FETCH_HALFWORDS as u32, None) }.ok()?;
    // SAFETY: the DMA transfer has completed; only this handler uses it.
    let code = unsafe { &*fetch };
    let slot = depth().min(DEPTHS - 1);
    // SAFETY: the slot of this depth: its context is the one that faulted
    // (not running), and no shallower context can be in it (02 §3.6).
    let buf = unsafe { &mut (*TRAMPOLINES.0.get())[slot] };
    let (_, _, xpsr) = bounce::build_into(buf, pc, xpsr, code).ok()?;
    Some((buf.as_ptr() as u32, xpsr))
}

/// The MemManage status, not cleared (the other fault handlers).
pub(crate) fn mem_status() -> MemStatus {
    MemStatus::read(|a| r(a as usize))
}

/// MemManage in an image that pages nothing: a crash (`paging`).
#[cfg(not(feature = "paging"))]
pub(crate) extern "C" fn orpheus_pager_fault(frame: *mut u32, exc_return: u32, ipsr: u32) {
    let s = mem_status();
    // SAFETY: word 6 of the stacked frame is the PC.
    let pc = unsafe { core::ptr::read_volatile(frame.add(6)) };
    fatal(frame, exc_return, ipsr, s, mpu::fault_address(s.cfsr, s.mmfar, pc))
}

/// Called from the MemManage entry with the stacked frame. Returns normally
/// when the fault was served (the instruction is retried, or for a bounce
/// runs from its trampoline); diverges into the crash path otherwise.
/// Only tells the two kinds of fault apart: a call through a link address
/// is short work and does not pay for the other's stack frame.
// Not `no_mangle`: the MemManage shim names it with `sym`, so an image
// without the shim (a payload) drops it with its statics.
#[cfg(feature = "paging")]
#[unsafe(link_section = ".text.resident.pager")]
pub(crate) extern "C" fn orpheus_pager_fault(frame: *mut u32, exc_return: u32, ipsr: u32) {
    let s = MemStatus::take(|a| r(a as usize), |a, v| w(a as usize, v));
    #[cfg(feature = "code-banks")]
    {
        // SAFETY: `frame` is the stacked exception frame handed over by the
        // entry shim; word 6 is the stacked PC.
        let pc = unsafe { core::ptr::read_volatile(frame.add(6)) };
        if PagerCore::is_far(pc) && s.cfsr & mpu::CFSR_MMARVALID == 0 {
            return bank_jump(frame, exc_return, ipsr, s, pc);
        }
    }
    page_fault(frame, exc_return, ipsr, s);
}

/// A call into a code bank, or the return from one (02 §3.7): no data
/// moves, the window's own fault follows if its line is not in.
#[cfg(feature = "code-banks")]
#[inline(never)]
#[unsafe(link_section = ".text.resident.pager_jump")]
fn bank_jump(frame: *mut u32, exc_return: u32, ipsr: u32, s: MemStatus, pc: u32) {
    // SAFETY: only this handler mutates the core after `init`.
    let core = unsafe { &mut *CORE.0.get() };
    // SAFETY: word 5 of the stacked frame is LR.
    let lr = unsafe { core::ptr::read_volatile(frame.add(5)) };
    #[cfg(feature = "bank-probe")]
    {
        // SAFETY: word 7 of the stacked frame is the xPSR.
        let xpsr = unsafe { core::ptr::read_volatile(frame.add(7)) };
        for (p, v) in PROBE.iter().zip([pc, lr, xpsr, s.cfsr, s.mmfar, exc_return]) {
            p.store(v, Ordering::Relaxed);
        }
    }
    let bank = core.bank();
    let Ok(j) = core.jump(pc, lr) else { fatal(frame, exc_return, ipsr, s, pc) };
    // SAFETY: words 5 and 6 of the stacked frame: LR and PC. The xPSR
    // stays: a function's entry is outside any IT block, and the branch
    // here had the Thumb bit.
    unsafe {
        core::ptr::write_volatile(frame.add(5), j.lr);
        core::ptr::write_volatile(frame.add(6), j.pc);
    }
    if core.bank() == bank {
        return;
    }
    LINK.store(core.link_map().0, Ordering::Relaxed);
    if j.off != 0 {
        w(MPU_CTRL, mpu::CTRL_OFF);
        barrier();
        for i in (0..POOL_REGIONS as u8).filter(|i| j.off & (1 << i) != 0) {
            set_region(FIRST_POOL_REGION + i, 0, 0);
        }
        w(MPU_CTRL, mpu::CTRL_ON);
        barrier();
    }
    if PagerCore::is_banked(core.page_at(j.pc)) {
        // No page of this bank is mapped yet: the fetch at the new PC
        // faults for certain. Served here, it costs no second exception.
        page_fault(frame, exc_return, ipsr, MemStatus { cfsr: mpu::CFSR_IACCVIOL, mmfar: 0 });
    }
}

/// A fault in the code or the rodata window (or nowhere: a crash).
#[cfg(feature = "paging")]
#[inline(never)]
#[unsafe(link_section = ".text.resident.pager_page")]
fn page_fault(frame: *mut u32, exc_return: u32, ipsr: u32, s: MemStatus) {
    let cfsr = s.cfsr;
    // SAFETY: word 6 of the stacked frame is the PC.
    let pc = unsafe { core::ptr::read_volatile(frame.add(6)) };
    let addr = mpu::fault_address(cfsr, s.mmfar, pc);
    // SAFETY: only this handler mutates the core after `init`.
    let core = unsafe { &mut *CORE.0.get() };
    let action = core.fault(addr, pc);
    #[cfg(feature = "prof")]
    if crate::prof::faults_on() {
        // WP-T-8: off by default; one load and one branch here when off.
        if !matches!(action, Action::Fatal(_)) {
            let loaded = matches!(action, Action::Load { .. });
            // A fault in the window leaves the bank as it is.
            let (addr, pc) = (link_addr(addr), link_addr(pc));
            crate::prof::log_fault(addr, pc, cfsr & mpu::CFSR_MMARVALID != 0, loaded);
        }
    }
    match action {
        Action::Remap(m) => {
            w(MPU_CTRL, mpu::CTRL_OFF);
            barrier();
            map(m);
            w(MPU_CTRL, mpu::CTRL_ON);
            barrier();
        }
        Action::Load { map: m, nor_offset, phys, unmap, bounce } => {
            // The instruction gives up its own line: copy it out first
            // (from the page store; its line is about to be overwritten).
            let tramp = if bounce {
                // SAFETY: word 7 of the stacked frame is the xPSR.
                let xpsr = unsafe { core::ptr::read_volatile(frame.add(7)) };
                match prepare_bounce(core, pc, xpsr) {
                    Some(t) => Some(t),
                    None => fatal(frame, exc_return, ipsr, s, addr),
                }
            } else {
                None
            };
            // No watchdog feed here: a line read takes ~175 us, and a
            // system that only faults pages in is not making progress.
            w(MPU_CTRL, mpu::CTRL_OFF);
            barrier();
            if let Some(u) = unmap {
                map(u);
            }
            let t0 = crate::time::now_us_raw();
            let store = STORE.load(Ordering::Relaxed);
            // SAFETY: `phys` is a line of SRAM2/3 that no mapped region
            // covers (the core unmapped it).
            let ok = unsafe { read_line(store + nor_offset, phys) };
            let dt = crate::time::now_us_raw().wrapping_sub(t0);
            // SAFETY: word 7 of the stacked frame is the xPSR.
            match By::of(unsafe { core::ptr::read_volatile(frame.add(7)) }, crate::executor::RT_IRQ) {
                By::Rt => {}
                By::Thread => LOADS_THREAD.store(LOADS_THREAD.load(Ordering::Relaxed) + 1, Ordering::Relaxed),
                By::Irq => LOADS_IRQ.store(LOADS_IRQ.load(Ordering::Relaxed) + 1, Ordering::Relaxed),
            }
            LOAD_US.fetch_add(dt, Ordering::Relaxed);
            LOAD_MAX_US.fetch_max(dt, Ordering::Relaxed);
            if ok {
                map(m);
                if let Some((at, xpsr)) = tramp {
                    // Return into the trampoline (the barrier below makes
                    // its instructions visible to the fetch).
                    // SAFETY: words 6 and 7 of the stacked frame: PC, xPSR.
                    unsafe {
                        core::ptr::write_volatile(frame.add(6), at);
                        core::ptr::write_volatile(frame.add(7), xpsr);
                    }
                }
                w(MPU_CTRL, mpu::CTRL_ON);
                barrier();
            } else {
                LOAD_ERRORS.fetch_add(1, Ordering::Relaxed);
                if let Some(fix) = core.abort_load(phys) {
                    map(fix);
                }
                w(MPU_CTRL, mpu::CTRL_ON);
                barrier();
                fatal(frame, exc_return, ipsr, s, addr);
            }
        }
        Action::Fatal(_) => fatal(frame, exc_return, ipsr, s, addr),
    }
}

#[cold]
fn fatal(frame: *mut u32, exc_return: u32, ipsr: u32, s: MemStatus, addr: u32) -> ! {
    crate::persist::record_fault(frame as usize, exc_return, ipsr, s);
    #[cfg(feature = "paging")]
    let loads = stats().loads;
    #[cfg(not(feature = "paging"))]
    let loads = 0;
    crate::persist::note_pager(link_addr(addr), loads);
    crate::wdt::reboot_after_fault()
}
