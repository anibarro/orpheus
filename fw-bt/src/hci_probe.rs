use ats2851_prototype::classic::hci::READ_BUFFER_SIZE;
use core::ffi::c_void;

pub(crate) const INVALID: i32 = -1;
const TRANSPORT: i32 = -2;
pub(crate) const BAD_EVENT: i32 = -3;
const REJECTED: i32 = -4;
const NO_CREDITS: i32 = -5;

type Exchange = unsafe extern "C" fn(*mut c_void, *const u8, u32, *mut u8, u32, u32) -> i32;

#[derive(Default)]
#[repr(C)]
pub struct Report {
    version: u32,
    completed: u32,
    failed_opcode: u16,
    hci_status: u8,
    command_credits: u8,
    local_version: [u8; 8],
    local_features: [u8; 8],
    buffer_size: [u8; 7],
    address: [u8; 6],
    reserved: [u8; 3],
}

impl Report {
    pub(crate) fn new() -> Self {
        Self { version: 1, ..Self::default() }
    }

    pub(crate) fn completed_command_credits(&self) -> Option<u8> {
        (self.version == 1 && self.completed == 4 && self.failed_opcode == 0 && self.hci_status == 0)
            .then_some(self.command_credits)
    }

    pub(crate) fn run(&mut self, mut exchange: impl FnMut(&[u8; 3], &mut [u8; 14]) -> i32) -> i32 {
        let steps: [(u16, &mut [u8]); 4] = [
            (0x1001, &mut self.local_version),
            (0x1003, &mut self.local_features),
            (u16::from_le_bytes([READ_BUFFER_SIZE[0], READ_BUFFER_SIZE[1]]), &mut self.buffer_size),
            (0x1009, &mut self.address),
        ];
        let mut event = [0; 14];
        for (opcode, result) in steps {
            self.failed_opcode = opcode;
            if self.completed != 0 && self.command_credits == 0 {
                return NO_CREDITS;
            }
            let [lo, hi] = opcode.to_le_bytes();
            let count = exchange(&[lo, hi, 0], &mut event);
            let Ok(count) = usize::try_from(count) else { return TRANSPORT };
            let Some(packet) = event.get(..count) else { return BAD_EVENT };
            match *packet {
                [0x0e, len, credits, command_lo, command_hi, status, ref bytes @ ..]
                    if usize::from(len) + 2 == count && [command_lo, command_hi] == [lo, hi] =>
                {
                    self.command_credits = credits;
                    self.hci_status = status;
                    if status != 0 {
                        return REJECTED;
                    }
                    if bytes.len() != result.len() {
                        return BAD_EVENT;
                    }
                    result.copy_from_slice(bytes);
                    self.completed += 1;
                }
                [0x0f, 4, status, credits, command_lo, command_hi]
                    if status != 0 && [command_lo, command_hi] == [lo, hi] =>
                {
                    self.command_credits = credits;
                    self.hci_status = status;
                    return REJECTED;
                }
                _ => return BAD_EVENT,
            }
        }
        self.failed_opcode = 0;
        0
    }
}

/// Read controller identity and capabilities using four HCI information commands.
///
/// # Safety
/// The caller supplies a synchronous, exclusive HCI exchange callback and
/// separate aligned writable report storage. Borrowed packet buffers last
/// only until the callback returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_hci(
    context: *mut c_void,
    exchange: Option<Exchange>,
    wait_ms: u32,
    out: *mut Report,
) -> i32 {
    let Some(exchange) = exchange else { return INVALID };
    if wait_ms == 0 || out.is_null() || !out.is_aligned() {
        return INVALID;
    }
    let mut report = Report::new();
    let status = report.run(|command, event| {
        // SAFETY: each buffer is live for the callback and limited to its given length.
        unsafe {
            exchange(
                context,
                command.as_ptr(),
                command.len() as u32,
                event.as_mut_ptr(),
                event.len() as u32,
                wait_ms,
            )
        }
    });
    // SAFETY: the caller supplies exclusive report storage.
    unsafe { out.write(report) };
    status
}
