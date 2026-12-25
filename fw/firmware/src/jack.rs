//! The Jack tools on the player (M18; 05 §7.17, §7.19; WPs JACK-0, JACK-1,
//! JACK-3): a mode of the card task, next to the recorder's (`rec`) and
//! the tape's (`tape`), that runs the `orpheus-jack` engine into the DAC's
//! ring.
//!
//! ```text
//! UI ─ mail (configuration, file, stops) ─► Engine ─► PCM ring ─DMA ch5─► DAC ─► amplifier ─► jack
//! ```
//!
//! * **Only with the cargo feature `jack`, which is off**: the firmware
//!   has no room for it (docs/status-inbox/JACK-0-1-3.md has the numbers).
//!   Nothing here has run on a player.
//! * The mode takes the output for itself: the UI stops the music first
//!   (its place is kept: Play goes on there; the paused track's decoder
//!   would hold the arena), the radio and a recording. Bluetooth sends
//!   audio only while music plays (`bt`), so none goes out.
//! * Volume, DSP chain, ReplayGain and the key click are bypassed: the
//!   DAC's digital volume is fixed at the player's own step 30
//!   ([`DAC_CODE`], −3 dB) and the amplifier at the music's gain
//!   ([`atj2157_hal::dac::PA_GAIN_MUSIC`]): values the drivers already
//!   use. The user's volume comes back at the end ([`USER_VOLUME`]).
//! * It ends in silence at once (the DAC muted, its DMA stopped) for
//!   music, the radio, a recording, an alert, the card going to USB, the
//!   power-off and a cable plugged in ([`interrupt`]); otherwise through
//!   the engine's ramp.
//! * Everything large lives in the card task's arena while the mode runs:
//!   [`Shared`] (the engine with an open profile, a keyed code), the read
//!   buffer, and behind them the IR remote's state (`crate::ir`). A mode
//!   that is off costs the statics below.
//! * The UI reads the engine where it is ([`with`], [`with_profile`]):
//!   short copies under the critical section; the profile's names while
//!   [`READING`] keeps the card task from replacing it.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, Ordering};

use atj2157_hal::dac;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::Timer;
use orpheus_apps::jack::{
    CODE_SEGMENTS, JackRequest, JackState, Opened, PRESET_DIR, PRESET_FILE, PROFILE_DIR, RATE,
};
use orpheus_apps::services::FileRef;
use orpheus_fs::{DirEntry, OpenMode, Volume};
use orpheus_jack::generator::Config;
use orpheus_jack::keyed::Code;
use orpheus_jack::limits::Limits;
use orpheus_jack::preset::{self, Slots};
use orpheus_jack::profile::{MAX_FILE, Profile};
use orpheus_jack::{Engine, Frame, Mode, SILENCE};
use yoton_bsp::card::Card;

use crate::audio::PcmOut;

type Vol = Volume<'static, Card>;
type Jack = Engine<CODE_SEGMENTS>;

/// The DAC's digital volume in the mode: the player's volume step 30
/// (`services::apply_volume`), the loudest the music's path uses.
const DAC_CODE: u8 = dac::VOL_0DB - 8;

/// Frames rendered at a time (2.7 ms at 48 kHz).
const BLOCK: usize = 128;

/// What lives in the arena while the mode runs.
struct Shared {
    engine: Jack,
    /// The keyed code last asked for.
    code: Code<CODE_SEGMENTS>,
    /// It is to start; whether its key is held.
    send: Option<bool>,
    last: JackState,
    buf: [Frame; BLOCK],
}

/// Requests that replace each other.
struct Mail {
    generate: Option<(Config, Limits)>,
    open: Option<(FileRef, Limits)>,
    /// Take the output for keyed codes (the IR remote) and keep it.
    keyed: Option<Limits>,
    save: Option<(u8, Option<Config>)>,
    opened: Opened,
    slots: Slots,
}

static MAIL: Mutex<CriticalSectionRawMutex, RefCell<Mail>> = Mutex::new(RefCell::new(Mail {
    generate: None,
    open: None,
    keyed: None,
    save: None,
    opened: Opened::No,
    slots: [None; preset::SLOTS],
}));

/// Presses and values for an open profile, in order: control, and the
/// value or [`PRESS`].
static OPS: Channel<CriticalSectionRawMutex, (u8, i16), 4> = Channel::new();
const PRESS: i16 = i16::MIN;

