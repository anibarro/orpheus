//! The recording mode with Speex, pre-record, reserved room and the monitor
//! (AU-13c, 04 §5.2; feature `voice-rec`). It does what the mode in
//! `rec.rs` does, with these differences:
//!
//! * **Memory**: the stream ring beside the arena belongs to it as well
//!   (≈ 80 KiB less the music library's state), cut up for the settings
//!   ([`Mode::prepare`]): with pre-record the capture ring is 8 KiB and the
//!   queue takes 16–49 KB; the write-behind ring gets the rest.
//! * **Pre-record**: armed, the capture goes through the processing into the
//!   queue ([`Kept`]) and never stops from there on: not while the file is
//!   created ([`during`]), nor while one file is closed and the next made.
//! * **Deadlines**: a half of the capture ring lasts 43 ms (48 kHz) to
//!   128 ms (16 kHz) with pre-record, twice that without, and must be taken
//!   before the next one is full. `Session::feed` encodes at most 1.5 times
//!   what came (Speex; the others 4 times) and leaves the rest in the queue.
//!   A capture lapped all the same is counted as lost.
//!
//! Not tried on a player.

use super::{
    CAP_BYTES, Capture, Cmd, MAX_WAIT_MS, REQ, Sub, TEST_DIR, Turn, Vol, WRITER, create, end_of, fs_time,
    input_of, looked_at_lately, monitor, now_ms, publish, publish_kind, publish_levels, saved_reply,
    set_ended, set_name, set_phase, shared, width,
};
use core::cell::RefCell;
use core::sync::atomic::Ordering::Relaxed;

use atj2157_hal::adc::{self, Width};
use embassy_futures::join::join;
use embassy_futures::select::{Either, Either3, select, select3};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::Timer;
use orpheus_apps::services::{RecEnd, RecPhase, RecSettings};
use orpheus_fs::{DirEntry, File};
use orpheus_rec::chain::Chain;
use orpheus_rec::encoder::{BUF_SAMPLES, MAX_BLOCK_BYTES, MAX_FRAMES, MAX_HEADER};
use orpheus_rec::name::{self, Path};
use orpheus_rec::preroll::{PreRoll, bytes_for, keep_samples};
use orpheus_rec::reserve::Reserve;
use orpheus_rec::session::{Config, FILE_MAX, Session, State, StopReason};
use orpheus_rec::{Format, Source};

use crate::audio::reply;

type Bytes = &'static mut [u8];
type Sess = Session<&'static mut [i16], Bytes>;

/// The file is closed as far as the queue goes.
static CLOSED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Samples encoded between two card writes at the end.
const CLOSING: usize = 640;

/// What the pieces of the memory depend on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    source: Source,
    rate: u32,
    speex: bool,
    pre: bool,
}

fn key(s: &RecSettings) -> Key {
    Key {
        source: s.source,
        rate: s.params.rate,
        speex: s.params.format == Format::Speex,
        pre: s.pre && s.params.channels == 1 && width() == Width::Bits16,
    }
}

/// The running capture, its processing, and what it keeps.
struct Kept {
    cap: Capture,
    chain: Chain,
    pre: Option<PreRoll<Bytes>>,
}

/// Byte offsets of the pieces.
#[derive(Clone, Copy, Default)]
struct Plan {
    cap: usize,
    cap_len: usize,
    enc: usize,
    enc_len: usize,
    scratch: usize,
    session: usize,
    queue: usize,
    queue_len: usize,
    wb: usize,
    wb_len: usize,
}

fn plan(base: *mut u8, len: usize, k: Key) -> Option<Plan> {
    let align = |o: usize, a: usize| (o + a - 1) & !(a - 1);
    let cap = base.align_offset(4);
    let cap_len = if k.pre { CAP_BYTES / 2 } else { CAP_BYTES };
    let enc = cap + cap_len;
    let enc_len = if k.speex { BUF_SAMPLES } else { MAX_FRAMES * 2 };
    let scratch = enc + enc_len * 2;
    let slot = core::mem::align_of::<Sess>().max(8);
    // (`cap` is 4-aligned; the slot is aligned as an address.)
    let session = align(base as usize + scratch + MAX_BLOCK_BYTES, slot) - base as usize;
    let queue = align(session + core::mem::size_of::<Sess>() - cap, 4) + cap;
    let queue_len = if k.pre { bytes_for(k.rate) } else { 0 };
    let wb = align(queue + queue_len - cap, 4) + cap;
    let wb_len = len.checked_sub(wb)? / 512 * 512;
    (wb_len >= 8 * 1024).then_some(Plan {
        cap,
        cap_len,
        enc,
        enc_len,
        scratch,
        session,
        queue,
        queue_len,
        wb,
        wb_len,
    })
}

