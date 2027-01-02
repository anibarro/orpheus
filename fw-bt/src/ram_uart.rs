use ats2851_prototype::classic::native::Transmit;
use ats2851_prototype::module::{HciSend, Module};
use ats2851_prototype::uart::runtime::{Error, UartRuntime};
use ats2851_prototype::uart::{Register, Registers, UART0_BASE, UART1_BASE};
use core::ffi::c_void;
use core::mem::{align_of, size_of};

const INVALID: i32 = -1;
const UART_ERROR: i32 = -2;
const RESET_REQUIRED: i32 = -4;

type Read = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type Write = unsafe extern "C" fn(*mut c_void, u32, u32);
type HostBusy = unsafe extern "C" fn(*mut c_void) -> u32;
type Hci = unsafe extern "C" fn(*mut c_void, u32, *const u8, u32) -> i32;

#[repr(C)]
pub struct Io {
    pub context: *mut c_void,
    pub read: Option<Read>,
    pub write: Option<Write>,
    pub host_busy: Option<HostBusy>,
    pub hci: Option<Hci>,
}

struct Fifo {
    base: u32,
    context: *mut c_void,
    read: Read,
    write: Write,
}

impl Registers for Fifo {
    fn read(&mut self, register: Register) -> u32 {
        // SAFETY: the loader owns this live, configured UART window.
        unsafe { (self.read)(self.context, self.base + register as u32) }
    }

    fn write(&mut self, register: Register, value: u32) {
        // SAFETY: the loader serializes UART use and completes each register write.
        unsafe { (self.write)(self.context, self.base + register as u32, value) };
    }
}

pub(crate) struct State {
    base: u32,
    uart: UartRuntime,
}

#[repr(C)]
#[derive(Default)]
pub struct Counts {
    pub received: u32,
    pub sent: u32,
    pub wire_errors: u32,
}

#[repr(C)]
pub struct Api {
    pub version: u32,
    pub state_bytes: u32,
    pub state_align: u32,
    pub init: unsafe extern "C" fn(*mut c_void, u32) -> i32,
    pub poll: unsafe extern "C" fn(*mut c_void, *mut c_void, u64, *const Io, *mut Counts) -> i32,
    pub prepare_restart: unsafe extern "C" fn(*mut c_void, u32) -> i32,
}

static API: Api = Api {
    version: 1,
    state_bytes: size_of::<State>() as u32,
    state_align: align_of::<State>() as u32,
    init,
    poll,
    prepare_restart,
};

/// The loader owns disjoint UART and module states. The board configures
/// the UART and supplies synchronous register, busy-pin and HCI callbacks.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_module_uart_api() -> *const Api {
    &API
}

fn aligned<T>(pointer: *const T) -> bool {
    !pointer.is_null() && pointer.is_aligned()
}

unsafe extern "C" fn init(state: *mut c_void, index: u32) -> i32 {
    let state = state.cast::<State>();
    if !aligned(state) {
        return INVALID;
    }
    let base = match index {
        0 => UART0_BASE,
        1 => UART1_BASE,
        _ => return INVALID,
    };
    // SAFETY: the loader supplies exclusive aligned storage of the advertised size.
    unsafe { state.write(State { base: base as u32, uart: UartRuntime::new() }) };
    0
}

unsafe extern "C" fn poll(
    state: *mut c_void,
    module: *mut c_void,
    now: u64,
    io: *const Io,
    counts: *mut Counts,
) -> i32 {
    // SAFETY: the loader supplies initialized, disjoint states and callbacks.
    unsafe { poll_with_activity(state, module, now, io, counts, &mut false) }
}

pub(crate) unsafe fn poll_with_activity(
    state: *mut c_void,
    module: *mut c_void,
    now: u64,
    io: *const Io,
    counts: *mut Counts,
    service_pending: &mut bool,
) -> i32 {
    let state = state.cast::<State>();
    let module = module.cast::<Module>();
    if !aligned(state) || !aligned(module) || !aligned(io) || !aligned(counts) {
        return INVALID;
    }
    // SAFETY: the loader supplies live, disjoint state and callback storage.
    let (state, module, io) = unsafe { (&mut *state, &mut *module, &*io) };
    let (Some(read), Some(write), Some(host_busy), Some(hci)) = (io.read, io.write, io.host_busy, io.hci)
    else {
        return INVALID;
    };
    let mut fifo = Fifo { base: state.base, context: io.context, read, write };
    let result = state.uart.poll_with_checked_hci(
        module,
        now,
        &mut fifo,
        // SAFETY: the loader supplies a live callback and context.
        || unsafe { host_busy(io.context) != 0 },
        |packet| {
            let (kind, data) = match packet {
                Transmit::Command(data) => (1, data),
                Transmit::Acl(data) => (2, data),
            };
            // SAFETY: the callback borrows the immutable packet until it returns.
            let status = unsafe { hci(io.context, kind, data.as_ptr(), data.len() as u32) };
            let sent = HciSend::from_callback_status(status);
            *service_pending |= sent == HciSend::Accepted;
            sent
        },
    );
    let (report, pending) = match result {
        Ok(result) => result,
        Err(Error::Runtime) => return UART_ERROR,
        Err(Error::ControllerReset) => return RESET_REQUIRED,
    };
    *service_pending |= pending;
    // SAFETY: the loader supplies writable space for the report outside both states.
    unsafe {
        counts.write(Counts {
            received: report.received as u32,
            sent: report.sent as u32,
            wire_errors: report.wire_errors,
        });
    }
    0
}

unsafe extern "C" fn prepare_restart(state: *mut c_void, fresh_boundary: u32) -> i32 {
    let state = state.cast::<State>();
    if !aligned(state) || fresh_boundary > 1 {
        return INVALID;
    }
    // SAFETY: the loader owns initialized UART state.
    let uart = &mut unsafe { &mut *state }.uart;
    if fresh_boundary != 0 {
        uart.reset_wire();
    } else if !uart.prepare_controller_restart() {
        return UART_ERROR;
    }
    0
}
