use ats2851_prototype::adc::capture::{CaptureDma, Poll, StartError};
use ats2851_prototype::adc::dma::{Channel, Registers};
use ats2851_prototype::adc::fifo::Channels;
use ats2851_prototype::module::Module;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::sync::atomic::{Ordering, fence};

const INVALID: i32 = -1;
pub(crate) const CAPTURE_GAP: i32 = -4;
pub(crate) const STOPPED: i32 = 4;
pub(crate) const HALF_SAMPLES: usize = 512;
pub(crate) type State = CaptureDma<HALF_SAMPLES>;

type Read = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type Write = unsafe extern "C" fn(*mut c_void, u32, u32);
type CopyHalf = unsafe extern "C" fn(*mut c_void, u32, *mut i16, u32);
pub(crate) type CheckedCopyHalf = unsafe extern "C" fn(*mut c_void, u32, *mut i16, u32) -> i32;

enum Copy {
    Legacy(CopyHalf),
    Checked(CheckedCopyHalf),
}

#[repr(C)]
pub struct Io {
    pub context: *mut c_void,
    pub read: Option<Read>,
    pub write: Option<Write>,
    pub copy_half: Option<CopyHalf>,
}

struct DmaRegisters {
    context: *mut c_void,
    read: Read,
    write: Write,
}

impl DmaRegisters {
    fn new(io: &Io) -> Option<Self> {
        Some(Self { context: io.context, read: io.read?, write: io.write? })
    }
}

impl Registers for DmaRegisters {
    fn read(&mut self, address: usize) -> u32 {
        // SAFETY: the loader serializes DMA access and provides this synchronous callback.
        unsafe { (self.read)(self.context, address as u32) }
    }

    fn write(&mut self, address: usize, value: u32) {
        // SAFETY: the loader owns this DMA channel and serializes shared register access.
        unsafe { (self.write)(self.context, address as u32, value) };
        fence(Ordering::SeqCst);
    }
}

#[repr(C)]
#[derive(Default)]
pub struct Counts {
    pub accepted: u32,
    pub remaining: u32,
}

#[repr(C)]
pub struct Api {
    pub version: u32,
    pub state_bytes: u32,
    pub state_align: u32,
    pub max_half_samples: u32,
    pub init: unsafe extern "C" fn(*mut c_void) -> i32,
    pub start: unsafe extern "C" fn(*mut c_void, *const c_void, u32, u32, u32, *const Io) -> i32,
    pub poll: unsafe extern "C" fn(*mut c_void, *mut c_void, *const Io, *mut Counts) -> i32,
    pub request_stop: unsafe extern "C" fn(*mut c_void, *const Io) -> i32,
}

static API: Api = Api {
    version: 1,
    state_bytes: size_of::<State>() as u32,
    state_align: align_of::<State>() as u32,
    max_half_samples: HALF_SAMPLES as u32,
    init,
    start,
    poll,
    request_stop,
};

/// The loader supplies exclusive, disjoint DMA state, module state, and
/// callback storage. Serialize calls and retain the ring until stopped and
/// device writes have quiesced.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_module_adc_api() -> *const Api {
    &API
}

fn aligned<T>(pointer: *const T) -> bool {
    !pointer.is_null() && pointer.is_aligned()
}

unsafe extern "C" fn init(state: *mut c_void) -> i32 {
    let state = state.cast::<State>();
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the loader supplies exclusive, aligned storage of the advertised size.
    unsafe { state.write(State::new()) };
    0
}

unsafe extern "C" fn start(
    state: *mut c_void,
    module: *const c_void,
    channel: u32,
    destination: u32,
    frames: u32,
    io: *const Io,
) -> i32 {
    // SAFETY: the loader supplies live, disjoint states and callback storage.
    unsafe { start_with_adc(state, module, channel, destination, frames, None, io) }
}

/// Start the board's analog ADC with the DMA ring. The caller holds the
/// configured ADC and DMA registers exclusively while the ring is live.
///
/// # Safety
/// `state` and `module` are initialized and exclusive to this operation.
/// `io` supplies live, synchronous callbacks and a separate context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_module_adc_start_managed(
    state: *mut c_void,
    module: *const c_void,
    channel: u32,
    destination: u32,
    frames: u32,
    adc_mask: u32,
    io: *const Io,
) -> i32 {
    let Some(mask) = Channels::from_mask(adc_mask).filter(|&mask| mask != Channels::Off) else {
        return INVALID;
    };
    // SAFETY: the loader supplies live, disjoint states and callback storage.
    unsafe { start_with_adc(state, module, channel, destination, frames, Some(mask), io) }
}

