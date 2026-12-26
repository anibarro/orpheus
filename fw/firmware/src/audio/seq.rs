//! The Sequencer on the player (SEQ-FW, 05 §7.16 "On the player"; feature
//! `seq`): a mode of the card task, like the recorder's and the Jack
//! tools', from the project's opening until it is closed.
//!
//! ```text
//! UI ── requests (`orpheus_apps::seq::desk`) ──► desk ── card
//! UI ◄─ the project, borrowed ([`studio`]) ─►─┐
//!                       player: Studio::render_i16 ─► DSP ─► PCM ring ─► DAC
//! ```
//!
//! **Memory.** The project (35.8 KB), its player (4 KB) and the synth
//! engine (38 KB: this build has no delay line) take the whole pool, the
//! stream ring and the arena ([`Shared`]): no music, no recording and no
//! picture decoding beside it (a picture's file says "busy", as while music
//! plays). Whatever needs the pool ends the mode; the
//! project is saved first ([`run`]). The card's requests, the DSP's pieces
//! and what goes to a file pass through the chorus's delay line (4 KB): a
//! project sends nothing to the chorus (`Engine::chorus_memory`).
//!
//! **Two halves of one task** ([`player`], [`desk`]), polled in turn: the
//! player renders pieces under the load governor, as a MIDI file's are
//! (`super::synth`); the desk does the card's work, one step each time the
//! player has filled the PCM ring ([`Local::room`]). For what needs the
//! engine or the scratch memory for itself (opening, exports) the player is
//! parked, its output stopped.
//!
//! **The screens** read and edit the project where it is. From their first
//! look ([`studio`]) until the UI's loop has done with the event or the
//! picture ([`release`]) this task does not touch it ([`quiet`]): it waits
//! for the UI's signal, never by polling. This task preempts the UI, never
//! the other way round.
//!
//! **When the CPU is late**: `orpheus_synth::load`'s governor raises the
//! clock up to 288 MHz, then drops the reverb, then voices (released ones
//! first, not below two); [`player`] stops the project when even that is
//! twice too slow for five seconds.
//!
//! Which code has a deadline: everything the player calls (`render_piece`,
//! `plan_piece`, `after_piece`, the engine, `orpheus_seq::player`). The
//! files (`orpheus_apps::seq::card`, `orpheus_seq::file`, the MIDI export)
//! run between its pieces and may lie in a bank, as the screens do.

use core::cell::Cell;
use core::future::{Future, poll_fn};
use core::pin::pin;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, Ordering};
use core::task::Poll;

use atj2157_hal::{dac, time};
use critical_section::Mutex;
use embassy_futures::select::select;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::waitqueue::AtomicWaker;
use embassy_time::Timer;
use orpheus_apps::seq::ThinNews;
use orpheus_apps::seq::card::{self, Export, OpenProject, Piece};
use orpheus_apps::seq::desk::{Answer, Desk, Op};
use orpheus_audio::pcm::{Fed, Feeder};
use orpheus_fs::Volume;
use orpheus_power::pace;
use orpheus_seq::export::{MIDI_PIECE, MidiExport, MidiPiece, WavRun};
use orpheus_seq::file::{MAX_FILE, MAX_PIECE, load_into};
use orpheus_seq::{Studio, midi_name, wav_name};
use orpheus_synth::load::{self, Estimate, Governor, Plan};
use orpheus_synth::{Engine, MAX_VOICES};
use yoton_bsp::card::Card;

use super::synth::{RATE_HZ, head_us, pace_rest, synth_floor};
use super::{
    ALERT, Apart, CHAIN, CLICK_AT, CMDS, CODEC_FLOOR, DSP_ON, Out, PLAYING, PcmOut, RATE, Ring,
    SCRATCH_FRAMES, SPARE, alert_tone, click_alone, dsp_clock_floor, effects, full_level, job_piece,
    serve_one, sound_active, sound_change, speech, work_waiting,
};
use crate::media::{self, Server};
use crate::pool;
use crate::rec;

type Vol = Volume<'static, Card>;

/// The data-ready tag that wakes the UI for an answer.
pub const TAG: u16 = 0x103;

/// Frames per render piece at most (2.2 ms at 44.1 kHz).
const BLOCK: usize = 96;
/// Frames rendered after the last note: the tails.
const TAIL: u32 = 2 * RATE_HZ;
/// How long New or Open may wait for the memory, ms.
const START_MS: u64 = 5_000;

/// What lies in the pool while a project is open.
#[repr(C)]
struct Shared {
    eng: Engine,
    studio: Studio,
    gov: Governor,
    pcm: [i16; 2 * BLOCK],
}

/// It fits, a project file fits where the engine is while it is read, and
/// the pool is aligned for it.
const _: () = assert!(size_of::<Shared>() <= pool::BYTES && align_of::<Shared>() <= 8);
const _: () = assert!(size_of::<Engine>() > MAX_FILE);

/// The chorus's line: the desk's half (requests, pieces of a project file),
/// then the player's (the DSP's pieces). Exports have both.
const LINE: usize = 4096;
const DESK: usize = LINE - 2 * 2 * SCRATCH_FRAMES;
const _: () = assert!(DESK >= SPARE && DESK >= MAX_PIECE);
const _: () = assert!(MIDI_PIECE <= LINE);

