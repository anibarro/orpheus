//! What the payloads that the boot ROM starts itself share: their start and
//! the way back: to the RAM monitor if it called them
//! (`orpheus_proto::monitor`), else into the ROM's USB recovery.
//!
//! The ROM is re-entered as boot stage 2 does it (`fw/boot/stage2`,
//! `adfu`): the USB device leaves the bus and comes back, SRAM0 stays. The
//! stack is reset first, so runs do not pile up on the ROM's stack, and an
//! exception the ROM may have called the payload from is ended.

#![no_std]

const WDT: *mut u32 = 0xC003_001C as *mut u32;

unsafe extern "C" {
    static mut __bss_start: u32;
    static mut __bss_end: u32;
}

/// Feed the watchdog.
#[inline(always)]
pub fn feed() {
    // SAFETY: watchdog register, fed as boot stage 2 does.
    unsafe { WDT.write_volatile(WDT.read_volatile() | 1) };
}

/// First thing in a payload: zero `.bss`. Returns the exception number the
/// ROM ran the payload in (0: thread mode).
#[inline(always)]
pub fn start() -> u32 {
    let ipsr: u32;
    // SAFETY: reads a core register; .bss is the payload's own memory,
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
    ipsr
}

/// Write the report at `at`, its magic word (the first) last: a report is
/// whole or not there.
///
/// # Safety
/// `at` must be RAM for the words that nothing else uses.
#[inline(always)]
pub unsafe fn report(at: u32, words: &[u32]) {
    for (i, w) in words.iter().enumerate().rev() {
        // SAFETY: the caller's report block.
        unsafe { (at as *mut u32).add(i).write_volatile(*w) };
    }
}

/// The payload's end. Under the monitor: back to it. Otherwise end the
/// exception we may run in and continue in [`recovery`] on boot stage 2's
/// stack.
#[unsafe(naked)]
pub extern "C" fn leave() -> ! {
    core::arch::naked_asm!(
        "ldr r2, ={hook}",
        "ldr r3, [r2]",
        "ldr r1, ={magic}",
        "cmp r3, r1",
        "bne 2f",
        "ldr r1, [r2, #4]",
        "movs r0, #0",
        "bx r1",
        "2:",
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
        hook = const orpheus_proto::monitor::HOOK,
        magic = const orpheus_proto::monitor::HOOK_MAGIC,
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
