use ats2851_prototype::nor::xip::{self, Mapping, Request};
use ats2851_prototype::nor::{self, AddressMode, EraseType, Geometry, Transfer};
use ats2851_prototype::nor::{boot, device};
use core::ffi::c_void;
use core::slice;

type Read = unsafe extern "C" fn(*mut c_void, *const u8, u32, *mut u8, u32) -> i32;
type ReadWord = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type ReadMapped = unsafe extern "C" fn(*mut c_void, u32, *mut u8, u32) -> i32;
type BlockSink = unsafe extern "C" fn(*mut c_void, u32, *const u8, u32) -> i32;
type ReferenceRead = unsafe extern "C" fn(*const c_void, u32, *mut u8, u32) -> i32;
const MAX_READ_BYTES: u32 = 4096;
const VERIFY_BLOCK_BYTES: u32 = 256;
const CAPTURE_MORE: i32 = 8;
const CAPTURE_BUSY: i32 = 9;
const CAPTURE_SINK_FAILED: i32 = 10;
const CAPTURE_MISMATCH: i32 = 11;

#[repr(C)]
pub struct NorBus {
    pub context: *mut c_void,
    pub read: Option<Read>,
}

impl Transfer for &NorBus {
    type Error = ();

    fn read(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), ()> {
        let read = self.read.ok_or(())?;
        // SAFETY: the loader can read the command and fill the destination for this call.
        let result = unsafe {
            read(self.context, command.as_ptr(), command.len() as u32, data.as_mut_ptr(), data.len() as u32)
        };
        (result == 0).then_some(()).ok_or(())
    }
}

#[derive(Default)]
#[repr(C)]
pub struct NorInfo {
    pub jedec_id: u32,
    pub capacity_bytes: u32,
    pub page_bytes: u32,
    pub address_mode: u32,
    pub sector_map_present: u32,
    pub erase: [EraseType; 4],
}

impl NorInfo {
    fn geometry(&self) -> Option<Geometry> {
        let address_mode = match self.address_mode {
            0 => AddressMode::Three,
            1 => AddressMode::ThreeOrFour,
            2 => AddressMode::Four,
            _ => return None,
        };
        (self.capacity_bytes != 0).then_some(Geometry {
            capacity_bytes: self.capacity_bytes,
            page_bytes: self.page_bytes,
            address_mode,
            sector_map_present: self.sector_map_present != 0,
            erase: self.erase,
        })
    }
}

fn fill(bus: &mut &NorBus, info: &mut NorInfo) -> Result<(), nor::Error<()>> {
    let [manufacturer, kind, density] = nor::identify(bus)?;
    info.jedec_id = u32::from_be_bytes([0, manufacturer, kind, density]);
    let geometry = nor::geometry(bus)?;
    info.capacity_bytes = geometry.capacity_bytes;
    info.page_bytes = geometry.page_bytes;
    info.address_mode = geometry.address_mode as u32;
    info.sector_map_present = u32::from(geometry.sector_map_present);
    info.erase = geometry.erase;
    Ok(())
}

/// Read identification and geometry using the loader's configured NOR bus.
///
/// # Safety
/// `bus` must point to a live callback table and `info` to separate writable
/// storage. The callback may use the supplied buffers only during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_info(bus: *const NorBus, info: *mut NorInfo) -> i32 {
    if bus.is_null() || !bus.is_aligned() || info.is_null() || !info.is_aligned() {
        return 1;
    }
    // SAFETY: the loader supplies a live table with an optional C function pointer.
    let mut bus = unsafe { &*bus };
    if bus.read.is_none() {
        return 1;
    }
    let mut result = NorInfo::default();
    let status = match fill(&mut bus, &mut result) {
        Ok(()) => 0,
        Err(nor::Error::Transfer(())) => 2,
        Err(nor::Error::NoIdentification) => 3,
        Err(nor::Error::NoSfdp) => 4,
        Err(_) => 5,
    };
    // SAFETY: the loader supplies separate writable storage for the result.
    unsafe { info.write(result) };
    status
}

/// Read a single block from NOR using the supplied geometry and SPI callback.
///
/// # Safety
/// The loader supplies a live bus table, a separate geometry record, and
/// exclusive writable RAM for `bytes` bytes when `bytes` is nonzero. The
/// flash must already be in three-byte, single-lane SPI command mode.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_read(
    bus: *const NorBus,
    info: *const NorInfo,
    address: u32,
    data: *mut u8,
    bytes: u32,
) -> i32 {
    if bus.is_null()
        || !bus.is_aligned()
        || info.is_null()
        || !info.is_aligned()
        || bytes > MAX_READ_BYTES
        || (bytes != 0 && data.is_null())
    {
        return 1;
    }
    // SAFETY: both records are initialized and live for the call.
    let (mut bus, info) = unsafe { (&*bus, &*info) };
    if bus.read.is_none() {
        return 1;
    }
    let Some(geometry) = info.geometry() else { return 1 };
    let data = if bytes == 0 {
        &mut []
    } else {
        // SAFETY: the loader owns this writable span and it is disjoint from both input records.
        unsafe { slice::from_raw_parts_mut(data, bytes as usize) }
    };
    match nor::read_24(&mut bus, &geometry, address, data) {
        Ok(()) => 0,
        Err(nor::Error::Transfer(())) => 2,
        Err(nor::Error::Range) => 6,
        Err(nor::Error::AddressMode) => 7,
        Err(_) => 1,
    }
}

