//! Isochronous endpoints (milestone M16; feature `usb-iso`: the bring-up
//! image `uac` and the firmware's `usb-audio`).
//!
//! Measured on the player at high speed (UAC-0, 2026-12-25, U-USB-12):
//! OUT, its feedback IN and IN at once, a packet a millisecond each, one
//! DMA per packet (14 µs for 192 bytes). One DMA over several packets
//! does **not** work: it ends early with wrong data. Two interrupt
//! endpoints cannot share a FIFO either (U-USB-16). The frame register
//! counts microframes (U-USB-15). Full speed only enumerates so far; no
//! stream was measured there.
//!
//! The FIFO type field takes 1 for isochronous as in the FOTG210 layout
//! this core follows (`yoton/re/usb_controller.md` §3.1), `GISR2` b3/b4
//! flag isochronous sequence errors and aborts, `GISR2` b5/b6 zero-length
//! packets [FOTG210]; transactions per microframe (`IN max-packet`
//! b14:13) stay 0.
//!
//! The data path differs from the bulk endpoints': a packet is worth
//! something for one interval only, so the FIFO's interrupt runs the
//! class's packet handler directly (no task in between). The handler
//! starts one DMA per packet between the FIFO and SRAM0 and waits for it
//! (tens of bytes to some hundred: microseconds). The bulk, interrupt and
//! control paths of the parent module are not touched: without an open
//! isochronous FIFO, [`service`] returns at its first test.

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use super::{
    CXFIFO, DMA_EN, DMA_STAT, DMCR, DMCR_FORCE_FS, EPMAP14, EPMAP58, FIBC_FFRST, FIFOCF, FIFOMAP, FIFOS,
    GIMR1, GISR2, UDMA_IN, UDMA_START, abort_dma, dma_reachable, dmak_addr, dmak_ctl, fibc, in_mps, out_mps,
    r,
};
use super::{EP_RSTG, SOFFNR};
use crate::interrupt::{CS_BASEPRI, Level};
use atj2157_pac::Reg;

/// Received zero-length packets, per endpoint, W1C [FOTG210 `RXZBR`].
const RXZBR: Reg = r(0x150);
/// Transferred zero-length packets [FOTG210 `TXZBR`].
const TXZBR: Reg = r(0x154);
/// Isochronous error/abort status, per endpoint [FOTG210 `ISOEASR`].
const ISOEASR: Reg = r(0x158);
/// `FIFOCF` b4 of a FIFO's byte: 1,024-byte blocks (else 512) [FOTG210].
const BLOCK_1024: u32 = 1 << 4;

/// FIFOs whose interrupt goes to [`HANDLER`].
static OWNED: AtomicU32 = AtomicU32::new(0);
/// The packet handler, a `fn(usize)` (0 = none).
static HANDLER: AtomicUsize = AtomicUsize::new(0);
/// `GISR2` b3…b8 events seen by [`take_events`], counted: sequence error,
/// abort, zero-length sent, zero-length received.
static EVENTS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// How an isochronous (or shared interrupt) FIFO is set up.
#[derive(Clone, Copy, Debug)]
pub struct Setup {
    /// FIFO number, 0–3 (the driver gives them out in allocation order).
    pub fifo: usize,
    /// Endpoint address (bit 7: IN).
    pub ep: u8,
    /// Bytes per packet, at most 1,024.
    pub max_packet: u16,
    /// Transactions per microframe for an IN endpoint, `IN max-packet`
    /// b14:13. 0, as the bulk endpoints, works for a single transaction.
    pub transactions: u8,
}

/// The USB interrupt's level while a packet handler is bound: above the RT
/// executor. The card task spins on the card for up to 8 ms before it rests
/// (`orpheus_power::pace`), and packets come every millisecond: below it,
/// each card access while the sound card plays would cost packets.
pub const LEVEL: Level = Level::Deadline;
const _: () = assert!(LEVEL.byte() >= CS_BASEPRI && LEVEL.byte() < Level::Rt.byte());

/// Bind the packet handler. It runs in the USB interrupt with the FIFO's
/// number each time an open FIFO has a packet (OUT) or room for one (IN),
/// and must empty or fill it: the interrupt is a level. Before the driver is
/// made (`usb::Driver::new` gives the interrupt its [`LEVEL`]).
///
/// # Safety
/// `h` and all it calls stay in memory, executable and without page faults
/// for as long as it is bound: resident code. An overlay's handler is bound
/// by `overlay::Overlay::start`, which sees to that.
pub unsafe fn set_handler(h: fn(usize)) {
    bind(h as usize);
}

/// No handler any more, and no FIFO of its own: an interrupt that is
/// pending still finds nothing to call.
pub fn clear_handler() {
    bind(0);
    OWNED.store(0, Ordering::Release);
}

pub(crate) fn bind(h: usize) {
    HANDLER.store(h, Ordering::Release);
}

pub(super) fn bound() -> bool {
    HANDLER.load(Ordering::Acquire) != 0
}

