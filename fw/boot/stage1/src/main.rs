//! Boot stage 1: the 512-byte boot record in NOR sector 0.
//!
//! The mask ROM loads it to `0x101000` and jumps to +0x11. It reads stage 2
//! (1 KiB at NOR `0x7DF400`) to `0x102400` and starts it if its magic and
//! its sum fit (`orpheus_proto::bootrec::stage2_ok`); after three failed
//! tries it enters the ROM's USB recovery.
//!
//! The ROM has no key that forces USB recovery, so a stage 1 that hangs
//! would need the case opened. Hence: every wait is bounded, SPI0 is set up
//! from scratch (the ROM leaves it as its last attempt had it, perhaps with
//! the descrambler on), nothing here writes the NOR, and every way out that
//! is not a good stage 2 is the ROM's recovery, entered as stage 2 does.
//! And should this code or stage 2 hang all the same, the watchdog the ROM
//! has armed ends it, and the next start goes to the recovery instead of
//! hanging again (`bootrec::SEEN`, a mark in the boot-info word).
//!
//! The entry is position independent and copies the record to `0x102000`
//! first: the ROM's own variables may lie where it loaded us, and the
//! recovery path calls ROM functions that return. It also lets a test start
//! the very bytes of a record from any RAM address.
//!
//! Assembly, because the record has 496 bytes for code: the same steps in
//! Rust came to 590. The addresses are the register crate's constants.
//! `cargo xtask boot-emu` runs the packed record on an emulated Cortex-M4
//! with a simulated flash chip, together with stage 2.

#![no_std]
#![no_main]

use atj2157_pac::spi::spi0;
use atj2157_pac::{cmu, gpio, rmu};
use orpheus_proto::bootrec;
use orpheus_proto::layout::{STAGE2_ENTRY_OFFSET, STAGE2_LOAD, STAGE2_MAGIC, dual};
use orpheus_proto::mailbox::{self, BootInfo, PATH_ADFU_HUNG, PATH_ADFU_NOSTAGE2, PATH_STAGE1};