/// Requests that must not be lost (bits of [`STOPS`]).
const STOP: u8 = 1;
const ALL_OFF: u8 = 2;
const CLOSE: u8 = 4;
const RELEASE: u8 = 8;
const KILL: u8 = 16;
static STOPS: AtomicU8 = AtomicU8::new(0);

/// The last preset asked for: 0 being written, 1 on the card, 2 not.
static SAVED: AtomicU8 = AtomicU8::new(2);

/// The presets: 0 not read, 1 asked for, 2 read.
static LOADED: AtomicU8 = AtomicU8::new(0);

/// The mode has the output.
static ON: AtomicBool = AtomicBool::new(false);
/// The output stays the keyed codes' between two of them.
static KEEP: AtomicBool = AtomicBool::new(false);
/// Set while the mode runs (`Shared` in the arena).
static SHARED: AtomicPtr<Shared> = AtomicPtr::new(core::ptr::null_mut());
/// The UI looks at the profile.
static READING: AtomicBool = AtomicBool::new(false);
/// It has stopped ([`quiet`]; stays set until the next look).
static READ_DONE: embassy_sync::signal::Signal<CriticalSectionRawMutex, ()> =
    embassy_sync::signal::Signal::new();
/// Counts changes for the UI ([`crate::services::Fw::sync_jack`]).
pub static GEN: AtomicU32 = AtomicU32::new(0);
/// The DAC code of the user's volume, set when the mode ends.
static USER_VOLUME: AtomicU8 = AtomicU8::new(0);
/// `/Peripherals`: its first cluster, its entry.
static DIR: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

fn mail<R>(f: impl FnOnce(&mut Mail) -> R) -> R {
    critical_section::with(|cs| f(&mut MAIL.borrow(cs).borrow_mut()))
}

fn changed() {
    GEN.fetch_add(1, Ordering::Relaxed);
}

// ------------------------------------------------------------ the UI's side

/// The mode has the output, or is about to.
#[must_use]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed) || mail(|m| m.generate.is_some() || m.open.is_some() || m.keyed.is_some())
}

/// Keep the user's volume for the end of the mode; true: the mode is on,
/// the DAC is not to be touched.
pub fn user_volume(v: u8) -> bool {
    USER_VOLUME.store(v, Ordering::Relaxed);
    ON.load(Ordering::Relaxed)
}

/// Copy something out of the engine, if the mode runs.
fn with<R>(f: impl FnOnce(&mut Shared) -> R) -> Option<R> {
    critical_section::with(|_| {
        // SAFETY: not null only while `Shared` is alive in the arena
        // (`run`); the card task, which owns it, cannot run inside the
        // critical section and keeps no reference to it across an await.
        unsafe { SHARED.load(Ordering::Acquire).as_mut() }.map(f)
    })
}

#[must_use]
pub fn state() -> JackState {
    let opened = mail(|m| m.opened);
    let kept = KEEP.load(Ordering::Relaxed) && STOPS.load(Ordering::Relaxed) & (KILL | CLOSE) == 0;
    with(|s| {
        let now = JackState { kept, ..JackState::of(&s.engine, opened) };
        // A code on its way to the engine is as good as sent.
        if s.send.is_some() { JackState { mode: Mode::Keyed, sounding: true, ..now } } else { now }
    })
    .unwrap_or(JackState { opened, ..JackState::OFF })
}

/// The open profile. The card task does not replace or drop it meanwhile
/// ([`quiet`]).
pub fn with_profile(f: &mut dyn FnMut(&Profile)) {
    if mail(|m| m.opened) != Opened::Yes {
        return;
    }
    READING.store(true, Ordering::SeqCst);
    let p = SHARED.load(Ordering::SeqCst);
    // SAFETY: as `with`; the profile changes and goes only after `quiet`,
    // which waits for READING. The UI task is preempted by the card task,
    // never the other way round, so READING set before the pointer is read
    // is seen before the profile is touched. Only the profile is borrowed:
    // the engine writes its other fields meanwhile.
    if let Some(p) = unsafe { p.as_ref().map(|_| &(*(&raw const (*p).engine.rig.profile))) } {
        f(p);
    }
    READING.store(false, Ordering::SeqCst);
    READ_DONE.signal(());
}

#[must_use]
pub fn preset(i: usize) -> Option<Config> {
    if LOADED.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        wake();
    }
    mail(|m| m.slots.get(i).copied().flatten())
}

#[must_use]
pub fn saved() -> Option<bool> {
    match SAVED.load(Ordering::Relaxed) {
        0 => None,
        n => Some(n == 1),
    }
}

