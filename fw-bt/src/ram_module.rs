#[cfg(not(ats2851_packed_boot))]
use ats2851_prototype::avdtp::{Endpoint, Seid};
use ats2851_prototype::classic::h4::MAX_FRAME;
use ats2851_prototype::classic::native::bond_store::{BODY_LEN, MARKER_LEN};
#[cfg(not(ats2851_external_bonds))]
use ats2851_prototype::classic::native::{
    BondImageError,
    bond_store::{self, Bank, Flash},
};
use ats2851_prototype::classic::native::{Receive, Transmit};
use ats2851_prototype::classic::transport::RtpSeed;
use ats2851_prototype::module::{Capture, HciSend, Module, Output};
use core::ffi::c_void;
use core::mem::{align_of, needs_drop, size_of};
#[cfg(not(ats2851_packed_boot))]
use core::ptr;
use core::slice;

const INVALID: i32 = -1;
const UART_ERROR: i32 = -2;
const HCI_ERROR: i32 = -3;
const RESET_REQUIRED: i32 = -4;
const STALE_CAPTURE: i32 = -5;
#[cfg(not(ats2851_external_bonds))]
const BOND_FLASH: i32 = -6;
#[cfg(not(ats2851_external_bonds))]
const BOND_VERIFY: i32 = -7;
#[cfg(not(ats2851_external_bonds))]
const BOND_GENERATIONS: i32 = -8;
#[cfg(not(ats2851_external_bonds))]
const BOND_BUSY: i32 = -9;
#[cfg(ats2851_external_bonds)]
const BOND_EXTERNAL_REQUIRED: i32 = -10;
#[cfg(not(ats2851_external_bonds))]
const BOND_BODY: u32 = 0;
#[cfg(not(ats2851_external_bonds))]
const BOND_MARKER: u32 = 1;

const COMMAND: u32 = 1;
const ACL: u32 = 2;
const EVENT: u32 = 4;

type ReadBond = unsafe extern "C" fn(*mut c_void, u32, *mut u8, u32, *mut u8, u32) -> i32;
type EraseBond = unsafe extern "C" fn(*mut c_void, u32) -> i32;
type ProgramBond = unsafe extern "C" fn(*mut c_void, u32, u32, *const u8, u32) -> i32;

#[repr(C)]
pub struct BondFlash {
    pub context: *mut c_void,
    pub read: Option<ReadBond>,
    pub erase: Option<EraseBond>,
    pub program: Option<ProgramBond>,
}

#[cfg(not(ats2851_external_bonds))]
impl BondFlash {
    fn program(&self, bank: Bank, part: u32, bytes: &[u8]) -> Result<(), ()> {
        let program = self.program.ok_or(())?;
        // SAFETY: the loader can read the buffer until the synchronous callback returns.
        let result = unsafe { program(self.context, bank as u32, part, bytes.as_ptr(), bytes.len() as u32) };
        (result == 0).then_some(()).ok_or(())
    }
}

#[cfg(not(ats2851_external_bonds))]
impl Flash for &BondFlash {
    type Error = ();

    fn read(
        &mut self,
        bank: Bank,
        body: &mut [u8; BODY_LEN],
        marker: &mut [u8; MARKER_LEN],
    ) -> Result<(), ()> {
        let read = self.read.ok_or(())?;
        // SAFETY: the loader can fill both separate buffers for the duration of this call.
        let result = unsafe {
            read(
                self.context,
                bank as u32,
                body.as_mut_ptr(),
                BODY_LEN as u32,
                marker.as_mut_ptr(),
                MARKER_LEN as u32,
            )
        };
        (result == 0).then_some(()).ok_or(())
    }

    fn erase(&mut self, bank: Bank) -> Result<(), ()> {
        let erase = self.erase.ok_or(())?;
        // SAFETY: the loader owns the durable erase operation for this bank.
        let result = unsafe { erase(self.context, bank as u32) };
        (result == 0).then_some(()).ok_or(())
    }

