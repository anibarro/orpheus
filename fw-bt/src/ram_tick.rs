use ats2851_prototype::adc::dma::{Channel, Transfer};
use ats2851_prototype::classic::inbox::Inbox;
use ats2851_prototype::module::Module;
use ats2851_prototype::radio_controller::service::{self, Progress};
use ats2851_prototype::timer::earliest_deadline;
use core::ffi::c_void;

use super::irq_probe::{self, Io as TimerIo};
use super::ram_adc::{self, CheckedCopyHalf};
use super::ram_uart;
use super::reference_hci_probe::{Worker, ats2851_reference_hci_service};
use super::timer_probe;

const INVALID: i32 = -1;
const SKIPPED: i32 = 5;
const ADC_ARM_WAIT: i32 = 6;
const ADC_ARMED: i32 = 7;
const CLOCK_UNAVAILABLE: i32 = -5;

type ArmAllowed = unsafe extern "C" fn(*mut c_void) -> u32;

#[repr(C)]
pub struct CapturePlan {
    pub channel: u32,
    pub destination: u32,
    pub frames: u32,
    pub adc_mask: u32,
    pub arm_allowed: Option<ArmAllowed>,
}

impl CapturePlan {
    fn layout_valid(&self) -> bool {
        let Some(channel) = u8::try_from(self.channel).ok().and_then(Channel::new) else {
            return false;
        };
        if !matches!(self.adc_mask, 1..=3) {
            return false;
        }
        let channels = self.adc_mask.count_ones();
        self.frames / 2 <= ram_adc::HALF_SAMPLES as u32 / channels
            && Transfer::new(channel, self.destination, self.frames, channels as u8).is_some()
    }
}

#[repr(C)]
pub struct Binding {
    pub module: *mut c_void,
    pub inbox: *const c_void,
    pub worker: Option<Worker>,
    pub uart: *mut c_void,
    pub uart_io: *const ram_uart::Io,
    pub adc: *mut c_void,
    pub adc_io: *const ram_adc::Io,
    pub adc_copy: Option<CheckedCopyHalf>,
}

#[repr(C)]
#[derive(Default)]
pub struct Report {
    pub controller_status: i32,
    pub uart_status: i32,
    pub adc_status: i32,
    pub controller: Progress,
    pub uart: ram_uart::Counts,
    pub adc: ram_adc::Counts,
}

impl Report {
    fn adc_serviced(&mut self, status: i32, needs_followup: bool) {
        self.adc_status = status;
        // The module has already polled. Accepted PCM needs another pass
        // even if the controller queue was empty.
        if self.controller_status == 0 && (self.adc.accepted != 0 || needs_followup) {
            self.controller_status = 1;
        }
    }
}

fn aligned<T>(pointer: *const T) -> bool {
    !pointer.is_null() && pointer.is_aligned()
}

/// Return one and write the next protocol timeout, or zero with no timeout.
///
/// # Safety
/// The loader supplies an initialized module and an aligned, writable,
/// disjoint deadline. It serializes the query with foreground module calls.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_next_deadline(
    module: *const c_void,
    deadline_ms: *mut u64,
) -> i32 {
    let module = module.cast::<Module>();
    if !aligned(module) || !aligned(deadline_ms) {
        return INVALID;
    }
    // SAFETY: the loader supplies a live, initialized module.
    let Some(deadline) = (unsafe { &*module }).next_protocol_deadline() else { return 0 };
    // SAFETY: the loader supplies writable deadline storage outside the module.
    unsafe { deadline_ms.write(deadline) };
    1
}

/// Arm the board's alarm for the next protocol or outstanding DMA check.
///
/// # Safety
/// The binding holds initialized, live module and optional ADC states. The
/// loader owns the disjoint alarm state and callback table and serializes IRQ
/// and foreground access to them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_arm_wakeup(
    binding: *const Binding,
    timer_state: *mut c_void,
    timer_io: *const TimerIo,
    now_ms: u64,
    timer_hz: u32,
    attempts: u32,
    adc_poll_ms: u32,
) -> i32 {
    let clock = WakeupClock { now_ms, maintenance: None };
    // SAFETY: the loader supplies the initialized binding and alarm state.
    unsafe { arm_wakeup(binding, timer_state, timer_io, clock, timer_hz, attempts, adc_poll_ms) }
}

