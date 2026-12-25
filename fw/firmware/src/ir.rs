//! The IR remote on the player (M18; 05 §7.18; WP JACK-2): where its state
//! lives and who has it. The codes go out through the Jack tools' mode
//! (`crate::jack`), the card work is `orpheus_apps::ir::card`.
//!
//! * **Only with the cargo feature `ir`, which is off** (it needs `jack`,
//!   which does not fit yet). Nothing here has run on a player.
//! * [`IrState`] (some 22 KB) lies in the card task's arena behind the jack
//!   mode's own data ([`work`] places it), so it exists only while that
//!   mode runs. Music that starts, an alert, a cable end the mode, and the
//!   state is gone ([`Lease::Lost`]).
//! * **Who has it.** The UI while [`LEASE`] is `HERE`: [`state`] marks it
//!   as in use until [`ui_release`], before the UI waits for its next
//!   event. A request hands it to the card task ([`request`]), which gives
//!   it back when the work is done. The card task preempts the UI, never
//!   the other way round; before the memory goes ([`end`]) it lets the
//!   UI's loop come to its end.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, Ordering};

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use orpheus_apps::ir::core::carrier::JackCode;
use orpheus_apps::ir::core::deck::{Run, Search};
use orpheus_apps::ir::core::{Deck, Remote, Signal};
use orpheus_apps::ir::{Files, IrRequest, IrState, Lease, card};
use orpheus_fs::Volume;
use orpheus_jack::limits::Limits;
use yoton_bsp::card::Card;

/// [`Lease`].
const NO: u8 = 0;
const COMING: u8 = 1;
const HERE: u8 = 2;
const LOST: u8 = 3;
static LEASE: AtomicU8 = AtomicU8::new(NO);
/// Null, or the state in the arena.
static STATE: AtomicPtr<IrState> = AtomicPtr::new(core::ptr::null_mut());
/// The UI's loop has a reference to it.
static USING: AtomicBool = AtomicBool::new(false);
/// It has let go of it ([`end`] looks at [`USING`] again; stays set until
/// then).
static RELEASED: embassy_sync::signal::Signal<CriticalSectionRawMutex, ()> =
    embassy_sync::signal::Signal::new();
/// Card work asked for and not begun.
static WORK: Mutex<CriticalSectionRawMutex, Cell<Option<IrRequest>>> = Mutex::new(Cell::new(None));
/// Counts changes for the UI (`Fw::sync_ir`).
pub static GEN: AtomicU32 = AtomicU32::new(0);

fn changed() {
    GEN.fetch_add(1, Ordering::Relaxed);
}

// ------------------------------------------------------------ the UI's side

/// The state's place, if the UI has it; it stays until [`ui_release`] or
/// [`request`].
fn look() -> *mut IrState {
    let before = USING.swap(true, Ordering::SeqCst);
    if LEASE.load(Ordering::SeqCst) != HERE {
        USING.store(before, Ordering::SeqCst);
        // `end` may have seen the `true` of a moment ago.
        RELEASED.signal(());
        return core::ptr::null_mut();
    }
    STATE.load(Ordering::SeqCst)
}

/// The state, for the UI task. `Fw` ties the references of both functions
/// to its own borrow: none lives over a [`request`] or [`ui_release`], and
/// a unique one has no other beside it.
#[must_use]
pub fn state() -> Option<&'static IrState> {
    // SAFETY: `HERE` is set only while the state is alive in the arena and
    // the card task has no reference to it; it takes the state back only by
    // a request of this task or in `end`, which waits for USING.
    unsafe { look().as_ref() }
}

/// As [`state`], to change it.
#[must_use]
pub fn state_mut() -> Option<&'static mut IrState> {
    // SAFETY: as in `state`.
    unsafe { look().as_mut() }
}

/// The UI's loop has no reference any more: before it waits for an event,
/// and before it waits for the card task.
pub fn ui_release() {
    USING.store(false, Ordering::SeqCst);
    RELEASED.signal(());
}

#[must_use]
pub fn lease() -> Lease {
    match LEASE.load(Ordering::SeqCst) {
        NO => Lease::No,
        COMING => Lease::Coming,
        HERE => Lease::Here,
        _ => Lease::Lost,
    }
}

/// Card work: the state goes to the card task. The caller has asked for
/// the output (`JackRequest::Keep`).
pub fn request(r: IrRequest) {
    critical_section::with(|_| {
        WORK.lock(|w| w.set(Some(r)));
        LEASE.store(COMING, Ordering::SeqCst);
        USING.store(false, Ordering::SeqCst);
        RELEASED.signal(());
    });
}

