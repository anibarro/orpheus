use ats2851_prototype::classic::h4::MAX_FRAME;
use ats2851_prototype::classic::inbox::Inbox;
use ats2851_prototype::classic::native::Transmit;
use ats2851_prototype::module::Module;
use ats2851_prototype::radio_controller::hci::{self, ExchangeProgress, SendError};
use ats2851_prototype::radio_controller::service::{self, Progress};
use core::sync::atomic::{AtomicPtr, Ordering};
use core::{ffi::c_void, num::NonZeroU32, ptr, slice};

use super::hci_probe::{INVALID, Report};

type Dispatch = unsafe extern "C" fn(u32, *const u8) -> i32;
pub(crate) type Worker = unsafe extern "C" fn() -> i32;

#[repr(C)]
pub struct Binding {
    dispatch: Option<Dispatch>,
}

#[repr(C)]
pub struct ReferenceHciApi {
    version: u32,
    send: unsafe extern "C" fn(*mut c_void, u32, *const u8, u32) -> i32,
    receive: unsafe extern "C" fn(*const c_void, u32, *const u8, u32) -> i32,
}

static API: ReferenceHciApi = ReferenceHciApi { version: 1, send, receive };

// The reference host callback has no context argument. A single radio
// owns the slot, and the loader changes it with callbacks quiesced.
static HOST_INBOX: AtomicPtr<Inbox> = AtomicPtr::new(ptr::null_mut());

#[repr(C)]
pub struct ProbeReport {
    hci: Report,
    worker_steps: u32,
    dispatch_attempts: u32,
    reply_pending: u32,
    transport_status: i32,
}

/// Return the adapter for a board-verified reference controller binding.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_reference_hci_api() -> *const ReferenceHciApi {
    &API
}

/// Run the read-only HCI probe through an initialized reference controller.
///
/// # Safety
/// The binding and inbox are initialized and the aligned report is writable
/// and disjoint. The loader owns HCI command flow and inbox consumption,
/// holds the first command credit and services radio IRQs during the call.
/// The verified dispatcher and worker can synchronously enqueue replies.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_hci_probe(
    binding: *const Binding,
    inbox: *const c_void,
    worker: Option<Worker>,
    worker_budget_per_command: u32,
    out: *mut ProbeReport,
) -> i32 {
    let inbox = inbox.cast::<Inbox>();
    if binding.is_null()
        || !binding.is_aligned()
        || inbox.is_null()
        || !inbox.is_aligned()
        || out.is_null()
        || !out.is_aligned()
    {
        return INVALID;
    }
    let (Some(worker), Some(budget)) = (worker, NonZeroU32::new(worker_budget_per_command)) else {
        return INVALID;
    };
    // SAFETY: the loader supplies initialized, aligned binding and inbox.
    let (binding, inbox) = unsafe { (&*binding, &*inbox) };
    let Some(dispatch) = binding.dispatch else { return INVALID };
    let mut report = Report::new();
    let mut progress = ExchangeProgress::default();
    let mut transport_status = 0;
    let status = report.run(|command, event| {
        let result = hci::exchange(
            inbox,
            command,
            event,
            budget,
            // SAFETY: the controller borrows a complete packet through this call.
            |kind, packet| unsafe { dispatch(kind, packet.as_ptr()) },
            // SAFETY: the loader supplies the verified controller worker.
            || unsafe { worker() },
            &mut progress,
        );
        match result {
            Ok(count) => count as i32,
            Err(error) => {
                transport_status = error as i32;
                -1
            }
        }
    });
    // SAFETY: the caller supplies exclusive writable output storage.
    unsafe {
        out.write(ProbeReport {
            hci: report,
            worker_steps: progress.worker_steps,
            dispatch_attempts: progress.dispatch_attempts,
            reply_pending: progress.reply_pending,
            transport_status,
        })
    };
    status
}

/// Set the initial host command window from a successful diagnostic report.
///
/// # Safety
/// Both states are initialized, aligned and disjoint. The report is from
/// the same live controller and the board retains exclusive HCI ownership.
/// Call before draining newer HCI events or polling the module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_hci_handoff(
    module: *mut c_void,
    report: *const ProbeReport,
) -> i32 {
    let module = module.cast::<Module>();
    if module.is_null() || !module.is_aligned() || report.is_null() || !report.is_aligned() {
        return -1;
    }
    // SAFETY: the loader supplies the completed report and owns the module.
    let (module, report) = unsafe { (&mut *module, &*report) };
    if report.reply_pending != 0 || report.transport_status != 0 {
        return -1;
    }
    let Some(credits) = report.hci.completed_command_credits() else { return -1 };
    if module.adopt_startup_command_credits(credits) { 0 } else { -2 }
}

/// Attach or detach the inbox for the reference host callback.
///
/// # Safety
/// The board quiesces all controller callbacks and foreground inbox users
/// before changing the binding. The inbox is initialized and live until
/// after detach. Mode 2 requires all received packets to come from the
/// verified worker, which can deliver at most one callback per step.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_hci_bind_host(inbox: *mut c_void, attach: u32) -> i32 {
    let inbox = inbox.cast::<Inbox>();
    if inbox.is_null() || !inbox.is_aligned() {
        return -1;
    }
    let (previous, next) = match attach {
        0 => (inbox, ptr::null_mut()),
        1 | 2 => (ptr::null_mut(), inbox),
        _ => return -1,
    };
    match HOST_INBOX.compare_exchange(previous, next, Ordering::AcqRel, Ordering::Acquire) {
        Err(current) if current != next => return 1,
        _ => {}
    }
    // SAFETY: the board quiesced the callback and foreground inbox users.
    unsafe { &mut *inbox }.set_single_callback_worker(attach == 2);
    0
}

