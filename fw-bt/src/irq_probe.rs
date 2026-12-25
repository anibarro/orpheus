use ats2851_prototype::adc::dma::Channel;
#[cfg(target_arch = "mips")]
use ats2851_prototype::irq::RoutingSnapshot;
use ats2851_prototype::irq::Snapshot;
use ats2851_prototype::mmio::Registers;
use ats2851_prototype::module::Module;
use ats2851_prototype::timer::alarm::{Alarm, Error, Wake};
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::num::NonZeroU32;

const INVALID: i32 = -1;

type Read = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type Write = unsafe extern "C" fn(*mut c_void, u32, u32);

#[repr(C)]
pub struct Io {
    context: *mut c_void,
    read: Option<Read>,
    write: Option<Write>,
}

struct Board {
    context: *mut c_void,
    read: Read,
    write: Write,
}

impl Registers for Board {
    fn read(&mut self, address: usize) -> u32 {
        // SAFETY: the loader provides exclusive, synchronous register access.
        unsafe { (self.read)(self.context, address as u32) }
    }

    fn write(&mut self, address: usize, value: u32) {
        // SAFETY: the loader owns the relevant device and serializes mask-bank updates.
        unsafe { (self.write)(self.context, address as u32, value) };
    }
}

#[repr(C)]
pub struct Api {
    version: u32,
    state_bytes: u32,
    state_align: u32,
    init: unsafe extern "C" fn(*mut c_void) -> i32,
    snapshot: unsafe extern "C" fn(*const Io, *mut Snapshot) -> i32,
    set_dma_route: unsafe extern "C" fn(*const Io, u32, u32) -> i32,
    arm_timer0: unsafe extern "C" fn(*mut c_void, *const Io, u32, u32) -> i32,
    take_timer0: unsafe extern "C" fn(*mut c_void, *const Io) -> i32,
    cancel_timer0: unsafe extern "C" fn(*mut c_void, *const Io) -> i32,
}

static API: Api = Api {
    version: 1,
    state_bytes: size_of::<Alarm>() as u32,
    state_align: align_of::<Alarm>() as u32,
    init,
    snapshot,
    set_dma_route,
    arm_timer0,
    take_timer0,
    cancel_timer0,
};

/// Timer0 and interrupt-controller access. The loader owns the clock, IRQ
/// vector, CPU mask and device registers, and serializes calls.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_irq_api() -> *const Api {
    &API
}

#[cfg(target_arch = "mips")]
#[repr(C)]
pub struct RoutingReport {
    version: u32,
    cp0_status: u32,
    cp0_cause_before: u32,
    cp0_cause_after: u32,
    controller: RoutingSnapshot,
}

/// Sample CP0 and the controller without changing any registers.
///
/// # Safety
/// The loader supplies a synchronous read callback and calls in privileged
/// MIPS32r2 context. The result must be exclusive, aligned writable storage
/// disjoint from any memory the callback accesses.
#[cfg(target_arch = "mips")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_irq_routing(
    context: *mut c_void,
    read: Option<Read>,
    out: *mut RoutingReport,
) -> i32 {
    let Some(read) = read else { return INVALID };
    if !aligned(out) {
        return INVALID;
    }

    let (cp0_status, cp0_cause_before, cp0_cause_after);
    // SAFETY: the loader guarantees privileged CP0 access, a live callback,
    // and exclusive storage for the report.
    // The asm blocks bracket the callback reads so the report can show an IRQ
    // arriving or clearing during the sample.
    unsafe {
        core::arch::asm!(
            ".set push",
            ".set noat",
            "mfc0 {status}, $12, 0",
            "mfc0 {cause}, $13, 0",
            ".set pop",
            status = out(reg) cp0_status,
            cause = out(reg) cp0_cause_before,
            options(nostack, preserves_flags),
        );
        let controller = RoutingSnapshot::read(|address| read(context, address as u32));
        core::arch::asm!(
            ".set push",
            ".set noat",
            "mfc0 {cause}, $13, 0",
            ".set pop",
            cause = out(reg) cp0_cause_after,
            options(nostack, preserves_flags),
        );
        out.write(RoutingReport { version: 1, cp0_status, cp0_cause_before, cp0_cause_after, controller });
    }
    0
}

fn aligned<T>(pointer: *const T) -> bool {
    !pointer.is_null() && pointer.is_aligned()
}

unsafe fn io(raw: *const Io) -> Option<Board> {
    if !aligned(raw) {
        return None;
    }
    // SAFETY: the caller supplies a live, disjoint callback table.
    let io = unsafe { &*raw };
    Some(Board { context: io.context, read: io.read?, write: io.write? })
}