/// The card's `/Peripherals` (0: none).
#[must_use]
pub fn dir() -> u32 {
    DIR[0].load(Ordering::Relaxed)
}

/// The entry of `/Peripherals`, by its id.
#[must_use]
pub fn entry(d: u32) -> Option<FileRef> {
    (d != 0 && d == dir())
        .then(|| FileRef { dir: DIR[1].load(Ordering::Relaxed), index: DIR[2].load(Ordering::Relaxed) })
}

/// Tell the card task there is mail (its idle loop; the running mode
/// looks for itself). A full queue: the UI's loop asks again
/// ([`nudge`]).
fn wake() {
    if !ON.load(Ordering::Relaxed) {
        crate::rec::request(crate::rec::Cmd::Jack);
    }
}

/// From the UI's loop: mail that is still waiting is announced again.
pub fn nudge() {
    if (on() || presets_due()) && crate::rec::REQ.is_empty() {
        wake();
    }
}

/// Stops go before everything asked for earlier.
fn stop_with(bit: u8) {
    mail(|m| (m.generate, m.open) = (None, None));
    let _ = with(|s| s.send = None);
    OPS.clear();
    STOPS.fetch_or(bit, Ordering::Relaxed);
}

/// The caller has made room for the mode (music, radio, recorder).
pub fn request(r: JackRequest, limits: Limits) {
    match r {
        JackRequest::Generate(c) => {
            mail(|m| {
                (m.generate, m.open) = (Some((c, limits)), None);
                m.opened = Opened::No;
            });
            wake();
        }
        JackRequest::Open(f) => {
            stop_with(ALL_OFF);
            mail(|m| {
                m.open = Some((f, limits));
                m.opened = Opened::Reading;
            });
            wake();
        }
        JackRequest::Stop => stop_with(STOP),
        JackRequest::AllOff => stop_with(ALL_OFF),
        JackRequest::Keep => {
            mail(|m| m.keyed = Some(limits));
            wake();
        }
        JackRequest::Close => {
            stop_with(CLOSE);
            mail(|m| (m.opened, m.keyed) = (Opened::No, None));
        }
        JackRequest::Press(i) => {
            let _ = OPS.try_send((i, PRESS));
        }
        JackRequest::Set(i, v) => {
            let _ = OPS.try_send((i, v.max(PRESS + 1)));
        }
        JackRequest::SavePreset(i, c) => {
            SAVED.store(0, Ordering::Relaxed);
            mail(|m| m.save = Some((i, c)));
            wake();
        }
    }
    changed();
}

/// Send `code`. False: the output is not kept for codes yet (it is asked
/// for; an event comes when it is), nothing was sent.
pub fn code(code: &Code<CODE_SEGMENTS>, held: bool, limits: Limits) -> bool {
    let sent = state().kept
        && with(|s| {
            s.code.copy_from(code);
            s.send = Some(held);
            // One that is still there is an earlier code's.
            STOPS.fetch_and(!RELEASE, Ordering::Relaxed);
        })
        .is_some();
    if !sent {
        mail(|m| m.keyed = Some(limits));
        wake();
    }
    sent
}

pub fn release() {
    let waiting = with(|s| match &mut s.send {
        Some(held) => {
            *held = false;
            true
        }
        None => false,
    });
    if waiting != Some(true) {
        STOPS.fetch_or(RELEASE, Ordering::Relaxed);
    }
}

/// Something else needs the output: silence at once.
pub fn interrupt() {
    if on() {
        stop_with(KILL);
        mail(|m| {
            m.keyed = None;
            if matches!(m.opened, Opened::Yes | Opened::Reading) {
                m.opened = Opened::Interrupted;
            }
        });
        #[cfg(feature = "ir")]
        crate::ir::lost();
        changed();
    }
}

/// Longest time a block of [`BLOCK`] frames took to make since the last
/// `jack status`, µs (it has 2,666 at 48 kHz).
static WORST_US: AtomicU32 = AtomicU32::new(0);

