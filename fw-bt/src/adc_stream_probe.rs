use ats2851_prototype::adc::dma::{Channel, Cyclic, StreamPoll, Transfer};
use ats2851_prototype::adc::rate::{self, Bounds, Snapshot};
use ats2851_prototype::timer::timer1_count;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::sync::atomic::{Ordering, fence};

use super::adc_probe::Mmio;

#[repr(C)]
pub struct AdcStreamConfig {
    channel: u32,
    destination: u32,
    frames: u32,
    channels: u32,
    generation: u32,
}

#[repr(C)]
pub struct CopyHalf {
    context: *mut c_void,
    copy: Option<LegacyCopy>,
}

type LegacyCopy = unsafe extern "C" fn(*mut c_void, u32, u32, u32);
type CheckedCopy = unsafe extern "C" fn(*mut c_void, u32, u32, u32) -> i32;
type ReadWord = unsafe extern "C" fn(*mut c_void, u32) -> u32;

enum Copy {
    Legacy(LegacyCopy),
    Checked(CheckedCopy),
}

struct State {
    dma: Cyclic,
    generation: u32,
    half_frames: u32,
    frame_bytes: u32,
    delivered_frames: u32,
}

#[repr(C)]
pub struct AdcStreamApi {
    version: u32,
    state_bytes: u32,
    state_align: u32,
    start: unsafe extern "C" fn(*mut c_void, *const AdcStreamConfig) -> i32,
    poll: unsafe extern "C" fn(*mut c_void, *const CopyHalf) -> i32,
    request_stop: unsafe extern "C" fn(*mut c_void) -> i32,
}

static API: AdcStreamApi = AdcStreamApi {
    version: 1,
    state_bytes: size_of::<State>() as u32,
    state_align: align_of::<State>() as u32,
    start,
    poll,
    request_stop,
};

/// Return the cyclic ADC DMA probe's o32 interface. The board must own the
/// channel, buffer and ADC. Keep the state and buffer valid until stopped.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_adc_stream_api() -> *const AdcStreamApi {
    &API
}

unsafe extern "C" fn start(state: *mut c_void, config: *const AdcStreamConfig) -> i32 {
    let state = state.cast::<State>();
    if state.is_null() || !state.is_aligned() || config.is_null() || !config.is_aligned() {
        return -1;
    }
    // SAFETY: the loader supplies readable configuration separate from the writable state.
    let config = unsafe { &*config };
    let Some(channel) = u8::try_from(config.channel).ok().and_then(Channel::new) else { return -1 };
    let Ok(channels) = u8::try_from(config.channels) else { return -1 };
    let Some(transfer) = Transfer::new(channel, config.destination, config.frames, channels) else {
        return -1;
    };
    let Some(dma) = transfer.arm_cyclic(&mut Mmio) else { return -4 };
    // SAFETY: the loader supplies exclusive state storage of the advertised size.
    unsafe {
        state.write(State {
            dma,
            generation: config.generation,
            half_frames: config.frames / 2,
            frame_bytes: u32::from(channels) * 2,
            delivered_frames: 0,
        })
    };
    0
}

unsafe extern "C" fn poll(state: *mut c_void, copier: *const CopyHalf) -> i32 {
    let state = state.cast::<State>();
    if state.is_null() || !state.is_aligned() || copier.is_null() || !copier.is_aligned() {
        return -1;
    }
    // SAFETY: the loader owns a readable callback table outside the state.
    let copier = unsafe { &*copier };
    let Some(copy) = copier.copy else { return -1 };
    // SAFETY: the loader owns exclusive state and provides a synchronous copy.
    unsafe { poll_stream(&mut *state, copier.context, Copy::Legacy(copy)) }
}

