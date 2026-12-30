//! Boot-ROM payload for two tests on a player that write nothing to its
//! flash (`orpheus_proto::ramtest` is the contract): start a boot record
//! from RAM as from a cold boot, and return to the ROM. There is no erase
//! or program call here.

#![no_std]
#![no_main]

use atj2157_hal::nor;
use orpheus_proto::hash::crc32;
use orpheus_proto::{bootrec, ramtest as t};
use payload_rom::{feed, report, start};

/// Entry: hand `payload` the ROM's return address and stack. It returns to
/// the ROM with the registers a call must keep.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".entry")]
#[unsafe(naked)]
pub extern "C" fn payload_entry() {
    core::arch::naked_asm!("mov r0, lr", "mov r1, sp", "b {f}", f = sym payload)
}

extern "C" fn payload(lr: u32, sp: u32) {
    let ipsr = start();
    let args = t::ARGS as *mut u32;
    // SAFETY: the argument block the host filled; a second jump finds it
    // cleared.
    let (arm, op) = unsafe { (args.read_volatile(), args.add(1).read_volatile()) };
    // SAFETY: as above.
    unsafe { args.write_volatile(0) };
    if arm != t::ARM {
        return;
    }
    match op {
        t::OP_START => {
            // SAFETY: the host put the record there; nothing writes it now.
            let rec = unsafe { core::slice::from_raw_parts(t::RECORD as *const u8, bootrec::LEN) };
            if bootrec::valid(rec) {
                launch()
            }
        }
        t::OP_RETURN => {
            // SAFETY: the data area of the contract.
            let b = unsafe { core::slice::from_raw_parts_mut(t::DATA as *mut u8, t::PIECE as usize) };
            nor::init();
            let jedec = nor::jedec_id();
            if nor::read(0, b).is_err() {
                return;
            }
            feed();
            // SAFETY: the report block of the contract.
            unsafe { report(t::REPORT, &[t::DONE, ipsr, lr, sp, jedec, crc32(b)]) };
        }
        _ => {}
    }
}

/// End the exception the ROM may have called us from and continue in
/// [`cold`] (as `payload_rom::leave`).
#[unsafe(naked)]
extern "C" fn launch() -> ! {
    core::arch::naked_asm!(
        "cpsid i",
        "dsb",
        "ldr r0, =0x00101AF8", // the ROM's boot stack less one frame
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
        "ldr lr, =0xFFFFFFF9",
        "bx lr",
        "1:",
        "ldr r1, ={next}",
        "bx r1",
        ".ltorg",
        next = sym cold,
    )
}

/// The core as the ROM's boot flow has it, then the record's entry.
#[unsafe(naked)]
extern "C" fn cold() -> ! {
    core::arch::naked_asm!(
        "movs r1, #0",
        "msr control, r1",
        "isb",
        "msr basepri, r1",
        "ldr r0, =0xe000e180", // no interrupt enabled or pending
        "mvn r1, #0",
        "str r1, [r0]",
        "str r1, [r0, #4]",
        "str r1, [r0, #0x100]",
        "str r1, [r0, #0x104]",
        "ldr r0, =0xe000ed08", // the ROM's vectors
        "movs r1, #0",
        "str r1, [r0]",
        "ldr r0, =0x00101B18",
        "mov sp, r0",
        "dsb",
        "isb",
        "cpsie i",
        "ldr r0, ={entry}",
        "bx r0",
        ".ltorg",
        entry = const t::RECORD + bootrec::ENTRY_OFFSET + 1,
    )
}
