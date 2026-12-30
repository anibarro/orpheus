//! RAM monitor for the web installer: takes the USB link over from the boot
//! ROM and keeps it while the flash payloads run (`orpheus_proto::monitor`
//! is the contract and says why).
//!
//! The controller stays exactly as the ROM's recovery mode configured it
//! (bulk IN 1 on FIFO 0, bulk OUT 2 on FIFO 2, 512 bytes): nothing here
//! resets, detaches or re-addresses it. Everything is polled, no interrupt
//! is enabled. When the bus is reset or stays suspended (the cable is out),
//! the player goes back to the ROM's recovery mode.

#![no_std]
#![no_main]

use atj2157_pac::Reg;
use atj2157_pac::rtc::{self, wd};
use atj2157_pac::usb::{
    self as u, CXFIFO, DMA_EN, DMA_STAT, DMA0_ADDR, DMA0_CTL, GIMR, GIMR0, GIMR1, GIMR2, GISR0, GISR1, GISR2,
    dma_addr, dma_ctl, dma_stat, epmps, fibc, udma,
};
use core::ptr::addr_of_mut;
use orpheus_proto::monitor::{self as m, Cmd, Control};
use payload_rom::{feed, leave, start};

/// FIFOs of the ROM's bulk endpoints.
const IN: usize = 0;
const OUT: usize = 2;
const PACKET: usize = 512;

#[repr(C, align(4))]
struct Buf<const N: usize>([u8; N]);
/// Everything on the bulk pipes passes through here: the DMA needs aligned
/// SRAM0.
static mut BOUNCE: Buf<4096> = Buf([0; 4096]);
static mut EP0: Buf<8> = Buf([0; 8]);
/// Polls since the bus went quiet; 0: it has not.
static mut QUIET: u32 = 0;
/// Polls after which a quiet bus means that the cable is out (seconds).
const QUIET_MOST: u32 = 1_000_000;
/// Polls a flag may precede or outlive what it stands for.
const SETTLE: u32 = 1000;

/// The host gave the command up: drop it and wait for the next.
struct GaveUp;

/// The words at [`m::HOOK`]: magic, resume address, the monitor's stack
/// pointer, then CFSR and address of the last fault.
const HOOK: *mut u32 = m::HOOK as *mut u32;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".entry")]
#[unsafe(naked)]
pub extern "C" fn payload_entry() -> ! {
    core::arch::naked_asm!(
        "cpsid i",
        "ldr r0, ={hook}",
        "movs r1, #0",
        "str r1, [r0]",
        "str r1, [r0, #12]",
        "str r1, [r0, #16]",
        "mov sp, r0",
        "ldr r2, =0xe000e180", // no interrupt enabled or pending
        "mvn r1, #0",
        "str r1, [r2]",
        "str r1, [r2, #4]",
        "str r1, [r2, #0x100]",
        "str r1, [r2, #0x104]",
        "ldr r2, =0xe000ed08",
        "ldr r1, ={vectors}",
        "str r1, [r2]",
        "movs r1, #0",
        "msr basepri, r1",
        "dsb",
        "isb",
        "b {main}",
        ".ltorg",
        hook = const m::HOOK,
        vectors = sym VECTORS,
        main = sym main,
    )
}

/// Only faults can arrive.
#[repr(C, align(128))]
struct Vectors([unsafe extern "C" fn(); 16]);
static VECTORS: Vectors = Vectors([fault; 16]);

/// A fault in a payload ends the payload with [`m::FAILED`]; one in the
/// monitor ends in the ROM's recovery mode.
#[unsafe(naked)]
unsafe extern "C" fn fault() {
    core::arch::naked_asm!(
        "ldr r0, ={hook}",
        "ldr r1, [r0]",
        "ldr r2, ={magic}",
        "cmp r1, r2",
        "bne {leave}",
        "ldr r3, =0xe000ed28", // CFSR, write 1 to clear
        "ldr r1, [r3]",
        "str r1, [r0, #12]",
        "str r1, [r3]",
        "ldr r1, [sp, #24]", // the faulting address
        "str r1, [r0, #16]",
        "ldr r2, [r0, #8]", // return to `resume` on the monitor's stack
        "subs r2, #32",
        "mov sp, r2",
        "movs r1, #1",
        "str r1, [r2]",
        "ldr r1, ={resume}",
        "bic r1, r1, #1",
        "str r1, [r2, #24]",
        "mov r1, #0x01000000",
        "str r1, [r2, #28]",
        "ldr lr, =0xFFFFFFF9",
        "bx lr",
        ".ltorg",
        hook = const m::HOOK,
        magic = const m::HOOK_MAGIC,
        leave = sym leave,
        resume = sym resume,
    )
}

/// Call the payload; it ends in [`resume`] (`payload_rom::leave`).
#[unsafe(naked)]
extern "C" fn call(at: u32) -> u32 {
    core::arch::naked_asm!(
        "push {{r3-r11, lr}}",
        "ldr r1, ={hook}",
        "mov r2, sp",
        "str r2, [r1, #8]",
        "ldr r2, ={resume}",
        "orr r2, r2, #1",
        "str r2, [r1, #4]",
        "ldr r2, ={magic}",
        "str r2, [r1]",
        "dsb",
        "cpsie i",
        "blx r0",
        "movs r0, #0",
        "b {resume}",
        ".ltorg",
        hook = const m::HOOK,
        magic = const m::HOOK_MAGIC,
        resume = sym resume,
    )
}