/// `jack status` (journey `jack_tools`): the engine, and what the output
/// is set to. Reads only.
pub fn status_reply() {
    let s = state();
    let [_, _, pa, vol] = dac::regs();
    crate::audio::reply(|w| {
        w.s(if ON.load(Ordering::Relaxed) { b"jack on" } else { b"jack off" });
        w.s(b" mode=").u(s.mode as u64).s(b" sounding=").u(u64::from(s.sounding));
        w.s(b" dac=").u(u64::from(vol & 0xFF)).s(b" pa=").u(u64::from(pa >> 12 & 7));
        w.s(b" block_us=").u(u64::from(WORST_US.swap(0, Ordering::Relaxed)));
        w.s(b" underruns=").u(u64::from(crate::audio::UNDERRUNS.load(Ordering::Relaxed)));
        w.s(b" shared=").u(size_of::<Shared>() as u64).s(b" kept=").u(u64::from(s.kept));
        #[cfg(feature = "ir")]
        w.s(b" ir=").u(IR as u64);
    });
}

// ------------------------------------------------------- the card task's side

/// At mount: where `/Peripherals` is.
pub async fn find_dir(vol: &mut Vol) {
    let mut e = DirEntry::new();
    let c = if vol.stat(PROFILE_DIR, &mut e).await.is_ok() && e.is_dir() { e.first_cluster() } else { 0 };
    let l = e.locator();
    DIR[1].store(l.dir, Ordering::Relaxed);
    DIR[2].store(l.index, Ordering::Relaxed);
    DIR[0].store(c, Ordering::Relaxed);
    // Another card has other presets.
    LOADED.store(0, Ordering::Relaxed);
}

/// The user's presets: read once, written when one changes. `buf`: at
/// least [`preset::FILE`] bytes.
async fn presets(vol: &mut Vol, buf: &mut [u8]) {
    let save = mail(|m| m.save.take());
    if LOADED.load(Ordering::Relaxed) != 2 {
        let mut n = 0;
        if let Ok(mut f) = vol.open(PRESET_FILE, OpenMode::Read).await {
            n = vol.read(&mut f, buf).await.unwrap_or(0);
            let _ = vol.close(f).await;
        }
        let s = preset::read(buf.get(..n).unwrap_or(&[]));
        mail(|m| m.slots = s);
        LOADED.store(2, Ordering::Relaxed);
        changed();
    }
    let Some((i, c)) = save else { return };
    let mut s = mail(|m| m.slots);
    if let Some(x) = s.get_mut(usize::from(i)) {
        *x = c;
    }
    let data = preset::write(&s);
    let _ = vol.create_dir(PRESET_DIR).await;
    let ok = match vol.open(PRESET_FILE, OpenMode::Truncate).await {
        Ok(mut f) => {
            let w = vol.write(&mut f, &data).await.is_ok_and(|n| n == data.len());
            vol.close(f).await.is_ok() && w && vol.flush().await.is_ok()
        }
        Err(_) => false,
    };
    // What the card has is what the list shows.
    if ok {
        mail(|m| m.slots = s);
    } else {
        atj2157_hal::log::line(b"jack: presets not written");
    }
    SAVED.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
    changed();
}

fn presets_due() -> bool {
    LOADED.load(Ordering::Relaxed) == 1 || mail(|m| m.save.is_some())
}

/// The radio has the output (it leaves over some 100 ms).
fn radio_on() -> bool {
    !matches!(crate::fm::with(|r| r.info().phase), orpheus_fm::Phase::Off | orpheus_fm::Phase::Failed)
}

/// Something else wants the output or this task.
fn wanted() -> bool {
    crate::audio::ALERT.load(Ordering::Relaxed)
        || !crate::media::PLAY.is_empty()
        || !crate::rec::REQ.is_empty()
        || radio_on()
}

/// Until the UI has stopped looking at the profile. A signal, no timer: this
/// task preempts the one it waits for (02 §3.2 item 7).
async fn quiet() {
    while READING.load(Ordering::SeqCst) {
        READ_DONE.wait().await;
    }
}

/// Written where it lives, the engine apart ([`place_engine`]): the whole
/// `Shared` made on the stack first took a frame of 8.9 KB (`xtask stack`).
#[inline(never)]
fn place(p: *mut Shared) {
    place_engine(p, RATE, Limits::UNMEASURED);
    // SAFETY: `run`'s: aligned, room for a `Shared`, nothing refers to it;
    // every field is written (the engine above).
    unsafe {
        (&raw mut (*p).code).write(Code::empty());
        (&raw mut (*p).send).write(None);
        (&raw mut (*p).last).write(JackState::OFF);
        (&raw mut (*p).buf).write([SILENCE; BLOCK]);
    }
}

