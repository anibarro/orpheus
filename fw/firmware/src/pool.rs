//! The mode pool on the player (02 §1.3, RAM-1): the stream ring and the
//! decoder arena, one 80 KiB region of SRAM0, and its loan to another task.
//!
//! * The card task takes the region once ([`take`]) and owns it from then
//!   on: `&'static mut` slices, lent on by ordinary borrows to whatever it
//!   runs. There is no second way to the bytes: the static is private to
//!   this file.
//! * Another task gets it only from the card task: [`lend`] moves the
//!   card task's slices into the loan (`orpheus_audio::pool::Loan`,
//!   host-tested), [`borrow`] moves them to the task they were lent to as a
//!   [`Lease`], and dropping the lease (at the end of a scope, or with a
//!   future dropped halfway) moves them back; [`reclaim`] waits for that.
//!
//! How a feature claims memory: 02 §1.3 "Claiming memory".

use core::cell::RefCell;
use core::mem::{MaybeUninit, size_of};
use core::ops::{Deref, DerefMut};
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};

use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use orpheus_audio::pool::{Loan, Reclaim, Use};

/// The stream ring's bytes (a power of two).
pub const RING: usize = 16 * 1024;
/// The decoder arena's bytes: the largest need (Opus stereo 60,032 B;
/// Vorbis q10 55,140 B), the 2 KiB kept free while playing
/// (`audio::SPARE`) and [`KEPT`].
pub const ARENA: usize = 64 * 1024;
/// The arena's last bytes: the music library's build state, never lent.
pub const KEPT: usize = crate::library::STATE;
/// What the card task owns and lends: the ring, then the arena less
/// [`KEPT`].
pub const BYTES: usize = RING + ARENA - KEPT;
/// The arena's end is aligned, so that the DSP's piece fits the last
/// `audio::SPARE` bytes (`orpheus_audio::pool::Spare`).
const _: () = assert!(BYTES.is_multiple_of(8));

/// What is left after the borrower's bytes, for its future ([`placed`]).
const ROOM: usize = BYTES - Use::max_bytes();
/// The alignment [`placed`] gives a future.
const FUTURE_ALIGN: usize = 8;
/// The largest future [`placed`] takes: 7,064 bytes (4,752 with the feature
/// `playlists`). It shrinks when a
/// [`Use`] needs more bytes for data or the arena gets shorter.
pub const FUTURE_MAX: usize = ROOM - FUTURE_ALIGN;
/// (Playlists keep their 2.3 KB in [`KEPT`].)
const _: () = assert!(
    FUTURE_MAX == if cfg!(feature = "playlists") { 4_752 } else { 7_064 },
    "say so in docs/plan/02-architecture.md §1.3 too"
);

/// The region: the ring's last byte is followed by the arena's first, so
/// that a synth source (SYN-3) or the USB buffer can use both as one.
#[repr(C, align(8))]
struct Pool([u8; RING + ARENA]);
#[unsafe(link_section = ".bss.pool")]
static mut POOL: Pool = Pool([0; RING + ARENA]);
static TAKEN: AtomicBool = AtomicBool::new(false);

type Mem = &'static mut [u8];

/// The card task's memory: the lendable pool and the [`KEPT`] bytes after
/// it. Once; `None` afterwards.
pub fn take() -> Option<(Mem, Mem)> {
    if TAKEN.swap(true, Ordering::AcqRel) {
        return None;
    }
    // SAFETY: the only reference ever made to the static (`TAKEN`).
    let all: Mem = unsafe { &mut (*(&raw mut POOL)).0 };
    Some(all.split_at_mut(BYTES))
}

/// The pool as the playback loop uses it: the ring's bytes, the arena's.
pub fn split(mem: Mem) -> (Mem, Mem) {
    let at = RING.min(mem.len());
    mem.split_at_mut(at)
}

/// Two adjacent slices as one (the ring's memory and the arena's). `None`
/// if they are not adjacent (never: both come from [`split`]).
pub fn join<'a>(ring: &'a mut [u8], arena: &'a mut [u8]) -> Option<&'a mut [u8]> {
    let (r, a) = (ring.as_mut_ptr(), arena.as_mut_ptr());
    if r.wrapping_add(ring.len()) != a {
        return None;
    }
    let len = ring.len() + arena.len();
    // SAFETY: the two slices are adjacent (checked), parts of one static
    // and both borrowed exclusively for 'a, so the joined slice is one
    // exclusive borrow of the same bytes for 'a.
    Some(unsafe { core::slice::from_raw_parts_mut(r, len) })
}

