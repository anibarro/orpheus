//! Memory a test wants for `'static` (VER-5, 07 §3.5): a cache lent to a
//! volume, a language pack, a path in a `proptest` configuration.
//!
//! `Box::leak` alone loses the only pointer to it when the borrower goes,
//! and LeakSanitizer reports that as a leak: 39 such reports in the run of
//! 2026-12-26, among which a real one would not have been seen. [`keep`]
//! notes the address in a static, so the memory stays reachable and every
//! report of `xtask test asan` is a real leak.
//!
//! Included with `#[path = "../../../tests/keep.rs"] mod keep;`, or through
//! `tests/adversarial.rs`.

use std::boxed::Box;
use std::sync::{Mutex, PoisonError};
use std::vec::Vec;

static KEPT: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// `b` for the rest of the process, on purpose.
pub fn keep<T: ?Sized>(b: Box<T>) -> &'static mut T {
    let r = Box::leak(b);
    KEPT.lock().unwrap_or_else(PoisonError::into_inner).push(std::ptr::from_mut(r).cast::<u8>() as usize);
    r
}