// Entry: r0 = where we were loaded; the record goes to RUN.
// main: r4 = SEEN and the mailbox behind it until the first try, r7 = tries
// left.
// transfer(r0 = command bytes, first on top; r1 = their count; r6 = bytes
// to read to STAGE2_LOAD): r4 = SPI0, sets r5 to 1 on a timeout; clobbers
// r0-r3.
// wait(r0 = flip, r1 = mask): until (STAT ^ flip) & mask is 0, at most
// 200,000 polls.
core::arch::global_asm!(
    ".syntax unified",
    ".section .st1_header, \"a\"",
    ".word 0, 0, 0, 0", // the packer fills the first (`bootrec::pack`)
    ".section .st1_entry, \"ax\"",
    ".global _stage1_start",
    ".thumb_func",
    "_stage1_start:",
    "    mov r0, pc", // this address + 4: the entry is 0x10 into the record
    "    subs r0, #0x14",
    "    ldr r1, ={run}",
    "    mov r2, #512",
    "1:  subs r2, #4",
    "    ldr r3, [r0, r2]",
    "    str r3, [r1, r2]",
    "    bne 1b",
    "    ldr r0, =0x00101800", // stage 2's stack, clear of both copies
    "    mov sp, r0",
    "    dsb",
    "    isb",
    "    ldr r0, =stage1_main",
    "    bx r0",
    "",
    ".thumb_func",
    "stage1_main:",
    "    ldr r4, ={seen}",
    "    ldr r0, ={wdt}",
    "    movw r3, #{mark}",
    "    ldr r1, [r4]",
    "    str r0, [r4]", // the watchdog's address is SEEN_MAGIC
    "    cmp r1, r0",
    "    bne 1f", // the first start since power-on
    "    ldrh r1, [r4, #{info}]",
    "    cmp r1, r3",
    "    bne 1f",
    "    adds r3, #1", // the start before this one hung: PATH_ADFU_HUNG
    "    b recovery",
    "1:  strh r3, [r4, #{info}]",
    "    movs r7, #3",
    "try:",
    "    ldr r0, ={wdt}", // as the ROM arms it, and fed
    "    movs r1, #{wd}",
    "    str r1, [r0]",
    // SPI0 and the flash chip from any state, as the HAL's nor::init [HW].
    "    ldr r0, ={cmu}",
    "    ldr r1, [r0, #{clk}]",
    "    movw r2, #0x101", // the ROM's own clock word
    "    bfi r1, r2, #0, #10",
    "    str r1, [r0, #{clk}]",
    "    ldr r1, [r0, #{en}]",
    "    orr r1, #{spi0}",
    "    str r1, [r0, #{en}]",
    "    ldr r0, ={rst}",
    "    ldr r1, [r0]",
    "    bic r1, #{spi0}",
    "    str r1, [r0]",
    "    orr r1, #{spi0}",
    "    str r1, [r0]",
    "    ldr r4, ={spi}",
    "    ldr r1, ={init}", // polled, one line, descrambler off
    "    str r1, [r4]",
    "    ldr r0, ={pins}",
    "    movw r1, #0x3027",
    "    str r1, [r0]",
    "    str r1, [r0, #4]",
    "    str r1, [r0, #8]",
    "    str r1, [r0, #12]",
    "    movs r6, #1", // what these three read is thrown away
    "    mov r0, #0xAB000000", // release from power-down
    "    movs r1, #1",
    "    bl transfer",
    "    movw r0, #20000", // it takes the chip 100 us at most
    "2:  subs r0, #1",
    "    bne 2b",
    "    mov r0, #0xFF000000", // leave continuous-read mode
    "    movs r1, #1",
    "    bl transfer",
    "    ldr r0, ={read}", // the first transaction is dropped [HW]
    "    movs r1, #4",
    "    bl transfer",
    // Stage 2's record.
    "    movs r5, #0",
    "    mov r6, #{len}",
    "    ldr r0, ={read}",
    "    movs r1, #4",
    "    bl transfer",
    "    cbnz r5, 5f",
    "    ldr r0, ={to}",
    "    ldr r1, [r0]",
    "    ldr r2, ={magic}",
    "    cmp r1, r2",
    "    bne 5f",
    "    ldr r1, [r0, #4]", // word 1 zero: a stage 2 without a sum
    "    cbz r1, 4f",
    "    movs r1, #0",
    "3:  subs r6, #4",
    "    ldr r2, [r0, r6]",
    "    add.w r1, r1, r2", // leaves the flags
    "    bne 3b",
    "    cbnz r1, 5f",
    "4:  adds r0, #{entry}",
    "    dsb",
    "    isb",
    "    bx r0",
    "5:  subs r7, #1",
    "    bne try",
    "",
    "    movw r3, #{none}",
    // The ROM's USB recovery with the interrupt state of a cold boot, as
    // stage 2 enters it; it feeds the watchdog itself. r3: why, for the host.
    "recovery:",
    "    ldr r4, ={seen}",
    "    strh r3, [r4, #{info}]",
    "    cpsid i",
    "    ldr r0, =0xe000e180",
    "    mvn r1, #0",
    "    str r1, [r0]",
    "    str r1, [r0, #4]",
    "    str r1, [r0, #0x100]",
    "    str r1, [r0, #0x104]",
    "    ldr r0, =0xe000ed08",
    "    movs r1, #0",
    "    str r1, [r0]",
    "    dsb",
    "    isb",
    "    cpsie i",
    "    movw r0, #0x11D5",
    "    blx r0",
    "    movw r0, #0x1259",
    "    blx r0",
    "    movw r0, #0x1145",
    "    blx r0",
    "6:  b 6b",
    "",
    ".thumb_func",
    "transfer:",
    "    push {{r7, lr}}",
    "    mov r2, r1",
    "    ldr r3, [r4]",
    "    bic r3, #0xB", // chip select low, idle
    "    str r3, [r4]",
    "    orr r3, #2", // write
    "    str r3, [r4]",
    "1:  lsrs r1, r0, #24",
    "    str r1, [r4, #{tx}]",
    "    lsls r0, r0, #8",
    "    subs r2, #1",
    "    bne 1b",
    "    movs r0, #0x10", // TX FIFO empty
    "    movs r1, #0x10",
    "    bl wait",
    "    movs r0, #0", // not busy
    "    movs r1, #0x40",
    "    bl wait",
    "    bic r3, #0x33", // idle, FIFOs off: empties them
    "    str r3, [r4]",
    "    orr r3, #0x30",
    "    str r3, [r4]",
    "    str r6, [r4, #{bc}]",
    "    orr r3, #1", // read
    "    str r3, [r4]",
    "    ldr r7, ={to}",
    "    mov r2, r6",
    "2:  movs r0, #0", // RX FIFO not empty
    "    movs r1, #4",
    "    cbnz r5, 3f", // after a timeout no more waiting
    "    bl wait",
    "3:  ldr r1, [r4, #{rx}]",
    "    strb r1, [r7], #1",
    "    subs r2, #1",
    "    bne 2b",
    "    bic r3, #3",
    "    orr r3, #8", // chip select high
    "    str r3, [r4]",
    "    pop {{r7, pc}}",
    "",
    ".thumb_func",
    "wait:",
    "    push {{r2, r3}}",
    "    ldr r3, =200000",
    "1:  ldr r2, [r4, #{sta}]",
    "    eors r2, r0",
    "    tst r2, r1",
    "    beq 2f",
    "    subs r3, #1",
    "    bne 1b",
    "    movs r5, #1",
    "2:  pop {{r2, r3}}",
    "    bx lr",
    ".ltorg",
    run = const bootrec::RUN,
    wdt = const bootrec::SEEN_MAGIC,
    wd = const bootrec::WATCHDOG,
    seen = const bootrec::SEEN,
    info = const mailbox::BASE + mailbox::OFF_BOOT_INFO as u32 + 2 - bootrec::SEEN,
    mark = const upper(PATH_STAGE1),
    none = const upper(PATH_ADFU_NOSTAGE2),
    cmu = const cmu::BASE as u32,
    clk = const cmu::SPI0CLK.addr() - cmu::BASE,
    en = const cmu::CLKEN0.addr() - cmu::BASE,
    spi0 = const cmu::clken0::SPI0,
    rst = const rmu::RST0.addr() as u32,
    spi = const spi0::CTL.addr() as u32,
    sta = const spi0::STA.addr() - spi0::CTL.addr(),
    tx = const spi0::TXDAT.addr() - spi0::CTL.addr(),
    rx = const spi0::RXDAT.addr() - spi0::CTL.addr(),
    bc = const spi0::BC.addr() - spi0::CTL.addr(),
    init = const spi0::VENDOR_INIT_CTL,
    pins = const gpio::mfp(12).addr() as u32,
    read = const 0x0300_0000u32 | dual::STAGE2,
    len = const dual::STAGE2_MAX,
    to = const STAGE2_LOAD,
    magic = const STAGE2_MAGIC,
    entry = const STAGE2_ENTRY_OFFSET,
);
const _: () = assert!(cmu::clken0::SPI0 == rmu::rst0::SPI0);
const _: () = assert!(bootrec::SEEN_MAGIC == atj2157_pac::rtc::WD_CTL.addr() as u32);
const _: () = assert!(PATH_ADFU_HUNG == PATH_STAGE1 + 1);

/// Upper half of the boot-info word for `path`.
const fn upper(path: u8) -> u32 {
    BootInfo { path, attempt: 0, keys: 0 }.to_word() >> 16
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