static LOAN: Mutex<RefCell<Loan<Mem>>> = Mutex::new(RefCell::new(Loan::new()));
/// The borrower gave the memory back.
static RETURNED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// The card task: lend `mem` to `u`, which takes it with [`borrow`]. Get it
/// back with [`reclaim`] before anything here needs the pool again (the
/// slice is gone until then).
pub fn lend(u: Use, mem: Mem) {
    let r = critical_section::with(|cs| LOAN.borrow(cs).borrow_mut().offer(u, mem));
    // `Err`: lent twice without `reclaim` — impossible with one memory.
    debug_assert!(r.is_ok());
}

/// The card task: the memory back, once the borrower has dropped its
/// lease (at once if it never took it). `None`: nothing was lent.
pub async fn reclaim() -> Option<Mem> {
    loop {
        match critical_section::with(|cs| LOAN.borrow(cs).borrow_mut().reclaim()) {
            Reclaim::Got(m) => return Some(m),
            Reclaim::Nothing => return None,
            Reclaim::Wait => RETURNED.wait().await,
        }
    }
}

/// Another task: the memory lent to `u`, if there is any.
pub fn borrow(u: Use) -> Option<Lease> {
    critical_section::with(|cs| LOAN.borrow(cs).borrow_mut().take(u)).map(Lease)
}

/// The pool while another task has it: its bytes, given back when this is
/// dropped. A DMA into it must have ended by then (the HAL's transfer
/// guards abort theirs when they are dropped).
pub struct Lease(Mem);

impl Lease {
    /// The borrower's bytes ([`Use::max_bytes`] of them) and the room after
    /// them for its future ([`placed`]).
    pub fn parts(&mut self) -> (&mut [u8], &mut [u8]) {
        let at = Use::max_bytes().min(self.0.len());
        self.0.split_at_mut(at)
    }
}

/// Run the future `make` builds inside `room` instead of in the caller's
/// own state, which for a task is `.bss` for good: what a mode needs only
/// while it has the pool lives in the pool. `None`: `room` is shorter than
/// a lease's is (never).
///
/// A future larger than [`FUTURE_MAX`] (or aligned to more than 8 bytes)
/// does not build: the assertion below is evaluated for every `F` this is
/// called with. That happens when code is generated, so `cargo build` and
/// `xtask build` stop with its message; `cargo check` and clippy do not see
/// it.
pub async fn placed<F: Future>(room: &mut [u8], make: impl FnOnce() -> F) -> Option<F::Output> {
    const { orpheus_audio::pool::assert_fits::<F, FUTURE_MAX, FUTURE_ALIGN>() }
    let at = room.as_ptr().align_offset(FUTURE_ALIGN);
    let bytes = room.get_mut(at..)?.get_mut(..size_of::<F>())?;
    // SAFETY: `size_of::<F>()` bytes, aligned for `F` (both checked above),
    // borrowed from `room` for the rest of this call; `MaybeUninit` asks
    // nothing of their contents.
    let slot = unsafe { &mut *bytes.as_mut_ptr().cast::<MaybeUninit<F>>() };
    let mut f = Placed(place(slot, make));
    Some(core::future::poll_fn(|cx| poll_placed(&mut f, cx)).await)
}

/// Write the future where it lives (a function of its own: the future is
/// built straight into the slot).
#[inline(never)]
fn place<F>(slot: &mut MaybeUninit<F>, make: impl FnOnce() -> F) -> &mut F {
    slot.write(make())
}

/// A future at its place in the pool: never moved from there, dropped
/// there when it is done or its owner is dropped halfway.
struct Placed<'a, F>(&'a mut F);

/// A function of its own: the placed state machine is not part of the
/// caller's poll (`hot.toml` packs it with the card reader's transport).
#[inline(never)]
fn poll_placed<F: Future>(f: &mut Placed<'_, F>, cx: &mut Context<'_>) -> Poll<F::Output> {
    // SAFETY: `Placed` has the only reference to the future, gives nobody
    // a way to move it, and drops it in place before `room` is free again
    // (the tasks' futures, which own the `Placed`, are never leaked).
    unsafe { Pin::new_unchecked(&mut *f.0) }.poll(cx)
}

impl<F> Drop for Placed<'_, F> {
    fn drop(&mut self) {
        // SAFETY: written by `place`, dropped only here; nothing reads the
        // slot as an `F` afterwards.
        unsafe { core::ptr::drop_in_place(self.0) };
    }
}

impl Deref for Lease {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.0
    }
}

impl DerefMut for Lease {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.0
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mem = core::mem::take(&mut self.0);
        let r = critical_section::with(|cs| LOAN.borrow(cs).borrow_mut().give_back(mem));
        // `Err`: a lease that was not lent (never: only `borrow` makes one).
        debug_assert!(r.is_ok());
        RETURNED.signal(());
    }
}
