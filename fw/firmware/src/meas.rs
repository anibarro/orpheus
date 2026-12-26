//! Measurement runs with the cable out (M13, MEAS-2; 07 §5.11): the thin
//! part between `orpheus_meas` (plan, engine, interlocks, log; tested on
//! the host with a simulated player) and the player. Firmware feature
//! `meas`, off by default.
//!
//! * the key tick (10 ms) looks at VBUS while a run is armed or under way
//!   and cuts the amplifier in the same tick ([`tick`]);
//! * the power task's second drives the engine ([`second`]); no timer of
//!   its own, so an idle step measures an idle player;
//! * the card task reads the plan, switches the amplifier on (0.3 s,
//!   blocking) and starts what a step plays through its own commands
//!   ([`serve`]), and appends the log where it writes the battery log's
//!   ([`flush`]);
//! * the UI, the governor and the volume ask what the step wants
//!   ([`screen`], [`light`], [`power_mode`], [`volume`]).
//!
//! Nothing here switches the player off, touches the charger or a
//! regulator, or knows a Bluetooth command: `Player` has no such method,
//! and Bluetooth is asked as the Bluetooth app asks it, for the device
//! connected last.
//!
//! Developer commands: `meas arm`, `meas status`, `meas stop`, `meas read
//! RUN OFFSET`.

use core::cell::RefCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed};

use atj2157_hal::{clock, dac, time, usb};
use critical_section::Mutex;
use orpheus_apps::services::BtPhase;
use orpheus_fs::Volume;
use orpheus_input::Key;
use orpheus_meas::card::{self, Path, Unusable};
use orpheus_meas::engine::{Engine, NotArmed, Now, Phase, Player, Sound, Work};
use orpheus_meas::log::{Batch, Counters, End, Sample};
use orpheus_meas::plan::{Bt, Look, MAX_FILE, Plan, Source};
use orpheus_power::backlight::Duty;
use orpheus_power::governor::PowerMode;

use yoton_bsp::card::Card;

use crate::audio::{Cmd, reply};

/// A byte string in a paged `static` (as `crate::drain`).
macro_rules! t {
    ($s:literal) => {{
        static S: [u8; $s.len()] = *$s;
        let s: &'static [u8] = &S;
        s
    }};
}

struct State {
    engine: Engine,
    /// The engine's key that is down, and ticks until it goes up.
    key: Option<(Key, u8)>,
    look: Option<Look>,
    /// What Bluetooth was asked for, and seconds since.
    bt: (Bt, u8),
    /// Seconds a radio recording still waits for its station.
    fm_rec: Option<(u32, u8)>,
}

static mut STATE: MaybeUninit<Mutex<RefCell<State>>> = MaybeUninit::uninit();

/// The player belongs to a plan (`Engine::holds`): off, all of the below
/// costs a load of this.
static HOLD: AtomicBool = AtomicBool::new(false);
static DUE: AtomicBool = AtomicBool::new(false);
/// The amplifier is on (kept from arming on).
static AMP: AtomicBool = AtomicBool::new(false);
static WORK: AtomicU8 = AtomicU8::new(0);
const IDLE: u8 = 0;
const BUSY: u8 = 1;
const FAILED: u8 = 2;
/// Seconds a folder's queue may take to begin.
static QUEUE_S: AtomicU8 = AtomicU8::new(0);
static LAST_IDLE: AtomicU32 = AtomicU32::new(0);
static LAST_US: AtomicU32 = AtomicU32::new(0);
/// The notice shown last ([`notice`]).
static SHOWN: AtomicU8 = AtomicU8::new(0);

/// Once, before the tasks start (`audio::init_chain`).
#[inline(never)]
pub fn init() {
    let s = State { engine: Engine::new(), key: None, look: None, bt: (Bt::Off, 0), fm_rec: None };
    // SAFETY: before any task runs; afterwards only shared references.
    unsafe { (*(&raw mut STATE)).write(Mutex::new(RefCell::new(s))) };
}

/// `f` on the state (nothing else holds it inside a critical section; a
/// nested call gets the default instead of a panic site).
fn with<R: Default>(f: impl FnOnce(&mut State) -> R) -> R {
    // SAFETY: `init` ran before any task.
    let s = unsafe { (*(&raw const STATE)).assume_init_ref() };
    critical_section::with(|cs| match s.borrow(cs).try_borrow_mut() {
        Ok(mut s) => f(&mut s),
        Err(_) => R::default(),
    })
}

