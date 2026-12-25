use core::arch::asm;
use core::ffi::c_void;

const HAS_CONFIG1: u32 = 1 << 31;

#[repr(C)]
pub struct CpuSnapshot {
    version: u32,
    prid: u32,
    status: u32,
    cause: u32,
    ebase: u32,
    config0: u32,
    config1: u32,
    stack_pointer: u32,
}

/// Read the loader's CPU context without changing CP0 or peripheral state.
///
/// # Safety
/// Call from privileged MIPS32r2 code with an initialized o32 stack.
/// The output must be valid, aligned writable RAM disjoint from the image.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ats2851_probe_cpu(out: *mut CpuSnapshot) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return 1;
    }

    let (prid, status, cause, ebase, config0, stack_pointer);
    // SAFETY: this entry runs with CP0 access under the loader's contract.
    // The instructions read processor registers without modifying CP0.
    unsafe {
        asm!(
            "mfc0 {prid}, $15, 0",
            "mfc0 {status}, $12, 0",
            "mfc0 {cause}, $13, 0",
            "mfc0 {ebase}, $15, 1",
            "mfc0 {config0}, $16, 0",
            "move {stack_pointer}, $sp",
            prid = out(reg) prid,
            status = out(reg) status,
            cause = out(reg) cause,
            ebase = out(reg) ebase,
            config0 = out(reg) config0,
            stack_pointer = out(reg) stack_pointer,
            options(nomem, nostack, preserves_flags),
        );
    }
    let mut config1 = 0;
    if config0 & HAS_CONFIG1 != 0 {
        // SAFETY: Config0's M bit confirms the optional Config1 register.
        unsafe {
            asm!("mfc0 {config1}, $16, 1", config1 = out(reg) config1, options(nomem, nostack, preserves_flags))
        };
    }

    // SAFETY: the loader guarantees writable storage for the complete record.
    unsafe {
        out.write(CpuSnapshot { version: 1, prid, status, cause, ebase, config0, config1, stack_pointer })
    };
    0
}

#[inline(always)]
pub(crate) fn count() -> u32 {
    let value;
    // SAFETY: the probe runs privileged and only reads the counter. The
    // compiler barrier keeps surrounding work outside the read.
    unsafe {
        asm!(
            ".set push", ".set noat", "mfc0 {value}, $9, 0", ".set pop",
            value = out(reg) value, options(nostack),
        )
    };
    value
}

/// Read the CP0 Count register using the reference counter callback ABI.
/// Call from privileged MIPS32r2 code.
#[unsafe(no_mangle)]
pub extern "C" fn ats2851_probe_cp0_count(_: *mut c_void) -> u32 {
    count()
}
