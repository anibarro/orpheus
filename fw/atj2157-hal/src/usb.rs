//! USB 2.0 device controller, `0xC0140000` (06-connectivity §2;
//! `yoton/re/usb_controller.md`; port `usb-atj2157.c` [HW]).
//!
//! A Faraday FOTG210-style device core whose data path is an Actions DMA
//! engine: channel 0 serves EP0 (SETUP packets and control data), channels
//! 1–4 serve FIFOs 0–3. The CPU never touches FIFO data. Completion of a
//! USB DMA is polled (no interrupt for it is known, U-USB-3); SETUP, FIFO
//! OUT data and bus events arrive on IRQ 12.
//!
//! Implements `embassy-usb-driver` 0.3 so `embassy-usb` handles enumeration
//! and the classes. EP0 data moves one packet per DMA (≤ 64 bytes), so
//! control transfers of any length work without relying on the DMA to
//! split them (U-USB-2). Buffers handed to the USB DMA must be in SRAM0 and
//! word aligned; others go through a bounce buffer.
//!
//! `Bus::poll` reports bus events and SETUP packets (one future since
//! `embassy-usb-driver` 0.3; before, `ControlPipe::setup` was a second one
//! that embassy-usb dropped whenever a bus event won its `select`).
//!
//! Robustness (USB-W1, 06-connectivity §2.6). The host abandons control
//! transfers the device is slow to finish, and bus events arrive in the
//! middle of them. So:
//!
//! * the SETUP read is drop-safe: whatever ends it (success, failure, the
//!   future dropped mid-DMA) unmasks the SETUP interrupt again and aborts
//!   the EP0 DMA (before USB-W1 a drop left the interrupt masked for good:
//!   no SETUP was ever read again, even after re-plugging);
//! * a bus event goes before a SETUP that waits, and a control stage that
//!   a reset or a suspend cuts off is given up, the event left for `poll`;
//! * a data or status stage that a newer SETUP has overtaken (the host
//!   cancelled) is given up instead of being finished into the next
//!   transfer (a late `CX_DONE`/`CX_STALL` lands on whatever runs now);
//! * DMA aborts follow the vendor (`DMA_EN = 0`, channel cleared);
//! * a bus reset re-arms EP0 and wakes every endpoint future;
//! * VBUS removal is reported (`PowerRemoved`) and the next VBUS starts
//!   from a fully re-initialised controller;
//! * a SETUP while suspended counts as a resume;
//! * counters and the last error for `STATS` (`orpheus_proto::devchan::usb`)
//!   and the firmware's liveness check (`orpheus_usb::liveness`).

use core::future::{Future, poll_fn};
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use core::task::Poll;

use orpheus_proto::devchan::usb as uerr;

use atj2157_pac::{Reg, cmu, irq, memctl, rmu};
use drv::{
    Direction, EndpointAddress, EndpointAllocError, EndpointConfig, EndpointDisabledError, EndpointError,
    EndpointInfo, EndpointType, Event, Speed, Unsupported,
};
use embassy_sync::waitqueue::CriticalSectionWaker;
use embassy_time::{Duration, Instant, Timer};
use embassy_usb_driver as drv;

use crate::interrupt::{self, Level};

#[cfg(feature = "usb-iso")]
pub mod iso;

const BASE: usize = 0xC014_0000;
const fn r(off: usize) -> Reg {
    Reg::at(BASE + off)
}
const DMCR: Reg = r(0x100);
const DAR: Reg = r(0x104);
const DTR: Reg = r(0x108);
const SOFFNR: Reg = r(0x10C);
const PHYTMSR: Reg = r(0x114);
const CXFIFO: Reg = r(0x120);
const IDLE: Reg = r(0x124);
const GIMR: Reg = r(0x130);
const GIMR0: Reg = r(0x134);
const GIMR1: Reg = r(0x138);
const GIMR2: Reg = r(0x13C);
const GISR: Reg = r(0x140);
const GISR0: Reg = r(0x144);
const GISR1: Reg = r(0x148);
const GISR2: Reg = r(0x14C);
const fn in_mps(n: usize) -> Reg {
    r(0x160 + 4 * (n - 1))
}
const fn out_mps(n: usize) -> Reg {
    r(0x180 + 4 * (n - 1))
}
const EPMAP14: Reg = r(0x1A0);
const EPMAP58: Reg = r(0x1A4);
const FIFOMAP: Reg = r(0x1A8);
const FIFOCF: Reg = r(0x1AC);
const fn fibc(k: usize) -> Reg {
    r(0x1B0 + 4 * k)
}
const DMA0_CTL: Reg = r(0x300);
const DMA0_ADDR: Reg = r(0x304);
const fn dmak_ctl(k: usize) -> Reg {
    r(0x308 + 8 * k)
}
const fn dmak_addr(k: usize) -> Reg {
    r(0x30C + 8 * k)
}
const DMA_STAT: Reg = r(0x328);
const DMA_EN: Reg = r(0x330);

const DMCR_GLINT_EN: u32 = 1 << 2;
const DMCR_GOSUSP: u32 = 1 << 3;
const DMCR_SFRST: u32 = 1 << 4;
const DMCR_CHIP_EN: u32 = 1 << 5;
const DMCR_HS: u32 = 1 << 6;
const DMCR_FORCE_FS: u32 = 1 << 9;
const DAR_AFT_CONF: u32 = 1 << 7;
const PHY_UNPLUG: u32 = 1;
const CX_DONE: u32 = 1;
const CX_STALL: u32 = 1 << 2;
/// `GISR0` b5: control transfer aborted by a new SETUP [FOTG210]; W1C
/// [ROM 0x2e22].
const CX_COMABT: u32 = 1 << 5;
const EP_STALL: u32 = 1 << 11;
const EP_RSTG: u32 = 1 << 12;
const FIBC_FFRST: u32 = 1 << 12;
const UDMA_START: u32 = 1;
const UDMA_IN: u32 = 1 << 1;

/// Data FIFOs (and so non-control endpoints).
const FIFOS: usize = 4;

