use ats2851_prototype::{Error, Serial};
use core::ffi::c_void;

/// o32 callbacks provided by a caller with an initialized stack and serial
/// transport. Byte counts are nonnegative and negative values indicate errors.
#[repr(C)]
pub struct Callbacks {
    pub context: *mut c_void,
    pub read: unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> i32,
    pub write: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> i32,
}

impl Serial for &Callbacks {
    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Error> {
        // SAFETY: the caller provides the callbacks and the buffer is writable
        // for the stated length throughout the call.
        let count = unsafe { (self.read)(self.context, bytes.as_mut_ptr(), bytes.len()) };
        usize::try_from(count).map_err(|_| Error::Transport)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<usize, Error> {
        // SAFETY: the caller provides the callbacks and the buffer is readable
        // for the stated length throughout the call.
        let count = unsafe { (self.write)(self.context, bytes.as_ptr(), bytes.len()) };
        usize::try_from(count).map_err(|_| Error::Transport)
    }
}
