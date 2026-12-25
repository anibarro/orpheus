use ats2851_prototype::uart::{Register, Registers, UART0_BASE, UART1_BASE, run_probe};
use core::ffi::c_void;
use core::ptr::without_provenance_mut;

#[repr(C)]
pub struct UartControl {
    context: *mut c_void,
    poll: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
}

struct Mmio(usize);

impl Registers for Mmio {
    fn read(&mut self, register: Register) -> u32 {
        let address = without_provenance_mut::<u32>(self.0 + register as usize);
        // SAFETY: the caller of the entry point supplies a live, exclusively owned UART.
        unsafe { address.read_volatile() }
    }

    fn write(&mut self, register: Register, value: u32) {
        let address = without_provenance_mut::<u32>(self.0 + register as usize);
        // SAFETY: the same exclusive UART window covers writes.
        unsafe { address.write_volatile(value) };
    }
}

/// Run the probe on a UART configured by the loader. `poll(context)` returns
/// 0 when the player can receive, a positive value while it is busy, or a
/// negative value to end the probe. The caller quiesces UART TX on return.
///
/// # Safety
/// The loader supplies a valid o32 stack and immutable callback table. It must
/// have clocked and configured the UART, established idle wire framing, and
/// handed the FIFO exclusively to the probe for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_run_uart(index: u32, control: *const UartControl) -> i32 {
    let base = match index {
        0 => UART0_BASE,
        1 => UART1_BASE,
        _ => return 1,
    };
    if control.is_null() || !control.is_aligned() {
        return 1;
    }
    // SAFETY: the caller guarantees the non-null table lives for this call.
    let control = unsafe { &*control };
    let Some(poll) = control.poll else { return 1 };
    let result = run_probe(&mut Mmio(base), || {
        // SAFETY: the caller owns the callback and context.
        let state = unsafe { poll(control.context) };
        (state >= 0).then_some(state > 0)
    });
    super::probe_status(result)
}