/// The app was left (the mode was told to close).
pub fn leave() {
    critical_section::with(|_| {
        WORK.lock(|w| w.set(None));
        LEASE.store(NO, Ordering::SeqCst);
    });
}

/// Something else takes the output (`jack::interrupt`; both tasks).
pub fn lost() {
    critical_section::with(|_| {
        if LEASE.load(Ordering::SeqCst) != NO {
            WORK.lock(|w| w.set(None));
            LEASE.store(LOST, Ordering::SeqCst);
        }
    });
    changed();
}

// ------------------------------------------------------- the card task's side

/// Written where it lives, field by field: the whole state made on the
/// stack first took a frame of 23.5 KB.
fn place(p: *mut IrState) {
    // Every field there is, so that a new one is not left out below.
    const _: fn(IrState) =
        |IrState { deck, files: _, listed: _, source: _, result: _, error: _, seen: _ }| {
            let Deck { text: _, remote: _, signal: _, code: _, run: _, search: _, limits: _ } = deck;
        };
    // SAFETY: `work`'s: aligned, room for the state, nothing refers to it.
    unsafe {
        (&raw mut (*p).deck.text).write_bytes(0, 1);
        place_remote(&raw mut (*p).deck.remote);
        place_code(&raw mut (*p).deck.signal, &raw mut (*p).deck.code);
        (&raw mut (*p).deck.run).write(Run::new());
        (&raw mut (*p).deck.search).write(Search::new());
        (&raw mut (*p).deck.limits).write(Limits::UNMEASURED);
        place_files(&raw mut (*p).files);
        (&raw mut (*p).listed).write(false);
        (&raw mut (*p).source).write(None);
        (&raw mut (*p).result).write(None);
        (&raw mut (*p).error).write(None);
        (&raw mut (*p).seen).write((false, 0, false));
    }
}

// Each with a frame of its own.
#[inline(never)]
fn place_remote(p: *mut Remote) {
    // SAFETY: `place`'s field.
    unsafe { p.write(Remote::new()) };
}

#[inline(never)]
fn place_code(s: *mut Signal, c: *mut JackCode) {
    // SAFETY: `place`'s fields.
    unsafe {
        s.write(Signal::new());
        c.write(JackCode::empty());
    }
}

#[inline(never)]
fn place_files(p: *mut Files) {
    // SAFETY: `place`'s field.
    unsafe { p.write(Files::EMPTY) };
}

/// There is card work.
#[must_use]
pub fn due() -> bool {
    WORK.lock(Cell::get).is_some()
}

/// Do the card work asked for; the state is made in `mem` first if it is
/// not there. The same `mem` until [`end`].
pub async fn work(vol: &mut Volume<'static, Card>, mem: &mut [u8]) {
    let Some(r) = WORK.lock(Cell::take) else { return };
    let mut p = STATE.load(Ordering::SeqCst);
    if p.is_null() {
        let pad = mem.as_ptr().align_offset(core::mem::align_of::<IrState>());
        // The arena has the room (`audio`, a constant assertion).
        let Some(m) = mem.get_mut(pad..).filter(|m| m.len() >= size_of::<IrState>()) else {
            lost();
            return;
        };
        p = m.as_mut_ptr().cast();
        place(p);
        STATE.store(p, Ordering::SeqCst);
    }
    // SAFETY: placed above or by an earlier call, alive until `end`, which
    // this task calls. The UI has no reference: the lease is not `HERE`
    // since its request, which ended its borrow.
    card::run(vol, unsafe { &mut *p }, r).await;
    critical_section::with(|_| {
        // Unless it was left or lost, or more was asked for meanwhile.
        if LEASE.load(Ordering::SeqCst) == COMING && !due() {
            LEASE.store(HERE, Ordering::SeqCst);
        }
    });
    changed();
}

/// The mode is over: the memory goes. A request made meanwhile waits for
/// the next time. The UI lets go with a signal, no timer: this task
/// preempts it (02 §3.2 item 7).
pub async fn end() {
    if LEASE.load(Ordering::SeqCst) == HERE {
        lost();
    }
    while USING.load(Ordering::SeqCst) {
        RELEASED.wait().await;
    }
    STATE.store(core::ptr::null_mut(), Ordering::SeqCst);
}