/// The card task's own look at [`Shared`], outside the critical section
/// (making a block takes too long for one).
fn own<R>(p: *mut Shared, f: impl FnOnce(&mut Shared) -> R) -> R {
    // SAFETY: `p` is `run`'s, alive until it returns, and this task is the
    // only one that writes to it (`code` apart, which the UI fills inside
    // the critical section). The UI task looks at it inside the critical
    // section or at the profile while READING is set; it is preempted by
    // this task, never the other way round, and the profile does not
    // change while READING is set (`quiet`).
    f(unsafe { &mut *p })
}

#[inline(never)]
fn place_engine(p: *mut Shared, rate: u32, limits: Limits) {
    // SAFETY: as `place`; an engine holds nothing to drop.
    unsafe { (&raw mut (*p).engine).write(Engine::new(rate, limits)) };
}

/// `rec::Cmd::Jack`: the presets, then the mode until it ends.
pub async fn run(vol: &mut Vol, srv: &mut crate::media::Server, arena: &mut [u8]) {
    let pad = arena.as_ptr().align_offset(core::mem::align_of::<Shared>().max(8));
    let Some((mem, spare)) = arena.get_mut(pad..).and_then(|a| a.split_at_mut_checked(size_of::<Shared>()))
    else {
        return;
    };
    const { assert!(MAX_FILE + 1 >= preset::FILE) };
    let Some((buf, rest)) = spare.split_at_mut_checked(MAX_FILE + 1) else { return };
    if presets_due() {
        presets(vol, buf).await;
    }
    if !on() {
        return;
    }
    if !crate::media::PLAY.is_empty() {
        // The music's stop first.
        wake();
        return;
    }
    // The radio leaves the amplifier.
    for _ in 0..100 {
        if !radio_on() {
            break;
        }
        Timer::after_millis(20).await;
    }
    if wanted() {
        interrupt();
        STOPS.store(0, Ordering::Relaxed);
        return;
    }
    let p: *mut Shared = mem.as_mut_ptr().cast();
    place(p);
    STOPS.store(0, Ordering::Relaxed);
    ON.store(true, Ordering::Relaxed);
    SHARED.store(p, Ordering::Release);
    changed();
    crate::CLOCK_FLOOR.fetch_max(1, Ordering::Relaxed);
    let mut out = PcmOut::new();
    dac::set_rate(RATE);
    dac::set_volume(DAC_CODE, DAC_CODE);
    dac::set_pa_gain(dac::PA_GAIN_MUSIC);
    let ramped = mode(vol, srv, p, &mut out, buf, rest).await;
    if ramped {
        // The ring's last samples (the ramp's end) play out.
        out.finish().await;
    } else {
        dac::set_volume(0, 0);
        out.stop();
        quiet().await;
    }
    quiet().await;
    KEEP.store(false, Ordering::Relaxed);
    #[cfg(feature = "ir")]
    crate::ir::end().await;
    critical_section::with(|_| SHARED.store(core::ptr::null_mut(), Ordering::SeqCst));
    ON.store(false, Ordering::Relaxed);
    let v = USER_VOLUME.load(Ordering::Relaxed);
    dac::set_volume(v, v);
    crate::CLOCK_FLOOR.store(0, Ordering::Relaxed);
    changed();
}

/// The arena the mode needs, with room to align its parts.
pub const ARENA: usize = size_of::<Shared>() + MAX_FILE + 1 + 16 + IR;
#[cfg(feature = "ir")]
const IR: usize = size_of::<orpheus_apps::ir::IrState>();
#[cfg(not(feature = "ir"))]
const IR: usize = 0;