/// The open project's memory; null: there is none for the screens.
static SHARED: AtomicPtr<Shared> = AtomicPtr::new(core::ptr::null_mut());
/// The UI has looked at the project and not said that it is done.
static HELD: AtomicBool = AtomicBool::new(false);
/// Counts what may be news for the card task ([`touch`]).
static TOUCHED: AtomicU32 = AtomicU32::new(0);
/// The card task, when it waits in the mode.
static WAKER: AtomicWaker = AtomicWaker::new();
/// The operation the UI asks for.
static MAIL: Mutex<Cell<Option<Op>>> = Mutex::new(Cell::new(None));
/// The answers; true: to the UI's operation, false: the project was saved
/// because its memory was needed.
static ANSWERS: Channel<CriticalSectionRawMutex, (Answer, bool), 3> = Channel::new();
/// The export's per cent; [`NONE`]: none runs.
static PROGRESS: AtomicU8 = AtomicU8::new(NONE);
const NONE: u8 = 0xFF;
/// The furthest the load governor went since the project began to sound
/// (`load::Level`), for the screens.
static THINNED: AtomicU8 = AtomicU8::new(0);

/// For `seq status`: the longest render of a piece (µs), the longest wait
/// for the screens (µs), the governor's highest predicted load (per cent),
/// clock step and level (`load::Level`).
static WORST_US: AtomicU32 = AtomicU32::new(0);
static HELD_US: AtomicU32 = AtomicU32::new(0);
static LOAD: AtomicU32 = AtomicU32::new(0);

// ------------------------------------------------------------ the UI's side

/// The open project, for the UI task alone, until [`release`].
fn shared() -> Option<*mut Shared> {
    HELD.store(true, Ordering::SeqCst);
    let p = SHARED.load(Ordering::SeqCst);
    (!p.is_null()).then_some(p)
}

/// The open project. The reference is not kept past the event or the
/// picture it is made for (`release` follows).
pub fn studio() -> Option<&'static Studio> {
    // SAFETY: not null only while the project is in the pool. HELD is set
    // before the pointer is read: from here until `release` the card task,
    // which preempts this one and never the other way round, neither takes
    // the memory away nor touches the studio (`quiet` before each access).
    shared().map(|p| unsafe { &*(&raw const (*p).studio) })
}

/// [`studio`], to edit.
pub fn studio_mut() -> Option<&'static mut Studio> {
    // SAFETY: as `studio`; the UI task has one such reference at a time
    // (`Fw` lends it out by `&mut self`).
    shared().map(|p| unsafe { &mut *(&raw mut (*p).studio) })
}

/// The UI's loop: nothing borrowed from the project is in use any more.
/// Called after each event and each picture, before every wait.
#[inline]
pub fn release() {
    if HELD.load(Ordering::Relaxed) {
        HELD.store(false, Ordering::SeqCst);
        touch();
    }
}

/// News for the card task's mode.
fn touch() {
    TOUCHED.fetch_add(1, Ordering::Relaxed);
    WAKER.wake();
}

/// Has the project a place in the pool now.
fn here() -> bool {
    !SHARED.load(Ordering::Relaxed).is_null()
}

fn mail(f: impl FnOnce(Option<Op>) -> Option<Op>) -> Option<Op> {
    critical_section::with(|cs| {
        let m = MAIL.borrow(cs);
        let was = m.get();
        m.set(f(was));
        was
    })
}

/// The UI's half of the requests (in `services::Fw`).
pub struct Client {
    pub desk: Desk,
    /// The operation under way is still to be sent, or was sent then (ms).
    sent: Option<u64>,
    progress: u8,
    /// What is left out of what plays.
    pub thin: ThinNews,
}

impl Client {
    pub const NEW: Client = Client { desk: Desk::NEW, sent: None, progress: NONE, thin: ThinNews::NEW };

    /// How far an export is, per cent.
    #[must_use]
    pub fn progress(&self) -> Option<u8> {
        (self.progress != NONE).then_some(self.progress)
    }

    /// Every UI loop and after a request: the answers, the next operation.
    /// True: the screens have news.
    #[inline(never)]
    pub fn pump(&mut self, now_ms: u64) -> bool {
        let mut news = false;
        while let Ok((a, asked)) = ANSWERS.try_receive() {
            news = true;
            if asked {
                self.answered(a);
            } else {
                self.desk.saved(a);
            }
        }
        // (An operation refused at once makes room for the next.)
        while self.desk.next_op().is_some() || self.sent.is_none() && self.desk.busy().is_some() {
            let Some(op) = self.desk.busy() else { break };
            match self.send(op, now_ms) {
                Some(a) => {
                    news = true;
                    self.answered(a);
                }
                None => break,
            }
        }
        if let (Some(Op::New | Op::Open(_)), Some(t)) = (self.desk.busy(), self.sent) {
            if now_ms.saturating_sub(t) > START_MS && mail(|_| None).is_some() {
                // Something keeps the memory (a recording being saved).
                self.answered(Answer::Failed);
                news = true;
            } else if !here() && rec::REQ.is_empty() && mail(|m| m).is_some() {
                // Again: the task was busy with something else.
                rec::request(rec::Cmd::Seq);
            }
        }
        let p = PROGRESS.load(Ordering::Relaxed);
        news |= self.thin.set(THINNED.load(Ordering::Relaxed));
        news | (core::mem::replace(&mut self.progress, p) != p)
    }