/// The payload has ended; r0: [`m::OK`] or [`m::FAILED`]. Whatever it did
/// to the core's masks and vectors is undone.
#[unsafe(naked)]
extern "C" fn resume() {
    core::arch::naked_asm!(
        "cpsid i",
        "ldr r1, ={hook}",
        "movs r2, #0",
        "str r2, [r1]",
        "ldr r2, [r1, #8]",
        "mov sp, r2",
        "movs r2, #0",
        "msr basepri, r2",
        "ldr r3, =0xe000e180",
        "mvn r1, #0",
        "str r1, [r3]",
        "str r1, [r3, #4]",
        "ldr r3, =0xe000ed08",
        "ldr r1, ={vectors}",
        "str r1, [r3]",
        "dsb",
        "isb",
        "pop {{r3-r11, pc}}",
        ".ltorg",
        hook = const m::HOOK,
        vectors = sym VECTORS,
    )
}

/// What must be looked at whenever the monitor waits.
fn attend() {
    feed();
    let e = GISR2.read() & (u::gisr2::USBRST | u::gisr2::SUSP | u::gisr2::RESM);
    if e & u::gisr2::USBRST != 0 {
        leave()
    }
    if e != 0 {
        GISR2.write(e);
    }
    // SAFETY: one thread, no interrupts.
    let q = unsafe { &mut *addr_of_mut!(QUIET) };
    if e & u::gisr2::RESM != 0 {
        *q = 0;
    } else if e != 0 || *q != 0 {
        *q += 1;
        if *q > QUIET_MOST {
            leave()
        }
    }
    if GISR0.read() & u::gisr0::CX_SETUP != 0 {
        setup();
    }
}

/// One transfer on the control pipe's DMA channel, at most 8 bytes.
fn ep0_dma(len: u32, input: bool) -> bool {
    DMA0_CTL.write(len << 8 | if input { udma::IN } else { 0 });
    DMA0_ADDR.write(addr_of_mut!(EP0) as u32);
    DMA_EN.write(1);
    DMA0_CTL.set_bits(udma::START);
    for _ in 0..100_000 {
        let s = DMA_STAT.read() & (dma_stat::EP0_DONE | dma_stat::EP0_ERR);
        if s != 0 {
            DMA_STAT.write(s);
            if s & dma_stat::EP0_ERR == 0 {
                return true;
            }
            break;
        }
    }
    abort(DMA0_CTL, dma_stat::EP0_DONE | dma_stat::EP0_ERR);
    false
}

/// Stop a DMA channel (the ROM's way).
fn abort(ctl: Reg, flags: u32) {
    DMA_EN.write(0);
    ctl.write(0);
    DMA_STAT.write(flags);
    DMA_EN.write(1);
}

/// Answer a request on the control pipe.
fn setup() {
    if GISR0.read() & u::gisr0::CX_COMABT != 0 {
        GISR0.write(u::gisr0::CX_COMABT);
    }
    if !ep0_dma(8, false) {
        return;
    }
    // SAFETY: the DMA has ended; one thread.
    let b = unsafe { &mut (*addr_of_mut!(EP0)).0 };
    let toggles = |r: Reg| {
        r.clear_bits(epmps::STL);
        r.set_bits(epmps::RSTG);
        r.clear_bits(epmps::RSTG);
    };
    let ok = match m::control(b) {
        Control::Toggles { ep_in, ep_out } => {
            if ep_in {
                toggles(u::inepmps(1));
            }
            if ep_out {
                toggles(u::outepmps(2));
            }
            true
        }
        Control::Zeros => {
            b.fill(0);
            ep0_dma(2, true)
        }
        Control::Refuse => false,
    };
    CXFIFO.set_bits(if ok { u::cxfifo::CX_DONE } else { u::cxfifo::CX_STALL });
}

/// Bytes of the packet waiting in the OUT FIFO; 0: none.
fn waiting() -> u32 {
    let flags = u::gisr1::fifo_out(OUT as u8) | u::gisr1::fifo_spk(OUT as u8);
    if GISR1.read() & flags == 0 { 0 } else { fibc(OUT).get(u::fibc::BC) }
}

/// Move `len` bytes between the bounce buffer and a FIFO.
fn dma(k: usize, len: u32, input: bool) -> Result<(), GaveUp> {
    let (done, err) = (dma_stat::fifo_done(k as u8), dma_stat::fifo_err(k as u8));
    dma_ctl(k).write(len << 8 | if input { udma::IN } else { 0 });
    dma_addr(k).write(addr_of_mut!(BOUNCE) as u32);
    DMA_EN.write(1);
    dma_ctl(k).set_bits(udma::START);
    let mut other = 0;
    loop {
        let s = DMA_STAT.read();
        if s & err != 0 {
            break;
        }
        if s & done != 0 {
            DMA_STAT.write(done);
            return Ok(());
        }
        attend();
        // A host that sends while we do does not want our answer any more
        // (a page closed in the middle and opened again).
        other = if input && waiting() != 0 { other + 1 } else { 0 };
        if other > SETTLE {
            break;
        }
    }
    abort(dma_ctl(k), done | err);
    fibc(k).set_bits(u::fibc::FFRST);
    Err(GaveUp)
}

