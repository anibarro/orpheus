use ats2851_prototype::adc::analog::routing::InputControls;
use ats2851_prototype::adc::dma::Registers;
use ats2851_prototype::adc::{ADC_CLOCK, ClockError, ClockPlan, Pll, analog, clock, fifo};
use core::ffi::c_void;

use super::adc_probe::Mmio;

#[repr(C)]
pub struct RegistersSnapshot {
    pll0: u32,
    pll1: u32,
    adc_clock: u32,
    digital_control: u32,
    fifo_control: u32,
    status: u32,
}

#[repr(C)]
pub struct ClockConfig {
    pll_address: u32,
    write_pll: u32,
    pll_control: u32,
    adc_clock: u32,
}

#[repr(C)]
pub struct AdcFifoApi {
    version: u32,
    snapshot: unsafe extern "C" fn(*mut RegistersSnapshot) -> i32,
    plan_clock: unsafe extern "C" fn(u32, u32, u32, u32, *mut ClockConfig) -> i32,
    prepare_dma: extern "C" fn() -> i32,
    enable_dma_requests: extern "C" fn() -> i32,
    stop: extern "C" fn() -> i32,
}

static API: AdcFifoApi =
    AdcFifoApi { version: 1, snapshot, plan_clock, prepare_dma, enable_dma_requests, stop };

#[repr(C)]
pub struct AdcAnalogApi {
    version: u32,
    snapshot: unsafe extern "C" fn(*mut analog::Snapshot) -> i32,
    set_clocks: extern "C" fn(u32) -> i32,
    set_gain: extern "C" fn(u32, u32) -> i32,
}

static ANALOG_API: AdcAnalogApi = AdcAnalogApi {
    version: 1,
    snapshot: analog_snapshot,
    set_clocks: set_analog_clocks,
    set_gain: set_gain_code,
};

/// Return the ATS2851 ADC FIFO probe table. The loader owns MMIO, clock
/// sharing, analog routing and DMA. Serialize accesses to the ADC block.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_adc_fifo_api() -> *const AdcFifoApi {
    &API
}

/// Return the analog ADC probe table. The loader owns the ADC clocks and
/// serializes ADC accesses. Stop both channels before changing settings.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_adc_analog_api() -> *const AdcAnalogApi {
    &ANALOG_API
}

/// Compute the reference input routing from the supplied starting register words.
///
/// # Safety
/// `controls` must be live, aligned and initialized, and writable on success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_adc_plan_routes(
    first: u32,
    second: u32,
    controls: *mut InputControls,
) -> i32 {
    if controls.is_null() || !controls.is_aligned() {
        return -1;
    }
    // SAFETY: the caller supplies initialized, aligned storage for both words.
    let initial = unsafe { controls.read() };
    let Some(planned) = initial.plan(first, second) else { return -1 };
    // SAFETY: the caller supplies writable storage on success.
    unsafe { controls.write(planned) };
    0
}

/// Prepare the analog ADC using the board's complete configuration.
///
/// # Safety
/// `config` must be live, aligned and initialized. The loader owns the ADC
/// block, confirms a stable source, and stops capture before this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_adc_configure_analog(config: *const analog::Configuration) -> i32 {
    if config.is_null() || !config.is_aligned() {
        return -1;
    }
    // SAFETY: the caller supplies initialized, aligned configuration storage.
    let config = unsafe { config.read() };
    analog::configure(&mut Mmio, config).map_or_else(analog_error, |()| 0)
}

type WaitStable = unsafe extern "C" fn(*mut c_void, u32) -> u32;

/// Apply the ADC clock while stopped. The callback returns one once the
/// selected PLL is stable, or zero at its deadline.
///
/// # Safety
/// The loader owns the stopped capture path and serializes ADC and shared
/// PLL configuration. The callback leaves clock configuration unchanged.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_adc_apply_clock(
    sample_rate: u32,
    context: *mut c_void,
    wait_stable: Option<WaitStable>,
) -> i32 {
    let Some(wait_stable) = wait_stable else { return -1 };
    let result = clock::configure(&mut Mmio, sample_rate, |pll| {
        // SAFETY: the callback and its context stay live throughout the call.
        unsafe { wait_stable(context, pll.address() as u32) == 1 }
    });
    match result {
        Ok(()) => 0,
        Err(clock::Error::Plan(error)) => clock_error(error),
        Err(clock::Error::FifoEnabled) => -6,
        Err(clock::Error::ChannelsActive) => -10,
        Err(clock::Error::PllUnstable) => -7,
        Err(clock::Error::WriteFailed) => -8,
        Err(clock::Error::RestoreFailed) => -9,
    }
}