static BUS_WAKER: CriticalSectionWaker = CriticalSectionWaker::new();
static SETUP_WAKER: CriticalSectionWaker = CriticalSectionWaker::new();
static FIFO_WAKERS: [CriticalSectionWaker; FIFOS] = [const { CriticalSectionWaker::new() }; FIFOS];
/// Bus events seen by the ISR: bit 0 reset, 1 suspend, 2 resume.
static BUS_EVENTS: AtomicU32 = AtomicU32::new(0);
const EV_RESET: u32 = 1;
const EV_SUSPEND: u32 = 1 << 1;
const EV_RESUME: u32 = 1 << 2;
/// The ISR latched a SETUP (its interrupt masked); `Bus::poll` takes it.
static SETUP_READY: AtomicBool = AtomicBool::new(false);
/// The SETUP interrupt is masked for a SETUP not read yet.
static SETUP_HELD: AtomicBool = AtomicBool::new(false);
/// The last attempt to read a SETUP failed.
static SETUP_FAILING: AtomicBool = AtomicBool::new(false);
/// `Bus::poll` reported a suspend and no resume yet.
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// Per-FIFO "OUT data waiting" flags.
static FIFO_OUT_READY: AtomicU32 = AtomicU32::new(0);
/// Per-FIFO "endpoint enabled" flags (all clear after a bus reset).
static ENABLED: AtomicU32 = AtomicU32::new(0);
/// Statistics (`orpheus_proto::devchan::usb` for the `STATS` words).
pub static RESETS: AtomicU32 = AtomicU32::new(0);
pub static SETUPS: AtomicU32 = AtomicU32::new(0);
pub static DMA_ERRORS: AtomicU32 = AtomicU32::new(0);
/// EP0 stalls sent.
pub static STALLS: AtomicU32 = AtomicU32::new(0);
/// Control transfers given up (overtaken, timed out, reset, read dropped).
pub static ABORTS: AtomicU32 = AtomicU32::new(0);
/// Controller initialisations.
pub static INITS: AtomicU32 = AtomicU32::new(0);
/// Recoveries (liveness re-inits, VBUS re-inits).
pub static REINITS: AtomicU32 = AtomicU32::new(0);
/// `CX_COMABT` found set when reading a SETUP.
pub static COMABTS: AtomicU32 = AtomicU32::new(0);
/// Last error: code | uptime (s) << 8.
static LAST_ERROR: AtomicU32 = AtomicU32::new(0);
static ADDR_PENDING: AtomicU8 = AtomicU8::new(0);
/// Test hook (`usb delay …`): stage << 16 | ms, 0 = none; and `SETUPS` when
/// it was armed.
static DELAY: AtomicU32 = AtomicU32::new(0);
static DELAY_AFTER: AtomicU32 = AtomicU32::new(0);

#[repr(C, align(4))]
struct Aligned<const N: usize>([u8; N]);
static mut SETUP_BUF: Aligned<8> = Aligned([0; 8]);
static mut EP0_BUF: Aligned<64> = Aligned([0; 64]);
/// One bounce buffer for the data FIFOs' transfers whose buffer the DMA
/// cannot reach (unaligned, or outside SRAM0): one packet at a time, held
/// by a [`Bounce`] guard. One, not one per FIFO (PERF-SD: 1.5 KiB of
/// static RAM): the personalities' bulk traffic is one transfer at a time
/// (mass storage) or aligned, and the mass-storage data pieces never
/// bounce (`orpheus_usb::msc::bot` uses the pool's halves and aligned
/// CBW/CSW buffers).
static mut BOUNCE: Aligned<512> = Aligned([0; 512]);
static BOUNCE_HELD: AtomicBool = AtomicBool::new(false);

/// The bounce buffer, taken: released when dropped (also when a transfer
/// is cut off).
struct Bounce;

impl Bounce {
    async fn take() -> Self {
        while BOUNCE_HELD.swap(true, Ordering::Acquire) {
            // WAITS: same executor (the bounce buffer's holder)
            Timer::after_micros(50).await;
        }
        Bounce
    }
    fn buf(&mut self) -> &mut [u8; 512] {
        // SAFETY: only the holder of the one `Bounce` reaches the buffer.
        unsafe { &mut (*(&raw mut BOUNCE)).0 }
    }
}

impl Drop for Bounce {
    fn drop(&mut self) {
        BOUNCE_HELD.store(false, Ordering::Release);
    }
}

fn dma_reachable(p: *const u8, len: usize) -> bool {
    let a = p as usize;
    a.is_multiple_of(4) && a >= 0x0010_0000 && a + len <= 0x0013_8000
}

fn on_irq() {
    let g = GISR.read() & !GIMR.read();
    if g & 4 != 0 {
        let s = GISR2.read() & !GIMR2.read();
        if s & 1 != 0 {
            hw_bus_reset();
            RESETS.fetch_add(1, Ordering::Relaxed);
        }
        GISR2.write(s & 7);
        BUS_EVENTS.fetch_or(s & 7, Ordering::Release);
        BUS_WAKER.wake();
    }
    if g & 1 != 0 {
        let s = GISR0.read() & !GIMR0.read();
        if s & 1 != 0 {
            // Level until the 8 bytes are read: mask it, `Bus::poll`
            // reads the packet and unmasks (also when it is dropped).
            GIMR0.set_bits(1);
            SETUP_HELD.store(true, Ordering::Relaxed);
            SETUP_READY.store(true, Ordering::Release);
            SETUP_WAKER.wake();
            // A SETUP proves the bus is awake: `Bus::poll` turns it into a
            // resume when embassy-usb thinks the bus is suspended.
            if SUSPENDED.load(Ordering::Relaxed) {
                BUS_WAKER.wake();
            }
        }
    }
    if g & 2 != 0 {
        let s = GISR1.read() & !GIMR1.read();
        #[cfg(feature = "usb-iso")]
        let s = iso::service(s);
        for (k, waker) in FIFO_WAKERS.iter().enumerate() {
            let bits = 3u32 << (2 * k);
            if s & bits != 0 {
                GIMR1.set_bits(bits);
                FIFO_OUT_READY.fetch_or(1 << k, Ordering::Release);
                waker.wake();
            }
        }
    }
}

/// Undo all endpoint configuration (bus reset; port/ROM sequence).
fn hw_bus_reset() {
    DAR.write(0);
    DTR.set_bits(1);
    for n in 1..=8 {
        in_mps(n).write(EP_RSTG);
        out_mps(n).write(EP_RSTG);
        in_mps(n).write(0);
        out_mps(n).write(0);
    }
    EPMAP14.write(0x3333_3333);
    EPMAP58.write(0x3333_3333);
    FIFOMAP.write(0x0F0F_0F0F);
    FIFOCF.write(0);
    DMA_EN.write(0);
    DMA0_CTL.write(0);
    for k in 0..FIFOS {
        dmak_ctl(k).write(0);
    }
    DMA_STAT.write(0x001F_001F);
    GIMR1.write(0x000F_00FF);
    ENABLED.store(0, Ordering::Relaxed);
    FIFO_OUT_READY.store(0, Ordering::Relaxed);
    #[cfg(feature = "usb-iso")]
    iso::on_reset();
    DMA_EN.write(1);
    // EP0 starts clean: a SETUP latched before the reset is stale, and the
    // SETUP interrupt is unmasked whatever became of an earlier read (it is
    // level-triggered: a SETUP still in the FIFO is taken again at once).
    SETUP_READY.store(false, Ordering::Relaxed);
    SETUP_HELD.store(false, Ordering::Relaxed);
    SUSPENDED.store(false, Ordering::Relaxed);
    GIMR0.clear_bits(1);
    // Endpoint futures waiting for FIFO data see their endpoint disabled and end
    // (before USB-W1 a bulk OUT read pending at a reset waited for ever).
    for w in &FIFO_WAKERS {
        w.wake();
    }
}

/// Why a USB DMA did not finish.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fail {
    Dma,
    Timeout,
    Reset,
    /// The control transfer was cut off ([`cut_off`]; EP0 data stages only).
    CutOff(u8),
}