    fn write_body(&mut self, bank: Bank, body: &[u8; BODY_LEN]) -> Result<(), ()> {
        self.program(bank, BOND_BODY, body)
    }

    fn write_marker(&mut self, bank: Bank, marker: &[u8; MARKER_LEN]) -> Result<(), ()> {
        self.program(bank, BOND_MARKER, marker)
    }
}

#[repr(C)]
pub struct BondsApi {
    pub version: u32,
    pub body_bytes: u32,
    pub marker_bytes: u32,
    pub restore: unsafe extern "C" fn(*mut c_void, *const BondFlash) -> i32,
    pub save: unsafe extern "C" fn(*mut c_void, *const BondFlash) -> i32,
    pub can_persist: u32,
    pub build_id: [u8; 16],
}

#[repr(C)]
pub struct Outputs {
    pub context: *mut c_void,
    pub uart: unsafe extern "C" fn(*mut c_void, *const u8, u32) -> i32,
    pub hci: unsafe extern "C" fn(*mut c_void, u32, *const u8, u32) -> i32,
}

impl Output for &Outputs {
    fn uart(&mut self, bytes: &[u8]) -> bool {
        // SAFETY: the loader callback can read the bytes until it returns.
        unsafe { (self.uart)(self.context, bytes.as_ptr(), bytes.len() as u32) > 0 }
    }

    fn hci(&mut self, packet: Transmit<'_>) -> bool {
        self.send_hci(packet) == HciSend::Accepted
    }

