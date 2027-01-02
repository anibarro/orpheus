use ats2851_prototype::classic::h4::MAX_FRAME;
use ats2851_prototype::classic::inbox::{DrainError, Fault, Inbox, PACKETS};
use ats2851_prototype::classic::native::Receive;
use ats2851_prototype::module::Module;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::slice;

const INVALID: i32 = -1;
const UNSUPPORTED: i32 = -2;
pub(super) const RESET_REQUIRED: i32 = -4;
const REJECTED: i32 = -7;
const ACL: u32 = 2;
const EVENT: u32 = 4;

#[repr(C)]
pub struct Api {
    pub version: u32,
    pub state_bytes: u32,
    pub state_align: u32,
    pub packet_slots: u32,
    pub max_packet_bytes: u32,
    pub init: unsafe extern "C" fn(*mut c_void) -> i32,
    pub enqueue: unsafe extern "C" fn(*const c_void, *const u8, u32, u32) -> i32,
    pub drain_one: unsafe extern "C" fn(*const c_void, *mut c_void, u64) -> i32,
    pub reset: unsafe extern "C" fn(*mut c_void) -> i32,
}

static API: Api = Api {
    version: 1,
    state_bytes: size_of::<Inbox>() as u32,
    state_align: align_of::<Inbox>() as u32,
    packet_slots: PACKETS as u32,
    max_packet_bytes: (MAX_FRAME - 1) as u32,
    init,
    enqueue,
    drain_one,
    reset,
};

/// The loader reserves disjoint inbox and runtime states. Enqueue can
/// preempt the foreground. Init and reset require quiesced callbacks.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_module_hci_rx_api() -> *const Api {
    &API
}

/// Check whether the foreground has a queued packet or a latched fault.
///
/// # Safety
/// The caller keeps the initialized inbox live and serializes this query
/// with initialization or reset. The controller may enqueue concurrently.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_module_hci_rx_pending(state: *const c_void) -> i32 {
    let state = state.cast::<Inbox>();
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the caller supplies a live, initialized inbox.
    i32::from(unsafe { &*state }.needs_service())
}

/// Check for an inbox fault or a packet the foreground can deliver now.
/// # Safety
/// The caller supplies live, disjoint inbox and module states and
/// serializes with their initialization and foreground service.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_module_hci_rx_runnable(state: *const c_void, module: *const c_void) -> i32 {
    let (state, module) = (state.cast::<Inbox>(), module.cast::<Module>());
    if !aligned(state) || !aligned(module) {
        return INVALID;
    }
    // SAFETY: the foreground supplied initialized, read-only states.
    unsafe { i32::from((&*state).runnable(&*module)) }
}

fn aligned<T>(pointer: *const T) -> bool {
    !pointer.is_null() && pointer.is_aligned()
}

unsafe extern "C" fn init(state: *mut c_void) -> i32 {
    let state = state.cast::<Inbox>();
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: all Inbox fields are zero-valid atomic integers or booleans,
    // and zero is the empty state. The caller owns the uninitialized slot.
    unsafe { state.write_bytes(0, 1) };
    0
}

fn fault_status(fault: Fault) -> i32 {
    match fault {
        Fault::Malformed => -3,
        Fault::Overflow => -5,
        Fault::Concurrent => -6,
        Fault::HardwareError => RESET_REQUIRED,
    }
}

pub(crate) fn drain_status(error: DrainError) -> i32 {
    match error {
        DrainError::Transport(fault) => fault_status(fault),
        DrainError::Receive(_) => REJECTED,
        DrainError::ControllerReset => RESET_REQUIRED,
    }
}

pub(crate) unsafe extern "C" fn enqueue(
    state: *const c_void,
    bytes: *const u8,
    count: u32,
    kind: u32,
) -> i32 {
    let state = state.cast::<Inbox>();
    if !aligned(state) || (count != 0 && bytes.is_null()) {
        return INVALID;
    }
    if !matches!(kind, ACL | EVENT) {
        return UNSUPPORTED;
    }
    // Impose a bound before creating the slice. One extra byte is enough
    // for the inbox to latch a malformed overlength packet.
    let count = (count as usize).min(MAX_FRAME);
    let data = if count == 0 {
        &[]
    } else {
        // SAFETY: the callback supplies this borrowed packet until enqueue returns.
        unsafe { slice::from_raw_parts(bytes, count) }
    };
    let packet = if kind == ACL { Receive::Acl(data) } else { Receive::Event(data) };
    // SAFETY: enqueue and drain use only shared access to the initialized inbox.
    unsafe { &*state }.enqueue(packet).map_or_else(fault_status, |()| 0)
}

unsafe extern "C" fn drain_one(state: *const c_void, module: *mut c_void, now: u64) -> i32 {
    let state = state.cast::<Inbox>();
    let module = module.cast::<Module>();
    if !aligned(state) || !aligned(module) {
        return INVALID;
    }
    // SAFETY: both states are initialized and disjoint, and the foreground owns the module.
    let (state, module) = unsafe { (&*state, &mut *module) };
    match state.drain_one(module, now) {
        Ok(false) => 0,
        Ok(true) => 1,
        Err(error) => drain_status(error),
    }
}

unsafe extern "C" fn reset(state: *mut c_void) -> i32 {
    let state = state.cast::<Inbox>();
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the controller and foreground have released all shared access.
    unsafe { &mut *state }.reset();
    0
}
