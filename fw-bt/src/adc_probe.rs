use ats2851_prototype::adc::dma::{Channel, Registers, Transfer};
use ats2851_prototype::adc::signal::{self, Stats};
use core::num::NonZeroU32;
use core::ptr::without_provenance_mut;
use core::slice;
use core::sync::atomic::{Ordering, fence};

#[repr(C)]
pub struct AdcCapture {
    channel: u32,
    destination: u32,
    frames: u32,
    channels: u32,
    poll_limit: u32,
}

pub(super) struct Mmio;

impl Registers for Mmio {
    fn read(&mut self, address: usize) -> u32 {
        // SAFETY: the probe reads ATS2851 registers under the loader's ownership contract.
        unsafe { without_provenance_mut::<u32>(address).read_volatile() }
    }

    fn write(&mut self, address: usize, value: u32) {
        // SAFETY: the loader owns the peripheral and serializes access to shared registers.
        unsafe { without_provenance_mut::<u32>(address).write_volatile(value) };
        fence(Ordering::SeqCst);
    }
}

/// Capture raw interleaved 16-bit PCM into loader-owned memory. Status 1
/// means invalid input. The other values are `adc::dma::ProbeResult`.
///
/// # Safety
/// The loader supplies an initialized o32 stack and a readable argument
/// table. It configures and starts the ADC, clocks the DMA engine, and
/// reserves the channel and shared interrupt register access for this call.
/// The destination must be DMA-writable for the full block, coherent with
/// CPU access, and kept live until all DMA writes have quiesced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_capture_adc(args: *const AdcCapture) -> i32 {
    if args.is_null() || !args.is_aligned() {
        return 1;
    }
    // SAFETY: the caller guarantees the non-null argument table is readable.
    let args = unsafe { &*args };
    let Some(channel) = u8::try_from(args.channel).ok().and_then(Channel::new) else { return 1 };
    let Ok(channels) = u8::try_from(args.channels) else { return 1 };
    let Some(poll_limit) = NonZeroU32::new(args.poll_limit) else { return 1 };
    let Some(transfer) = Transfer::new(channel, args.destination, args.frames, channels) else { return 1 };
    transfer.probe(&mut Mmio, poll_limit) as i32
}

/// Analyze a CPU-readable block of signed little-endian ADC samples.
///
/// # Safety
/// The source storage must be readable for `byte_len` bytes, coherent
/// and immutable for this call. The reply is separate writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_adc_signal(
    pcm: *const u8,
    byte_len: u32,
    channels: u32,
    out: *mut Stats,
) -> i32 {
    let byte_len = byte_len as usize;
    if pcm.is_null() || byte_len > isize::MAX as usize || out.is_null() || !out.is_aligned() {
        return 1;
    }
    // SAFETY: the loader supplies a coherent, readable buffer.
    let pcm = unsafe { slice::from_raw_parts(pcm, byte_len) };
    let Some(stats) = signal::analyze(pcm, channels) else { return 1 };
    // SAFETY: the loader supplies separate writable reply storage.
    unsafe { out.write(stats) };
    0
}
