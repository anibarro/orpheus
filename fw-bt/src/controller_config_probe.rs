use ats2851_prototype::radio_controller::rom::{self, RomReport};
use ats2851_prototype::radio_controller::{ConfigInput, ReferenceConfig};
use core::slice;

#[repr(C)]
pub struct ReferenceController {
    ready: *const u8,
    start: Option<unsafe extern "C" fn(*mut ReferenceConfig) -> i32>,
    stop: Option<unsafe extern "C" fn() -> i32>,
}

const INVALID: i32 = -1;
const WRONG_STATE: i32 = -2;
const INCONSISTENT_RESULT: i32 = -3;

/// Assemble a configuration for the AGPTEK reference controller.
///
/// # Safety
/// `input` and `out` refer to live, disjoint aligned records. The input
/// is initialized and the output is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_controller_config(
    input: *const ConfigInput,
    out: *mut ReferenceConfig,
) -> i32 {
    if input.is_null() || out.is_null() || !input.is_aligned() || !out.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader supplies a live initialized input record.
    let input = unsafe { input.read() };
    let Some(config) = ReferenceConfig::build(input) else { return INVALID };
    // SAFETY: the loader supplies exclusive writable storage for the result.
    unsafe { out.write(config) };
    0
}

/// Start the reference controller from the stopped state.
///
/// # Safety
/// Both inputs are live, initialized and aligned. The board has verified
/// the entries, ready byte, controller prerequisites and exclusive ownership.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_controller_start(
    controller: *const ReferenceController,
    input: *const ConfigInput,
) -> i32 {
    if controller.is_null() || !controller.is_aligned() || input.is_null() || !input.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader supplies both initialized records.
    let (controller, input) = unsafe { (&*controller, input.read()) };
    let Some(start) = controller.start else { return INVALID };
    let Some(mut config) = ReferenceConfig::build(input) else { return INVALID };
    if controller.ready.is_null() {
        return INVALID;
    }
    // SAFETY: the ready byte is live throughout the call under board ownership.
    if unsafe { controller.ready.read_volatile() } != 0 {
        return WRONG_STATE;
    }
    // SAFETY: the verified entry borrows an aligned configuration for this call.
    let result = unsafe { start(&mut config) };
    // SAFETY: the byte remains valid after startup.
    match (result, unsafe { controller.ready.read_volatile() }) {
        (0, 1) => 0,
        _ => INCONSISTENT_RESULT,
    }
}

/// Shut down the ready reference controller without discarding a busy binding.
///
/// # Safety
/// The input is live, initialized and aligned. The board has verified the
/// entries and ready byte and quiesced foreground dispatch and worker calls.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_controller_stop(controller: *const ReferenceController) -> i32 {
    if controller.is_null() || !controller.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader supplies an initialized record.
    let controller = unsafe { &*controller };
    let Some(stop) = controller.stop else { return INVALID };
    if controller.ready.is_null() {
        return INVALID;
    }
    // SAFETY: the ready byte is live throughout the call under board ownership.
    if unsafe { controller.ready.read_volatile() } != 1 {
        return WRONG_STATE;
    }
    // SAFETY: the verified entry owns shutdown and cannot reenter foreground operations.
    let result = unsafe { stop() };
    // SAFETY: the byte remains valid after shutdown.
    match (result, unsafe { controller.ready.read_volatile() }) {
        (0, 0) => 0,
        (-1, 1) => 1,
        _ => INCONSISTENT_RESULT,
    }
}

/// Inspect a snapshot of the reference controller ROM's header and API table.
///
/// # Safety
/// The capture contains initialized bytes and the aligned report is writable.
/// Both regions are live and disjoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_controller_rom(
    capture: *const u8,
    count: u32,
    out: *mut RomReport,
) -> i32 {
    let count = count as usize;
    if capture.is_null()
        || count > isize::MAX as usize
        || capture.addr().checked_add(count).is_none()
        || out.is_null()
        || !out.is_aligned()
    {
        return INVALID;
    }
    // SAFETY: the loader supplies a live readable snapshot.
    let capture = unsafe { slice::from_raw_parts(capture, count) };
    match rom::inspect(capture) {
        Ok(report) => {
            // SAFETY: the loader supplies exclusive writable report storage.
            unsafe { out.write(report) };
            0
        }
        Err(error) => error as i32,
    }
}