/// The mode's memory and what goes on between two recordings.
struct Mode {
    base: *mut u8,
    len: usize,
    key: Option<Key>,
    plan: Plan,
    kept: Option<Kept>,
}

/// Run `f`; meanwhile what is captured is kept.
async fn during<T>(kept: &mut Option<Kept>, f: impl Future<Output = T>) -> T {
    let Some(k) = kept.as_mut() else { return f.await };
    let hold = async {
        loop {
            k.hear().await;
        }
    };
    match select(f, hold).await {
        Either::First(x) => x,
        Either::Second(never) => never,
    }
}

impl Kept {
    /// The next captured half through the processing into the queue.
    async fn hear(&mut self) {
        let rate_keep = self.keep();
        let (half, lost) = self.cap.next_heard().await;
        self.chain.process(half);
        if let Some(p) = &mut self.pre {
            if lost > 0 {
                // Not one piece any more.
                p.clear();
            }
            p.hold(half, rate_keep);
        }
    }

    fn keep(&self) -> usize {
        keep_samples(shared().rate.load(Relaxed))
    }
}

/// The monitor follows its setting (the microphone, 16-bit capture).
fn follow(cap: &Capture, s: &RecSettings) {
    if !s.monitor {
        monitor::reset();
    } else if s.source == Source::Mic && !cap.w32 {
        monitor::start(cap.ring, cap.bytes / 2, s.params.rate);
    }
}

impl Mode {
    /// The memory cut up for `s`, a capture for other settings stopped.
    /// `false`: too small.
    fn prepare(&mut self, s: &RecSettings) -> bool {
        let k = key(s);
        if self.key == Some(k) {
            return true;
        }
        self.stop();
        self.key = None;
        let Some(p) = plan(self.base, self.len, k) else {
            reply(|w| {
                w.s(b"rec: no room");
            });
            return false;
        };
        (self.key, self.plan) = (Some(k), p);
        true
    }

    /// Stop the capture between recordings.
    fn stop(&mut self) {
        if let Some(k) = self.kept.take() {
            k.cap.stop();
        }
    }

    async fn capture(&self, s: &RecSettings) -> Capture {
        // SAFETY: inside the mode's memory (`plan`); one capture at a time.
        Capture::start_in(s, unsafe { self.base.add(self.plan.cap) }, self.plan.cap_len).await
    }

    /// The capture that runs before a recording, started if none does.
    async fn listen(&mut self, s: &RecSettings) {
        publish_kind(s);
        if self.kept.is_none() {
            let cap = self.capture(s).await;
            let pre = self.key.is_some_and(|k| k.pre).then(|| {
                // SAFETY: the queue's piece of the mode's memory, which only
                // the one `Kept` (or the session it goes through) holds.
                PreRoll::new(unsafe {
                    core::slice::from_raw_parts_mut(self.base.add(self.plan.queue), self.plan.queue_len)
                })
            });
            let chain = Chain::new(s.chain, s.params.rate, s.params.channels);
            self.kept = Some(Kept { cap, chain, pre });
        }
        if let Some(k) = &mut self.kept {
            k.chain.set_config(s.chain);
            follow(&k.cap, s);
        }
    }

    /// Meters (and the queue), until a request that is not for them
    /// (returned).
    async fn meter(&mut self, mut s: RecSettings) -> Cmd {
        if !self.prepare(&s) {
            return Cmd::Disarm;
        }
        self.listen(&s).await;
        set_phase(RecPhase::Armed);
        loop {
            let Some(k) = self.kept.as_mut() else { return Cmd::Disarm };
            match select3(k.hear(), REQ.receive(), Timer::after_millis(500)).await {
                Either3::First(()) => publish_levels(&k.chain.levels()),
                Either3::Second(Cmd::Arm(n)) if Some(key(&n)) == self.key => {
                    s = n;
                    k.chain.set_config(s.chain);
                    publish_kind(&s);
                    follow(&k.cap, &s);
                }
                Either3::Second(Cmd::Gain(g)) => k.cap.set_offset(input_of(s.source), g),
                Either3::Second(c @ (Cmd::Arm(_) | Cmd::Start { .. } | Cmd::Disarm)) => return c,
                #[cfg(feature = "usb-audio")]
                Either3::Second(Cmd::SoundCard) => return Cmd::SoundCard,
                Either3::Second(_) | Either3::Third(()) => {}
            }
            if !looked_at_lately() {
                return Cmd::Disarm;
            }
        }
    }

