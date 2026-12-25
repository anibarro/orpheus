#![no_std]
#![no_main]
#![cfg_attr(any(target_arch = "mips", feature = "qemu-user"), feature(asm_experimental_arch))]

use ats2851_prototype::Error;

mod o32;
pub use o32::Callbacks;

// Track linker script edits in Cargo's dependency information.
const _: &str = include_str!("../link/ram.ld");
const _: &str = include_str!("../link/xip.ld");

#[cfg(not(feature = "audio-check"))]
mod adc_fifo_probe;
#[cfg(not(feature = "audio-check"))]
mod adc_probe;
#[cfg(not(feature = "audio-check"))]
mod adc_stream_probe;
#[cfg(not(feature = "audio-check"))]
mod controller_config_probe;
#[cfg(all(target_arch = "mips", not(feature = "audio-check")))]
mod cpu_probe;
#[cfg(not(feature = "audio-check"))]
mod hci_probe;
#[cfg(not(feature = "audio-check"))]
mod irq_probe;
#[cfg(not(feature = "audio-check"))]
mod nor_probe;
#[cfg(not(feature = "audio-check"))]
mod radio_clock_probe;
#[cfg(not(feature = "audio-check"))]
mod ram_adc;
#[cfg(not(feature = "audio-check"))]
mod ram_hci;
#[cfg(not(feature = "audio-check"))]
mod ram_layout;
#[cfg(not(feature = "audio-check"))]
mod ram_module;
#[cfg(not(feature = "audio-check"))]
mod ram_tick;
#[cfg(not(feature = "audio-check"))]
mod ram_uart;
#[cfg(not(feature = "audio-check"))]
mod reference_hci_probe;
#[cfg(all(target_arch = "mips", not(feature = "audio-check")))]
mod sbc_probe;
#[cfg(all(target_arch = "mips", not(feature = "audio-check")))]
mod sram_probe;
#[cfg(not(feature = "audio-check"))]
mod timer_probe;
#[cfg(not(feature = "audio-check"))]
mod uart_probe;
#[cfg(not(feature = "audio-check"))]
mod watchdog_probe;

#[cfg(not(feature = "audio-check"))]
use ats2851_prototype::serve;
#[cfg(feature = "audio-check")]
mod audio_check;
#[cfg(feature = "audio-check")]
use audio_check::run as serve;

#[cfg(feature = "qemu-user")]
core::arch::global_asm!(include_str!("qemu-user.s"), entry = sym ats2851_probe_run, stack_bytes = const 0);

#[cfg(target_arch = "mips")]
core::arch::global_asm!(include_str!("memory.s"));

#[cfg(all(target_arch = "mips", not(feature = "audio-check")))]
core::arch::global_asm!(include_str!("exception-probe.s"));

#[cfg(ats2851_xip)]
core::arch::global_asm!(include_str!("../loader/xip.S"));

/// Entry point for a RAM loader or the Linux MIPS emulator harness.
///
/// # Safety
/// The caller must provide an initialized o32 stack and a live callback table.
/// The callbacks must access only the given buffer for its stated length and
/// may use the context pointer according to the caller's own contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_run(callbacks: *const Callbacks) -> i32 {
    if callbacks.is_null() {
        return 1;
    }
    // SAFETY: the caller guarantees the non-null table is initialized and
    // readable. The table lives until the probe finishes.
    let mut port = unsafe { &*callbacks };
    probe_status(serve(&mut port))
}

fn probe_status(result: Result<(), Error>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(Error::Transport) => 2,
        Err(Error::InvalidTransferLength) => 3,
    }
}

#[repr(C)]
pub struct HelloReply {
    tag: [u8; 8],
    version: u32,
    challenge: u32,
}

static HELLO_TAG: [u8; 8] = *b"ATS2851\0";

/// Confirm the loader can call the image and read back its reply.
///
/// # Safety
/// `reply` must point to writable loader-owned storage separate from the image.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_hello(challenge: u32, reply: *mut HelloReply) -> i32 {
    if reply.is_null() || !reply.is_aligned() {
        return 1;
    }
    // SAFETY: the immutable tag is a valid image address. Load it from rodata
    // so the probe checks that the loader placed both code and static data.
    let tag = unsafe { (&raw const HELLO_TAG).read_volatile() };
    // SAFETY: the loader reserves writable storage for the entire reply.
    unsafe { reply.write(HelloReply { tag, version: 1, challenge }) };
    0
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