/// Poll the cyclic ADC probe with a fallible board copy.
///
/// # Safety
/// The state must be live and exclusive. The board callback copies into
/// separate staging and returns zero only when the copy is complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_adc_stream_poll_checked(
    state: *mut c_void,
    context: *mut c_void,
    copy: Option<CheckedCopy>,
) -> i32 {
    let state = state.cast::<State>();
    if state.is_null() || !state.is_aligned() {
        return -1;
    }
    let Some(copy) = copy else { return -1 };
    // SAFETY: the loader owns exclusive state and provides a synchronous copy.
    unsafe { poll_stream(&mut *state, context, Copy::Checked(copy)) }
}

// Share the register state machine between the two callback ABIs.
#[inline(never)]
unsafe fn poll_stream(state: &mut State, context: *mut c_void, copy: Copy) -> i32 {
    let generation = state.generation;
    let status = state.dma.poll_checked(&mut Mmio, |half, bytes| {
        fence(Ordering::SeqCst);
        // SAFETY: the caller's callback copies synchronously into separate staging memory.
        let copied = unsafe {
            match copy {
                Copy::Legacy(copy) => {
                    copy(context, half as u32, bytes, generation);
                    true
                }
                Copy::Checked(copy) => copy(context, half as u32, bytes, generation) == 0,
            }
        };
        fence(Ordering::SeqCst);
        copied
    });
    match status {
        StreamPoll::Pending => 0,
        StreamPoll::Ready(half) => {
            state.delivered_frames = state.delivered_frames.wrapping_add(state.half_frames);
            1 + half as i32
        }
        StreamPoll::StopPending => 3,
        StreamPoll::Stopped => 4,
        StreamPoll::Overrun => -2,
        StreamPoll::ChannelStopped => -3,
        StreamPoll::CopyFailed => -5,
    }
}

/// Bracket a coherent DMA residue read with the verified Timer1 counter.
///
/// # Safety
/// The loader supplies initialized active state, separate output and live
/// register read access. Serialize with cyclic polling and shutdown.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_adc_stream_rate_sample(
    state: *const c_void,
    context: *mut c_void,
    read_word: Option<ReadWord>,
    out: *mut Snapshot,
) -> i32 {
    let state = state.cast::<State>();
    let Some(read_word) = read_word else { return 1 };
    if state.is_null() || !state.is_aligned() || out.is_null() || !out.is_aligned() {
        return 1;
    }
    // SAFETY: the loader owns initialized state and supplies verified register access.
    let state = unsafe { &*state };
    let mut read = |address: usize| unsafe { read_word(context, address as u32) };
    let Some(before) = timer1_count(&mut read) else { return 2 };
    let Some(progress) = state.dma.progress_in_half(&mut read) else { return 6 };
    let Some(after) = timer1_count(&mut read) else { return 2 };
    let frames = state.delivered_frames.wrapping_add(progress / state.frame_bytes);
    // SAFETY: the loader supplies separate writable output storage.
    unsafe { out.write(Snapshot { generation: state.generation, before, frames, after }) };
    0
}

/// Estimate the capture's average DMA frame rate from one interval.
///
/// # Safety
/// The snapshots and writable output are live and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_adc_stream_rate_estimate(
    start: *const Snapshot,
    end: *const Snapshot,
    timer_hz: u32,
    out: *mut Bounds,
) -> i32 {
    if start.is_null()
        || !start.is_aligned()
        || end.is_null()
        || !end.is_aligned()
        || out.is_null()
        || !out.is_aligned()
    {
        return 1;
    }
    // SAFETY: the caller supplies live snapshots.
    match rate::estimate(unsafe { *start }, unsafe { *end }, timer_hz) {
        Ok(bounds) => {
            // SAFETY: the caller supplies separate storage for the result.
            unsafe { out.write(bounds) };
            0
        }
        Err(error) => error as i32,
    }
}

unsafe extern "C" fn request_stop(state: *mut c_void) -> i32 {
    let state = state.cast::<State>();
    if state.is_null() || !state.is_aligned() {
        return -1;
    }
    // SAFETY: the loader passes initialized, exclusive state for its DMA channel.
    unsafe { &mut *state }.dma.request_stop(&mut Mmio);
    0
}
