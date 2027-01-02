use ats2851_prototype::radio_clock::{self, Snapshot};
use core::ffi::c_void;

use super::adc_probe::Mmio;

type Settle = unsafe extern "C" fn(*mut c_void, u32) -> u32;

#[repr(C)]
pub struct RadioClockApi {
    version: u32,
    snapshot: unsafe extern "C" fn(*mut Snapshot) -> i32,
    start: unsafe extern "C" fn(*mut c_void, Option<Settle>, *mut Snapshot) -> i32,
    restore: unsafe extern "C" fn(*const Snapshot) -> i32,
}

static API: RadioClockApi = RadioClockApi { version: 1, snapshot, start, restore };

/// Return the reference Bluetooth clock and reset probe table.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_radio_clock_api() -> *const RadioClockApi {
    &API
}

unsafe extern "C" fn snapshot(out: *mut Snapshot) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return -1;
    }
    // SAFETY: the loader supplies writable, aligned storage.
    unsafe { out.write(radio_clock::snapshot(&mut Mmio)) };
    0
}

unsafe extern "C" fn start(context: *mut c_void, settle: Option<Settle>, previous: *mut Snapshot) -> i32 {
    if previous.is_null() || !previous.is_aligned() {
        return -1;
    }
    let Some(settle) = settle else { return -1 };
    let result = radio_clock::start(&mut Mmio, |us| {
        // SAFETY: the loader supplies a synchronous callback with a live context.
        unsafe { settle(context, us) == 1 }
    });
    match result {
        Ok(saved) => {
            // SAFETY: the loader supplies writable storage separate from the callback context.
            unsafe { previous.write(saved) };
            0
        }
        Err(error) => status(error),
    }
}

unsafe extern "C" fn restore(previous: *const Snapshot) -> i32 {
    if previous.is_null() || !previous.is_aligned() {
        return -1;
    }
    // SAFETY: this word array is live and initialized from the same board.
    let saved = unsafe { previous.read() };
    radio_clock::restore(&mut Mmio, saved).map_or_else(status, |()| 0)
}

fn status(error: radio_clock::Error) -> i32 {
    match error {
        radio_clock::Error::WriteFailed => -2,
        radio_clock::Error::SettleFailed => -3,
        radio_clock::Error::RestoreFailed => -4,
    }
}