#[must_use]
pub fn holds() -> bool {
    HOLD.load(Relaxed)
}

fn now_ms() -> u32 {
    (time::now_us() / 1000) as u32
}

/// The amplifier with its virtual ground off, now.
fn cut() {
    dac::amp_cut();
    AMP.store(false, Relaxed);
}

/// What the engine asked for in one call, carried out after it (outside the
/// critical section).
#[derive(Default)]
struct Asks {
    amp: Option<bool>,
    look: Option<Look>,
    load: Option<u8>,
    play: Option<(u8, bool)>,
    stop: bool,
    radio: Option<Option<u32>>,
    record: Option<Option<Source>>,
    key: Option<Key>,
    bt: Option<Bt>,
    restart: bool,
}

impl Player for Asks {
    fn amp(&mut self, on: bool) {
        self.amp = Some(on);
    }
    fn look(&mut self, l: Option<Look>) {
        self.look = l;
    }
    fn load(&mut self, i: u8) {
        self.load = Some(i);
    }
    fn play(&mut self, i: u8, marker: bool) {
        self.play = Some((i, marker));
    }
    fn stop(&mut self) {
        self.stop = true;
    }
    fn radio(&mut self, khz: Option<u32>) {
        self.radio = Some(khz);
    }
    fn record(&mut self, s: Option<Source>) {
        self.record = Some(s);
    }
    fn key(&mut self, k: Key) {
        self.key = Some(k);
    }
    fn bt(&mut self, b: Bt) {
        self.bt = Some(b);
    }
    fn restart(&mut self) {
        self.restart = true;
    }
}

/// `meas X<i>` to the card task's idle loop.
fn card_task(what: u8, i: u8) -> bool {
    let mut c = Cmd { len: 8, text: [0; crate::audio::CMD_LEN] };
    for (d, s) in c.text.iter_mut().zip(t!(b"meas ")) {
        *d = *s;
    }
    if let Some([w, tens, ones]) = c.text.get_mut(5..8) {
        (*w, *tens, *ones) = (what, b'0' + i / 10, b'0' + i % 10);
    }
    crate::audio::CMDS.try_send(c).is_ok()
}

impl Asks {
    /// Main executor (the power task).
    fn run(self) {
        match self.amp {
            Some(false) => cut(),
            Some(true) => {
                card_task(b'A', 0);
            }
            None => {}
        }
        if self.stop {
            crate::audio::request_stop();
        }
        if let Some(r) = self.radio {
            if let Some(khz) = r {
                crate::fm::request(orpheus_fm::Req::Tune(khz));
                crate::fm::request(orpheus_fm::Req::Volume(volume(0)));
            } else if crate::fm::with(|r| r.phase()) != orpheus_fm::Phase::Off {
                crate::fm::request(orpheus_fm::Req::Off);
            }
        }
        match self.record {
            Some(Some(Source::Fm(khz))) => {
                crate::fm::request(orpheus_fm::Req::Tune(khz));
                with(|s| s.fm_rec = Some((khz, 10)));
            }
            Some(Some(s)) => record(s, 0),
            Some(None) => {
                with(|s| s.fm_rec = None);
                if crate::rec::active() {
                    crate::rec::request(crate::rec::Cmd::Stop);
                }
            }
            None => {}
        }
        if let Some(l) = self.look {
            with(|s| s.look = Some(l));
            crate::services::apply_volume(l.volume);
            crate::GOV_ON.store(l.clock.is_none(), Relaxed);
        }
        if let Some(b) = self.bt {
            with(|s| s.bt = (b, 0));
        }
        if let Some(i) = self.load {
            card_task(b'L', i);
        }
        if let Some((i, marker)) = self.play {
            WORK.store(BUSY, Relaxed);
            if !card_task(if marker { b'M' } else { b'P' }, i) {
                WORK.store(FAILED, Relaxed);
            }
        }
        if let Some(k) = self.key
            && crate::KEYS.try_send((k, true)).is_ok()
        {
            with(|s| s.key = Some((k, 8)));
        }
        if self.restart {
            crate::ui::request_restart();
        }
    }
}