    fn answered(&mut self, a: Answer) {
        let _ = self.desk.done(a);
        self.sent = None;
    }

    /// `None`: on its way (or, with the queue full, in the next loop).
    fn send(&mut self, op: Op, now_ms: u64) -> Option<Answer> {
        if !crate::state::CARD_READY.load(Ordering::Relaxed) {
            return Some(Answer::Failed);
        }
        if !op.needs_memory() {
            if media::try_request(media::Req::Seq(op)) {
                self.sent = Some(now_ms);
            }
            return None;
        }
        let begins = matches!(op, Op::New | Op::Open(_));
        if !begins && !here() {
            // It is gone (and saved) already.
            return Some(if op == Op::Close { Answer::Done } else { Answer::Failed });
        }
        mail(|_| Some(op));
        self.sent = Some(now_ms);
        if here() {
            touch();
        } else {
            rec::request(rec::Cmd::Seq);
        }
        None
    }
}

/// `seq status` (07 §5.12): the mode, what it cost since the last one.
/// Reads only.
pub fn status_reply() {
    let l = LOAD.swap(0, Ordering::Relaxed);
    super::reply(|w| {
        w.s(if here() { b"seq open" } else { b"seq closed" });
        w.s(b" playing=").u(u64::from(PLAYING.load(Ordering::Relaxed)));
        w.s(b" piece_us=").u(u64::from(WORST_US.swap(0, Ordering::Relaxed)));
        w.s(b" held_us=").u(u64::from(HELD_US.swap(0, Ordering::Relaxed)));
        w.s(b" load=").u(u64::from(l >> 16)).s(b" clk=").u(u64::from(l >> 8 & 0xFF));
        w.s(b" lvl=").u(u64::from(l & 0xFF));
        w.s(b" underruns=").u(u64::from(super::UNDERRUNS.load(Ordering::Relaxed)));
        w.s(b" export=").u(u64::from(PROGRESS.load(Ordering::Relaxed)));
        w.s(b" shared=").u(size_of::<Shared>() as u64).s(b" pool=").u(pool::BYTES as u64);
    });
}

// ------------------------------------------------------- the card task's side

/// `media::Req::Seq`: what needs no project, idle, beside music or in the
/// mode.
pub async fn serve(vol: &mut Vol, op: Op, buf: &mut [u8]) {
    let a = match op {
        Op::Find(after) => match card::find(vol, after, buf).await {
            Some((no, name)) => Answer::Found(no, name),
            None => Answer::Done,
        },
        Op::Delete(no) => done(card::remove(vol, no).await),
        _ => Answer::Failed,
    };
    answer(a, true);
}

fn done(ok: bool) -> Answer {
    if ok { Answer::Done } else { Answer::Failed }
}

fn answer(a: Answer, asked: bool) {
    // Never full: one operation at a time, and one save of the memory's
    // end after it.
    let _ = ANSWERS.try_send((a, asked));
    media::ready(TAG);
}

/// Until the UI has done with the project.
async fn quiet() {
    if !HELD.load(Ordering::SeqCst) {
        return;
    }
    let t0 = super::now32();
    poll_fn(|cx| {
        WAKER.register(cx.waker());
        if HELD.load(Ordering::SeqCst) { Poll::Pending } else { Poll::Ready(()) }
    })
    .await;
    HELD_US.fetch_max(super::now32().wrapping_sub(t0), Ordering::Relaxed);
}

/// The two halves' own state.
struct Local {
    p: *mut Shared,
    /// The player is to stop its output and keep away, and does.
    park: Cell<bool>,
    parked: Cell<bool>,
    /// The output runs.
    sounding: Cell<bool>,
    /// The PCM ring has just been filled: one step of the desk may start.
    turn: Cell<bool>,
    /// The ring is full: the player waits for room in it.
    full: Cell<bool>,
}

/// The desk's code is in a bank (02 §3.7) and the task wakes several times
/// a piece: between the player's waits for the ring the desk is looked at
/// this often only (µs), so that a stop gets through when the ring never
/// fills.
const DESK_US: u32 = 20_000;

impl Local {
    /// Look at the project and the engine (after [`quiet`], with no wait
    /// between the two).
    fn own<R>(&self, f: impl FnOnce(&mut Shared) -> R) -> R {
        // SAFETY: `p` is `run`'s, alive until both halves are dropped. The
        // halves are one task and this returns before either waits; the UI
        // task has let go of the studio (`quiet`) and does not run
        // meanwhile. The chorus's line, which `line` lends beyond this, is
        // read and written by no code of the engine while it is lent.
        f(unsafe { &mut *self.p })
    }