#[repr(C)]
pub struct NorCapture {
    pub next: u32,
    end: u32,
    pending: u32,
    buffer_bytes: u32,
    buffer: *mut u8,
    info: *const NorInfo,
}

/// Validate a capture range and reserve the reusable block buffer.
///
/// # Safety
/// The report, geometry and scratch buffer are live and disjoint. Keep
/// the geometry and buffer at these addresses for the life of the capture.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_capture_init(
    info: *const NorInfo,
    offset: u32,
    bytes: u32,
    buffer: *mut u8,
    buffer_bytes: u32,
    out: *mut NorCapture,
) -> i32 {
    if info.is_null()
        || !info.is_aligned()
        || buffer.is_null()
        || !(1..=MAX_READ_BYTES).contains(&buffer_bytes)
        || out.is_null()
        || !out.is_aligned()
    {
        return 1;
    }
    // SAFETY: the loader supplies an initialized geometry record.
    let Some(geometry) = (unsafe { &*info }).geometry() else { return 1 };
    let Some(limit) = geometry.read_limit_24() else { return 7 };
    let Some(end) = offset.checked_add(bytes).filter(|&end| end <= limit) else { return 6 };
    // SAFETY: the loader supplies separate writable storage for the cursor
    // and buffer. Initialize the buffer before borrowing it as a byte slice.
    unsafe {
        buffer.write_bytes(0, buffer_bytes as usize);
        out.write(NorCapture { next: offset, end, pending: 0, buffer_bytes, buffer, info });
    }
    0
}

/// Read or deliver one capture block. Advance only on a complete acceptance.
///
/// # Safety
/// The loader supplies an initialized, exclusive capture, its scratch
/// storage and a live SPI table. The sink borrows bytes only during the
/// call. Serialize calls and keep the flash stable during the capture.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_capture_step(
    capture: *mut NorCapture,
    bus: *const NorBus,
    context: *mut c_void,
    sink: Option<BlockSink>,
) -> i32 {
    // SAFETY: the loader supplies the initialized exclusive capture and live callbacks.
    unsafe { capture_step(capture, bus, context, sink, false) }
}

/// Verify every newly staged block with a differently initialized second read.
///
/// # Safety
/// The same requirements as `ats2851_probe_nor_capture_step` apply. Use
/// this entry for the entire capture. The bus callback accepts the
/// verification buffer in addition to the caller's scratch buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_capture_step_verified(
    capture: *mut NorCapture,
    bus: *const NorBus,
    context: *mut c_void,
    sink: Option<BlockSink>,
) -> i32 {
    // SAFETY: the loader supplies the initialized exclusive capture and live callbacks.
    unsafe { capture_step(capture, bus, context, sink, true) }
}

#[inline(never)]
unsafe fn capture_step(
    capture: *mut NorCapture,
    bus: *const NorBus,
    context: *mut c_void,
    sink: Option<BlockSink>,
    verify: bool,
) -> i32 {
    let Some(sink) = sink else { return 1 };
    if capture.is_null() || !capture.is_aligned() {
        return 1;
    }
    // SAFETY: the loader supplies the initialized exclusive cursor.
    let capture = unsafe { &mut *capture };
    if capture.next == capture.end {
        return 0;
    }
    if capture.pending == 0 {
        let bytes = (capture.end - capture.next).min(capture.buffer_bytes);
        // SAFETY: init binds live and separate geometry and scratch storage.
        let status = if verify {
            unsafe { read_verified(bus, capture, bytes) }
        } else {
            unsafe { ats2851_probe_nor_read(bus, capture.info, capture.next, capture.buffer, bytes) }
        };
        if status != 0 {
            return status;
        }
        capture.pending = bytes;
    }
    // SAFETY: the loader's sink borrows the complete staged block for this call.
    match unsafe { sink(context, capture.next, capture.buffer, capture.pending) } {
        ..0 => CAPTURE_SINK_FAILED,
        0 => CAPTURE_BUSY,
        _ => {
            capture.next += capture.pending;
            capture.pending = 0;
            if capture.next == capture.end { 0 } else { CAPTURE_MORE }
        }
    }
}