/// Wait for a USB DMA channel: `done` / `err` bits of `DMA_STAT`, at most
/// `limit_ms`. `control`: give up when the control transfer is cut off
/// (EP0 data stages).
async fn dma_wait(done: u32, err: u32, control: bool, limit_ms: u16) -> Result<(), Fail> {
    let start = Instant::now();
    // A reset since the start ends the transfer. (Not the sticky
    // `BUS_EVENTS` bit: it stays set until `Bus::poll` runs, so every DMA
    // in between failed at once and a SETUP read retried without yielding.)
    let epoch = RESETS.load(Ordering::Relaxed);
    let mut spins = 0u32;
    loop {
        let s = DMA_STAT.read();
        if s & err != 0 {
            DMA_STAT.write(err | done);
            DMA_ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(Fail::Dma);
        }
        if s & done != 0 {
            DMA_STAT.write(done);
            return Ok(());
        }
        if GISR2.read() & 1 != 0 || RESETS.load(Ordering::Relaxed) != epoch {
            return Err(Fail::Reset);
        }
        if control && let Some(code) = cut_off() {
            return Err(Fail::CutOff(code));
        }
        spins += 1;
        if spins > 200 {
            let waited = start.elapsed();
            if waited > Duration::from_millis(u64::from(limit_ms)) {
                DMA_ERRORS.fetch_add(1, Ordering::Relaxed);
                return Err(Fail::Timeout);
            }
            if waited.as_micros() >= u64::from(SPIN_US.load(Ordering::Relaxed)) {
                // WAITS: hardware (the DMA)
                Timer::after_micros(20).await;
            }
        }
        // ≈ 1 µs between polls: the bus stays with the DMAs (PERF-SD
        // round 2, `delay::pause`).
        crate::delay::pause();
    }
}

/// How long a bulk wait spins before it sleeps (µs; 0 = the 200 polls of
/// before): the card reader's transport sets it for its session (PERF-SD
/// round 2). A sleeping wait sends the task back through the executor and
/// everything its `select` polls, whose code lines then load again: at a
/// few hundred µs per round trip, more than the transfer itself.
static SPIN_US: AtomicU32 = AtomicU32::new(0);

/// See [`SPIN_US`]: bulk DMA waits and the wait for OUT data spin up to
/// `us` µs before they sleep.
pub fn set_spin(us: u32) {
    SPIN_US.store(us, Ordering::Relaxed);
}

/// Abort a USB DMA channel the vendor's way [UD 0x10b27c, ROM 0x4c06]:
/// `DMA_EN = 0` stops the engine, then the channel is cleared. (Writing the
/// channel's control word alone, as before USB-W1, is not known to stop a
/// running transfer.) A bulk DMA running at the same time is cut too and
/// ends in its own timeout; this only happens on paths that already fail.
fn abort_dma(ctl: Reg, stat: u32) {
    DMA_EN.write(0);
    ctl.write(0);
    DMA_STAT.write(stat);
    DMA_EN.write(1);
}

/// Aborts the EP0 DMA unless forgotten (the transfer finished): covers the
/// future being dropped mid-transfer.
struct Ep0Dma;

impl Drop for Ep0Dma {
    fn drop(&mut self) {
        abort_dma(DMA0_CTL, 0x0001_0001);
    }
}

async fn ep0_dma(addr: u32, len: usize, input: bool, control: bool) -> Result<(), Fail> {
    DMA0_CTL.write(((len as u32) << 8) | if input { UDMA_IN } else { 0 });
    DMA0_ADDR.write(addr);
    DMA_EN.write(1);
    let guard = Ep0Dma;
    DMA0_CTL.set_bits(UDMA_START);
    let r = dma_wait(1, 1 << 16, control, DMA_MS).await;
    if r.is_ok() {
        core::mem::forget(guard);
    }
    r
}

/// Record the last error (`orpheus_proto::devchan::usb::ERR_*`).
pub fn note_error(code: u8) {
    let s = (crate::time::now_us() / 1_000_000) as u32;
    LAST_ERROR.store(u32::from(code) | s << 8, Ordering::Relaxed);
}

/// The last error: code | uptime (s) << 8.
#[must_use]
pub fn last_error() -> u32 {
    LAST_ERROR.load(Ordering::Relaxed)
}

/// A recovery (re-initialisation) with its reason code.
pub fn note_recovery(code: u8) {
    REINITS.fetch_add(1, Ordering::Relaxed);
    note_error(code);
}

/// A SETUP waits unread (its interrupt masked), or the last read failed.
/// Software flags only: safe while the controller is powered down.
#[must_use]
pub fn setup_waiting() -> bool {
    SETUP_HELD.load(Ordering::Relaxed) || SETUP_FAILING.load(Ordering::Relaxed)
}

/// Give up the running control transfer.
fn give_up(code: u8) -> EndpointDisabledError {
    ABORTS.fetch_add(1, Ordering::Relaxed);
    note_error(code);
    EndpointDisabledError
}

fn ep0_fail(f: Fail) -> EndpointDisabledError {
    give_up(match f {
        Fail::Dma => uerr::ERR_DATA_DMA,
        Fail::Timeout => uerr::ERR_DATA_TIMEOUT,
        Fail::Reset => uerr::ERR_RESET,
        Fail::CutOff(code) => code,
    })
}

/// The running control transfer can no longer complete, and why: a newer
/// SETUP waits (the host gave up on it), or the bus was reset or suspended
/// since `Bus::poll` returned its SETUP (`poll` takes every bus event
/// before it reads one). Looks only: `poll` reports what happened.
fn cut_off() -> Option<u8> {
    if SETUP_READY.load(Ordering::Acquire) {
        Some(uerr::ERR_OVERTAKEN)
    } else if BUS_EVENTS.load(Ordering::Acquire) & (EV_RESET | EV_SUSPEND) != 0 {
        Some(uerr::ERR_RESET)
    } else {
        None
    }
}

/// Give the running control transfer up if it was cut off.
fn check_cut_off() -> Result<(), EndpointDisabledError> {
    cut_off().map_or(Ok(()), |code| Err(give_up(code)))
}

/// Where the `usb delay` test hook holds the next control transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Before the SETUP packet is read.
    Setup = 1,
    /// Before the data stage.
    Data = 2,
    /// Before the status stage (`CX_DONE`).
    Status = 3,
}

/// Test hook (USB-W1, development builds): hold the next control transfer
/// at `stage` for `ms` (at most 5 s), as a USB task late by that much would.
/// The USB task awaits a timer meanwhile; nothing else is blocked.
pub fn delay_next(stage: Stage, ms: u32) {
    DELAY_AFTER.store(SETUPS.load(Ordering::Relaxed), Ordering::Relaxed);
    DELAY.store((stage as u32) << 16 | ms.min(5000), Ordering::Relaxed);
}