unsafe extern "C" fn snapshot(out: *mut RegistersSnapshot) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return -1;
    }
    let mut registers = Mmio;
    let pll0 = registers.read(Pll::Zero.address());
    let pll1 = registers.read(Pll::One.address());
    let adc_clock = registers.read(ADC_CLOCK);
    let (digital_control, fifo_control, status, code) = match fifo::snapshot(&mut registers) {
        Ok(adc) => (adc.digital_control, adc.fifo_control, adc.status, 0),
        Err(error) => (0, 0, 0, fifo_status(Err(error))),
    };
    // SAFETY: the caller supplies aligned, writable snapshot storage.
    unsafe { out.write(RegistersSnapshot { pll0, pll1, adc_clock, digital_control, fifo_control, status }) };
    code
}

unsafe extern "C" fn plan_clock(
    sample_rate: u32,
    pll0: u32,
    pll1: u32,
    adc_clock: u32,
    out: *mut ClockConfig,
) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return -1;
    }
    let plan = match ClockPlan::new(sample_rate, pll0, pll1, adc_clock) {
        Ok(plan) => plan,
        Err(error) => return clock_error(error),
    };
    // SAFETY: the caller supplies aligned, writable plan storage.
    unsafe {
        out.write(ClockConfig {
            pll_address: plan.pll.address() as u32,
            write_pll: u32::from(plan.pll_control.is_some()),
            pll_control: plan.pll_control.unwrap_or_default(),
            adc_clock: plan.adc_clock,
        });
    }
    0
}

fn clock_error(error: ClockError) -> i32 {
    match error {
        ClockError::UnsupportedSampleRate => -4,
        ClockError::NoAvailablePll => -5,
    }
}

fn fifo_status(result: Result<(), fifo::Error>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(fifo::Error::ClockDisabled) => -2,
        Err(fifo::Error::Unprepared) => -3,
        Err(fifo::Error::ChannelsActive) => -10,
        Err(fifo::Error::ChannelWriteFailed) => -11,
    }
}

/// The loader owns MMIO and the stopped or prepared capture path.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_adc_set_channels(mask: u32) -> i32 {
    let Some(channels) = fifo::Channels::from_mask(mask) else { return -1 };
    fifo_status(fifo::set_channels(&mut Mmio, channels))
}

extern "C" fn prepare_dma() -> i32 {
    fifo_status(fifo::prepare_dma(&mut Mmio))
}

extern "C" fn enable_dma_requests() -> i32 {
    fifo_status(fifo::enable_dma_requests(&mut Mmio))
}

extern "C" fn stop() -> i32 {
    fifo_status(fifo::stop(&mut Mmio))
}

unsafe extern "C" fn analog_snapshot(out: *mut analog::Snapshot) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return -1;
    }
    match analog::snapshot(&mut Mmio) {
        Ok(snapshot) => {
            // SAFETY: the caller supplies aligned, writable snapshot storage.
            unsafe { out.write(snapshot) };
            0
        }
        Err(error) => analog_error(error),
    }
}

extern "C" fn set_analog_clocks(enabled: u32) -> i32 {
    if enabled > 1 {
        return -1;
    }
    analog::set_clocks(&mut Mmio, enabled == 1).map_or_else(analog_error, |()| 0)
}

extern "C" fn set_gain_code(channel: u32, code: u32) -> i32 {
    let channel = match channel {
        1 => analog::Channel::First,
        2 => analog::Channel::Second,
        _ => return -1,
    };
    analog::set_gain(&mut Mmio, channel, code).map_or_else(analog_error, |()| 0)
}

fn analog_error(error: analog::Error) -> i32 {
    match error {
        analog::Error::InvalidConfiguration | analog::Error::InvalidGain => -1,
        analog::Error::ClockDisabled => -2,
        analog::Error::ChannelsActive => -10,
        analog::Error::FifoEnabled => -6,
        analog::Error::PathClocksEnabled => -14,
        analog::Error::WriteFailed => -12,
        analog::Error::RestoreFailed => -13,
    }
}