    /// The chorus's line from byte `from` to `to`.
    fn line(&self, from: usize, to: usize) -> &'static mut [u8] {
        self.own(|s| {
            let m = s.eng.chorus_memory();
            let (p, n) = (m.as_mut_ptr(), to.min(m.len()).saturating_sub(from));
            // SAFETY: inside the line, which lies in the pool until `run`
            // ends. The desk takes its half and the player its own; the
            // whole goes to the desk while the player is parked. Each use
            // ends before the same half is taken again.
            unsafe { core::slice::from_raw_parts_mut(p.add(from), n) }
        })
    }

    /// The desk may use the card now: nothing sounds, or the player has just
    /// filled the ring (35–70 ms).
    async fn room(&self) {
        poll_fn(|cx| {
            WAKER.register(cx.waker());
            if self.turn.replace(false) || !self.sounding.get() { Poll::Ready(()) } else { Poll::Pending }
        })
        .await;
    }

    /// The player's output stops; it does not touch the engine any more.
    async fn stop_player(&self) {
        self.park.set(true);
        touch();
        poll_fn(|cx| {
            WAKER.register(cx.waker());
            if self.parked.get() { Poll::Ready(()) } else { Poll::Pending }
        })
        .await;
    }

    fn start_player(&self) {
        self.park.set(false);
        touch();
    }
}

/// The open project, a step at a time beside the player.
impl OpenProject for &Local {
    async fn with<R>(&mut self, f: impl FnOnce(&mut Studio) -> R) -> R {
        self.room().await;
        quiet().await;
        self.own(|s| f(&mut s.studio))
    }
}

/// `rec::Cmd::Seq`: the mode, from the operation in the mail until the
/// project is closed or its memory is needed for something else.
pub async fn run(vol: &mut Vol, srv: &mut Server, ring: &mut Ring, arena: &mut [u8]) {
    if !media::PLAY.is_empty() {
        // The music's stop first; the UI asks again.
        return;
    }
    let first = match mail(|_| None) {
        Some(op @ (Op::New | Op::Open(_))) => op,
        Some(op) => return answer(done(op == Op::Close), true),
        None => return,
    };
    ring.cancel_next();
    ring.shown = None;
    ring.prepared = None;
    let Some(mem) = pool::join(ring.s.lend(), arena) else { return answer(Answer::Failed, true) };
    if mem.len() < size_of::<Shared>() || mem.as_ptr().align_offset(align_of::<Shared>()) != 0 {
        return answer(Answer::Failed, true);
    }
    let l = Local {
        p: mem.as_mut_ptr().cast(),
        park: Cell::new(true),
        parked: Cell::new(false),
        sounding: Cell::new(false),
        turn: Cell::new(false),
        full: Cell::new(false),
    };
    atj2157_hal::log::line(b"seq: open");
    {
        // A poll each: the player's is common code and may not reach a bank
        // (`stack.toml` `bank_free`). Every change the desk waits for is
        // made in a poll of the player just before the desk's turn here, or
        // wakes the task.
        let mut p = pin!(Apart(player(&l)));
        let mut d = pin!(Apart(desk(vol, srv, &l, first)));
        let mut looked = super::now32().wrapping_sub(DESK_US);
        poll_fn(|cx| {
            let _ = p.as_mut().poll(cx);
            let now = super::now32();
            let rendering = l.sounding.get() && !l.full.get() && !l.parked.get();
            if rendering && now.wrapping_sub(looked) < DESK_US {
                return Poll::Pending;
            }
            looked = now;
            d.as_mut().poll(cx)
        })
        .await;
    }
    // The desk leaves with the player parked and the project saved; the
    // screens find none from here on.
    quiet().await;
    SHARED.store(core::ptr::null_mut(), Ordering::SeqCst);
    PROGRESS.store(NONE, Ordering::Relaxed);
    match mail(|m| m.filter(|op| matches!(op, Op::New | Op::Open(_)))) {
        // Those two stay in the mail: the UI asks for the mode again.
        None | Some(Op::New | Op::Open(_)) => {}
        Some(op) => answer(done(op == Op::Close), true),
    }
    media::ready(TAG);
    atj2157_hal::log::line(b"seq: closed");
}

// -- the desk

/// Something else needs the pool or this task: not a request the desk
/// serves.
fn wanted() -> bool {
    !media::PLAY.is_empty()
        || !CMDS.is_empty()
        || rec::REQ.try_peek().is_ok_and(|c| !matches!(c, rec::Cmd::Seq))
}

/// An export under way. (Never moved: a MIDI export is 1 KB, and the desk's
/// frame held six copies of it.)
struct Exporting {
    /// None: written to its end, or given up.
    file: Option<Export>,
    of: Source,
}

#[allow(clippy::large_enum_variant)] // in the task's future, once
enum Source {
    Wav { run: WavRun, begun: bool },
    Midi(MidiExport),
}