async fn test_delay(stage: Stage) {
    let d = DELAY.load(Ordering::Relaxed);
    if d == 0 || d >> 16 != stage as u32 {
        return;
    }
    // Not the transfer that armed it (its own status stage).
    if stage != Stage::Setup && SETUPS.load(Ordering::Relaxed) == DELAY_AFTER.load(Ordering::Relaxed) {
        return;
    }
    DELAY.store(0, Ordering::Relaxed);
    Timer::after_millis(u64::from(d & 0xFFFF)).await;
}

/// Software state of a fresh controller.
fn reset_soft_state() {
    SETUP_READY.store(false, Ordering::Relaxed);
    SETUP_HELD.store(false, Ordering::Relaxed);
    SETUP_FAILING.store(false, Ordering::Relaxed);
    SUSPENDED.store(false, Ordering::Relaxed);
    BUS_EVENTS.store(0, Ordering::Relaxed);
    FIFO_OUT_READY.store(0, Ordering::Relaxed);
    ENABLED.store(0, Ordering::Relaxed);
    for w in &FIFO_WAKERS {
        w.wake();
    }
    SETUP_WAKER.wake();
    BUS_WAKER.wake();
    INITS.fetch_add(1, Ordering::Relaxed);
}

/// The interrupt's level: `Normal`, with an isochronous handler bound
/// [`iso::LEVEL`].
fn level() -> Level {
    #[cfg(feature = "usb-iso")]
    if iso::bound() {
        return iso::LEVEL;
    }
    Level::Normal
}
/// The critical section masks the interrupt at either level: what it guards
/// (the MPU's change of region, `pager::lend_region`; the class's state) is
/// safe from the packet handler.
const _: () = assert!(Level::Normal.byte() >= interrupt::CS_BASEPRI);

/// Reset and re-initialise the controller in place (detached).
fn reinit_controller() {
    interrupt::disable(irq::USB);
    PHYTMSR.set_bits(PHY_UNPLUG);
    DMA_EN.write(0);
    hw_init();
}

/// Power up the controller (ROM/UDISK sequence [HW]) and leave it detached.
fn hw_init() {
    reset_soft_state();
    // VERBATIM(boot ROM 0x23c4 / port usb_init_device)
    atj2157_pac::pmu::VOUT_CTL.set_bits(1 << 29);
    crate::delay::spin_us(5);
    atj2157_pac::pmu::VOUT_CTL.set_bits(1 << 28);
    memctl::MASTER_EN.set_bits(0xFF);
    cmu::CLKEN0.set_bits(cmu::clken0::USB | cmu::clken0::DMA);
    rmu::RST0.clear_bits(rmu::rst0::USB2);
    crate::delay::spin_us(10);
    rmu::RST0.set_bits(rmu::rst0::USB2);
    crate::delay::spin_us(10);
    Reg::at(0xC000_1100).write(0x3055); // USB PHY clock, VERBATIM
    rmu::RST0.clear_bits(rmu::rst0::USB);
    crate::delay::spin_us(10);
    rmu::RST0.set_bits(rmu::rst0::USB);
    crate::delay::spin_us(10);
    PHYTMSR.set_bits(PHY_UNPLUG);
    IDLE.write(7);
    DMCR.set_bits(DMCR_CHIP_EN);
    DTR.set_bits(1);
    DMCR.set_bits(DMCR_SFRST);
    for _ in 0..1_000_000 {
        if DMCR.read() & DMCR_SFRST == 0 {
            break;
        }
    }
    DMCR.set_bits(0x02);
    GISR0.write(0x20);
    GISR2.write(0x1FF);
    GIMR.write(0);
    GIMR0.write(0x3E);
    GIMR1.write(0x000F_00FF);
    GIMR2.write(0x7F8);
    DMA_STAT.write(0x001F_001F);
    r(0x32C).write(0x001F_001F);
    r(0x334).write(0);
    r(0x338).write(1);
    r(0x03C).write(0);
    r(0x1C8).modify(|v| v & 0x3FFF_FFFE);
    DMA_EN.write(1);
    DMCR.clear_bits(DMCR_FORCE_FS);
    DMCR.set_bits(DMCR_GLINT_EN);
    interrupt::install(irq::USB, level(), on_irq);
}

/// VBUS present (`WAKE_PD` bit 30 or DC5V ADC > 0x200) [code].
#[must_use]
pub fn vbus_present() -> bool {
    atj2157_pac::pmu::WAKE_PD.read() & (1 << 30) != 0 || atj2157_pac::pmu::DC5VADC_DATA.read() & 0x3FF > 0x200
}

/// SOF frame number (a host is sending SOFs when it changes).
#[must_use]
pub fn frame_number() -> u32 {
    SOFFNR.read() & 0x7FF
}

#[must_use]
pub fn high_speed() -> bool {
    DMCR.read() & DMCR_HS != 0
}

/// Soft detach / attach (D+ pull-up).
pub fn set_attached(on: bool) {
    if on {
        PHYTMSR.clear_bits(PHY_UNPLUG);
    } else {
        PHYTMSR.set_bits(PHY_UNPLUG);
    }
}

/// The speed the bus runs at. Valid from the first SETUP after a reset on:
/// the reset interrupt may come before the high-speed handshake is over.
fn speed() -> Speed {
    if high_speed() { Speed::High } else { Speed::Full }
}

#[derive(Clone, Copy)]
struct EpAlloc {
    used: bool,
    addr: u8,
    ep_type: EndpointType,
    /// Max packet size at high speed and at full speed.
    mps: u16,
    fs_mps: u16,
}

/// The driver. One per program.
pub struct Driver {
    eps: [EpAlloc; FIFOS],
}

impl Driver {
    /// Power the controller up (detached). The bus attaches on
    /// `Bus::enable`.
    #[must_use]
    pub fn new() -> Self {
        hw_init();
        Self {
            eps: [EpAlloc { used: false, addr: 0, ep_type: EndpointType::Bulk, mps: 0, fs_mps: 0 }; FIFOS],
        }
    }

    fn alloc(
        &mut self,
        dir: Direction,
        c: &EndpointConfig,
    ) -> Result<(usize, EndpointInfo), EndpointAllocError> {
        if c.ep_type == EndpointType::Control {
            return Err(EndpointAllocError);
        }
        let k = self.eps.iter().position(|e| !e.used).ok_or(EndpointAllocError)?;
        // Endpoint numbers 1..=4 = FIFO index + 1 unless the class asks.
        let num = c.addr.map_or(k + 1, |a| a.index());
        if num == 0 || num > 8 {
            return Err(EndpointAllocError);
        }
        let addr = EndpointAddress::from_parts(num, dir);
        self.eps[k] = EpAlloc {
            used: true,
            addr: addr.into(),
            ep_type: c.ep_type,
            mps: c.max_packet_size,
            fs_mps: c.full_speed_max_packet_size,
        };
        let mut info = EndpointInfo::new(addr, c.ep_type, c.max_packet_size, c.interval);
        info.full_speed_max_packet_size = c.full_speed_max_packet_size;
        Ok((k, info))
    }
}