/// Schedule the next runtime or Timer1 sample wakeup from a fresh sample.
///
/// # Safety
/// The Timer1 clock, binding, alarm and callback table remain initialized
/// and disjoint. The caller serializes access with the foreground and IRQ.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_arm_clocked_wakeup(
    binding: *const Binding,
    clock_state: *const c_void,
    timer_state: *mut c_void,
    timer_io: *const TimerIo,
    timer_hz: u32,
    attempts: u32,
    adc_poll_ms: u32,
) -> i32 {
    // SAFETY: the caller supplies the initialized states and callback table.
    unsafe {
        ats2851_reference_runtime_arm_clocked_wakeup_bounded(
            binding,
            clock_state,
            timer_state,
            timer_io,
            timer_hz,
            attempts,
            adc_poll_ms,
            0,
        )
    }
}

/// Include an optional foreground poll in the next clocked wakeup.
/// A zero interval leaves scheduling to runtime deadlines and clock maintenance.
///
/// # Safety
/// The Timer1 clock, binding, alarm and callback table remain initialized
/// and disjoint. The caller serializes access with the foreground and IRQ.
#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "C" fn ats2851_reference_runtime_arm_clocked_wakeup_bounded(
    binding: *const Binding,
    clock_state: *const c_void,
    timer_state: *mut c_void,
    timer_io: *const TimerIo,
    timer_hz: u32,
    attempts: u32,
    adc_poll_ms: u32,
    service_poll_ms: u32,
) -> i32 {
    let clock = clock_state.cast::<timer_probe::State>();
    if !aligned(clock) {
        return INVALID;
    }
    // SAFETY: the loader supplies an initialized, live Timer1 clock state.
    let Some(clock) = (unsafe { &*clock }).as_ref() else { return CLOCK_UNAVAILABLE };
    let (now_ms, mut deadline) = clock.sample_window();
    if service_poll_ms != 0 {
        deadline = deadline.min(now_ms.saturating_add(u64::from(service_poll_ms)));
    }
    let clock = WakeupClock { now_ms, maintenance: Some(deadline) };
    // SAFETY: the loader owns the initialized binding and alarm state.
    unsafe { arm_wakeup(binding, timer_state, timer_io, clock, timer_hz, attempts, adc_poll_ms) }
}

struct WakeupClock {
    now_ms: u64,
    maintenance: Option<u64>,
}

#[inline(never)]
unsafe fn arm_wakeup(
    binding: *const Binding,
    timer_state: *mut c_void,
    timer_io: *const TimerIo,
    clock: WakeupClock,
    timer_hz: u32,
    attempts: u32,
    adc_poll_ms: u32,
) -> i32 {
    if !aligned(binding) {
        return INVALID;
    }
    // SAFETY: the loader supplies the same initialized binding used for tick.
    let binding = unsafe { &*binding };
    let module = binding.module.cast::<Module>();
    let adc = binding.adc.cast::<ram_adc::State>();
    if !aligned(module) || (!adc.is_null() && !aligned(adc)) {
        return INVALID;
    }
    // SAFETY: the loader owns initialized foreground states. A null ADC omits capture.
    let (module, adc) = unsafe { (&*module, adc.as_ref()) };
    let now_ms = clock.now_ms;
    let adc_deadline = adc.and_then(|adc| {
        let delay =
            if adc.stop_pending() { adc_poll_ms } else { adc_poll_ms.min(adc.reload_poll_limit_ms()?) };
        Some(now_ms.saturating_add(u64::from(delay)))
    });
    let deadline = earliest_deadline(&[module.next_wakeup_deadline(), adc_deadline, clock.maintenance]);
    // SAFETY: the loader supplies the live alarm state and disjoint timer callbacks.
    unsafe { irq_probe::arm_timer0_deadline(timer_state, timer_io, now_ms, deadline, timer_hz, attempts) }
}

/// Run one foreground iteration for a verified reference controller.
///
/// # Safety
/// The binding and states are initialized. All storage is aligned and
/// disjoint and the report is writable. The loader owns the devices, keeps
/// the inbox live for callbacks and serializes foreground calls. The worker
/// and I/O callbacks are bounded and never reenter the foreground or
/// access its states.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_tick(
    binding: *const Binding,
    now_ms: u64,
    worker_budget: u32,
    out: *mut Report,
) -> i32 {
    // SAFETY: the caller supplies the binding, callbacks, states and report.
    unsafe { tick(binding, now_ms, worker_budget, None, out) }
}