    fn send_hci(&mut self, packet: Transmit<'_>) -> HciSend {
        let (kind, bytes) = match packet {
            Transmit::Command(bytes) => (COMMAND, bytes),
            Transmit::Acl(bytes) => (ACL, bytes),
        };
        // SAFETY: the loader callback can read the bytes until it returns.
        let status = unsafe { (self.hci)(self.context, kind, bytes.as_ptr(), bytes.len() as u32) };
        HciSend::from_callback_status(status)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CaptureInfo {
    pub generation: u32,
    pub sample_rate: u32,
    pub channels: u32,
}

#[repr(C)]
pub struct Api {
    pub version: u32,
    pub state_bytes: u32,
    pub state_align: u32,
    pub init: unsafe extern "C" fn(*mut c_void, u32, *const RtpSeed) -> i32,
    pub poll: unsafe extern "C" fn(*mut c_void, u64, *const Outputs) -> i32,
    pub uart: unsafe extern "C" fn(*mut c_void, u64, *const u8, u32, *const Outputs) -> i32,
    pub hci: unsafe extern "C" fn(*mut c_void, u64, u32, *const u8, u32) -> i32,
    pub capture: unsafe extern "C" fn(*mut c_void, *mut CaptureInfo) -> i32,
    pub pcm: unsafe extern "C" fn(*mut c_void, u32, *const i16, u32) -> i32,
    pub gap: unsafe extern "C" fn(*mut c_void, u32, u32) -> i32,
    pub restart: unsafe extern "C" fn(*mut c_void, u64, *const RtpSeed) -> i32,
}

#[cfg(not(ats2851_packed_boot))]
#[cfg_attr(target_arch = "mips", unsafe(export_name = "ats2851_module_boot_template"))]
#[cfg_attr(target_arch = "mips", unsafe(link_section = ".ats2851_boot"))]
static INITIAL: Module = {
    let endpoint = Endpoint {
        seid: Seid::new(1).unwrap(),
        sample_rate: 44_100,
        channels: 2,
        preferred_bitpool: 53,
        media_mtu: 672,
        timeout_ms: 3_000,
    };
    Module::new(endpoint, 672, RtpSeed { sequence: 0, timestamp: 0, ssrc: 0 }).unwrap()
};

const _: () = assert!(!needs_drop::<Module>());

#[cfg(ats2851_packed_boot)]
const BOOT_BYTES: &[u8] = include_bytes!(env!("ATS2851_PACKED_BOOT"));

#[cfg(ats2851_packed_boot)]
const _: () = {
    assert!(BOOT_BYTES.len() >= 4);
    let size = u32::from_le_bytes([BOOT_BYTES[0], BOOT_BYTES[1], BOOT_BYTES[2], BOOT_BYTES[3]]);
    assert!(size as usize == size_of::<Module>());
    assert!((BOOT_BYTES.len() - 4).is_multiple_of(3));
    let mut n = 4;
    let mut first_free = 0;
    while n < BOOT_BYTES.len() {
        let offset = u16::from_le_bytes([BOOT_BYTES[n], BOOT_BYTES[n + 1]]) as usize;
        assert!(offset >= first_free && offset < size_of::<Module>());
        first_free = offset + 1;
        n += 3;
    }
};

// Initialize exclusive storage with the exact bytes of the boot value
// compiled for this target. The packed image has no relocation-bearing
// fields and the build extracts it using the same Module type and target.
unsafe fn initialize_boot(storage: *mut Module) {
    #[cfg(not(ats2851_packed_boot))]
    // SAFETY: the loader supplies exclusive writable Module storage.
    unsafe {
        ptr::copy_nonoverlapping(&INITIAL, storage, 1)
    };

    #[cfg(ats2851_packed_boot)]
    {
        let storage = storage.cast::<u8>();
        // SAFETY: restore the zero bytes before filling the nonzero
        // offsets. No typed value is borrowed until the entire copy ends.
        unsafe { storage.write_bytes(0, size_of::<Module>()) };
        for &[lo, hi, byte] in BOOT_BYTES[4..].as_chunks::<3>().0 {
            let offset = usize::from(u16::from_le_bytes([lo, hi]));
            // SAFETY: the constant check bounds each offset to the type.
            unsafe { storage.add(offset).write(byte) };
        }
    }
}

static API: Api = Api {
    version: 1,
    state_bytes: size_of::<Module>() as u32,
    state_align: align_of::<Module>() as u32,
    init,
    poll,
    uart,
    hci,
    capture,
    pcm,
    gap,
    restart,
};

/// Return the immutable loader interface. Callers must provide aligned,
/// exclusive state storage of the advertised size, initialize it before
/// using other entries, and serialize calls. All pointer arguments must be
/// valid for the advertised lengths and must not alias mutable state. Output
/// callbacks copy accepted bytes synchronously. Call the API outside callbacks.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_module_api() -> *const Api {
    &API
}

static BONDS_API: BondsApi = BondsApi {
    version: 2,
    body_bytes: BODY_LEN as u32,
    marker_bytes: MARKER_LEN as u32,
    #[cfg(not(ats2851_external_bonds))]
    restore: restore_bonds,
    #[cfg(not(ats2851_external_bonds))]
    save: save_bonds,
    #[cfg(ats2851_external_bonds)]
    restore: external_bonds_required,
    #[cfg(ats2851_external_bonds)]
    save: external_bonds_required,
    can_persist: (!cfg!(ats2851_external_bonds)) as u32,
    #[cfg(ats2851_bond_build_id)]
    build_id: *include_bytes!(env!("ATS2851_BOND_BUILD_ID")),
    #[cfg(not(ats2851_bond_build_id))]
    build_id: [0; 16],
};

#[cfg(ats2851_external_bonds)]
unsafe extern "C" fn external_bonds_required(_: *mut c_void, _: *const BondFlash) -> i32 {
    BOND_EXTERNAL_REQUIRED
}

/// Return the optional bond journal interface for the same initialized state.
/// The loader supplies exclusive access to two disjoint erase banks. Callback
/// buffers are borrowed only during the call, and callbacks must not reenter.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_module_bonds_api() -> *const BondsApi {
    &BONDS_API
}

unsafe fn module<'a>(storage: *mut c_void) -> Option<&'a mut Module> {
    let storage = storage.cast::<Module>();
    if !storage.is_aligned() {
        return None;
    }
    // SAFETY: the loader supplies live, exclusive module storage.
    unsafe { storage.as_mut() }
}