/// Into the run's folder (`rec::record` asks [`rec_dir`]).
fn record(s: Source, fm_khz: u32) {
    use orpheus_rec::{Format, Params};
    let source = match s {
        Source::Mic => orpheus_rec::Source::Mic,
        Source::Line => orpheus_rec::Source::Line,
        Source::Fm(_) => orpheus_rec::Source::Fm,
    };
    let s = crate::rec::plain(
        source,
        Params { rate: 44_100, channels: source.channels(), format: Format::Wav, level: 1 },
    );
    crate::rec::request(crate::rec::Cmd::Start { s, fm_khz, dev: Some((0, None)) });
}

/// The folder a recording goes to while a run is on.
#[must_use]
pub fn rec_dir() -> Option<Path> {
    holds().then(|| Path::run(with(|s| s.engine.header().run)))
}

/// The key tick (10 ms), while [`holds`]: USB is there: the amplifier goes
/// before anything else happens. (While the card task switches it on, for
/// 0.3 s, this task does not run: [`serve`] looks after that.)
#[inline(never)]
pub fn tick() {
    let vbus = usb::vbus_present();
    let up = with(|s| {
        if s.engine.watch(vbus) && AMP.load(Relaxed) {
            cut();
        }
        match &mut s.key {
            Some((_, n)) if *n > 0 => {
                *n -= 1;
                None
            }
            k => k.take(),
        }
    });
    if let Some((k, _)) = up {
        let _ = crate::KEYS.try_send((k, false));
    }
}

/// A key of the owner's; true: it goes no further.
#[inline(never)]
#[must_use]
pub fn owner_key(k: Key, down: bool) -> bool {
    holds() && with(|s| s.engine.owner_key(k, down, now_ms()))
}

fn work() -> Work {
    let left = QUEUE_S.load(Relaxed);
    if left > 0 {
        // The folder's queue is on its way, or it plays now.
        let playing = crate::audio::PLAYING.load(Relaxed);
        QUEUE_S.store(if playing { 0 } else { left - 1 }, Relaxed);
        return Work::Busy;
    }
    if crate::rec::active() || with(|s| s.fm_rec.is_some()) {
        return Work::Busy;
    }
    match WORK.load(Relaxed) {
        BUSY => Work::Busy,
        FAILED => Work::Failed,
        _ => Work::Idle,
    }
}

/// Bluetooth on its way to what the step asked for; true: it is there.
fn bluetooth() -> bool {
    use crate::bt::{Req, SNAP, request};
    let (phase, last) = critical_section::with(|cs| {
        SNAP.borrow(cs).try_borrow().map_or((BtPhase::Off, None), |s| (s.phase, s.last))
    });
    let (want, secs) = with(|s| {
        let b = s.bt;
        s.bt.1 = (b.1 + 1) % 20;
        Some(b)
    })
    .unwrap_or((Bt::Off, 1));
    let on = !matches!(phase, BtPhase::Off | BtPhase::NotResponding);
    match want {
        Bt::Off => {
            if on && secs == 0 {
                request(Req::Power(false));
            }
            !on
        }
        Bt::On | Bt::Stream if !on => {
            if secs == 0 {
                request(Req::Power(true));
            }
            false
        }
        Bt::On => phase != BtPhase::Starting,
        Bt::Stream => {
            if phase == BtPhase::Ready
                && secs % 10 == 5
                && let Some(a) = last
            {
                request(Req::ConnectTo(a));
            }
            matches!(phase, BtPhase::Connected | BtPhase::Streaming)
        }
    }
}