/// Wait for a packet; its length.
fn arrive() -> u32 {
    let mut empty = 0;
    loop {
        attend();
        let n = waiting();
        if n != 0 {
            // SAFETY: one thread, no interrupts.
            unsafe { QUIET = 0 };
            return n;
        }
        // An empty packet: its flag stays. (Right after a transfer the flag
        // may outlive the data for a moment.)
        let flag = GISR1.read() & u::gisr1::fifo_spk(OUT as u8) != 0;
        empty = if flag { empty + 1 } else { 0 };
        if empty > SETTLE {
            fibc(OUT).set_bits(u::fibc::FFRST);
            empty = 0;
        }
    }
}

fn copy(to: u32, from: u32, n: usize) {
    for i in 0..n {
        // SAFETY: SRAM0 on both sides: the bounce buffer, and an address
        // `m::parse` has checked.
        unsafe { (to as *mut u8).add(i).write_volatile((from as *const u8).add(i).read_volatile()) };
    }
}

/// Receive the data stage to `to`, or nowhere. A packet of another length
/// than the stage's next one is a new command: the old one is dropped.
fn receive(len: u32, to: Option<u32>) -> Result<(), GaveUp> {
    let mut got = 0;
    while got < len {
        let want = (len - got).min(PACKET as u32);
        if arrive() != want {
            return Err(GaveUp);
        }
        dma(OUT, want, false)?;
        if let Some(to) = to {
            copy(to + got, addr_of_mut!(BOUNCE) as u32, want as usize);
        }
        got += want;
    }
    Ok(())
}

fn send(from: u32, len: u32) -> Result<(), GaveUp> {
    let most = size_of::<Buf<4096>>() as u32;
    let mut sent = 0;
    while sent < len {
        let n = (len - sent).min(most);
        copy(addr_of_mut!(BOUNCE) as u32, from + sent, n as usize);
        dma(IN, n, true)?;
        sent += n;
    }
    Ok(())
}

fn send_bytes(b: &[u8]) -> Result<(), GaveUp> {
    send(b.as_ptr() as u32, b.len() as u32)
}

/// One command, if a whole one arrives.
fn serve() -> Result<(), GaveUp> {
    let n = arrive().min(PACKET as u32);
    dma(OUT, n, false)?;
    // SAFETY: the DMA has ended; one thread.
    let r = m::parse(unsafe { &(&(*addr_of_mut!(BOUNCE)).0)[..n as usize] }).ok_or(GaveUp)?;
    let mut status = m::OK;
    match r.cmd {
        Cmd::Ping => {
            // SAFETY: the monitor's own words.
            let (cfsr, pc) = unsafe { (HOOK.add(3).read_volatile(), HOOK.add(4).read_volatile()) };
            let words = [m::PING_MAGIC, m::VERSION, cfsr, pc];
            send(words.as_ptr() as u32, m::PING_LEN)?;
        }
        Cmd::Write { addr } => receive(r.data, Some(addr))?,
        Cmd::Read { addr } => send(addr, r.data)?,
        Cmd::Run => status = call(m::ENTRY | 1) as u8,
        Cmd::Reset => {}
        Cmd::No(s) => {
            if !r.to_host {
                receive(r.data, None)?;
            }
            status = s;
        }
    }
    send_bytes(&m::csw(r.tag, status))?;
    if r.cmd == Cmd::Reset {
        // Let the status leave, then restart.
        for _ in 0..20_000 {
            feed();
        }
        // The chip ignores SYSRESETREQ [HW]: the watchdog, 176 ms, as
        // `atj2157_hal::wdt::reboot`.
        rtc::WD_CTL.write(wd::CLKSEL.val(wd::PERIOD_176MS) | wd::EN | wd::CLR);
        loop {
            let _ = rtc::WD_CTL.read();
        }
    }
    Ok(())
}

extern "C" fn main() -> ! {
    if start() != 0 {
        leave() // entered from an exception: not the ROM we know
    }
    // Old bus events are the ROM's; from now on they mean something.
    GISR2.write(u::gisr2::USBRST | u::gisr2::SUSP | u::gisr2::RESM);
    // Show the sources this program polls (no interrupt is enabled).
    GIMR0.clear_bits(u::gisr0::CX_SETUP);
    GIMR1.clear_bits(u::gisr1::fifo_out(OUT as u8) | u::gisr1::fifo_spk(OUT as u8));
    GIMR2.clear_bits(u::gisr2::USBRST | u::gisr2::SUSP | u::gisr2::RESM);
    GIMR.write(0);
    loop {
        let _ = serve();
    }
}