impl Default for Driver {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> drv::Driver<'a> for Driver {
    type EndpointOut = EndpointOut;
    type EndpointIn = EndpointIn;
    type Bus = Bus;

    fn max_speed(&self) -> Speed {
        Speed::High
    }

    fn alloc_endpoint_out(&mut self, config: &EndpointConfig) -> Result<EndpointOut, EndpointAllocError> {
        let (k, info) = self.alloc(Direction::Out, config)?;
        Ok(EndpointOut { k, info })
    }

    fn alloc_endpoint_in(&mut self, config: &EndpointConfig) -> Result<EndpointIn, EndpointAllocError> {
        let (k, info) = self.alloc(Direction::In, config)?;
        Ok(EndpointIn { k, info })
    }

    fn start(self, control_max_packet_size: u16) -> Bus {
        Bus {
            eps: self.eps,
            powered: false,
            replugged: false,
            speed: Speed::Full,
            control_mps: control_max_packet_size,
        }
    }
}

/// VBUS is checked this often while waiting for bus events; absent three
/// times in a row = removed.
const VBUS_POLL_MS: u64 = 250;

pub struct Bus {
    eps: [EpAlloc; FIFOS],
    powered: bool,
    /// VBUS went away since the controller was initialised.
    replugged: bool,
    /// The speed embassy-usb was told with the last `Event::Reset`.
    speed: Speed,
    control_mps: u16,
}

/// What `Bus::poll` woke up for.
enum Woken {
    Event(Event),
    Setup,
    Tick,
}

/// The next bus event the ISR recorded (or a resume proven by a SETUP).
fn take_bus_event() -> Option<Event> {
    let ev = BUS_EVENTS.swap(0, Ordering::Acquire);
    if ev & EV_RESET != 0 {
        ADDR_PENDING.store(0, Ordering::Relaxed);
        SUSPENDED.store(false, Ordering::Relaxed);
        Some(Event::Reset(speed()))
    } else if ev & EV_RESUME != 0 {
        SUSPENDED.store(false, Ordering::Relaxed);
        Some(Event::Resume)
    } else if ev & EV_SUSPEND != 0 {
        SUSPENDED.store(true, Ordering::Relaxed);
        Some(Event::Suspend)
    } else if SUSPENDED.load(Ordering::Relaxed) && SETUP_READY.load(Ordering::Acquire) {
        // A missed resume interrupt: the handlers hear of the resume
        // before the SETUP is served.
        SUSPENDED.store(false, Ordering::Relaxed);
        Some(Event::Resume)
    } else {
        None
    }
}

impl Bus {
    fn fifo_of(&self, addr: EndpointAddress) -> Option<usize> {
        let a: u8 = addr.into();
        self.eps.iter().position(|e| e.used && e.addr == a)
    }

    /// Read the SETUP the ISR latched. `None`: it is gone or could not be
    /// read; look again.
    async fn read_setup(&mut self) -> Option<Event> {
        // Dropped here: the SETUP stays latched and is taken next time.
        test_delay(Stage::Setup).await;
        if BUS_EVENTS.load(Ordering::Acquire) != 0 || !SETUP_READY.load(Ordering::Acquire) {
            return None;
        }
        // The first SETUP after a reset (address still 0) proves the speed.
        // If the reset was reported with the other one (the interrupt came
        // before the handshake was over), report it again: embassy-usb
        // answers with the descriptors of the speed it was told.
        if DAR.read() & 0x7F == 0 && self.speed != speed() {
            self.speed = speed();
            return Some(Event::Reset(self.speed));
        }
        SETUP_READY.store(false, Ordering::Relaxed);
        // From here on, however this ends, the interrupt is unmasked
        // again: USB-W1.
        let mut read = SetupRead { lost: true };
        if GISR0.read() & CX_COMABT != 0 {
            // The previous control transfer was cut by this SETUP
            // [FOTG210]; cleared as the FOTG210 driver does.
            GISR0.write(CX_COMABT);
            COMABTS.fetch_add(1, Ordering::Relaxed);
        }
        let buf = (&raw mut SETUP_BUF) as u32;
        let r = ep0_dma(buf, 8, false, false).await;
        // A reset or a suspend during the read makes the SETUP stale.
        let stale = BUS_EVENTS.load(Ordering::Acquire) & (EV_RESET | EV_SUSPEND) != 0;
        read.lost = r.is_ok() && stale;
        SETUP_FAILING.store(r.is_err(), Ordering::Relaxed);
        match r {
            Ok(()) if stale => return None,
            Ok(()) => {
                SETUPS.fetch_add(1, Ordering::Relaxed);
                // SAFETY: the DMA has finished writing the 8 bytes; only
                // this task touches SETUP_BUF.
                let setup = unsafe { (*(&raw const SETUP_BUF)).0 };
                drop(read);
                return Some(Event::Setup(setup));
            }
            Err(f) => note_error(if f == Fail::Reset { uerr::ERR_SETUP_LOST } else { uerr::ERR_SETUP_DMA }),
        }
        drop(read);
        // Never retry without yielding: a SETUP whose read keeps failing
        // would spin here and starve the executor.
        // WAITS: rest
        Timer::after_micros(100).await;
        None
    }
}

/// Set or clear an endpoint's STALL (clearing resets the data toggle).
fn set_stall(ep_addr: EndpointAddress, stalled: bool) {
    let n = ep_addr.index();
    let reg = if ep_addr.is_in() { in_mps(n) } else { out_mps(n) };
    if stalled {
        reg.set_bits(EP_STALL);
    } else {
        reg.clear_bits(EP_STALL);
        reg.set_bits(EP_RSTG);
        reg.clear_bits(EP_RSTG);
    }
}

fn is_stalled(ep_addr: EndpointAddress) -> bool {
    let n = ep_addr.index();
    let reg = if ep_addr.is_in() { in_mps(n) } else { out_mps(n) };
    reg.read() & EP_STALL != 0
}

impl drv::Bus for Bus {
    async fn enable(&mut self) {
        if core::mem::take(&mut self.replugged) {
            // VBUS came back: start from a fresh controller (USB-W1), as
            // every personality switch does, whatever the last cable left.
            reinit_controller();
            note_recovery(uerr::ERR_VBUS_REINIT);
        }
        set_attached(false);
        Timer::after_millis(20).await;
        set_attached(true);
    }

    async fn disable(&mut self) {
        set_attached(false);
    }