/// The card's work of the mode. Returns when the mode is over: the player
/// parked, the project saved.
async fn desk(vol: &mut Vol, srv: &mut Server, l: &Local, first: Op) {
    let mut op = Some(first);
    let mut export: Option<Exporting> = None;
    loop {
        if let Some(o) = op.take().or_else(|| mail(|_| None)) {
            // (The screens do not ask while an export runs.)
            end_export(vol, l, &mut export).await;
            match o {
                Op::New | Op::Open(_) => {
                    let ok = Apart(open(vol, l, o)).await;
                    answer(done(ok), true);
                    if !ok {
                        return;
                    }
                }
                Op::Save => {
                    let a = save(vol, l).await;
                    answer(a, true);
                }
                Op::Export { wav, step_len } => {
                    if !Apart(begin_export(vol, l, wav, step_len, &mut export)).await {
                        l.start_player();
                        answer(Answer::Failed, true);
                    }
                }
                Op::Close => {
                    let a = close(vol, l).await;
                    answer(a, true);
                    return;
                }
                Op::Find(_) | Op::Delete(_) => answer(Answer::Failed, true),
            }
            continue;
        }
        if wanted() {
            break;
        }
        // The mode runs already.
        if matches!(rec::REQ.try_peek(), Ok(rec::Cmd::Seq)) {
            let _ = rec::REQ.try_receive();
        }
        if !media::REQS.is_empty() {
            l.room().await;
            let go_on = serve_one(vol, srv, l.line(0, DESK)).await;
            // (A click, an effect or an alert for the player.)
            touch();
            if !go_on {
                break;
            }
            continue;
        }
        if srv.games_pending() {
            l.room().await;
            Apart(srv.games_step(vol)).await;
            continue;
        }
        if srv.has_job() {
            l.room().await;
            job_piece(vol, srv, l.line(0, DESK), true).await;
            continue;
        }
        if crate::books::wants() {
            // A book opened while a project is: as beside a decoder.
            l.room().await;
            Apart(crate::books::chore(vol, l.line(0, DESK))).await;
            // WAITS: rest
            Timer::after_micros(2_000).await;
            continue;
        }
        if crate::drain::due() {
            l.room().await;
            Apart(super::drain_flush(vol, l.line(0, DESK))).await;
        }
        if crate::sensor::card_due() {
            l.room().await;
            Apart(super::sensor_flush(vol, l.line(0, DESK), false)).await;
        }
        if let Some(x) = &mut export {
            if let Err(ok) = Apart(export_piece(vol, l, x)).await {
                export = None;
                export_over(l).await;
                answer(done(ok), true);
            }
            continue;
        }
        news().await;
    }
    end_export(vol, l, &mut export).await;
    let a = close(vol, l).await;
    if a != Answer::Done {
        answer(a, false);
    }
}