#[repr(align(32))]
struct AlignedReadBlock([u8; VERIFY_BLOCK_BYTES as usize]);

#[inline(never)]
unsafe fn read_verified(bus: *const NorBus, capture: &mut NorCapture, bytes: u32) -> i32 {
    // SAFETY: init bound this writable buffer, and bytes fits it.
    unsafe { capture.buffer.write_bytes(0xa5, bytes as usize) };
    let status = unsafe { ats2851_probe_nor_read(bus, capture.info, capture.next, capture.buffer, bytes) };
    if status != 0 {
        return status;
    }
    // SAFETY: only the separate verification buffer is written below.
    let staged = unsafe { slice::from_raw_parts(capture.buffer, bytes as usize) };
    let mut scratch = AlignedReadBlock([0; VERIFY_BLOCK_BYTES as usize]);
    for (index, block) in staged.chunks(VERIFY_BLOCK_BYTES as usize).enumerate() {
        let verify = &mut scratch.0[..block.len()];
        verify.fill(0x5a);
        let address = capture.next + index as u32 * VERIFY_BLOCK_BYTES;
        // SAFETY: the span is within the original read and the writable scratch is disjoint.
        let status = unsafe {
            ats2851_probe_nor_read(bus, capture.info, address, verify.as_mut_ptr(), verify.len() as u32)
        };
        if status != 0 {
            return status;
        }
        if verify != block {
            return CAPTURE_MISMATCH;
        }
    }
    0
}

#[repr(C)]
pub struct ReferenceNor {
    pub device: *const c_void,
    pub read: Option<ReferenceRead>,
    pub capacity_bytes: u32,
}

/// Adapt the verified reference flash device's array-read slot to the NOR
/// bus callback. The reference wrapper discards the underlying status, so
/// read into two different fills and compare them before accepting a block.
///
/// # Safety
/// Context points to a live binding of a verified device and o32 read
/// entry. The input and output spans are live and disjoint. The caller
/// keeps flash stable and serializes use of the device.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_reference_read(
    context: *mut c_void,
    command: *const u8,
    command_bytes: u32,
    data: *mut u8,
    bytes: u32,
) -> i32 {
    let reference = context.cast::<ReferenceNor>();
    if reference.is_null()
        || !reference.is_aligned()
        || command.is_null()
        || command_bytes != 4
        || data.is_null()
        || !(1..=MAX_READ_BYTES).contains(&bytes)
    {
        return -1;
    }
    // SAFETY: the loader supplies the resolved device and four command bytes.
    let (reference, command) = unsafe { (&*reference, &*command.cast::<[u8; 4]>()) };
    let [3, high, middle, low] = *command else { return -1 };
    let Some(read) = reference.read else { return -1 };
    if reference.device.is_null() {
        return -1;
    }
    let base = u32::from_be_bytes([0, high, middle, low]);
    let limit = reference.capacity_bytes.min(nor::ADDRESS_24_END);
    if base > limit || bytes > limit - base {
        return -2;
    }

    let mut first = AlignedReadBlock([0; VERIFY_BLOCK_BYTES as usize]);
    let mut second = AlignedReadBlock([0; VERIFY_BLOCK_BYTES as usize]);
    let mut copied = 0;
    while copied < bytes {
        let count = (bytes - copied).min(VERIFY_BLOCK_BYTES);
        let offset = base + copied;
        let block = &mut first.0[..count as usize];
        let verify = &mut second.0[..count as usize];
        block.fill(0xa5);
        verify.fill(0x5a);
        // SAFETY: the verified read entry borrows each buffer for the call.
        if unsafe { read(reference.device, offset, block.as_mut_ptr(), count) } != 0
            || unsafe { read(reference.device, offset, verify.as_mut_ptr(), count) } != 0
        {
            return -3;
        }
        if block != verify {
            return -4;
        }
        // SAFETY: the caller owns the disjoint writable destination.
        unsafe { core::ptr::copy_nonoverlapping(block.as_ptr(), data.add(copied as usize), block.len()) };
        copied += count;
    }
    0
}

/// Resolve an execution address using the board's read-only mapping access.
///
/// # Safety
/// The request and writable report are separate, live, and aligned. The
/// board verifies the register map and keeps its entries stable throughout
/// the call. The callback reads only the specified mapping word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_mapping(
    context: *mut c_void,
    read_word: Option<ReadWord>,
    request: *const Request,
    out: *mut Mapping,
) -> i32 {
    let Some(read_word) = read_word else { return -1 };
    if request.is_null() || !request.is_aligned() || out.is_null() || !out.is_aligned() {
        return -1;
    }
    // SAFETY: the loader supplies an initialized request.
    let request = unsafe { &*request };
    let result = xip::resolve(request, |address| {
        // SAFETY: the board supplies live, read-only mapping access.
        unsafe { read_word(context, address) }
    });
    match result {
        Ok(mapping) => {
            // SAFETY: the loader supplies exclusive writable report storage.
            unsafe { out.write(mapping) };
            0
        }
        Err(error) => error as i32,
    }
}