fn status(error: Error) -> i32 {
    match error {
        Error::InvalidTicks => INVALID,
        Error::Busy => -2,
        Error::ClockDisabled => -3,
        Error::WriteTimeout => -4,
    }
}

unsafe extern "C" fn init(state: *mut c_void) -> i32 {
    let state = state.cast::<Alarm>();
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the loader supplies exclusive aligned storage of the reported size.
    unsafe { state.write(Alarm::new()) };
    0
}

unsafe extern "C" fn snapshot(registers: *const Io, out: *mut Snapshot) -> i32 {
    if !aligned(out) {
        return INVALID;
    }
    // SAFETY: the board owns the callback table and output storage.
    let Some(mut registers) = (unsafe { io(registers) }) else { return INVALID };
    let banks = Snapshot::read(&mut registers);
    unsafe { out.write(banks) };
    0
}

unsafe extern "C" fn set_dma_route(registers: *const Io, channel: u32, enabled: u32) -> i32 {
    let Some(channel) = u8::try_from(channel).ok().and_then(Channel::new) else { return INVALID };
    if enabled > 1 {
        return INVALID;
    }
    // SAFETY: the board provides serialized access to its DMA source's mask bank.
    let Some(mut registers) = (unsafe { io(registers) }) else { return INVALID };
    channel.irq_source().set_enabled(&mut registers, enabled != 0);
    0
}

unsafe extern "C" fn arm_timer0(state: *mut c_void, registers: *const Io, ticks: u32, attempts: u32) -> i32 {
    let state = state.cast::<Alarm>();
    let Some(attempts) = NonZeroU32::new(attempts) else { return INVALID };
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the loader supplies initialized, exclusive state and a disjoint callback table.
    let Some(mut registers) = (unsafe { io(registers) }) else { return INVALID };
    unsafe { &mut *state }.arm(&mut registers, ticks, attempts).map_or_else(status, |()| 0)
}

unsafe extern "C" fn take_timer0(state: *mut c_void, registers: *const Io) -> i32 {
    let state = state.cast::<Alarm>();
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the loader owns both the initialized alarm and callbacks for its registers.
    let Some(mut registers) = (unsafe { io(registers) }) else { return INVALID };
    unsafe { &mut *state }.take_expiry(&mut registers).map_or_else(status, i32::from)
}

unsafe extern "C" fn cancel_timer0(state: *mut c_void, registers: *const Io) -> i32 {
    let state = state.cast::<Alarm>();
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the loader supplies initialized, exclusive state and live callbacks.
    let Some(mut registers) = (unsafe { io(registers) }) else { return INVALID };
    unsafe { &mut *state }.cancel(&mut registers).map_or_else(status, |()| 0)
}

/// Schedule a module timeout using the board-owned Timer0 alarm.
///
/// # Safety
/// The initialized module, alarm and callback table are live and disjoint.
/// The loader owns Timer0 and serializes access with the foreground and IRQ.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_arm_timer0(
    module: *const c_void,
    state: *mut c_void,
    registers: *const Io,
    now_ms: u64,
    ticks_per_second: u32,
    attempts: u32,
) -> i32 {
    let module = module.cast::<Module>();
    if !aligned(module) {
        return INVALID;
    }
    // SAFETY: the loader owns the initialized, disjoint module and timer states.
    let deadline = unsafe { (&*module).next_wakeup_deadline() };
    unsafe { arm_timer0_deadline(state, registers, now_ms, deadline, ticks_per_second, attempts) }
}

pub(crate) unsafe fn arm_timer0_deadline(
    state: *mut c_void,
    registers: *const Io,
    now_ms: u64,
    deadline: Option<u64>,
    ticks_per_second: u32,
    attempts: u32,
) -> i32 {
    let state = state.cast::<Alarm>();
    let (Some(rate), Some(attempts)) = (NonZeroU32::new(ticks_per_second), NonZeroU32::new(attempts)) else {
        return INVALID;
    };
    if !aligned(state) {
        return INVALID;
    }
    // SAFETY: the loader supplies callbacks for its verified Timer0 registers.
    let Some(mut registers) = (unsafe { io(registers) }) else { return INVALID };
    // SAFETY: the loader owns initialized alarm state and serializes IRQ access.
    match unsafe { &mut *state }.arm_deadline(&mut registers, now_ms, deadline, rate, attempts) {
        Ok(Wake::Idle) => 0,
        Ok(Wake::Armed) => 1,
        Ok(Wake::Due) => 2,
        Err(error) => status(error),
    }
}