    /// One recording, from the first file's creation to the last one's close.
    /// Returns the next request that is not about it (if one came).
    async fn record(
        &mut self,
        vol: &mut Vol,
        s: RecSettings,
        fm_khz: u32,
        dev: Option<(u32, Option<Sub>)>,
    ) -> Option<Cmd> {
        if !self.prepare(&s) {
            set_ended(RecEnd::NoCard);
            return None;
        }
        let queued = self.key.is_some_and(|k| k.pre);
        if queued {
            self.listen(&s).await;
        } else {
            self.stop();
        }
        let Some((mut file, mut path, card_free)) = during(&mut self.kept, open(vol, &s, fm_khz, dev)).await
        else {
            vol.set_write_prefix(Some("/.orpheus"));
            set_ended(RecEnd::NoCard);
            reply(|w| {
                w.s(b"rec: cannot create the file");
            });
            return None;
        };
        set_name(path.as_str());
        let p = self.plan;
        let chunk = if p.wb_len >= 32 * 1024 { 8 * 1024 } else { 4 * 1024 };
        let cfg = Config {
            params: s.params,
            chain: s.chain,
            limit_ms: dev.and_then(|(secs, _)| (secs > 0).then_some(u64::from(secs) * 1000)),
            split_ms: (s.split_min > 0).then_some(u64::from(s.split_min) * 60_000),
            file_max: FILE_MAX,
            ring_bytes: p.wb_len,
            chunk,
            max_wait_ms: MAX_WAIT_MS,
        };
        let mut running = None;
        // SAFETY: disjoint, aligned pieces of the mode's memory (`plan`),
        // written here, used only by this call and never dropped (they hold
        // no resources); 'static as the pool is a static and they are gone
        // before `run` returns.
        let ss: &mut Sess = unsafe {
            let enc = core::slice::from_raw_parts_mut(self.base.add(p.enc).cast::<i16>(), p.enc_len);
            let scratch = core::slice::from_raw_parts_mut(self.base.add(p.scratch), MAX_BLOCK_BYTES);
            let slot = self.base.add(p.session).cast::<Sess>();
            let new = Session::new(cfg, card_free, now_ms(), enc, scratch);
            match self.kept.take() {
                Some(Kept { cap, chain, pre: Some(pre) }) => {
                    running = Some(cap);
                    slot.write(new.with_pre(pre, chain));
                }
                _ => slot.write(new),
            }
            &mut *slot
        };
        // SAFETY: the write-behind ring's piece of the mode's memory.
        let wb = unsafe { self.base.add(p.wb) };
        let put = move |at: usize, bytes: &[u8]| {
            // SAFETY: `at..at + len` is a free region of the write-behind
            // ring (`WriteBehind::put_at`), never the one a card write is
            // reading.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), wb.add(at), bytes.len()) };
        };
        ss.begin(now_ms(), &mut { put });
        shared().ended.store(0, Relaxed);
        let bps = s.params.bytes_per_second();
        publish_kind(&s);
        shared().fm_khz.store(if s.source == Source::Fm { fm_khz } else { 0 }, Relaxed);
        let f = shared().flags.load(Relaxed);
        shared().flags.store((f & !4) | (u8::from(dev.is_some()) << 2), Relaxed);
        publish(ss, bps);
        reply(|w| {
            w.s(b"rec started ").s(path.as_str().as_bytes());
        });
        super::hold_clock(&s);
        CLOSED.reset();
        let cell = RefCell::new(ss);
        let mut pending: Option<Cmd> = None;
        let mut why = StopReason::User;
        let mode = &*self;
        let capture = async {
            let mut put = put;
            let mut cap = match running {
                Some(c) => c,
                None => mode.capture(&s).await,
            };
            follow(&cap, &s);
            let frames_per_half = cap.frames_per_half() as u64;
            let mut share = orpheus_power::pace::Capture::new(crate::audio::now32());
            loop {
                let t0 = crate::audio::now32();
                let got = select(cap.next_heard(), REQ.receive()).await;
                share.took(t0, crate::audio::now32(), atj2157_hal::wake::thread_asleep());
                match got {
                    Either::First((half, lost)) => {
                        let mut ss = cell.borrow_mut();
                        if lost > 0 {
                            ss.lost(lost.min(frames_per_half * 8));
                        }
                        ss.feed(half, now_ms(), &mut put);
                        publish(&ss, bps);
                        if let Some(r) = ss.due_stop() {
                            why = r;
                            ss.finish(r, now_ms(), &mut put);
                            break;
                        }
                    }
                    Either::Second(c) => {
                        let mut ss = cell.borrow_mut();
                        match c {
                            Cmd::Pause => ss.pause(),
                            Cmd::Resume => ss.resume(),
                            Cmd::Mark => ss.mark(),
                            Cmd::Gain(g) => cap.set_offset(input_of(s.source), g),
                            Cmd::Arm(n) => {
                                ss.set_chain(n.chain);
                                follow(&cap, &RecSettings { monitor: n.monitor, ..s });
                            }
                            Cmd::Start { .. } | Cmd::Tape(..) => {}
                            // Its UI side asks again while it has mail.
                            #[cfg(feature = "seq")]
                            Cmd::Seq => {}
                            #[cfg(feature = "jack")]
                            Cmd::Jack => {}
                            #[cfg(feature = "usb-audio")]
                            Cmd::SoundCard => {
                                pending = Some(c);
                                ss.finish(StopReason::User, now_ms(), &mut put);
                                break;
                            }
                            Cmd::Stop | Cmd::Disarm => {
                                if matches!(c, Cmd::Disarm) {
                                    pending = Some(Cmd::Disarm);
                                }
                                ss.finish(StopReason::User, now_ms(), &mut put);
                                break;
                            }
                        }
                        publish(&ss, bps);
                    }
                }
                WRITER.signal(());
                super::turn(&mut share).await;
            }
            WRITER.signal(());
            if !queued {
                cap.stop();
                return None;
            }
            // On into the next file's queue while this one is closed.
            while let Either::First((half, _)) = select(cap.next_heard(), CLOSED.wait()).await {
                cell.borrow_mut().feed(half, now_ms(), &mut put);
            }
            Some(cap)
        };
        let mut turn = Turn::new(s, fm_khz);
        let writer = async {
            let mut put = put;
            let mut h = [0u8; MAX_HEADER];
            let mut room = Reserve::new(bps, card_free);
            loop {
                let t = now_ms();
                let w = cell.borrow_mut().next_write(t);
                if let Some(w) = w {
                    // SAFETY: the ring piece handed out for this write; the
                    // producer does not touch it until `written`.
                    let bytes = unsafe { core::slice::from_raw_parts(wb.add(w.at), w.len) };
                    file.set_position(w.file_at);
                    let ok = vol.write(&mut file, bytes).await.is_ok();
                    cell.borrow_mut().written(ok, now_ms());
                    continue;
                }
                let ended = cell.borrow().ended().map(|e| {
                    let n = e.header().len();
                    h[..n].copy_from_slice(e.header());
                    (n, e.status)
                });
                if let Some((n, st)) = ended {
                    let free = turn.over(vol, &mut file, &mut path, &h[..n], &st).await;
                    cell.borrow_mut().next_file(free);
                    room = Reserve::new(bps, free.unwrap_or(0));
                    continue;
                }
                let (state, drained, due, written, soon) = {
                    let ss = cell.borrow();
                    (ss.state(), ss.drained(), ss.header_due(t), ss.status().written, ss.split_soon())
                };
                match state {
                    State::Done => break,
                    State::Closing if drained => break,
                    State::Closing => {
                        // The rest of the queue, the captured halves between.
                        cell.borrow_mut().work(CLOSING, t, &mut put);
                        Timer::after_ticks(1).await;
                        continue;
                    }
                    _ => {}
                }
                if due {
                    let n = cell.borrow_mut().header(&mut h, t);
                    let end = file.position();
                    file.set_position(0);
                    let _ = vol.write(&mut file, &h[..n]).await;
                    file.set_position(end);
                    let _ = vol.flush_file(&mut file).await;
                    continue;
                }
                if soon && !turn.tried {
                    turn.ahead(vol, &path).await;
                    continue;
                }
                if let Some(len) = room.due(written) {
                    let ok = vol.reserve(&mut file, len).await.is_ok();
                    room.done(len, ok);
                    continue;
                }
                let _ = select(WRITER.wait(), Timer::after_millis(100)).await;
            }
            CLOSED.signal(());
        };
        let (cap, ()) = join(capture, writer).await;
        let ss = cell.into_inner();
        // `Done` before the final header: the writes kept failing.
        let failed = ss.state() == State::Done;
        let mut h = [0u8; MAX_HEADER];
        let n = if failed { 0 } else { ss.final_header(&mut h) };
        let st = ss.status();
        if let (Some(cap), Some((pre, chain))) = (cap, ss.take_pre()) {
            self.kept = Some(Kept { cap, chain, pre: Some(pre) });
        }
        let size = file.size();
        let close = async {
            if n > 0 {
                file.set_position(0);
                let _ = vol.write(&mut file, &h[..n]).await;
            }
            // The room left over goes back.
            let _ = vol.set_len(&mut file, size).await;
            let ok = vol.close(file).await.is_ok() && vol.flush().await.is_ok();
            turn.done(vol).await;
            ok
        };
        let closed = during(&mut self.kept, close).await;
        vol.set_write_prefix(Some("/.orpheus"));
        crate::CLOCK_FLOOR.store(0, Relaxed);
        let why = if failed || !closed { StopReason::CardError } else { why };
        shared().dropouts.store(st.gaps, Relaxed);
        set_ended(end_of(why));
        saved_reply(path.as_str(), size, &st, why);
        pending
    }
}