#[repr(C)]
pub struct NorCompareIo {
    pub context: *mut c_void,
    pub read_word: Option<ReadWord>,
    pub read_mapped: Option<ReadMapped>,
}

struct CompareAdapter<'a> {
    bus: &'a NorBus,
    geometry: Geometry,
    context: *mut c_void,
    register: ReadWord,
    mapped: ReadMapped,
}

impl xip::CompareIo for CompareAdapter<'_> {
    fn register(&mut self, address: u32) -> u32 {
        // SAFETY: the board verifies accesses to the mapping registers.
        unsafe { (self.register)(self.context, address) }
    }

    fn array(&mut self, offset: u32, data: &mut [u8]) -> bool {
        nor::read_24(&mut self.bus, &self.geometry, offset, data).is_ok()
    }

    fn mapped(&mut self, address: u32, data: &mut [u8]) -> bool {
        // SAFETY: the board verifies mapped reads and borrows this buffer only during the call.
        unsafe { (self.mapped)(self.context, address, data.as_mut_ptr(), data.len() as u32) == 0 }
    }
}

/// Verify a linear mapped NOR span against its array bytes.
///
/// # Safety
/// The loader supplies live input records, a disjoint report and verified
/// callbacks. The bus callback restores mapped array access before return.
/// Keep flash stable and serialize the comparison with other flash use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_compare(
    bus: *const NorBus,
    info: *const NorInfo,
    io: *const NorCompareIo,
    request: *const Request,
    out: *mut xip::Comparison,
) -> i32 {
    if bus.is_null()
        || !bus.is_aligned()
        || info.is_null()
        || !info.is_aligned()
        || io.is_null()
        || !io.is_aligned()
        || request.is_null()
        || !request.is_aligned()
        || out.is_null()
        || !out.is_aligned()
    {
        return xip::Error::Invalid as i32;
    }
    // SAFETY: the loader supplies live, initialized input records.
    let (bus, info, io, request) = unsafe { (&*bus, &*info, &*io, &*request) };
    let (Some(_), Some(geometry), Some(register), Some(mapped)) =
        (bus.read, info.geometry(), io.read_word, io.read_mapped)
    else {
        return xip::Error::Invalid as i32;
    };
    let Some(limit) = geometry.read_limit_24() else { return xip::Error::AddressMode as i32 };
    let mut adapter = CompareAdapter { bus, geometry, context: io.context, register, mapped };
    match xip::compare(request, limit, &mut adapter) {
        Ok(report) => {
            // SAFETY: the loader supplies separate writable report storage.
            unsafe { out.write(report) };
            if report.matched_bytes == request.bytes { 0 } else { xip::Error::Mismatch as i32 }
        }
        Err(error) => error as i32,
    }
}

/// Capture the AGPTEK reference boot-service chain without calling it.
///
/// # Safety
/// The loader supplies separate live request and report storage and
/// verifies the readable spans and register addresses for its board.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_boot(
    context: *mut c_void,
    read_word: Option<ReadWord>,
    request: *const boot::Request,
    out: *mut boot::Report,
) -> i32 {
    let Some(read_word) = read_word else { return -1 };
    if request.is_null() || !request.is_aligned() || out.is_null() || !out.is_aligned() {
        return -1;
    }
    // SAFETY: the loader supplies a live request and verified read callback.
    let request = unsafe { &*request };
    let report = boot::snapshot(request, |address| unsafe { read_word(context, address) });
    match report {
        Ok(report) => {
            // SAFETY: the report has separate writable storage.
            unsafe { out.write(report) };
            0
        }
        Err(error) => error as i32,
    }
}

/// Resolve the initialized reference flash device through bounded reads.
///
/// # Safety
/// The loader supplies disjoint live request and report storage and a
/// verified read callback. Keep all device data stable during the search.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_nor_device(
    context: *mut c_void,
    read_word: Option<ReadWord>,
    request: *const device::Request,
    out: *mut device::Report,
) -> i32 {
    let Some(read_word) = read_word else { return -1 };
    if request.is_null() || !request.is_aligned() || out.is_null() || !out.is_aligned() {
        return -1;
    }
    // SAFETY: the loader supplies a live request and verified read callback.
    let request = unsafe { &*request };
    let report = device::resolve(request, |address| unsafe { read_word(context, address) });
    match report {
        Ok(report) => {
            // SAFETY: the report has separate writable storage.
            unsafe { out.write(report) };
            0
        }
        Err(error) => error as i32,
    }
}