/// Wait for mail, a request, or whoever wants the pool.
async fn news() {
    let seen = TOUCHED.load(Ordering::Relaxed);
    poll_fn(|cx| {
        WAKER.register(cx.waker());
        let mut any = TOUCHED.load(Ordering::Relaxed) != seen || mail(|m| m).is_some();
        any |= media::REQS.poll_ready_to_receive(cx).is_ready();
        any |= media::PLAY.poll_ready_to_receive(cx).is_ready();
        any |= rec::REQ.poll_ready_to_receive(cx).is_ready();
        any |= CMDS.poll_ready_to_receive(cx).is_ready();
        if any { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
}

/// The project's memory made, and project file `no` read into it. The open
/// one is saved first. The player starts when it is there; false: the mode
/// is over.
async fn open(vol: &mut Vol, l: &Local, op: Op) -> bool {
    if here() {
        let a = close(vol, l).await;
        if a != Answer::Done {
            answer(a, false);
        }
        quiet().await;
        SHARED.store(core::ptr::null_mut(), Ordering::SeqCst);
    }
    place(l.p);
    if let Op::Open(no) = op {
        let n = {
            // SAFETY: the engine's bytes, before the engine is made: nobody
            // refers to them (the player is parked, SHARED is null).
            let buf = unsafe {
                core::slice::from_raw_parts_mut((&raw mut (*l.p).eng).cast::<u8>(), size_of::<Engine>())
            };
            // One more than a project has: a longer file is none.
            card::read(vol, no, &mut buf[..=MAX_FILE]).await
        };
        if !load(l.p, no, n) {
            return false;
        }
    }
    make_engine(l.p);
    SHARED.store(l.p, Ordering::SeqCst);
    l.start_player();
    true
}

/// An empty project and its player, in place (none of it passes through the
/// stack).
#[inline(never)]
fn place(p: *mut Shared) {
    // SAFETY: `run`'s memory: aligned, large enough, nobody refers to it.
    // All bytes zero is a valid project, player and governor
    // (`bytemuck::Zeroable`); the studio's two other fields are written
    // before a reference is made.
    unsafe {
        p.cast::<u8>().write_bytes(0, size_of::<Shared>());
        (&raw mut (*p).studio.open).write(None);
        (&raw mut (*p).studio.saved_rev).write(0);
        (*(&raw mut (*p).studio)).init(RATE_HZ);
    }
}

/// The file's `n` bytes, where the engine will be, into the project.
#[inline(never)]
fn load(p: *mut Shared, no: u8, n: usize) -> bool {
    // SAFETY: as in `open`; the studio is another field.
    let (d, st) = unsafe {
        let d = core::slice::from_raw_parts((&raw const (*p).eng).cast::<u8>(), n.min(size_of::<Engine>()));
        (d, &mut *(&raw mut (*p).studio))
    };
    if load_into(&mut st.project, d).is_err() {
        return false;
    }
    st.open = Some(no);
    st.saved_rev = st.project.rev();
    true
}

/// A new engine, in place, and the player told that it is new.
#[inline(never)]
fn make_engine(p: *mut Shared) {
    // SAFETY: the player is parked and nothing borrows the line; all bytes
    // zero is a valid engine (`Zeroable`).
    unsafe {
        let e = &raw mut (*p).eng;
        e.cast::<u8>().write_bytes(0, size_of::<Engine>());
        (*e).init(RATE_HZ, 1);
        let _ = (*e).chorus_memory();
        (*(&raw mut (*p).studio.seq)).engine_new();
    }
}

/// Save the project as it is now.
async fn save(vol: &mut Vol, l: &Local) -> Answer {
    match Apart(card::save(vol, &mut { l }, l.line(0, DESK))).await {
        Some((no, name)) => Answer::Saved(no, name),
        None => Answer::Failed,
    }
}

/// The project stops and is saved if it changed. The player is parked.
async fn close(vol: &mut Vol, l: &Local) -> Answer {
    l.stop_player().await;
    quiet().await;
    let dirty = l.own(|s| {
        s.studio.seq.stop();
        s.studio.dirty()
    });
    if dirty { save(vol, l).await } else { Answer::Done }
}

/// Begin an export: the project saved if it has no file yet, the player
/// parked, the engine new.
async fn begin_export(
    vol: &mut Vol,
    l: &Local,
    wav: bool,
    step_len: orpheus_seq::StepLen,
    to: &mut Option<Exporting>,
) -> bool {
    if { l }.with(|st| st.open).await.is_none() {
        let a = save(vol, l).await;
        answer(a, false);
    }
    let Some(no) = { l }.with(|st| st.open).await else { return false };
    l.stop_player().await;
    let Some(file) = Export::begin(vol, if wav { wav_name(no) } else { midi_name(no) }).await else {
        return false;
    };
    quiet().await;
    make_engine(l.p);
    l.own(|s| {
        let st = &mut s.studio;
        let of = if wav {
            Source::Wav { run: WavRun::start(&mut st.seq, &st.project, RATE_HZ, step_len), begun: false }
        } else {
            Source::Midi(MidiExport::new(&st.project, step_len))
        };
        *to = Some(Exporting { file: Some(file), of });
    });
    // As a MIDI file's playing (04 §9); no more: it may take its time.
    CODEC_FLOOR.store(2, Ordering::Relaxed);
    dsp_clock_floor(false);
    PROGRESS.store(0, Ordering::Relaxed);
    media::ready(TAG);
    true
}

/// The export's next piece, rendered with rests for the UI and written.
/// `Err`: it is over; true: the file is there.
async fn export_piece(vol: &mut Vol, l: &Local, x: &mut Exporting) -> Result<(), bool> {
    let buf = l.line(0, LINE);
    let piece = match &mut x.of {
        Source::Wav { run, begun } => {
            let mut n = 0;
            if !core::mem::replace(begun, true) {
                let h = run.header();
                buf[..h.len()].copy_from_slice(&h);
                n = h.len();
            }
            let mut since = time::now_us();
            loop {
                quiet().await;
                if stopped(l, |st| run.disturbed(&st.seq, &st.project)) {
                    break Piece::Stop;
                }
                let k = export_frames(l, run, &mut buf[n..]);
                n += k;
                if k == 0 || n == buf.len() {
                    break if n == 0 { Piece::End } else { Piece::Bytes(&buf[..n]) };
                }
                let now = time::now_us();
                if now - since >= 4_000 {
                    // WAITS: rest
                    Timer::after_micros(u64::from(orpheus_audio::chore::rest_us((now - since) as u32))).await;
                    since = time::now_us();
                }
            }
        }
        Source::Midi(m) => {
            quiet().await;
            if stopped(l, |st| m.disturbed(&st.seq, &st.project)) {
                Piece::Stop
            } else {
                match l.own(|s| m.next(&s.studio.project, &mut s.studio.seq, buf)) {
                    Ok(MidiPiece::Append(n)) => Piece::Bytes(&buf[..n]),
                    Ok(MidiPiece::Patch(at, d)) => Piece::Patch(at, d),
                    Ok(MidiPiece::Done) => Piece::End,
                    Err(_) => Piece::Stop,
                }
            }
        }
    };
    // WAITS: rest
    Timer::after_micros(2_000).await;
    let Some(file) = x.file.take() else { return Err(false) };
    x.file = Some(file.put(vol, piece).await?);
    let (at, of) = match &x.of {
        Source::Wav { run, .. } => (run.done_frames(), run.total_frames()),
        Source::Midi(m) => {
            let (at, of) = m.progress();
            (u64::from(at), u64::from(of))
        }
    };
    let pct = (at * 100 / of.max(1)).min(100) as u8;
    if PROGRESS.swap(pct, Ordering::Relaxed) != pct {
        media::ready(TAG);
    }
    Ok(())
}

/// The export is to end without a file: the screens played, stopped or
/// edited the project, or an alert is to sound.
fn stopped(l: &Local, disturbed: impl FnOnce(&Studio) -> bool) -> bool {
    ALERT.load(Ordering::Relaxed) || l.own(|s| disturbed(&s.studio))
}

/// Up to [`BLOCK`] frames of the export into `to`; the bytes written.
#[inline(never)]
fn export_frames(l: &Local, run: &mut WavRun, to: &mut [u8]) -> usize {
    l.own(|s| {
        let want = (to.len() / 4).min(BLOCK);
        let n = run.render(&mut s.studio.seq, &s.studio.project, &mut s.eng, &mut s.pcm[..2 * want]);
        for (b, v) in to.chunks_exact_mut(2).zip(&s.pcm[..2 * n]) {
            b.copy_from_slice(&v.to_le_bytes());
        }
        4 * n
    })
}

/// An export, if there is one, ended from outside: no file, and the answer.
async fn end_export(vol: &mut Vol, l: &Local, export: &mut Option<Exporting>) {
    let Some(x) = export else { return };
    let file = x.file.take();
    *export = None;
    if let Some(file) = file {
        let _ = file.put(vol, Piece::Stop).await;
    }
    export_over(l).await;
    answer(Answer::Failed, true);
}

/// The player has the project again, stopped.
async fn export_over(l: &Local) {
    quiet().await;
    PROGRESS.store(NONE, Ordering::Relaxed);
    l.own(|s| s.studio.seq.init(RATE_HZ));
    make_engine(l.p);
    CODEC_FLOOR.store(0, Ordering::Relaxed);
    dsp_clock_floor(false);
    l.start_player();
}

// -- the player

/// The project into the PCM ring while it plays or its notes sound; between
/// that, what the idle loop sounds (an alert, speech, the key click, a
/// game's effects). Never returns; dropped by [`run`] when it is parked.
async fn player(l: &Local) {
    let mut out = PcmOut::new();
    let mut tail = 0u32;
    let mut on = false;
    let (mut rested, mut deferred) = (time::now_us(), 0u32);
    let mut sound_gen = 0;
    loop {
        let seen = TOUCHED.load(Ordering::Relaxed);
        let park = l.park.get();
        if park || ALERT.load(Ordering::Relaxed) {
            tail = 0;
            if on {
                out.hush().await;
                output_off(l);
                on = false;
            }
            if here() && !park {
                quiet().await;
                l.own(|s| s.studio.seq.stop());
            }
        } else {
            quiet().await;
            // (`park` may have been set meanwhile.)
            if !l.park.get() && l.own(busy) {
                tail = TAIL;
            }
        }
        l.parked.set(l.park.get());
        if l.parked.get() || tail == 0 {
            if on {
                out.finish().await;
                output_off(l);
                on = false;
                continue;
            }
            if l.parked.get() {
                WAKER.wake();
            } else {
                Apart(silent(&mut out)).await;
            }
            let _ = select(
                poll_fn(|cx| {
                    WAKER.register(cx.waker());
                    if TOUCHED.load(Ordering::Relaxed) == seen { Poll::Pending } else { Poll::Ready(()) }
                }),
                speech::wait(),
            )
            .await;
            continue;
        }
        // SAFETY: initialised at the start of the audio task, whose this is.
        let chain = unsafe { (*(&raw mut CHAIN)).assume_init_mut() };
        if !on {
            if !output_on(l, chain) {
                tail = 0;
                quiet().await;
                l.own(|s| s.studio.seq.stop());
                continue;
            }
            on = true;
            sound_gen = media::SOUND_GEN.load(Ordering::Acquire);
            (rested, deferred) = (time::now_us(), 0);
        }
        let g = media::SOUND_GEN.load(Ordering::Acquire);
        if core::mem::replace(&mut sound_gen, g) != g {
            sound_change(chain);
        }
        let head = head_us(&mut out);
        let (plan, e) = l.own(|s| plan_piece(s, head));
        Apart(pace_rest(&mut rested, &mut deferred, plan.us, plan.frames.min(BLOCK as u32), head)).await;
        quiet().await;
        if l.park.get() {
            continue;
        }
        let n = l.own(|s| {
            let n = (plan.frames as usize).clamp(1, BLOCK);
            let (dt, pg) = render_piece(s, n);
            if after_piece(s, &plan, &e, n, dt, pg) {
                atj2157_hal::log::line(b"seq: stopped, too slow for this player");
                s.studio.seq.stop();
            }
            n
        });
        tail = tail.saturating_sub(n as u32);
        // SAFETY: a field of its own, the player's alone (an export uses it
        // while this half is parked), alive as `own` says.
        let pcm = unsafe { &*(&raw const (*l.p).pcm) };
        let sc = words(l.line(DESK, LINE));
        let dsp = DSP_ON.load(Ordering::Relaxed);
        let mut frames = 0;
        let mut feed = Feeder::new();
        while feed.run(
            &pcm[..2 * n],
            sc,
            2,
            &mut Out { out: &mut out, chain: &mut *chain, dsp, stereo: true, frames: &mut frames },
        ) == Fed::Wait
        {
            // The ring is full: the desk's turn.
            l.turn.set(true);
            l.full.set(true);
            WAKER.wake();
            let w0 = time::now_us();
            out.half().await;
            l.turn.set(false);
            l.full.set(false);
            let w1 = time::now_us();
            if w1 - w0 >= u64::from(pace::REST_US) {
                (rested, deferred) = (w1, 0);
            }
        }
    }
}

/// The scratch line as samples.
fn words(m: &mut [u8]) -> &mut [i16] {
    let (_, w, _) = bytemuck::pod_align_to_mut::<u8, i16>(m);
    let n = w.len().min(2 * SCRATCH_FRAMES);
    &mut w[..n]
}

/// The project sounds, or is about to. The radio has the output for itself:
/// it stops the playing (06 §2.7).
fn busy(s: &mut Shared) -> bool {
    let radio =
        !matches!(crate::fm::with(|r| r.info().phase), orpheus_fm::Phase::Off | orpheus_fm::Phase::Failed);
    if radio {
        s.studio.seq.stop();
    }
    !radio && s.studio.seq.busy()
}

/// The DAC, the DSP chain, the clock and the governor for the project.
#[inline(never)]
fn output_on(l: &Local, chain: &mut orpheus_dsp::Chain) -> bool {
    speech::end_alone();
    let Ok(rate) = chain.set_format(orpheus_dsp::Format {
        rate: RATE_HZ,
        channels: 2,
        kind: orpheus_audio::SampleKind::I16,
        bits: 16,
    }) else {
        return false;
    };
    media::apply_sound(chain);
    full_level(chain);
    dac::set_rate(rate);
    RATE.store(rate, Ordering::Relaxed);
    CODEC_FLOOR.store(2, Ordering::Relaxed);
    dsp_clock_floor(sound_active());
    l.own(|s| s.gov = Governor::new(MAX_VOICES as u8, atj2157_hal::clock::current().hz(), RATE_HZ));
    THINNED.store(0, Ordering::Relaxed);
    super::PAUSED.store(false, Ordering::Relaxed);
    PLAYING.store(true, Ordering::Relaxed);
    l.sounding.set(true);
    true
}

fn output_off(l: &Local) {
    l.sounding.set(false);
    PLAYING.store(false, Ordering::Relaxed);
    CODEC_FLOOR.store(0, Ordering::Relaxed);
    dsp_clock_floor(false);
    WAKER.wake();
}

/// Nothing of the project sounds: what the idle loop would sound.
async fn silent(out: &mut PcmOut) {
    if ALERT.load(Ordering::Relaxed) && !work_waiting() {
        speech::end_alone();
        alert_tone(out).await;
    }
    speech::alone();
    if CLICK_AT.load(Ordering::Relaxed) != u32::MAX {
        if speech::alone_running() {
            CLICK_AT.store(u32::MAX, Ordering::Relaxed);
        } else {
            click_alone(out).await;
        }
    }
    if effects::waiting() {
        effects::alone(out).await;
    }
}

/// Before a piece: the load governor's plan applied to the engine
/// (`super::synth::plan_piece`, for the project's engine).
#[inline(never)]
fn plan_piece(s: &mut Shared, head: u32) -> (Plan, Estimate) {
    let step = s.gov.clock();
    s.gov.set_clock(atj2157_hal::clock::current().hz(), RATE_HZ);
    s.gov.set_head(head);
    let e = s.eng.estimate(&load::PLAYER);
    let plan = s.gov.plan(&e);
    if plan.clock != step {
        synth_floor(plan.clock);
    }
    s.eng.set_fx_enabled(plan.fx);
    s.eng.set_voice_limit(usize::from(plan.limit));
    if let Some(k) = plan.keep {
        s.eng.shed(usize::from(k));
    }
    (plan, e)
}

/// Render `n` frames: µs, and µs of them in the pager's line loads.
#[inline(never)]
fn render_piece(s: &mut Shared, n: usize) -> (u32, u32) {
    let (t0, p0) = (super::now32(), atj2157_hal::pager::LOAD_US.load(Ordering::Relaxed));
    s.studio.render_i16(&mut s.eng, &mut s.pcm[..2 * n]);
    let dt = super::now32().wrapping_sub(t0);
    WORST_US.fetch_max(dt, Ordering::Relaxed);
    (dt, atj2157_hal::pager::LOAD_US.load(Ordering::Relaxed).wrapping_sub(p0))
}

/// After it: the governor's measurement. True: nothing can play.
#[inline(never)]
fn after_piece(s: &mut Shared, plan: &Plan, e: &Estimate, n: usize, dt: u32, pg: u32) -> bool {
    let mhz = atj2157_hal::clock::current().hz() / 1_000_000;
    let after = s.eng.estimate(&load::PLAYER).total();
    s.gov.measured(e, after, n as u32, dt.saturating_mul(mhz), pg.min(dt).saturating_mul(mhz));
    let load = s.gov.load() * 100 / s.gov.rt().max(1);
    let level = s.gov.level() as u8;
    LOAD.fetch_max(load << 16 | u32::from(plan.clock) << 8 | u32::from(level), Ordering::Relaxed);
    if level > THINNED.load(Ordering::Relaxed) {
        THINNED.store(level, Ordering::Relaxed);
        media::ready(TAG);
    }
    s.gov.give_up()
}