fn out_bits(k: usize) -> u32 {
    3 << (2 * k)
}
fn in_bit(k: usize) -> u32 {
    1 << (16 + k)
}

/// Serve the isochronous FIFOs' interrupts; returns the other sources.
pub(super) fn service(pending: u32) -> u32 {
    let owned = OWNED.load(Ordering::Acquire);
    if owned == 0 {
        return pending;
    }
    let h = HANDLER.load(Ordering::Acquire);
    let mut rest = pending;
    for k in 0..FIFOS {
        if owned & (1 << k) == 0 {
            continue;
        }
        let bits = out_bits(k) | in_bit(k);
        if pending & bits != 0 {
            rest &= !bits;
            if h == 0 {
                GIMR1.set_bits(bits);
            } else {
                // SAFETY: only `bind` stores here, always a `fn(usize)` that
                // is in memory (`set_handler`, `overlay`).
                let f: fn(usize) = unsafe { core::mem::transmute::<usize, fn(usize)>(h) };
                f(k);
            }
        }
    }
    rest
}

/// A bus reset cleared every FIFO and masked their interrupts.
pub(super) fn on_reset() {
    OWNED.store(0, Ordering::Release);
}

/// Open a FIFO for an isochronous endpoint. Call it from the class's
/// `set_alternate_setting`: embassy-usb has enabled and disabled the
/// endpoint once per alternate setting of the interface by then, in
/// descriptor order, so the last one's state stands, whichever was chosen.
pub fn open(s: &Setup) {
    let k = s.fifo;
    let n = usize::from(s.ep & 0xF);
    if k >= FIFOS || n == 0 || n > 8 || s.max_packet > 1024 {
        return;
    }
    critical_section::with(|_| {
        stop(k);
        let input = s.ep & 0x80 != 0;
        let mps = u32::from(s.max_packet);
        let reg = if input { in_mps(n) } else { out_mps(n) };
        reg.write(EP_RSTG);
        reg.write(if input { mps | u32::from(s.transactions & 3) << 13 } else { mps });
        map(k, s.ep);
        fibc(k).set_bits(FIBC_FFRST);
        let block = if s.max_packet > 512 { BLOCK_1024 } else { 0 };
        FIFOCF.modify(|v| (v & !(0xFF << (8 * k))) | ((0x20 | block | 1) << (8 * k)));
        OWNED.fetch_or(1 << k, Ordering::AcqRel);
        GIMR1.clear_bits(if input { in_bit(k) } else { out_bits(k) });
    });
}

/// Point FIFO `k` at endpoint `ep` (both maps).
fn map(k: usize, ep: u8) {
    let n = usize::from(ep & 0xF);
    let input = ep & 0x80 != 0;
    let (reg, sh) = if n <= 4 { (EPMAP14, 8 * (n - 1)) } else { (EPMAP58, 8 * (n - 5)) };
    let sh = if input { sh } else { sh + 4 };
    reg.modify(|v| (v & !(0x3 << sh)) | ((k as u32) << sh));
    let dir = if input { 0x10 } else { 0 };
    FIFOMAP.modify(|v| (v & !(0xFF << (8 * k))) | ((dir | n as u32) << (8 * k)));
}

/// Let interrupt IN endpoint `ep` share FIFO `k` with the endpoint the
/// driver gave it to: point the FIFO at `ep` until the next call. **Does
/// not work** (U-USB-16: the packet goes to whichever endpoint the host
/// asks next); kept for the bring-up image that shows it. Only while the FIFO is empty
/// ([`fifo_empty`]).
pub fn share_in(k: usize, ep: u8, max_packet: u16) {
    let n = usize::from(ep & 0xF);
    if k >= FIFOS || n == 0 || n > 8 || ep & 0x80 == 0 {
        return;
    }
    critical_section::with(|_| {
        in_mps(n).write(u32::from(max_packet & 0x7FF));
        map(k, ep);
    });
}

#[inline(always)]
fn stop(k: usize) {
    GIMR1.set_bits(out_bits(k) | in_bit(k));
    OWNED.fetch_and(!(1 << k), Ordering::AcqRel);
    if dmak_ctl(k).read() & UDMA_START != 0 {
        abort_dma(dmak_ctl(k), 0x0002_0002 << k);
    }
    FIFOCF.modify(|v| v & !(0xFF << (8 * k)));
}

/// Close FIFO `k`: its interrupt masked, its DMA stopped, disabled.
#[inline(never)]
pub fn close(k: usize) {
    close_inlined(k);
}

/// [`close`] as part of its caller: a packet handler that is an overlay
/// has a copy of its own, thread mode's is paged.
#[inline(always)]
pub fn close_inlined(k: usize) {
    if k < FIFOS {
        critical_section::with(|_| stop(k));
    }
}

/// Bytes waiting in OUT FIFO `k`.
#[must_use]
pub fn count(k: usize) -> usize {
    (fibc(k).read() & 0x7FF) as usize
}

/// Throw away what FIFO `k` holds.
pub fn flush(k: usize) {
    fibc(k).set_bits(FIBC_FFRST);
}