/// Replace the upper callback invoked by the reference HCI receive driver.
///
/// # Safety
/// For an in-range event or ACL packet, the controller owns a live,
/// readable buffer of exactly `count` bytes through the synchronous copy.
/// The loader holds the inbox binding live through the callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_hci_host_received(bytes: *const u8, count: u32, kind: u32) {
    let inbox = HOST_INBOX.load(Ordering::Acquire).cast::<c_void>();
    if inbox.is_null() || kind == 3 {
        return;
    }
    if !matches!(kind, 2 | 4)
        || bytes.is_null()
        || count as usize >= MAX_FRAME
        || bytes.addr().checked_add(count as usize).is_none()
    {
        // SAFETY: the live inbox latches an empty event as malformed.
        unsafe { super::ram_hci::enqueue(inbox, ptr::null(), 0, 4) };
        return;
    }
    // SAFETY: the controller owns the exact readable extent until return.
    unsafe { super::ram_hci::enqueue(inbox, bytes, count, kind) };
}

unsafe extern "C" fn send(context: *mut c_void, kind: u32, bytes: *const u8, count: u32) -> i32 {
    let binding = context.cast::<Binding>();
    let count = count as usize;
    if binding.is_null()
        || !binding.is_aligned()
        || bytes.is_null()
        || count == 0
        || count >= MAX_FRAME
        || bytes.addr().checked_add(count).is_none()
        || !matches!(kind, 1 | 2)
    {
        return -1;
    }
    // SAFETY: the loader supplies an initialized binding and a complete readable packet.
    let (binding, bytes) = unsafe { (&*binding, slice::from_raw_parts(bytes, count)) };
    let Some(dispatch) = binding.dispatch else { return -1 };
    let packet = if kind == 1 { Transmit::Command(bytes) } else { Transmit::Acl(bytes) };
    match hci::send(packet, |kind, packet| {
        // SAFETY: the verified controller consumes the packet synchronously.
        unsafe { dispatch(kind, packet.as_ptr()) }
    }) {
        Ok(accepted) => i32::from(accepted),
        Err(SendError::InvalidPacket) => -1,
        Err(SendError::UnexpectedStatus(_)) => -2,
    }
}

unsafe extern "C" fn receive(inbox: *const c_void, kind: u32, bytes: *const u8, available: u32) -> i32 {
    let state = inbox.cast::<Inbox>();
    if state.is_null() || !state.is_aligned() {
        return -1;
    }
    let Some(header_bytes) = hci::receive_header_bytes(kind) else { return -2 };
    let available = available as usize;
    if (bytes.is_null() && available != 0) || bytes.addr().checked_add(available).is_none() {
        return -1;
    }
    let count = if available < header_bytes {
        None
    } else {
        // SAFETY: the controller owns a live readable header within the supplied extent.
        let header = unsafe { slice::from_raw_parts(bytes, header_bytes) };
        hci::receive_bytes(kind, header, available)
    };
    // SAFETY: the loader supplies an initialized inbox and owns the received
    // bytes until the synchronous copy completes. An empty packet latches
    // the existing malformed-input fault without reading the buffer.
    match count {
        Some(count) => unsafe { super::ram_hci::enqueue(inbox, bytes, count as u32, kind) },
        None => unsafe { super::ram_hci::enqueue(inbox, ptr::null(), 0, kind) },
    }
}

/// Service the board's controller worker and drain its HCI callbacks.
///
/// # Safety
/// The states and report are live, aligned and disjoint. The board owns
/// the controller and foreground module. The verified worker may enqueue
/// into the shared inbox and must return without reentering the foreground.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_hci_service(
    inbox: *const c_void,
    module: *mut c_void,
    now_ms: u64,
    budget: u32,
    worker: Option<Worker>,
    out: *mut Progress,
) -> i32 {
    let inbox = inbox.cast::<Inbox>();
    let module = module.cast::<Module>();
    if inbox.is_null()
        || !inbox.is_aligned()
        || module.is_null()
        || !module.is_aligned()
        || out.is_null()
        || !out.is_aligned()
    {
        return -1;
    }
    let (Some(budget), Some(worker)) = (NonZeroU32::new(budget), worker) else { return -1 };
    // SAFETY: the loader supplies initialized disjoint states and exclusively owns the module.
    let (inbox, module) = unsafe { (&*inbox, &mut *module) };
    let mut progress = Progress::default();
    let result = service::poll(
        inbox,
        module,
        now_ms,
        budget,
        || {
            // SAFETY: the board supplies the verified synchronous worker entry.
            unsafe { worker() }
        },
        &mut progress,
    );
    // SAFETY: the caller supplies exclusive writable report storage.
    unsafe { out.write(progress) };
    match result {
        Ok(pending) => i32::from(pending),
        Err(service::Error::Worker) => -2,
        Err(service::Error::Inbox(error)) => super::ram_hci::drain_status(error),
    }
}