    async fn poll(&mut self) -> Event {
        if !self.powered {
            // Wait for VBUS, then report power once.
            loop {
                if vbus_present() {
                    self.powered = true;
                    return Event::PowerDetected;
                }
                Timer::after_millis(50).await;
            }
        }
        let mut gone = 0u8;
        loop {
            let mut tick = Timer::after_millis(VBUS_POLL_MS);
            // One turn for the other tasks before each request, also when it
            // is there already (UPD-TURN): a run of requests with work in
            // them, an update's chunks, kept them from running for good.
            let mut turn = orpheus_power::pace::Turn::default();
            let ev = poll_fn(|cx| {
                BUS_WAKER.register(cx.waker());
                SETUP_WAKER.register(cx.waker());
                if let Some(e) = take_bus_event() {
                    return Poll::Ready(Woken::Event(e));
                }
                let ready = SETUP_READY.load(Ordering::Acquire);
                if turn.take(ready) {
                    return Poll::Ready(Woken::Setup);
                }
                if ready {
                    cx.waker().wake_by_ref();
                }
                if Pin::new(&mut tick).poll(cx).is_ready() {
                    return Poll::Ready(Woken::Tick);
                }
                Poll::Pending
            })
            .await;
            match ev {
                Woken::Event(e) => {
                    if let Event::Reset(s) = e {
                        self.speed = s;
                    }
                    return e;
                }
                Woken::Setup => {
                    if let Some(e) = self.read_setup().await {
                        return e;
                    }
                    continue;
                }
                Woken::Tick => {}
            }
            if vbus_present() {
                gone = 0;
            } else {
                gone += 1;
                if gone >= 3 {
                    // Cable out: embassy-usb detaches (`disable`) and waits
                    // for power again; `enable` then re-initialises.
                    self.powered = false;
                    self.replugged = true;
                    return Event::PowerRemoved;
                }
            }
        }
    }

    fn control_max_packet_size(&self) -> usize {
        usize::from(self.control_mps)
    }

    async fn control_data_out(&mut self, buf: &mut [u8]) -> Result<usize, EndpointError> {
        test_delay(Stage::Data).await;
        for part in buf.chunks_mut(64) {
            check_cut_off()?;
            ep0_dma((&raw mut EP0_BUF) as u32, part.len(), false, true).await.map_err(ep0_fail)?;
            // A SETUP that arrived meanwhile may be what the DMA just read.
            check_cut_off()?;
            // SAFETY: DMA finished; only the control stages use EP0_BUF.
            let src = unsafe { &(*(&raw const EP0_BUF)).0 };
            part.copy_from_slice(&src[..part.len()]);
        }
        Ok(buf.len())
    }

    /// (`needs_zlp`: no DMA for the empty packet, `CX_DONE` ends the data
    /// stage; as before `embassy-usb-driver` 0.3.)
    async fn control_data_in(&mut self, data: &[u8], _needs_zlp: bool) -> Result<(), EndpointDisabledError> {
        test_delay(Stage::Data).await;
        for chunk in data.chunks(64) {
            check_cut_off()?;
            // SAFETY: only the control stages use EP0_BUF, and no DMA is
            // running on it.
            let dst = unsafe { &mut (*(&raw mut EP0_BUF)).0 };
            dst[..chunk.len()].copy_from_slice(chunk);
            ep0_dma((&raw mut EP0_BUF) as u32, chunk.len(), true, true).await.map_err(ep0_fail)?;
        }
        test_delay(Stage::Status).await;
        check_cut_off()?;
        CXFIFO.set_bits(CX_DONE);
        Ok(())
    }

    async fn control_accept(&mut self) {
        test_delay(Stage::Status).await;
        // Finishing a transfer the host gave up would finish the next one.
        if check_cut_off().is_ok() {
            CXFIFO.set_bits(CX_DONE);
        }
    }

    async fn control_reject(&mut self) {
        if check_cut_off().is_ok() {
            STALLS.fetch_add(1, Ordering::Relaxed);
            CXFIFO.set_bits(CX_STALL);
        }
    }

    async fn control_accept_set_address(&mut self, addr: u8) {
        if check_cut_off().is_ok() {
            DAR.modify(|v| (v & DAR_AFT_CONF) | u32::from(addr & 0x7F));
            CXFIFO.set_bits(CX_DONE);
        }
    }

    async fn endpoint_set_enabled(&mut self, ep_addr: EndpointAddress, enabled: bool) {
        if ep_addr.index() == 0 {
            return;
        }
        let Some(k) = self.fifo_of(ep_addr) else { return };
        let n = ep_addr.index();
        let e = self.eps[k];
        if !enabled {
            ENABLED.fetch_and(!(1 << k), Ordering::AcqRel);
            FIFOCF.modify(|v| v & !(0xFF << (8 * k)));
            FIFO_WAKERS[k].wake();
            return;
        }
        let mps = u32::from(if high_speed() { e.mps } else { e.fs_mps });
        let ty = match e.ep_type {
            EndpointType::Isochronous => 1,
            EndpointType::Bulk => 2,
            EndpointType::Interrupt => 3,
            EndpointType::Control => 0,
        };
        if ep_addr.is_in() {
            in_mps(n).write(mps);
            // EP map byte for n: bits[1:0] IN FIFO.
            let (reg, sh) = if n <= 4 { (EPMAP14, 8 * (n - 1)) } else { (EPMAP58, 8 * (n - 5)) };
            reg.modify(|v| (v & !(0x3 << sh)) | ((k as u32) << sh));
            FIFOMAP.modify(|v| (v & !(0xFF << (8 * k))) | ((0x10 | n as u32) << (8 * k)));
        } else {
            out_mps(n).write(mps);
            let (reg, sh) = if n <= 4 { (EPMAP14, 8 * (n - 1) + 4) } else { (EPMAP58, 8 * (n - 5) + 4) };
            reg.modify(|v| (v & !(0x3 << sh)) | ((k as u32) << sh));
            FIFOMAP.modify(|v| (v & !(0xFF << (8 * k))) | ((n as u32) << (8 * k)));
        }
        FIFOCF.modify(|v| (v & !(0xFF << (8 * k))) | ((0x20 | ty) << (8 * k)));
        DAR.set_bits(DAR_AFT_CONF);
        ENABLED.fetch_or(1 << k, Ordering::AcqRel);
    }

    fn endpoint_is_enabled(&mut self, ep_addr: EndpointAddress) -> bool {
        ep_addr.index() == 0 || self.fifo_of(ep_addr).is_some_and(enabled)
    }

    async fn endpoint_set_stalled(&mut self, ep_addr: EndpointAddress, stalled: bool) {
        if ep_addr.index() != 0 {
            set_stall(ep_addr, stalled);
        } else if stalled {
            STALLS.fetch_add(1, Ordering::Relaxed);
            CXFIFO.set_bits(CX_STALL);
        }
    }

    fn endpoint_is_stalled(&mut self, ep_addr: EndpointAddress) -> bool {
        ep_addr.index() != 0 && is_stalled(ep_addr)
    }

    async fn remote_wakeup(&mut self) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
}

/// A SETUP read in progress: unmasks the SETUP interrupt when it ends,
/// also when the future is dropped (`lost`).
struct SetupRead {
    lost: bool,
}

impl Drop for SetupRead {
    fn drop(&mut self) {
        if self.lost {
            ABORTS.fetch_add(1, Ordering::Relaxed);
            note_error(uerr::ERR_SETUP_LOST);
        }
        SETUP_HELD.store(false, Ordering::Relaxed);
        GIMR0.clear_bits(1);
    }
}

/// The host has configured the device (and no bus reset came since).
#[must_use]
pub fn configured() -> bool {
    ENABLED.load(Ordering::Acquire) != 0
}