/// FIFO `k` is empty (`CX` status b8+k [FOTG210]).
#[must_use]
pub fn fifo_empty(k: usize) -> bool {
    CXFIFO.read() & (1 << (8 + k)) != 0
}

/// Start one DMA between FIFO `k` and `addr` (word aligned, in SRAM0).
/// False: the DMA cannot reach the buffer, nothing started.
///
/// # Safety
/// `addr..addr + len` stays valid, and is not touched otherwise, until
/// [`finish`] has returned or the FIFO is closed.
// (The packet handler's alone; part of the overlay, 02 §3.8.)
#[cfg_attr(feature = "overlay", unsafe(link_section = ".text.ovl_uac.iso_start"))]
pub unsafe fn start(k: usize, addr: *mut u8, len: usize, input: bool) -> bool {
    if k >= FIFOS || len == 0 || len > 65536 || !dma_reachable(addr, len) {
        return false;
    }
    DMA_STAT.write(0x0002_0002 << k);
    dmak_ctl(k).write(((len as u32) << 8) | if input { UDMA_IN } else { 0 });
    dmak_addr(k).write(addr as u32);
    DMA_EN.write(1);
    dmak_ctl(k).set_bits(UDMA_START);
    true
}

/// How a DMA stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dma {
    Busy,
    Done,
    Failed,
}

/// Look at FIFO `k`'s DMA (acknowledges its end).
#[must_use]
pub fn state(k: usize) -> Dma {
    let s = DMA_STAT.read();
    if s & (1 << (17 + k)) != 0 {
        DMA_STAT.write(0x0002_0002 << k);
        Dma::Failed
    } else if s & (1 << (1 + k)) != 0 {
        DMA_STAT.write(1 << (1 + k));
        Dma::Done
    } else {
        Dma::Busy
    }
}

/// Bytes FIFO `k`'s DMA still has to move (its length field while it runs
/// [inferred, `usb_controller.md` §3.2]).
#[must_use]
pub fn dma_left(k: usize) -> usize {
    ((dmak_ctl(k).read() >> 8) & 0x1_FFFF) as usize
}

/// Wait for FIFO `k`'s DMA, spinning, at most `limit_us`: a packet, in the
/// interrupt. A DMA that fails or runs over is stopped and the FIFO
/// emptied. Returns whether it finished.
// (As `start`: the packet handler's alone.)
#[cfg_attr(feature = "overlay", unsafe(link_section = ".text.ovl_uac.iso_finish"))]
pub fn finish(k: usize, limit_us: u32) -> bool {
    let t0 = crate::time::now_us_raw();
    loop {
        match state(k) {
            Dma::Done => return true,
            Dma::Failed => break,
            Dma::Busy => {}
        }
        if crate::time::now_us_raw().wrapping_sub(t0) > limit_us {
            break;
        }
    }
    abort_dma(dmak_ctl(k), 0x0002_0002 << k);
    flush(k);
    false
}

/// The frame register: b10:0 the frame number, b13:11 the microframe
/// (U-USB-15, measured).
#[must_use]
pub fn frame_raw() -> u32 {
    SOFFNR.read()
}

/// Count and clear the isochronous event flags of `GISR2` (masked: they
/// raise no interrupt) and return the totals: sequence errors, aborts,
/// zero-length packets sent, received.
pub fn take_events() -> [u32; 4] {
    let s = GISR2.read() & 0x78;
    if s != 0 {
        ISOEASR.write(ISOEASR.read());
        TXZBR.write(TXZBR.read());
        RXZBR.write(RXZBR.read());
        GISR2.write(s);
    }
    let mut out = [0; 4];
    for (i, (o, e)) in out.iter_mut().zip(&EVENTS).enumerate() {
        *o = e.fetch_add((s >> (3 + i)) & 1, Ordering::Relaxed) + ((s >> (3 + i)) & 1);
    }
    out
}

/// Zero-length packets received since the last call: an isochronous OUT
/// interval without data must not be mistaken for a missing packet.
#[must_use]
pub fn take_zero_received() -> u32 {
    let v = RXZBR.read();
    if v != 0 {
        RXZBR.write(v);
    }
    v
}

/// Registers for the developer status: `FIFOCF`, `FIFOMAP`, `EPMAP14`,
/// `GIMR1`, `GISR1`, `GISR2`, `DMA_STAT`, `ISOEASR`.
#[must_use]
pub fn regs() -> [u32; 8] {
    [
        FIFOCF.read(),
        FIFOMAP.read(),
        EPMAP14.read(),
        GIMR1.read(),
        super::GISR1.read(),
        GISR2.read(),
        DMA_STAT.read(),
        ISOEASR.read(),
    ]
}

/// Full speed only from the next attach on (`DMCR` b9, set by the vendor's
/// cable detection [KT 0x146]): USB Audio 1.0 hosts.
pub fn force_full_speed(on: bool) {
    if on {
        DMCR.set_bits(DMCR_FORCE_FS);
    } else {
        DMCR.clear_bits(DMCR_FORCE_FS);
    }
}