/// Run one runtime tick and arm the configured ADC ring for new capture.
///
/// # Safety
/// Use the same owned states and callbacks as the regular tick. The plan
/// is initialized, aligned and disjoint. The board keeps the DMA buffer
/// live and the ADC configured. Its arm callback verifies that DMA writes
/// have quiesced and that the ring is safe to arm with the given plan.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_reference_runtime_tick_managed(
    binding: *const Binding,
    plan: *const CapturePlan,
    now_ms: u64,
    worker_budget: u32,
    out: *mut Report,
) -> i32 {
    if !aligned(plan) {
        return INVALID;
    }
    // SAFETY: the caller supplies a live initialized plan.
    let plan = unsafe { &*plan };
    let Some(arm_allowed) = plan.arm_allowed else { return INVALID };
    if !plan.layout_valid() {
        return INVALID;
    }
    // SAFETY: the caller supplies the binding, callbacks, states and report.
    unsafe { tick(binding, now_ms, worker_budget, Some((plan, arm_allowed)), out) }
}

#[inline(never)]
unsafe fn tick(
    binding: *const Binding,
    now_ms: u64,
    worker_budget: u32,
    capture: Option<(&CapturePlan, ArmAllowed)>,
    out: *mut Report,
) -> i32 {
    if !aligned(binding) || !aligned(out) || worker_budget == 0 {
        return INVALID;
    }
    // SAFETY: the loader supplies an initialized binding.
    let binding = unsafe { &*binding };
    let inbox = binding.inbox.cast::<Inbox>();
    let module = binding.module.cast::<Module>();
    if !aligned(inbox)
        || !aligned(module)
        || binding.worker.is_none()
        || !aligned(binding.uart.cast::<ram_uart::State>())
        || !aligned(binding.uart_io)
    {
        return INVALID;
    }
    // SAFETY: the loader supplies an initialized, live UART callback table.
    let uart_io = unsafe { &*binding.uart_io };
    if uart_io.read.is_none()
        || uart_io.write.is_none()
        || uart_io.host_busy.is_none()
        || uart_io.hci.is_none()
    {
        return INVALID;
    }
    let adc_enabled = !binding.adc.is_null() || !binding.adc_io.is_null() || binding.adc_copy.is_some();
    let adc = binding.adc.cast::<ram_adc::State>();
    if adc_enabled || capture.is_some() {
        if !aligned(adc) || !aligned(binding.adc_io) || binding.adc_copy.is_none() {
            return INVALID;
        }
        // SAFETY: the loader supplies a live ADC callback table.
        let adc_io = unsafe { &*binding.adc_io };
        if adc_io.read.is_none() || adc_io.write.is_none() {
            return INVALID;
        }
    }

    let mut result = Report { uart_status: SKIPPED, adc_status: SKIPPED, ..Report::default() };
    // SAFETY: the loader supplies initialized, disjoint states and worker.
    result.controller_status = unsafe {
        ats2851_reference_hci_service(
            binding.inbox,
            binding.module,
            now_ms,
            worker_budget,
            binding.worker,
            &mut result.controller,
        )
    };
    if result.controller_status >= 0 {
        let mut service_pending = false;
        // SAFETY: the verified UART callbacks and states are live and disjoint.
        result.uart_status = unsafe {
            ram_uart::poll_with_activity(
                binding.uart,
                binding.module,
                now_ms,
                uart_io,
                &mut result.uart,
                &mut service_pending,
            )
        };
        // HCI dispatch during the UART poll may deliver events synchronously.
        // Preserve the worker's work hint if this pass made no TX progress.
        // SAFETY: the worker and UART poll have returned their foreground borrows.
        let (inbox, module) = unsafe { (&*inbox, &mut *module) };
        result.controller_status = match service::drain(inbox, module, now_ms, &mut result.controller) {
            Ok(delivered) => i32::from(
                delivered || service_pending || result.controller_status == 1 || inbox.runnable(module),
            ),
            Err(error) => super::ram_hci::drain_status(error),
        };
    }
    if adc_enabled {
        // Run shutdown even on a controller fault so the active ring is
        // serviced after that fault invalidates capture.
        // SAFETY: the validated ADC state is live and owned by this foreground call.
        let was_reloading = unsafe { (&*adc).reload_pending() };
        // SAFETY: the verified ADC callbacks and states are live and disjoint.
        let status = unsafe { poll_adc(binding, adc, module, capture, &mut result.adc) };
        // SAFETY: the ADC poll returned its exclusive borrows of both states.
        let (adc, module) = unsafe { (&*adc, &*module) };
        let stopped_with_capture =
            status == ram_adc::STOPPED && capture.is_some() && module.capture().is_some();
        // Give a new reload one fast retry. The board alarm can pace further checks.
        let reload_started = !was_reloading && adc.reload_pending();
        result.adc_serviced(status, reload_started || stopped_with_capture);
    }
    // SAFETY: the loader supplies exclusive writable report storage.
    unsafe { out.write(result) };
    0
}