/// The power task's second, while [`holds`].
#[inline(never)]
pub fn second(mv: u32, mv_raw: u32, percent: u8) {
    use crate::audio as a;
    let (us, idle) = (time::now_us() as u32, atj2157_hal::executor::idle_us());
    let took = us.wrapping_sub(LAST_US.swap(us, Relaxed));
    let idle = orpheus_power::governor::idle_percent(
        u64::from(idle.wrapping_sub(LAST_IDLE.swap(idle, Relaxed))),
        u64::from(took),
    );
    let playing = a::PLAYING.load(Relaxed);
    let mv = mv.min(0xFFFF) as u16;
    let now = Now {
        ms: now_ms(),
        usb: usb::vbus_present(),
        mv,
        jack: crate::state::EARPHONES.load(Relaxed),
        amp: AMP.load(Relaxed),
        bt: bluetooth(),
        sound: Sound { work: work(), playing },
    };
    let sh = crate::drain::shared();
    let (dec_us, dec_n) = a::decoded();
    let s = Sample {
        t_s: now.ms / 1000,
        mv,
        mv_raw: mv_raw.min(0xFFFF) as u16,
        percent,
        level: clock::current(),
        idle: idle.min(100) as u8,
        playing,
        head: a::take_head_min().min(0xFFFF) as u16,
        light: sh.backlight.load(Relaxed),
        screen: sh.screen_on.load(Relaxed),
        bt: crate::drain::bt_code(),
        n: Counters {
            dec_us,
            dec_n,
            loads: atj2157_hal::pager::stats().loads as u32,
            card_io: yoton_bsp::card::io_count(),
            underruns: a::UNDERRUNS.load(Relaxed),
            corrupt: a::CORRUPT.load(Relaxed),
        },
    };
    let mut asks = Asks::default();
    let (due, pinned) = with(|st| {
        st.engine.second(&now, &s, &mut asks);
        (st.engine.log_due(), st.look.and_then(|l| l.clock))
    });
    asks.run();
    if let Some(l) = pinned
        && clock::current() != l
    {
        clock::set_level(l);
    }
    // A radio recording begins once the station is there.
    let khz = with(|st| {
        let (khz, left) = st.fm_rec?;
        let on = crate::fm::with(|r| r.phase()) == orpheus_fm::Phase::Playing;
        st.fm_rec = (!on && left > 0).then_some((khz, left.saturating_sub(1)));
        on.then_some(khz)
    });
    if let Some(khz) = khz {
        record(Source::Fm(khz), khz);
    }
    DUE.store(due, Relaxed);
    if due {
        let _ = crate::media::try_request(crate::media::Req::Drain);
    }
}

/// The log is to be written (with [`crate::drain::due`]).
#[must_use]
pub fn due() -> bool {
    DUE.load(Relaxed)
}

/// Before a power-off or restart: the rest of the log goes out with the
/// card task's last writes.
#[inline(never)]
pub fn power_off() {
    if !holds() {
        return;
    }
    let mv = crate::state::snapshot().millivolts;
    let left = with(|s| {
        s.engine.switching_off(&Now { ms: now_ms(), mv, ..Now::default() });
        !s.engine.log.clean()
    });
    DUE.store(left, Relaxed);
}

/// Card task: append what waits (formatted in `buf`, 2 KiB or more).
pub async fn flush(vol: &mut Volume<'static, Card>, buf: &mut [u8]) {
    if !DUE.swap(false, Relaxed) {
        return;
    }
    let mut b = Batch::default();
    while with(|s| {
        let (h, crc) = (*s.engine.header(), s.engine.crc());
        s.engine.log.more(&mut b, &h, crc, buf)
    }) {}
    let run = with(|s| s.engine.header().run);
    let ok = card::append(vol, run, buf.get(..b.len).unwrap_or(&[])).await;
    with(|s| s.engine.wrote(b, ok));
}

// ------------------------------------------------- what the step wants

fn look<R>(f: impl FnOnce(Look) -> Option<R>) -> Option<R> {
    if holds() { with(|s| s.look).and_then(f) } else { None }
}

/// The volume instead of the user's `v`.
#[must_use]
pub fn volume(v: u8) -> u8 {
    look(|l| Some(l.volume)).unwrap_or(v)
}

#[must_use]
pub fn power_mode() -> Option<PowerMode> {
    look(|l| Some(l.power))
}

/// The screen is on or off by the run (on from arming to the first step).
#[must_use]
pub fn screen() -> Option<bool> {
    holds().then(|| look(|l| Some(l.light.is_some())).unwrap_or(true))
}

/// The backlight instead of `d`.
#[must_use]
pub fn light(d: Option<Duty>) -> Option<Duty> {
    match look(|l| Some(l.light)) {
        Some(l) => l.map(|l| Duty::of_level(i16::from(l))),
        None => d,
    }
}