unsafe fn start_with_adc(
    state: *mut c_void,
    module: *const c_void,
    channel: u32,
    destination: u32,
    frames: u32,
    adc_channels: Option<Channels>,
    io: *const Io,
) -> i32 {
    let state = state.cast::<State>();
    let module = module.cast::<Module>();
    if !aligned(state) || !aligned(module) || !aligned(io) {
        return INVALID;
    }
    let Some(channel) = u8::try_from(channel).ok().and_then(Channel::new) else { return INVALID };
    // SAFETY: the loader supplies a live callback table and both states, all disjoint.
    let (state, module, io) = unsafe { (&mut *state, &*module, &*io) };
    let Some(mut registers) = DmaRegisters::new(io) else { return INVALID };
    if adc_channels.is_none() && io.copy_half.is_none() {
        return INVALID;
    }
    let result = match adc_channels {
        Some(mask) => state.start_managed(module, channel, destination, frames, mask, &mut registers),
        None => state.start(module, channel, destination, frames, &mut registers),
    };
    match result {
        Ok(()) => 0,
        Err(StartError::InvalidBuffer) => INVALID,
        Err(StartError::Inactive) => -2,
        Err(StartError::Busy) => -3,
        Err(StartError::CaptureGap) => CAPTURE_GAP,
        Err(StartError::AdcUnavailable) => -7,
        Err(StartError::StopPending) => 3,
    }
}

unsafe extern "C" fn poll(
    state: *mut c_void,
    module: *mut c_void,
    io: *const Io,
    counts: *mut Counts,
) -> i32 {
    // SAFETY: the loader supplies live, disjoint states and callback storage.
    unsafe { poll_with_copy(state, module, io, counts, None) }
}

/// Poll capture with a callback that returns zero on a complete copy.
///
/// # Safety
/// The loader supplies initialized exclusive states, a synchronous
/// callback and writable counts in disjoint storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_module_adc_poll_checked(
    state: *mut c_void,
    module: *mut c_void,
    io: *const Io,
    counts: *mut Counts,
    copy_half: Option<CheckedCopyHalf>,
) -> i32 {
    let Some(copy_half) = copy_half else { return INVALID };
    // SAFETY: the loader supplies live, disjoint states and callback storage.
    unsafe { poll_with_copy(state, module, io, counts, Some(copy_half)) }
}

// Keep both callbacks on one instance of the capture state machine.
#[inline(never)]
unsafe fn poll_with_copy(
    state: *mut c_void,
    module: *mut c_void,
    io: *const Io,
    counts: *mut Counts,
    checked: Option<CheckedCopyHalf>,
) -> i32 {
    let state = state.cast::<State>();
    let module = module.cast::<Module>();
    if !aligned(state) || !aligned(module) || !aligned(io) || !aligned(counts) {
        return INVALID;
    }
    // SAFETY: the loader supplies live, disjoint states and callback storage.
    let (state, module, io) = unsafe { (&mut *state, &mut *module, &*io) };
    let copy = checked.map(Copy::Checked).or_else(|| io.copy_half.map(Copy::Legacy));
    let (Some(mut registers), Some(copy)) = (DmaRegisters::new(io), copy) else {
        return INVALID;
    };
    let mut result = Counts::default();
    let code = match state.poll_checked(module, &mut registers, |half, staging| {
        fence(Ordering::SeqCst);
        let output = staging.as_mut_ptr();
        let count = staging.len() as u32;
        // SAFETY: the loader accesses this exclusive slice synchronously and releases it on return.
        let copied = unsafe {
            match copy {
                Copy::Checked(copy) => copy(io.context, half as u32, output, count) == 0,
                Copy::Legacy(copy) => {
                    copy(io.context, half as u32, output, count);
                    true
                }
            }
        };
        fence(Ordering::SeqCst);
        copied
    }) {
        Poll::Pending => 0,
        Poll::Submitted(accepted) => {
            result.accepted = accepted as u32;
            1
        }
        Poll::Backpressure { accepted, remaining } => {
            result.accepted = accepted as u32;
            result.remaining = remaining as u32;
            2
        }
        Poll::StopPending => 3,
        Poll::Stopped => STOPPED,
        Poll::Overrun => -5,
        Poll::ChannelStopped => -6,
        Poll::AdcStopFailed => -8,
        Poll::CopyFailed => -9,
    };
    // SAFETY: the loader supplies writable counts outside either state and the callback table.
    unsafe { counts.write(result) };
    code
}

unsafe extern "C" fn request_stop(state: *mut c_void, io: *const Io) -> i32 {
    let state = state.cast::<State>();
    if !aligned(state) || !aligned(io) {
        return INVALID;
    }
    // SAFETY: the loader supplies initialized, exclusive state and a disjoint IO table.
    let (state, io) = unsafe { (&mut *state, &*io) };
    let Some(mut registers) = DmaRegisters::new(io) else { return INVALID };
    state.request_stop(&mut registers);
    0
}