/// The folder, the write prefix, the file, the card's free space.
async fn open(
    vol: &mut Vol,
    s: &RecSettings,
    fm_khz: u32,
    dev: Option<(u32, Option<Sub>)>,
) -> Option<(File, Path, u64)> {
    let mut dir = Path::of(if dev.is_some() { TEST_DIR } else { name::FOLDER });
    if let Some((_, Some(sub))) = dev {
        dir.push("/");
        dir.push(core::str::from_utf8(&sub.b[..usize::from(sub.len)]).unwrap_or(""));
    }
    #[cfg(feature = "meas")]
    if let Some(d) = crate::meas::rec_dir() {
        dir = Path::of(d.as_str());
    }
    if dev.is_none() {
        vol.set_write_prefix(Some(name::FOLDER));
    }
    fs_time(vol);
    let created = create(vol, dir.as_str(), s, fm_khz).await;
    if dev.is_none() {
        let mut e = DirEntry::new();
        if vol.stat(name::FOLDER, &mut e).await.is_ok() {
            let l = e.locator();
            shared().rec_ref_dir.store(l.dir, Relaxed);
            shared().rec_ref_index.store(l.index, Relaxed);
            shared().rec_dir.store(e.first_cluster(), Relaxed);
        }
    }
    let (f, p) = created?;
    Some((f, p, vol.free_bytes().await.unwrap_or(0)))
}

