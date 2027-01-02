use ats2851_prototype::watchdog::{self, CONTROL, Register};
use core::ptr::without_provenance_mut;
use core::sync::atomic::{Ordering, fence};

struct Mmio;

impl Register for Mmio {
    fn read(&mut self) -> u32 {
        // SAFETY: the loader guarantees that the watchdog register is accessible.
        unsafe { without_provenance_mut::<u32>(CONTROL).read_volatile() }
    }

    fn write(&mut self, value: u32) {
        // SAFETY: the loader serializes watchdog configuration and IRQ handling with the feed.
        unsafe { without_provenance_mut::<u32>(CONTROL).write_volatile(value) };
        fence(Ordering::SeqCst);
    }
}

#[repr(C)]
pub struct WatchdogApi {
    pub version: u32,
    pub snapshot: unsafe extern "C" fn(*mut u32) -> i32,
    pub feed: unsafe extern "C" fn() -> i32,
}

static API: WatchdogApi = WatchdogApi { version: 1, snapshot, feed };

/// Return the loader's read and single-feed interface. The loader must
/// guarantee MMIO access and serialize feeds with other watchdog writers.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_watchdog_api() -> *const WatchdogApi {
    &API
}

unsafe extern "C" fn snapshot(result: *mut u32) -> i32 {
    if result.is_null() || !result.is_aligned() {
        return 1;
    }
    let value = Mmio.read();
    // SAFETY: the loader supplies writable RAM for the result.
    unsafe { result.write(value) };
    0
}

unsafe extern "C" fn feed() -> i32 {
    if watchdog::feed(&mut Mmio) { 0 } else { 2 }
}