unsafe fn reference<'a, T>(value: *const T) -> Option<&'a T> {
    if !value.is_aligned() {
        return None;
    }
    // SAFETY: non-null pointers supplied by the loader point to a live value.
    unsafe { value.as_ref() }
}

unsafe fn input<'a, T>(data: *const T, count: u32) -> Option<&'a [T]> {
    if count == 0 {
        return Some(&[]);
    }
    let count = count as usize;
    if data.is_null()
        || !data.is_aligned()
        || count > i32::MAX as usize
        || count > isize::MAX as usize / size_of::<T>().max(1)
    {
        return None;
    }
    // SAFETY: the loader supplies a readable buffer of the stated length.
    unsafe { Some(slice::from_raw_parts(data, count)) }
}

fn status(module: &mut Module, code: i32) -> i32 {
    if module.radio_mut().requires_reset() { RESET_REQUIRED } else { code }
}

unsafe extern "C" fn init(storage: *mut c_void, sample_rate: u32, seed: *const RtpSeed) -> i32 {
    if !matches!(sample_rate, 44_100 | 48_000) {
        return INVALID;
    }
    let storage = storage.cast::<Module>();
    if storage.is_null() || !storage.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader supplies a valid seed and exclusive storage.
    let Some(seed) = (unsafe { reference(seed) }) else { return INVALID };
    // SAFETY: the loader owns an aligned writable Module slot.
    unsafe { initialize_boot(storage) };
    if unsafe { &mut *storage }.configure_boot(sample_rate, *seed) { 0 } else { INVALID }
}

unsafe extern "C" fn poll(storage: *mut c_void, now: u64, out: *const Outputs) -> i32 {
    // SAFETY: the loader passes initialized state and a callback table.
    let (Some(module), Some(mut out)) = (unsafe { (module(storage), reference(out)) }) else {
        return INVALID;
    };
    if module.radio_mut().requires_reset() {
        return RESET_REQUIRED;
    }
    let code = module.poll(now, &mut out).map_or(UART_ERROR, |()| 0);
    status(module, code)
}

unsafe extern "C" fn uart(
    storage: *mut c_void,
    now: u64,
    data: *const u8,
    count: u32,
    out: *const Outputs,
) -> i32 {
    // SAFETY: the loader passes initialized state, a buffer and a callback table.
    let (Some(module), Some(bytes), Some(mut out)) =
        (unsafe { (module(storage), input(data, count), reference(out)) })
    else {
        return INVALID;
    };
    if module.radio_mut().requires_reset() {
        return RESET_REQUIRED;
    }
    module.receive_uart(now, bytes, &mut out).map_or(UART_ERROR, |used| used as i32)
}

unsafe extern "C" fn hci(storage: *mut c_void, now: u64, kind: u32, data: *const u8, count: u32) -> i32 {
    if count == 0 || count as usize >= MAX_FRAME || !matches!(kind, ACL | EVENT) {
        return INVALID;
    }
    // SAFETY: the loader passes initialized state and a complete HCI packet.
    let (Some(module), Some(bytes)) = (unsafe { (module(storage), input(data, count)) }) else {
        return INVALID;
    };
    let packet = if kind == ACL { Receive::Acl(bytes) } else { Receive::Event(bytes) };
    let code = module.receive_hci(now, packet).map_or(HCI_ERROR, |()| 0);
    status(module, code)
}

unsafe extern "C" fn capture(storage: *mut c_void, info: *mut CaptureInfo) -> i32 {
    if info.is_null() || !info.is_aligned() {
        return INVALID;
    }
    // SAFETY: the loader passes initialized state.
    let Some(module) = (unsafe { module(storage) }) else { return INVALID };
    let Some(active) = module.capture() else { return 0 };
    let value = CaptureInfo {
        generation: active.generation(),
        sample_rate: active.sample_rate(),
        channels: u32::from(active.channels()),
    };
    // SAFETY: the loader reserves writable storage for the result.
    unsafe { info.write(value) };
    1
}