/// A text for the screen, once at every change.
#[must_use]
#[inline(never)]
pub fn notice() -> Option<&'static str> {
    if !holds() {
        return None;
    }
    let p = with(|s| Some(s.engine.phase()))?;
    let (n, text) = match p {
        Phase::Off | Phase::Step(_) => (0, ""),
        Phase::Armed => (1, "Measuring: pull the USB cable now"),
        Phase::Delay(_) => (2, "Plug the jack into the line input"),
        Phase::Ended(End::Done) => (3, "Measured. Jack out, then USB in"),
        Phase::Ended(End::Floor | End::Weak | End::Battery) => {
            (4, "Battery low, not charging: end. Jack out, USB in")
        }
        Phase::Ended(End::Card) => (5, "Card not writable: end. Jack out, then USB in"),
        Phase::Ended(_) => (6, "Ended early. Jack out, then USB in"),
        Phase::Pull => (7, "Pull the jack: restarting"),
    };
    (SHOWN.swap(n, Relaxed) != n && n != 0).then_some(text)
}

// ------------------------------------------------------- the card task

/// The file asked for with `M` or `P` is over (or its queue begins).
pub fn played(ok: bool, queue: bool) {
    if holds() {
        if queue && ok {
            QUEUE_S.store(20, Relaxed);
        }
        WORK.store(if ok { IDLE } else { FAILED }, Relaxed);
    }
}