/// Render until the mode is over. False: it is to be silent at once.
/// `rest`: the arena behind the mode's own data.
async fn mode(
    vol: &mut Vol,
    srv: &mut crate::media::Server,
    p: *mut Shared,
    out: &mut PcmOut,
    file: &mut [u8],
    #[cfg_attr(not(feature = "ir"), allow(unused_variables))] rest: &mut [u8],
) -> bool {
    let mut then: Option<(Config, Limits)> = None;
    let mut since = 0;
    loop {
        let stops = STOPS.swap(0, Ordering::Relaxed);
        if stops & (KILL | CLOSE) != 0 {
            return false;
        }
        if wanted() || !crate::audio::serve_one(vol, srv, file).await {
            interrupt();
            return false;
        }
        if presets_due() {
            presets(vol, file).await;
        }
        let (generate, open, keyed) = mail(|m| (m.generate.take(), m.open.take(), m.keyed.take()));
        if let Some((f, limits)) = open {
            // Silence first: the ring runs dry while the card is read.
            out.finish().await;
            quiet().await;
            place_engine(p, RATE, limits);
            dac::set_rate(RATE);
            let n = read(vol, f, file).await;
            let opened = if n == 0 {
                Opened::Unreadable
            } else {
                own(p, |s| match s.engine.rig.profile.parse(file.get(..n).unwrap_or(&[]), RATE, &limits) {
                    Ok(()) => {
                        s.engine.open_rig();
                        Opened::Yes
                    }
                    Err(e) => Opened::Wrong(e),
                })
            };
            // Unless it was closed or interrupted meanwhile.
            mail(|m| {
                if m.opened == Opened::Reading {
                    m.opened = opened;
                }
            });
            changed();
        }
        if let Some(limits) = keyed {
            // Asked for again meanwhile: what is being sent goes on.
            if !KEEP.swap(true, Ordering::Relaxed) {
                place_engine(p, RATE, limits);
            }
            changed();
        }
        // Between two codes (the UI stopped the one before it asked).
        #[cfg(feature = "ir")]
        if KEEP.load(Ordering::Relaxed) && crate::ir::due() && own(p, |s| s.engine.mode()) == Mode::Off {
            // Silence first: the ring runs dry while the card is read.
            out.finish().await;
            crate::ir::work(vol, rest).await;
        }
        if let Some((c, limits)) = generate {
            let ready = own(p, |s| {
                let e = &mut s.engine;
                if e.rate() == c.rate && *e.limits() == limits {
                    // The screens check before they ask.
                    let _ = e.generate(&c);
                    true
                } else {
                    e.stop();
                    false
                }
            });
            then = if ready { None } else { Some((c, limits)) };
        }
        if stops & STOP != 0 {
            then = None;
        }
        let t0 = atj2157_hal::time::now_us();
        let more = own(p, |s| {
            let e = &mut s.engine;
            if stops & STOP != 0 {
                e.stop();
            }
            if stops & ALL_OFF != 0 {
                e.all_off();
            }
            if stops & RELEASE != 0 {
                e.release_key();
            }
            if let Some(held) = s.send.take() {
                e.key(&s.code, held);
            }
            while let Ok((i, v)) = OPS.try_receive() {
                // A refusal shows as the control staying as it was.
                if v == PRESS {
                    let _ = e.rig.press(usize::from(i));
                } else {
                    let _ = e.rig.set(usize::from(i), v);
                }
            }
            e.render(&mut s.buf)
        });
        WORST_US.fetch_max((atj2157_hal::time::now_us() - t0) as u32, Ordering::Relaxed);
        for k in 0..BLOCK {
            // SAFETY: `run`'s `Shared`, which lives until this returns; one
            // frame read, no reference kept over the await.
            let f = unsafe { (&raw const (*p).buf).cast::<Frame>().add(k).read() };
            if out.put(u32::from(f[0] as u16) | u32::from(f[1] as u16) << 16) {
                out.half().await;
            }
        }
        since += 1;
        if since >= 4 {
            since = 0;
            let opened = mail(|m| m.opened);
            let new = own(p, |s| {
                let now = JackState { elapsed_s: 0, ..JackState::of(&s.engine, opened) };
                core::mem::replace(&mut s.last, now) != now
            });
            if new {
                changed();
            }
        }
        if !more {
            if let Some((c, limits)) = then.take() {
                out.finish().await;
                quiet().await;
                place_engine(p, c.rate, limits);
                dac::set_rate(c.rate);
                own(p, |s| {
                    let _ = s.engine.generate(&c);
                });
            } else if !KEEP.load(Ordering::Relaxed) && own(p, |s| s.engine.mode()) == Mode::Off && !on_mail()
            {
                return true;
            }
        }
    }
}

/// Mail for the running mode.
fn on_mail() -> bool {
    mail(|m| m.generate.is_some() || m.open.is_some() || m.keyed.is_some())
}

/// The file into `buf` (its first `MAX_FILE + 1` bytes: one more than a
/// profile may have); 0: not read.
async fn read(vol: &mut Vol, f: FileRef, buf: &mut [u8]) -> usize {
    let mut e = DirEntry::new();
    if vol.open_locator(orpheus_fs::Locator { dir: f.dir, index: f.index }, &mut e).await.is_err() {
        return 0;
    }
    let Ok(mut file) = vol.open_entry(&e) else { return 0 };
    let mut n = 0;
    while let Some(b) = buf.get_mut(n..).filter(|b| !b.is_empty()) {
        match vol.read(&mut file, b).await {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return 0,
        }
    }
    n
}