fn capture_by_generation(module: &Module, generation: u32) -> Option<Capture> {
    module.capture().filter(|capture| capture.generation() == generation)
}

unsafe extern "C" fn pcm(storage: *mut c_void, generation: u32, data: *const i16, count: u32) -> i32 {
    // SAFETY: the loader passes initialized state and completed PCM.
    let (Some(module), Some(samples)) = (unsafe { (module(storage), input(data, count)) }) else {
        return INVALID;
    };
    capture_by_generation(module, generation)
        .and_then(|active| module.submit_capture(active, samples))
        .map_or(STALE_CAPTURE, |used| used as i32)
}

unsafe extern "C" fn gap(storage: *mut c_void, generation: u32, missing: u32) -> i32 {
    // SAFETY: the loader passes initialized state.
    let Some(module) = (unsafe { module(storage) }) else { return INVALID };
    capture_by_generation(module, generation)
        .and_then(|active| module.report_capture_gap(active, missing))
        .map_or(STALE_CAPTURE, |_| 0)
}

unsafe extern "C" fn restart(storage: *mut c_void, now: u64, seed: *const RtpSeed) -> i32 {
    // SAFETY: the loader passes initialized state and a fresh seed.
    let (Some(module), Some(seed)) = (unsafe { (module(storage), reference(seed)) }) else { return INVALID };
    module.restart_after_controller_reset(now, *seed);
    0
}

#[cfg(not(ats2851_external_bonds))]
fn bond_status(result: Result<bool, bond_store::Error<()>>) -> i32 {
    match result {
        Ok(changed) => i32::from(changed),
        Err(bond_store::Error::Flash(())) => BOND_FLASH,
        Err(bond_store::Error::Verify) => BOND_VERIFY,
        Err(bond_store::Error::Generations) => BOND_GENERATIONS,
        Err(bond_store::Error::Image(BondImageError::Busy)) => BOND_BUSY,
        Err(bond_store::Error::Image(_)) => BOND_VERIFY,
    }
}

#[cfg(not(ats2851_external_bonds))]
unsafe extern "C" fn restore_bonds(storage: *mut c_void, flash: *const BondFlash) -> i32 {
    // SAFETY: the loader supplies initialized runtime state and a separate flash callback table.
    let (Some(module), Some(mut flash)) = (unsafe { (module(storage), reference(flash)) }) else {
        return INVALID;
    };
    if flash.read.is_none() {
        return INVALID;
    }
    bond_status(bond_store::restore(&mut flash, module.radio_mut()))
}

/// Check a live module for bond changes awaiting a verified save.
///
/// # Safety
/// The loader owns the initialized state and serializes this query with
/// all other foreground access to it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_module_bonds_pending(storage: *mut c_void) -> i32 {
    // SAFETY: the caller supplies live, exclusive module state.
    let Some(module) = (unsafe { module(storage) }) else { return INVALID };
    i32::from(module.radio_mut().bonds_pending())
}

/// Configure the shutdown reply gate before delivering UART commands.
///
/// # Safety
/// The caller owns initialized, exclusive module storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_module_enable_shutdown_bond_flush(storage: *mut c_void) -> i32 {
    // SAFETY: the loader supplies live, exclusive module state.
    let Some(module) = (unsafe { module(storage) }) else { return INVALID };
    module.set_shutdown_bond_flush(true);
    0
}

#[cfg(not(ats2851_external_bonds))]
unsafe extern "C" fn save_bonds(storage: *mut c_void, flash: *const BondFlash) -> i32 {
    // SAFETY: the loader supplies initialized runtime state and a separate flash callback table.
    let (Some(module), Some(mut flash)) = (unsafe { (module(storage), reference(flash)) }) else {
        return INVALID;
    };
    if flash.read.is_none() || flash.erase.is_none() || flash.program.is_none() {
        return INVALID;
    }
    bond_status(bond_store::save(&mut flash, module.radio_mut()))
}