fn number(b: &[u8]) -> Option<u32> {
    let ok = !b.is_empty() && b.len() <= 9 && b.iter().all(u8::is_ascii_digit);
    ok.then(|| b.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0')))
}

/// `meas …` in the card task's idle loop. False: `c` is now a command of
/// the loop's own (`play`, `playdir`).
pub async fn serve(vol: &mut Volume<'static, Card>, arena: &mut [u8], c: &mut Cmd) -> bool {
    let Some(buf) = arena.get_mut(..MAX_FILE + 1) else { return true };
    let len = c.len.min(c.text.len());
    let rest = c.text.get(5..len).unwrap_or(&[]);
    if rest == t!(b"arm") {
        arm(vol, buf).await;
        return true;
    }
    if let Some(a) = rest.strip_prefix(t!(b"read ")) {
        let mut w = a.split(|&b| b == b' ');
        if let (Some(run), Some(at)) = (w.next().and_then(number), w.next().and_then(number)) {
            read(vol, buf, run.min(0xFFFF) as u16, at).await;
        }
        return true;
    }
    let (Some(&what), Some(i)) = (rest.first(), rest.get(1..).and_then(number)) else { return true };
    if !holds() {
        return true;
    }
    let i = i.min(255) as u8;
    if what == b'A' {
        amp_up();
        return true;
    }
    if what == b'M' {
        put(c, t!(b"play "), Path::marker(i).as_str());
    } else {
        let crc = with(|s| s.engine.crc());
        let step =
            card::plan(vol, buf).await.ok().filter(|p: &Plan<'_>| p.crc == crc).and_then(|p| p.step(i));
        if what == b'L' {
            with(|s| s.engine.loaded(i, step));
            return true;
        }
        let Some((_, path)) = step else {
            played(false, false);
            return true;
        };
        let folder = path.strip_suffix('/');
        put(c, if folder.is_some() { t!(b"playdir ") } else { t!(b"play ") }, folder.unwrap_or(path));
    }
    let mv = crate::state::snapshot().millivolts;
    with(|s| s.engine.sounds(now_ms(), mv));
    false
}

fn put(c: &mut Cmd, cmd: &[u8], path: &str) {
    let mut n = 0;
    for (d, s) in c.text.iter_mut().zip(cmd.iter().chain(path.as_bytes())) {
        *d = *s;
        n += 1;
    }
    c.len = n;
}

/// The amplifier on, silent. The key tick cannot run meanwhile: USB is
/// looked at right before and after.
fn amp_up() {
    if usb::vbus_present() {
        return;
    }
    dac::amp_up(44_100);
    let ok = !usb::vbus_present();
    if ok {
        AMP.store(true, Relaxed);
    } else {
        cut();
    }
}

async fn arm(vol: &mut Volume<'static, Card>, buf: &mut [u8]) {
    let p = match card::plan(vol, buf).await {
        Ok(p) => p,
        Err(e) => {
            refused(e);
            return;
        }
    };
    if let Err(e) = card::prepare(vol, p.header.run).await {
        refused(e);
        return;
    }
    let mv = crate::state::snapshot().millivolts;
    let paired =
        critical_section::with(|cs| crate::bt::SNAP.borrow(cs).try_borrow().is_ok_and(|s| s.last.is_some()));
    let mut asks = Asks::default();
    let r = with(|s| {
        s.look = None;
        s.bt = (Bt::Off, 0);
        Some(s.engine.arm(&p, mv, paired, &mut asks))
    });
    match r {
        Some(Ok(())) => {
            // Before the answer: whoever reads it may pull the cable.
            cut();
            WORK.store(IDLE, Relaxed);
            HOLD.store(true, Relaxed);
            status();
        }
        Some(Err(NotArmed::Weak(need))) => reply(|w| {
            w.s(t!(b"meas refused: battery ")).u(u64::from(mv)).s(t!(b" mV, the plan needs "));
            w.u(u64::from(need)).s(t!(b" mV"));
        }),
        Some(Err(NotArmed::NoDevice)) => reply(|w| {
            w.s(t!(b"meas refused: a Bluetooth step, and no device is paired"));
        }),
        _ => reply(|w| {
            w.s(t!(b"meas refused: armed already"));
        }),
    }
}

fn refused(e: Unusable) {
    reply(|w| {
        w.s(t!(b"meas refused: "));
        match e {
            Unusable::Card => w.s(t!(b"no plan on the card, or the card failed")),
            Unusable::Exists => w.s(t!(b"this run has a log already")),
            Unusable::Plan(r) => {
                w.s(r.text());
                if let Some(i) = r.step() {
                    w.u(u64::from(i));
                }
                w
            }
        };
    });
}

/// `log <size> <at>`, a line end, and up to 900 bytes of the run's log.
async fn read(vol: &mut Volume<'static, Card>, buf: &mut [u8], run: u16, at: u32) {
    let buf = buf.get_mut(..900).unwrap_or(&mut []);
    match card::read_log(vol, run, u64::from(at), buf).await {
        Some((size, n)) => reply(|w| {
            w.s(t!(b"log ")).u(size).s(b" ").u(u64::from(at)).s(b"\n").s(buf.get(..n).unwrap_or(&[]));
        }),
        None => reply(|w| {
            w.s(t!(b"log none"));
        }),
    }
}

/// `meas status`, `meas stop`; false: for the card task ([`serve`]).
pub fn test_command(rest: &[u8]) -> bool {
    if rest == t!(b"stop") {
        with(|s| s.engine.stop());
    } else if rest != t!(b"status") {
        return false;
    }
    status();
    true
}

fn status() {
    let Some((p, h, crc)) = with(|s| Some((s.engine.phase(), *s.engine.header(), s.engine.crc()))) else {
        return;
    };
    let (word, n): (&[u8], u32) = match p {
        Phase::Off => (t!(b"off"), 0),
        Phase::Armed => (t!(b"armed"), 0),
        Phase::Delay(s) => (t!(b"delay"), u32::from(s)),
        Phase::Step(i) => (t!(b"step"), u32::from(i)),
        Phase::Ended(e) => (e.word(), 0),
        Phase::Pull => (t!(b"pull"), 0),
    };
    let on = |b: bool| u64::from(b);
    reply(|w| {
        w.s(t!(b"meas ")).s(word).s(b" ").u(u64::from(n));
        w.s(t!(b" run=")).u(u64::from(h.run)).s(t!(b" steps=")).u(u64::from(h.steps));
        w.s(t!(b" plan=")).u(u64::from(crc)).s(t!(b" mv=")).u(u64::from(crate::state::snapshot().millivolts));
        // The register itself: what the device check of the interlock reads.
        w.s(t!(b" amp=")).u(on(dac::amp_on())).s(t!(b" jack=")).u(on(crate::state::EARPHONES.load(Relaxed)));
        w.s(t!(b" bt=")).u(on(critical_section::with(|cs| {
            crate::bt::SNAP.borrow(cs).try_borrow().is_ok_and(|s| s.last.is_some())
        })));
    });
}
