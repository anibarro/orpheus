//! Boot-ROM payload: copy a piece of the NOR to RAM, then go back to the
//! ROM's USB recovery (`orpheus_proto::norread` is the contract).
//!
//! It is what makes a backup possible with nothing but this repository's
//! code: the ROM reads RAM but not the NOR, and the `ymon` monitor belongs
//! to another project. There is no erase or program call here.
//!
//! The ROM is re-entered as boot stage 2 does it (`fw/boot/stage2`,
//! `adfu`): the USB device leaves the bus and comes back, SRAM0 stays. The
//! stack is reset first, so runs do not pile up on the ROM's stack, and an
//! exception the ROM may have called us from is ended.

#![no_std]
#![no_main]

use atj2157_hal::nor;
use orpheus_proto::norread::{self, Args, Report};

const ARGS: *const u32 = norread::ARGS as *const u32;
const REPORT: *mut u32 = norread::REPORT as *mut u32;
const WDT: *mut u32 = 0xC003_001C as *mut u32;

unsafe extern "C" {
    static mut __bss_start: u32;
    static mut __bss_end: u32;
}

fn feed() {
    // SAFETY: watchdog register, fed as boot stage 2 does.
    unsafe { WDT.write_volatile(WDT.read_volatile() | 1) };
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".entry")]
pub extern "C" fn payload_entry() -> ! {
    let ipsr: u32;
    // SAFETY: reads a core register; .bss is this payload's own memory,
    // which nobody zeroed.
    unsafe {
        core::arch::asm!("mrs {}, ipsr", out(reg) ipsr);
        let mut p = &raw mut __bss_start;
        while p < &raw mut __bss_end {
            p.write_volatile(0);
            p = p.add(1);
        }
    }
    feed();
    // SAFETY: the argument block the host filled.
    let a = unsafe {
        Args {
            addr: ARGS.read_volatile(),
            len: ARGS.add(1).read_volatile(),
            dst: ARGS.add(2).read_volatile(),
        }
    };
    let mut r = Report { error: norread::REFUSED, addr: a.addr, len: a.len, jedec: 0, crc: 0, ipsr };
    if a.valid() {
        // SAFETY: `valid` keeps it inside the buffer area, which nothing
        // else uses while the payload runs.
        let buf = unsafe { core::slice::from_raw_parts_mut(a.dst as *mut u8, a.len as usize) };
        nor::init();
        r.jedec = nor::jedec_id();
        r.error = norread::OK;
        let mut at = a.addr;
        for piece in buf.chunks_mut(0x1000) {
            feed();
            if nor::read(at, piece).is_err() {
                r.error = norread::READ_FAILED;
                break;
            }
            at += piece.len() as u32;
        }
        feed();
        r.crc = orpheus_proto::hash::crc32(buf);
        feed();
    }
    // The magic word last: a report is whole or not there.
    for (i, w) in r.words().iter().enumerate().rev() {
        // SAFETY: the report block.
        unsafe { REPORT.add(i).write_volatile(*w) };
    }
    leave()
}

/// End the exception we may run in and continue in [`recovery`] on boot
/// stage 2's stack.
#[unsafe(naked)]
extern "C" fn leave() -> ! {
    core::arch::naked_asm!(
        "cpsid i",
        "dsb",
        "ldr r0, =0x001017E0", // 0x101800 less one exception frame
        "mrs r3, ipsr",
        "msr msp, r0",
        "isb",
        "cbz r3, 1f",
        "movs r1, #0",
        "str r1, [r0]",
        "str r1, [r0, #4]",
        "str r1, [r0, #8]",
        "str r1, [r0, #12]",
        "str r1, [r0, #16]",
        "str r1, [r0, #20]",
        "ldr r1, ={next}",
        "bic r1, r1, #1",
        "str r1, [r0, #24]",
        "mov r1, #0x01000000",
        "str r1, [r0, #28]",
        "ldr lr, =0xFFFFFFF9", // thread mode, main stack, no FP frame
        "bx lr",
        "1:",
        "ldr r1, ={next}",
        "bx r1",
        ".ltorg",
        next = sym recovery,
    )
}

/// The boot ROM's USB recovery, entered as from a cold boot.
#[unsafe(naked)]
extern "C" fn recovery() -> ! {
    core::arch::naked_asm!(
        "movs r1, #0",
        "msr control, r1",
        "isb",
        "msr basepri, r1",
        "ldr r0, =0xe000e180", // every interrupt off and not pending
        "mvn r1, #0",
        "str r1, [r0]",
        "str r1, [r0, #4]",
        "str r1, [r0, #0x100]",
        "str r1, [r0, #0x104]",
        "ldr r0, =0xe000ed08", // the ROM's vectors
        "movs r1, #0",
        "str r1, [r0]",
        "dsb",
        "isb",
        "cpsie i",
        "ldr r0, =0x11D5", // ROM functions [HW], as boot stage 2
        "blx r0",
        "ldr r0, =0x1259",
        "blx r0",
        "ldr r0, =0x1145",
        "blx r0",
        "2: b 2b",
        ".ltorg",
    )
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    leave()
}