unsafe fn poll_adc(
    binding: &Binding,
    adc: *mut ram_adc::State,
    module: *mut Module,
    capture: Option<(&CapturePlan, ArmAllowed)>,
    counts: &mut ram_adc::Counts,
) -> i32 {
    if let Some((plan, arm_allowed)) = capture {
        // SAFETY: the validated states are initialized and exclusively owned here.
        let (dma, module) = unsafe { (&*adc, &*module) };
        if !dma.owns_ring()
            && let Some(interval) = module.capture()
        {
            return arm_capture(
                dma.requires_capture_gap(interval),
                // SAFETY: the caller supplies a live callback and ADC context.
                || unsafe { arm_allowed((*binding.adc_io).context) != 0 },
                // SAFETY: the board verified that the ring can be armed with this plan.
                || unsafe {
                    ram_adc::ats2851_module_adc_start_managed(
                        binding.adc,
                        binding.module,
                        plan.channel,
                        plan.destination,
                        plan.frames,
                        plan.adc_mask,
                        binding.adc_io,
                    )
                },
            );
        }
    }
    // SAFETY: the tick validated the live states and checked callback.
    unsafe {
        ram_adc::ats2851_module_adc_poll_checked(
            binding.adc,
            binding.module,
            binding.adc_io,
            counts,
            binding.adc_copy,
        )
    }
}

fn arm_capture(requires_gap: bool, arm_allowed: impl FnOnce() -> bool, start: impl FnOnce() -> i32) -> i32 {
    if requires_gap {
        return ram_adc::CAPTURE_GAP;
    }
    if !arm_allowed() {
        return ADC_ARM_WAIT;
    }
    let status = start();
    if status == 0 { ADC_ARMED } else { status }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-29. A board withholding permission to arm masked a stale
    /// capture interval as ARM_WAIT after DMA had stopped.
    #[test]
    fn regress_managed_arm_reports_capture_gap_before_board_wait() {
        let calls = core::cell::Cell::new(0);
        assert_eq!(
            arm_capture(
                true,
                || {
                    calls.set(calls.get() + 1);
                    false
                },
                || panic!("must wait for a fresh capture interval"),
            ),
            ram_adc::CAPTURE_GAP,
        );
        assert_eq!(calls.get(), 0);
        assert_eq!(arm_capture(false, || false, || panic!("board still draining")), ADC_ARM_WAIT);
        assert_eq!(arm_capture(false, || true, || 0), ADC_ARMED);
    }

    /// 2026-11-29. An idle controller status could leave newly accepted
    /// PCM queued until a later interrupt.
    #[test]
    fn regress_adc_submission_requests_next_tick() {
        for (controller, status, accepted, pending) in [
            (0, 1, 256, 1),   // A complete half was submitted.
            (0, 2, 128, 1),   // Some samples were accepted before backpressure.
            (0, 2, 0, 0),     // Full backpressure still needs outside progress.
            (1, 0, 0, 1),     // Earlier stages already requested a pass.
            (-4, 1, 256, -4), // The controller fault still takes priority.
        ] {
            let mut report = Report { controller_status: controller, ..Report::default() };
            report.adc.accepted = accepted;
            report.adc_serviced(status, false);
            assert_eq!((report.controller_status, report.adc_status), (pending, status));
        }
    }

    /// 2026-11-29. DMA completion before counter reload could make a
    /// foreground pass report idle even though the event was still pending.
    #[test]
    fn regress_dma_reload_transition_requests_next_tick() {
        for (controller_status, reload_started, expected) in [(0, false, 0), (0, true, 1), (-4, true, -4)] {
            let mut report = Report { controller_status, ..Report::default() };
            report.adc_serviced(0, reload_started);
            assert_eq!((report.controller_status, report.adc_status), (expected, 0));
        }
    }
}