/// Recording mode: from the first request until disarmed. Returns to the
/// card task's idle loop.
pub async fn run(vol: &mut Vol, arena: &mut [u8], first: Cmd) {
    let mut m =
        Mode { base: arena.as_mut_ptr(), len: arena.len(), key: None, plan: Plan::default(), kept: None };
    let mut cmd = first;
    let mut armed: Option<RecSettings> = None;
    loop {
        cmd = match cmd {
            Cmd::Arm(s) => {
                // (The mode's memory is planned for the format.)
                let s = RecSettings { params: super::fit(s.params, &s.chain), ..s };
                armed = Some(s);
                m.meter(s).await
            }
            Cmd::Start { s, fm_khz, dev } => {
                if s.source == Source::Fm && fm_khz == 0 {
                    set_ended(RecEnd::NoSource);
                    reply(|w| {
                        w.s(b"rec: the radio is off (fm on first)");
                    });
                } else if !adc::rate_supported(s.params.rate) {
                    set_ended(RecEnd::NoSource);
                } else {
                    let s = RecSettings { params: super::fit(s.params, &s.chain), ..s };
                    if let Some(n) = m.record(vol, s, fm_khz, dev).await {
                        cmd = n;
                        continue;
                    }
                }
                match armed {
                    Some(a) if dev.is_none() && looked_at_lately() => Cmd::Arm(a),
                    _ => Cmd::Disarm,
                }
            }
            Cmd::Disarm => break,
            #[cfg(feature = "usb-audio")]
            Cmd::SoundCard => {
                // Back to the idle loop, which runs it.
                let _ = REQ.try_send(cmd);
                break;
            }
            // Nothing to stop, pause or mark: wait for the next request.
            _ => {
                if !looked_at_lately() && armed.is_none() {
                    break;
                }
                REQ.receive().await
            }
        };
    }
    m.stop();
    monitor::reset();
    set_phase(RecPhase::Off);
    shared().meters.store(0xC4C4_C4C4, Relaxed);
}
