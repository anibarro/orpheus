use ats2851_prototype::timer::rate::{self, Bounds, Snapshot};
use ats2851_prototype::timer::{Monotonic, timer1_count};
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::num::NonZeroU32;
use core::ptr::without_provenance;

const INVALID: i32 = 1;
const NOT_CONFIGURED: i32 = 2;
type Read = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type ReadReference = unsafe extern "C" fn(*mut c_void) -> u32;

pub(crate) type State = Option<Monotonic>;

#[repr(C)]
pub struct TimerSample {
    pub now_ms: u64,
    pub counter: u32,
}

#[repr(C)]
pub struct TimerApi {
    pub version: u32,
    pub state_bytes: u32,
    pub state_align: u32,
    pub init: unsafe extern "C" fn(*mut c_void, u32, u64) -> i32,
    pub sample: unsafe extern "C" fn(*mut c_void, *mut TimerSample) -> i32,
}

#[repr(C)]
pub struct ReferenceTimerApi {
    pub version: u32,
    pub state_bytes: u32,
    pub state_align: u32,
    pub init: unsafe extern "C" fn(*mut c_void, *mut c_void, Option<Read>, u32, u64) -> i32,
    pub sample: unsafe extern "C" fn(*mut c_void, *mut c_void, Option<Read>, *mut TimerSample) -> i32,
}

static API: TimerApi = TimerApi {
    version: 1,
    state_bytes: size_of::<State>() as u32,
    state_align: align_of::<State>() as u32,
    init,
    sample,
};

static REFERENCE_API: ReferenceTimerApi = ReferenceTimerApi {
    version: 1,
    state_bytes: size_of::<State>() as u32,
    state_align: align_of::<State>() as u32,
    init: reference_init,
    sample: reference_sample,
};

/// Return the read-only Timer1 interface. The loader enables the clock,
/// configures Timer1 and supplies its rate and exclusive software state.
/// Serialize calls and initialize state before sampling.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_timer_api() -> *const TimerApi {
    &API
}

#[unsafe(no_mangle)]
pub extern "C" fn ats2851_reference_timer1_api() -> *const ReferenceTimerApi {
    &REFERENCE_API
}

/// Read Timer1 between two reads of a board-controlled reference counter.
///
/// # Safety
/// The board supplies live synchronous callbacks and disjoint writable
/// output storage. The clocks remain stable during and between snapshots.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_timer_rate_sample(
    context: *mut c_void,
    read: Option<Read>,
    reference: Option<ReadReference>,
    out: *mut Snapshot,
) -> i32 {
    let (Some(read), Some(reference)) = (read, reference) else { return INVALID };
    if out.is_null() || !out.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader provides the live reference and Timer1 reads.
    let before = unsafe { reference(context) };
    let Some(timer1) = (unsafe { reference_count(context, read) }) else { return NOT_CONFIGURED };
    let after = unsafe { reference(context) };
    // SAFETY: the loader reserved this writable record.
    unsafe { out.write(Snapshot { before, timer1, after }) };
    0
}

/// Bound Timer1's rate from two reference-bracketed snapshots.
///
/// # Safety
/// The input snapshots are initialized and separate from the output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_timer_rate_estimate(
    start: *const Snapshot,
    end: *const Snapshot,
    reference_hz: u32,
    out: *mut Bounds,
) -> i32 {
    if start.is_null()
        || !start.is_aligned()
        || end.is_null()
        || !end.is_aligned()
        || out.is_null()
        || !out.is_aligned()
    {
        return INVALID;
    }
    // SAFETY: the caller supplies live snapshots.
    match rate::estimate(unsafe { *start }, unsafe { *end }, reference_hz) {
        Ok(bounds) => {
            // SAFETY: the caller supplies separate writable output storage.
            unsafe { out.write(bounds) };
            0
        }
        Err(error) => error as i32,
    }
}

fn read_register(address: usize) -> u32 {
    // SAFETY: each caller uses a Timer1 register while the loader guarantees MMIO is accessible.
    unsafe { without_provenance::<u32>(address).read_volatile() }
}

unsafe extern "C" fn init(state: *mut c_void, ticks_per_second: u32, now_ms: u64) -> i32 {
    // SAFETY: the loader provides initialized hardware and reserved state.
    unsafe { init_clock(state, ticks_per_second, now_ms, || timer1_count(read_register)) }
}

unsafe extern "C" fn sample(state: *mut c_void, result: *mut TimerSample) -> i32 {
    // SAFETY: the loader provides initialized state and writable output.
    unsafe { sample_clock(state, result, || timer1_count(read_register)) }
}

/// Initialize a Timer1 clock using the loader's read callback.
///
/// # Safety
/// The loader owns live Timer1 registers and aligned state, disjoint from
/// the context. Read callbacks are synchronous and do not reenter the clock.
unsafe extern "C" fn reference_init(
    state: *mut c_void,
    context: *mut c_void,
    read: Option<Read>,
    ticks_per_second: u32,
    now_ms: u64,
) -> i32 {
    let Some(read) = read else { return INVALID };
    // SAFETY: the loader owns state and supplies a live Timer1 read callback.
    unsafe { init_clock(state, ticks_per_second, now_ms, || reference_count(context, read)) }
}

/// Sample the same Timer1 counter through the loader's callback.
///
/// # Safety
/// Initialize the clock first. The state, output and context are disjoint
/// and the loader serializes calls and keeps the timer available.
unsafe extern "C" fn reference_sample(
    state: *mut c_void,
    context: *mut c_void,
    read: Option<Read>,
    result: *mut TimerSample,
) -> i32 {
    let Some(read) = read else { return INVALID };
    // SAFETY: the loader owns initialized state, writable output and the callback.
    unsafe { sample_clock(state, result, || reference_count(context, read)) }
}

#[inline(never)]
unsafe fn reference_count(context: *mut c_void, read: Read) -> Option<u32> {
    // SAFETY: the loader supplies a live synchronous read callback and context.
    timer1_count(|address| unsafe { read(context, address as u32) })
}

unsafe fn init_clock(
    state: *mut c_void,
    ticks_per_second: u32,
    now_ms: u64,
    count: impl FnOnce() -> Option<u32>,
) -> i32 {
    let state = state.cast::<State>();
    let Some(rate) = NonZeroU32::new(ticks_per_second) else { return INVALID };
    if state.is_null() || !state.is_aligned() {
        return INVALID;
    }
    let Some(counter) = count() else { return NOT_CONFIGURED };
    // SAFETY: the caller supplies writable storage of the advertised size and alignment.
    unsafe { state.write(Some(Monotonic::new(counter, rate, now_ms))) };
    0
}

unsafe fn sample_clock(
    state: *mut c_void,
    result: *mut TimerSample,
    count: impl FnOnce() -> Option<u32>,
) -> i32 {
    let state = state.cast::<State>();
    if state.is_null() || !state.is_aligned() || result.is_null() || !result.is_aligned() {
        return INVALID;
    }
    // SAFETY: state belongs to a successfully initialized, exclusive sampler.
    let state = unsafe { &mut *state };
    let Some(clock) = state else { return NOT_CONFIGURED };
    let Some(counter) = count() else {
        *state = None;
        return NOT_CONFIGURED;
    };
    // SAFETY: the caller reserves separate writable storage for this sample.
    unsafe { result.write(TimerSample { now_ms: clock.observe(counter), counter }) };
    0
}