/// FIFO `k`'s endpoint is enabled (the host configured the device).
fn enabled(k: usize) -> bool {
    ENABLED.load(Ordering::Acquire) & (1 << k) != 0
}

async fn wait_enabled(k: usize) {
    while !enabled(k) {
        // WAITS: same executor (the bus events)
        Timer::after_millis(5).await;
    }
}

/// An endpoint's data with the packet size of the speed the bus runs at
/// (the allocated one until the host has enabled it).
fn info_now(k: usize, info: &EndpointInfo) -> EndpointInfo {
    let mut i = *info;
    if enabled(k) && !high_speed() {
        i.max_packet_size = i.full_speed_max_packet_size;
    }
    i
}

pub struct EndpointIn {
    k: usize,
    info: EndpointInfo,
}

impl drv::Endpoint for EndpointIn {
    fn info(&self) -> EndpointInfo {
        info_now(self.k, &self.info)
    }
    async fn wait_enabled(&mut self) {
        wait_enabled(self.k).await;
    }
    fn is_enabled(&self) -> bool {
        enabled(self.k)
    }
    async fn set_stalled(&mut self, stalled: bool) {
        set_stall(self.info.addr, stalled);
    }
    fn is_stalled(&self) -> bool {
        is_stalled(self.info.addr)
    }
}

impl drv::EndpointIn for EndpointIn {
    async fn write_transfer(&mut self, buf: &[u8], _needs_zlp: bool) -> Result<(), EndpointError> {
        let k = self.k;
        if !enabled(k) {
            return Err(EndpointError::Disabled);
        }
        if buf.is_empty() {
            // Zero-length packets (also `needs_zlp`): not yet supported by
            // this controller driver (U-USB-2); report success so callers
            // proceed.
            return Ok(());
        }
        // One DMA start per 64 KiB: the controller packetises it. A buffer
        // the DMA cannot reach goes through the bounce buffer 512 B at a
        // time (before PERF-SD a longer one sent the bounce buffer's
        // 512 B and then whatever followed it).
        let direct = dma_reachable(buf.as_ptr(), buf.len());
        let mut bounce = if direct { None } else { Some(Bounce::take().await) };
        for piece in buf.chunks(if direct { 65536 } else { 512 }) {
            let mut addr = piece.as_ptr() as u32;
            if let Some(b) = bounce.as_mut() {
                let b = b.buf();
                b[..piece.len()].copy_from_slice(piece);
                addr = b.as_ptr() as u32;
            }
            dmak_ctl(k).write(((piece.len() as u32) << 8) | UDMA_IN);
            dmak_addr(k).write(addr);
            DMA_EN.write(1);
            dmak_ctl(k).set_bits(UDMA_START);
            if let Err(f) = dma_wait(1 << (1 + k), 1 << (17 + k), false, DMA_MS).await {
                return Err(bulk_fail(k, f));
            }
        }
        Ok(())
    }
}

impl EndpointIn {
    /// Stall this endpoint until the host clears it.
    pub fn stall(&mut self) {
        set_stall(self.info.addr, true);
    }
    #[must_use]
    pub fn stalled(&self) -> bool {
        is_stalled(self.info.addr)
    }

    /// Start sending `buf` as one transfer (the controller packetises
    /// it) and return at once; [`InFlight::wait`] waits for its end.
    /// `None` (nothing started): not configured, empty, longer than
    /// 64 KiB, or not DMA-reachable: send it with `write_transfer` instead. PERF-SD
    /// round 2: the card reader's transport starts a piece, reads the next
    /// one from the card meanwhile, then waits, all in one poll.
    ///
    /// # Safety
    /// The returned guard must not be forgotten (`mem::forget`): dropping
    /// it stops the DMA, which reads `buf` until then.
    pub unsafe fn start<'a>(&'a mut self, buf: &'a [u8]) -> Option<InFlight<'a>> {
        if !enabled(self.k) || buf.is_empty() || buf.len() > 65536 || !dma_reachable(buf.as_ptr(), buf.len())
        {
            return None;
        }
        let k = self.k;
        dmak_ctl(k).write(((buf.len() as u32) << 8) | UDMA_IN);
        dmak_addr(k).write(buf.as_ptr() as u32);
        DMA_EN.write(1);
        dmak_ctl(k).set_bits(UDMA_START);
        Some(InFlight { k, limit_ms: DMA_MS, out: false, done: false, _buf: core::marker::PhantomData })
    }
}

/// A bulk DMA started by [`EndpointIn::start`] or [`EndpointOut::start`]:
/// [`Self::wait`] for its end; dropped before that, it stops the DMA.
pub struct InFlight<'a> {
    k: usize,
    limit_ms: u16,
    out: bool,
    done: bool,
    _buf: core::marker::PhantomData<&'a mut ()>,
}

impl InFlight<'_> {
    /// Wait for the transfer's end (a failure is aborted and recorded).
    pub async fn wait(mut self) -> Result<(), EndpointError> {
        let k = self.k;
        let r = dma_wait(1 << (1 + k), 1 << (17 + k), false, self.limit_ms).await;
        self.done = true;
        if let Err(f) = r {
            let e = bulk_fail(k, f);
            if self.out {
                fibc(k).set_bits(FIBC_FFRST);
            }
            return Err(e);
        }
        Ok(())
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if !self.done {
            abort_dma(dmak_ctl(self.k), 0x0002_0002 << self.k);
            if self.out {
                fibc(self.k).set_bits(FIBC_FFRST);
            }
        }
    }
}

/// A DMA's time limit (IN data, EP0, one OUT packet).
const DMA_MS: u16 = 500;
/// The time limit of an OUT data phase's DMA ([`EndpointOut::read_exact`]):
/// the host sends when it is ready.
const OUT_DATA_MS: u16 = 2000;

/// The last failed bulk DMA, for the log: FIFO (bits 3:0), [`Fail`] (7:4:
/// 0 DMA, 1 time-out, 2 bus reset) and `DMA_STAT` shifted up by 8.
/// Bit 31 is the firmware's (a class reset came). In the persistent area,
/// for the RAM; random until the first `store`.
#[must_use]
pub fn bulk_fault() -> &'static AtomicU32 {
    // SAFETY: an aligned word of the persistent area, reached only here.
    unsafe { AtomicU32::from_ptr(orpheus_proto::mem::DIAG_BULK_FAULT as *mut u32) }
}

/// A bulk DMA on FIFO `k` failed: abort it, record it.
fn bulk_fail(k: usize, f: Fail) -> EndpointError {
    let kind = match f {
        Fail::Dma => 0u32,
        Fail::Timeout => 1,
        _ => 2,
    };
    bulk_fault().store(DMA_STAT.read() << 8 | kind << 4 | k as u32, Ordering::Relaxed);
    abort_dma(dmak_ctl(k), 0x0002_0002 << k);
    note_error(uerr::ERR_BULK);
    EndpointError::Disabled
}

pub struct EndpointOut {
    k: usize,
    info: EndpointInfo,
}

impl drv::Endpoint for EndpointOut {
    fn info(&self) -> EndpointInfo {
        info_now(self.k, &self.info)
    }
    async fn wait_enabled(&mut self) {
        wait_enabled(self.k).await;
    }
    fn is_enabled(&self) -> bool {
        enabled(self.k)
    }
    async fn set_stalled(&mut self, stalled: bool) {
        set_stall(self.info.addr, stalled);
    }
    fn is_stalled(&self) -> bool {
        is_stalled(self.info.addr)
    }
}

impl drv::EndpointOut for EndpointOut {
    async fn read_transfer(&mut self, buf: &mut [u8]) -> Result<usize, EndpointError> {
        let mut got = 0;
        loop {
            let n = self.read_packet(&mut buf[got..]).await?;
            got += n;
            if got == buf.len() || n < usize::from(drv::Endpoint::info(self).max_packet_size) {
                return Ok(got);
            }
        }
    }
}

impl EndpointOut {
    /// Wait for one packet and read it.
    async fn read_packet(&mut self, buf: &mut [u8]) -> Result<usize, EndpointError> {
        let k = self.k;
        // Unmask this FIFO's OUT/short-packet interrupts and wait for data.
        FIFO_OUT_READY.fetch_and(!(1 << k), Ordering::AcqRel);
        GIMR1.clear_bits(3 << (2 * k));
        // In the card reader the next CBW follows the CSW within ≈ 0.1–
        // 0.3 ms: wait for it here rather than through the executor
        // ([`SPIN_US`]).
        let spin = SPIN_US.load(Ordering::Relaxed);
        if spin > 0 {
            let t0 = crate::time::now_us_raw();
            while FIFO_OUT_READY.load(Ordering::Acquire) & (1 << k) == 0
                && crate::time::now_us_raw().wrapping_sub(t0) < spin
            {
                crate::delay::pause();
            }
        }
        if !enabled(k) {
            return Err(EndpointError::Disabled);
        }
        // Data already here (the spin caught it): no waker to register.
        if FIFO_OUT_READY.load(Ordering::Acquire) & (1 << k) == 0 {
            poll_fn(|cx| {
                FIFO_WAKERS[k].register(cx.waker());
                if !enabled(k) {
                    return Poll::Ready(Err(EndpointError::Disabled));
                }
                if FIFO_OUT_READY.load(Ordering::Acquire) & (1 << k) != 0 {
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                }
            })
            .await?;
        }
        let n = (fibc(k).read() & 0x7FF) as usize;
        if n == 0 {
            fibc(k).set_bits(FIBC_FFRST);
            return Ok(0);
        }
        if n > buf.len() {
            fibc(k).set_bits(FIBC_FFRST);
            return Err(EndpointError::BufferOverflow);
        }
        let direct = dma_reachable(buf.as_ptr(), n);
        let mut bounce = if direct { None } else { Some(Bounce::take().await) };
        let addr = match bounce.as_mut() {
            Some(b) => b.buf().as_mut_ptr() as u32,
            None => buf.as_mut_ptr() as u32,
        };
        dmak_ctl(k).write((n as u32) << 8);
        dmak_addr(k).write(addr);
        DMA_EN.write(1);
        dmak_ctl(k).set_bits(UDMA_START);
        if let Err(f) = dma_wait(1 << (1 + k), 1 << (17 + k), false, DMA_MS).await {
            let e = bulk_fail(k, f);
            fibc(k).set_bits(FIBC_FFRST);
            return Err(e);
        }
        if let Some(b) = bounce.as_mut() {
            buf[..n].copy_from_slice(&b.buf()[..n]);
        }
        Ok(n)
    }
}

impl EndpointOut {
    /// Stall this endpoint until the host clears it.
    pub fn stall(&mut self) {
        set_stall(self.info.addr, true);
        // What the host sent before it saw the stall is not kept.
        fibc(self.k).set_bits(FIBC_FFRST);
    }
    #[must_use]
    pub fn stalled(&self) -> bool {
        is_stalled(self.info.addr)
    }

    /// Receive exactly `buf.len()` bytes: one DMA start per 64 KiB, the
    /// controller taking the packets as they arrive (the ROM's WRITERAM
    /// command does this [ROM 0x620]; `yoton/re/usb_controller.md` §5),
    /// instead of an interrupt, a byte count and a DMA per packet. For a
    /// data phase whose length the class knows (mass storage, PERF-SD): the
    /// host's packets must fill it, a short one leaves the DMA waiting
    /// until [`OUT_DATA_MS`] and fails. So does a buffer the DMA cannot
    /// reach (the transport's are word-aligned SRAM0): reading it packet by
    /// packet as well cost the card reader's code cluster 0.3 KB.
    pub async fn read_exact(&mut self, buf: &mut [u8]) -> Result<usize, EndpointError> {
        for piece in buf.chunks_mut(65536) {
            // Through the guard (RAM-1): this future dropped in the middle
            // (a personality switch, an upload that ended) stops the DMA;
            // without it the controller went on writing into a buffer that
            // was somebody else's by then.
            // SAFETY: the guard lives in this future, which holds the
            // borrow of `buf`, and is never forgotten.
            let Some(dma) = (unsafe { self.start(piece) }) else { return Err(EndpointError::Disabled) };
            dma.wait().await?;
        }
        Ok(buf.len())
    }
}

impl EndpointOut {
    /// Start receiving exactly `buf.len()` bytes (≤ 64 KiB, a data phase
    /// of known length as [`Self::read_exact`]) and return at once;
    /// [`InFlight::wait`] waits for its end. `None`: nothing started (as
    /// [`EndpointIn::start`]); use `read_exact`.
    ///
    /// # Safety
    /// As [`EndpointIn::start`]: the guard must not be forgotten (the DMA
    /// writes `buf` until it ends or the guard is dropped).
    pub unsafe fn start<'a>(&'a mut self, buf: &'a mut [u8]) -> Option<InFlight<'a>> {
        if !enabled(self.k) || buf.is_empty() || buf.len() > 65536 || !dma_reachable(buf.as_ptr(), buf.len())
        {
            return None;
        }
        let k = self.k;
        dmak_ctl(k).write((buf.len() as u32) << 8);
        dmak_addr(k).write(buf.as_mut_ptr() as u32);
        DMA_EN.write(1);
        dmak_ctl(k).set_bits(UDMA_START);
        Some(InFlight { k, limit_ms: OUT_DATA_MS, out: true, done: false, _buf: core::marker::PhantomData })
    }
}

/// Detach and power the controller down (port `usb_drv_exit` order).
pub fn shutdown() {
    interrupt::disable(irq::USB);
    PHYTMSR.set_bits(PHY_UNPLUG);
    DMCR.set_bits(DMCR_GOSUSP);
    DMA_EN.write(0);
    rmu::RST0.clear_bits(rmu::rst0::USB);
    rmu::RST0.clear_bits(rmu::rst0::USB2);
    cmu::CLKEN0.clear_bits(cmu::clken0::USB);
}
