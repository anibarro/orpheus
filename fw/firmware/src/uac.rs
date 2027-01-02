//! The USB sound card on the player (UAC-2/3/4, 06 §2.7; feature
//! `usb-audio`, off by default until it fits: STATUS "UAC").
//!
//! Three parties share one [`Engine`] (behind the critical section):
//!
//! * the **USB interrupt** moves the packets ([`on_packet`]): one DMA each
//!   between the FIFO and a buffer, converted into the DAC's ring or out
//!   of the ADC's (`orpheus_usb::uac`);
//! * the **USB task** runs the device (`usbdev::run_uac`): descriptors,
//!   class requests ([`Port`]), media keys ([`keys_pump`]);
//! * the **card task** lends the memory and runs the converters ([`run`]):
//!   the DAC's DMA round the ring, the ADC while something wants it, and
//!   every 2 ms a look at the ring, so that it fades out when the computer
//!   stops sending. It lays the player's own voices over the computer's
//!   sound (the screen reader, an alarm: `orpheus_usb::uac::desk`) and sets
//!   the DAC's volume.
//!
//! **Memory.** Nothing here is static but flags. While no music plays the
//! mode pool is idle: the card task lends its first bytes
//! (`Use::SoundCard`) to the USB task, which puts a [`Block`] there
//! ([`open`]), and gets them back when the personality has ended
//! ([`give_back`]). With the rest it goes on serving the screens' requests,
//! playlists' jobs and Books. The DAC's ring is the first 4 KiB of the PCM
//! ring in SRAM3, the card task's.
//!
//! **Who may use the block.** The USB task has the lease; the interrupt and
//! the card task reach the block through [`ENGINE`], which is set after the
//! block is written and cleared by the card task when its converters have
//! stopped. Only then does the USB task drop the lease. The two tasks take
//! turns ([`REPLY`], [`TURN`]):
//!
//! ```text
//! USB   borrow ──────► (lease) open ──► ....run.... device gone ► give_back ──────► lease dropped
//! card         lend ►           start ►  requests                          stop ►  reclaim
//! ```
//!
//! **Two copies.** The packet handler is resident now and becomes an overlay
//! (02 §3.8): nothing in thread mode or in a task may call into it. What
//! both sides need exists twice, once in the input sections
//! `.text.ovl_uac.*` (the names also keep the linker from folding the two
//! into one): [`Engine::track`], [`iso::close`].
//!
//! The packets pass through a buffer and are converted by the CPU: the
//! width, the dither, the fades and the monitor need every sample anyway,
//! and the FIFO's DMA reaches only word-aligned SRAM0.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering::Relaxed};

use atj2157_hal::usb::{self, iso};
use atj2157_hal::{adc, dac, dma, log};
use critical_section::Mutex;
use embassy_futures::select::{Either4, select, select4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use embassy_usb_driver::{Endpoint, EndpointIn};
use orpheus_apps::soundcard::{self, Format, Info, MediaKey, Meter, Options, Phase, Request, Source};
use orpheus_audio::pool::Use;
use orpheus_fs::Volume;
use orpheus_rec::meter::Meter as Peaks;
use orpheus_usb::uac::class::{Host, SoundCard};
use orpheus_usb::uac::desc::Map;
use orpheus_usb::uac::desk::{Desk, Voice};
use orpheus_usb::uac::feedback::Feedback;
use orpheus_usb::uac::recorder::Recorder;
use orpheus_usb::uac::ring::{FULL, Player};
use orpheus_usb::uac::{
    Card, Change, Controls, Dir, MAX_FRAMES, Version, Width, adc_step, convert, dac_code, ep,
};
use yoton_bsp::card::Card as SdCard;

use crate::audio::{Apart, Beeps, work_waiting};
use crate::pool;
use crate::rec::Cmd;

/// DAC ring: 1,024 frames (21 ms at 48 kHz), kept at 8 ms.
const RING: usize = 1024;
const TARGET: u32 = 384;
const DAC_CH: usize = 5;
const ADC_CH: usize = dma::RING_CH;
/// ADC ring in 32-bit words: 43 ms of the microphone, half of it of the
/// radio's two channels.
const ADC_WORDS: usize = 2048;
/// The largest packet of either direction ([`Card::max_packet`]).
const PACKET: usize = MAX_FRAMES * 2 * 4;
/// Longest wait for a packet's DMA, µs (14 measured, UAC-0).
const DMA_US: u32 = 300;

/// The overlay's end is at most this far into the lent memory, wherever
/// the linker puts the pool (02 §3.8).
const CODE: usize = 5 * 1024 + 5 * 1024 - 1;
const _: () = assert!(CODE + align_of::<Block>() + size_of::<Block>() <= Use::SoundCard.bytes());

/// What lies in the lent memory.
#[repr(C, align(8))]
struct Block {
    adc: [u32; ADC_WORDS],
    out: [u32; PACKET / 4],
    input: [u32; PACKET / 4],
    /// The capture packet's samples before their conversion.
    samples: [i32; MAX_FRAMES],
    fb: u32,
    /// The configuration descriptor (the duplex card's is 300-odd bytes).
    config: [u8; 512],
    class: Option<SoundCard<Port>>,
    desk: Desk,
    engine: Engine,
}

struct Engine {
    mem: *mut Block,
    options: Options,
    card: Card,
    map: Map,
    controls: Controls,
    player: Player<'static>,
    feedback: Feedback,
    recorder: Recorder,
    /// The open streams.
    play: Option<Width>,
    capture: Option<Width>,
    configured: bool,
    asleep: bool,
    /// The ADC runs, with this input and rate, since it settled.
    adc: Option<(adc::Input, u32)>,
    /// Its next sample for the monitor.
    monitor_at: u32,
    /// The microphone is the source and the panel does not show that it
    /// is recorded ([`mic_shown`]): the computer gets silence.
    hidden: bool,
    /// Largest captured sample since it was last taken.
    peak: i16,
    levels: [Peaks; 2],
    stats: Stats,
}

// SAFETY: the pointer is to the lent block, reached only through `with`.
unsafe impl Send for Engine {}

/// Counters for the developer channel (`usb audio stats`).
#[derive(Clone, Copy, Default)]
struct Stats {
    out: u32,
    odd: u32,
    input: u32,
    fb: u32,
    failed: u32,
    irq_us: u32,
}

static ENGINE: AtomicPtr<Engine> = AtomicPtr::new(core::ptr::null_mut());
/// The USB task wants the card task's memory; false again: it is done.
static WANTED: AtomicBool = AtomicBool::new(false);
/// The card task to the USB task: the memory is lent; the converters run;
/// they have stopped.
static REPLY: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// The USB task to the card task: the block is ready, or [`WANTED`] is
/// false.
static TURN: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// The card is offered (from Start to the personality's end).
static ON: AtomicBool = AtomicBool::new(false);
/// The last start failed ([`failed`]).
static FAILED: AtomicBool = AtomicBool::new(false);
/// Chosen by the UI: the options, packed ([`pack`]).
static OPTIONS: AtomicU8 = AtomicU8::new(0);
/// The controls outlive a reconnection.
static CONTROLS: Mutex<Cell<Controls>> = Mutex::new(Cell::new(Controls::DEFAULT));
/// The player's own volume as a DAC code: its voices sound at it.
static USER_VOLUME: AtomicU8 = AtomicU8::new(0);
static KEYS: Channel<CriticalSectionRawMutex, MediaKey, 4> = Channel::new();

fn pack(o: Options) -> u8 {
    o.source as u8
        | u8::from(o.stereo) << 2
        | u8::from(o.version == Version::Uac1) << 3
        | u8::from(o.monitor) << 4
}

fn unpack(b: u8) -> Options {
    Options {
        source: match b & 3 {
            1 => Source::Radio,
            2 => Source::Loopback,
            3 => Source::Off,
            _ => Source::Microphone,
        },
        stereo: b & 4 != 0,
        version: if b & 8 != 0 { Version::Uac1 } else { Version::Uac2 },
        monitor: b & 16 != 0,
    }
}

/// Run `f` on the engine; `None`: it is not lent.
fn with<R>(f: impl FnOnce(&mut Engine) -> R) -> Option<R> {
    critical_section::with(|_| {
        let p = ENGINE.load(Relaxed);
        // SAFETY: set by `run` for as long as the block is lent; every user
        // is here, inside the critical section, and never nested.
        unsafe { p.as_mut() }.map(f)
    })
}

/// Run `f` on the controls, wherever they are.
fn controls<R>(f: impl FnOnce(&mut Controls) -> R) -> R {
    critical_section::with(|cs| {
        // SAFETY: as in `with`.
        if let Some(e) = unsafe { ENGINE.load(Relaxed).as_mut() } {
            return f(&mut e.controls);
        }
        let mut c = CONTROLS.borrow(cs).get();
        let r = f(&mut c);
        CONTROLS.borrow(cs).set(c);
        r
    })
}

// ------------------------------------------------- the packets (interrupt)

impl Engine {
    /// Bring the ring up to date with the DAC (a task's copy).
    #[inline(never)]
    fn track(&mut self) {
        self.track_inlined();
    }

    /// The same, the packet handler's.
    #[inline(never)]
    #[unsafe(link_section = ".text.ovl_uac.track")]
    fn track_packet(&mut self) {
        self.track_inlined();
    }

    #[inline(always)]
    fn track_inlined(&mut self) {
        let left = dma::remaining_of(DAC_CH) as usize;
        if left <= RING * 4 {
            self.player.poll(((RING * 4 - left) / 4 % RING) as u32);
        }
    }

    #[inline(never)]
    #[unsafe(link_section = ".text.ovl_uac.out_packet")]
    fn out_packet(&mut self, k: usize) {
        self.track_packet();
        let n = iso::count(k);
        let Some(w) = self.play else { return close_packet(k) };
        if n == 0 || n > PACKET || !n.is_multiple_of(self.card.frame_bytes(Dir::Playback, w)) {
            self.stats.odd += u32::from(n != 0);
            return iso::flush(k);
        }
        // SAFETY: the block is lent while the engine exists, and only this
        // handler uses `out`; the DMA has ended when `finish` returns.
        let bytes = unsafe {
            let p = (&raw mut (*self.mem).out).cast::<u8>();
            if !(iso::start(k, p, n, false) && iso::finish(k, DMA_US)) {
                self.stats.failed += 1;
                return;
            }
            core::slice::from_raw_parts(p, n)
        };
        self.player.packet(self.card.version, w, bytes);
        self.stats.out += 1;
        let r = &self.player.ring;
        self.feedback.update((iso::frame_raw() & 0x7FF) as u16, r.played(), r.fill());
    }

    #[inline(never)]
    #[unsafe(link_section = ".text.ovl_uac.fb_packet")]
    fn fb_packet(&mut self, k: usize) {
        let (v, n) = match self.card.version {
            Version::Uac2 => (self.feedback.high_speed(), 4),
            Version::Uac1 => {
                let b = self.feedback.full_speed();
                ([b[0], b[1], b[2], 0], 3)
            }
        };
        // SAFETY: as in `out_packet`, for `fb`.
        let ok = unsafe {
            let p = &raw mut (*self.mem).fb;
            p.write_volatile(u32::from_ne_bytes(v));
            iso::start(k, p.cast(), n, true) && iso::finish(k, DMA_US)
        };
        self.stats.fb += 1;
        self.stats.failed += u32::from(!ok);
    }

    /// One sample of the ADC's ring, left-justified; the radio's two
    /// channels mixed.
    fn heard(adc: *const u32, stereo: bool, at: u32) -> i32 {
        // SAFETY: callers pass a sample inside the ring; the ADC's DMA
        // writes whole words.
        let word = |i: usize| unsafe { adc.add(i % ADC_WORDS).read_volatile() } as i32 & !0xFF;
        if stereo {
            (word(2 * at as usize) >> 1) + (word(2 * at as usize + 1) >> 1)
        } else {
            word(at as usize)
        }
    }

    /// The ADC's place in its ring, and the ring's length, in samples.
    fn adc_at(input: adc::Input) -> (u32, u32) {
        let ch = u32::from(input.channels());
        let left = dma::remaining_of(ADC_CH).min(ADC_WORDS as u32 * 4);
        let len = ADC_WORDS as u32 / ch;
        ((ADC_WORDS as u32 - left / 4) / ch % len, len)
    }

    #[inline(never)]
    #[unsafe(link_section = ".text.ovl_uac.in_packet")]
    fn in_packet(&mut self, k: usize) {
        self.track_packet();
        let Some(w) = self.capture else { return close_packet(k) };
        let rate = self.controls.effective_capture_rate();
        // SAFETY: as in `out_packet`, for `samples` and `input`.
        let (samples, input, adc) = unsafe {
            let b = self.mem;
            let p = (&raw mut (*b).input).cast::<u8>();
            (&mut (*b).samples, core::slice::from_raw_parts_mut(p, PACKET), (&raw const (*b).adc).cast())
        };
        let loopback = self.options.source == Source::Loopback;
        let n = match self.adc {
            // What is played, from just before where it is written (what
            // the DAC has played is silenced); at another rate it would be
            // at another pitch.
            _ if loopback && self.play.is_some() && rate == self.controls.play_rate => {
                let p = &self.player;
                self.recorder.packet(p.ring.write_at(), |i| p.mono(i), samples)
            }
            Some((i, r)) if !loopback && r == rate => {
                let stereo = i.channels() == 2;
                self.recorder.packet(Self::adc_at(i).0, |at| Self::heard(adc, stereo, at), samples)
            }
            // Nothing to hear yet: silence, in time.
            _ => {
                let n = ((rate / 1000) as usize).min(samples.len());
                samples.iter_mut().take(n).for_each(|x| *x = 0);
                n
            }
        };
        let mute = self.controls.capture.mute || self.hidden;
        let samples = samples.get(..n).unwrap_or(&[]);
        if !mute {
            self.peak = samples.iter().fold(self.peak, |m, x| m.max(((x >> 16) as i16).saturating_abs()));
        }
        let n = convert::capture(self.card.version, w, self.card.capture, mute, samples, input);
        // SAFETY: as in `out_packet`.
        let ok = unsafe { iso::start(k, input.as_mut_ptr(), n, true) } && iso::finish(k, DMA_US);
        self.stats.input += 1;
        self.stats.failed += u32::from(!ok);
    }
}

/// [`iso::close`], the packet handler's copy.
#[inline(never)]
#[unsafe(link_section = ".text.ovl_uac.close")]
fn close_packet(k: usize) {
    iso::close_inlined(k);
}

/// A FIFO of the card has a packet or room for one (the USB interrupt;
/// a residency root, `resident.toml`).
#[inline(never)]
#[unsafe(link_section = ".text.ovl_uac.on_packet")]
fn on_packet(k: usize) {
    let t0 = atj2157_hal::time::now_us_raw();
    let known = with(|e| {
        let fifo = Some(k as u8);
        if fifo == e.map.play_fifo {
            e.out_packet(k);
        } else if fifo == e.map.feedback_fifo {
            e.fb_packet(k);
        } else if fifo == e.map.capture_fifo {
            e.in_packet(k);
        } else {
            close_packet(k);
        }
        e.stats.irq_us = e.stats.irq_us.max(atj2157_hal::time::now_us_raw().wrapping_sub(t0));
    });
    if known.is_none() {
        // The interrupt is a level: nobody left to serve it.
        close_packet(k);
    }
}

// ------------------------------------------------- the class (USB task)

/// The class's view of the player.
pub struct Port;

impl Host for Port {
    fn controls<R>(&mut self, f: impl FnOnce(&mut Controls) -> R) -> R {
        controls(f)
    }

    fn changed(&mut self, what: Change) {
        apply(what);
    }

    fn stream(&mut self, dir: Dir, width: Option<Width>) {
        with(|e| {
            let fifos = match dir {
                Dir::Playback => [e.map.play_fifo, e.map.feedback_fifo],
                Dir::Capture => [e.map.capture_fifo, None],
            };
            for f in fifos.into_iter().flatten() {
                iso::close(usize::from(f));
            }
            match dir {
                Dir::Playback => {
                    e.player.close();
                    e.feedback = Feedback::new(e.controls.play_rate, TARGET as i32);
                    e.play = width;
                }
                Dir::Capture => {
                    e.capture = width;
                    e.restart_recorder();
                }
            }
            let Some(w) = width else { return };
            let data = match dir {
                Dir::Playback => ep::PLAY,
                Dir::Capture => ep::CAPTURE,
            };
            let feedback = orpheus_usb::uac::desc::feedback_bytes(e.card.version);
            for (f, ep, max) in
                [(fifos[1], ep::FEEDBACK, feedback), (fifos[0], data, e.card.max_packet(dir, w) as u16)]
            {
                if let Some(f) = f {
                    iso::open(&iso::Setup { fifo: usize::from(f), ep, max_packet: max, transactions: 0 });
                }
            }
        });
    }

    fn configured(&mut self, on: bool) {
        with(|e| {
            (e.configured, e.asleep) = (on, false);
            if !on {
                // (A bus reset has closed the FIFOs.)
                (e.play, e.capture) = (None, None);
                e.player.close();
            }
        });
    }

    fn suspended(&mut self, on: bool) {
        with(|e| {
            e.asleep = on;
            if on {
                e.player.close();
            }
        });
    }
}

impl Engine {
    /// The capture stream starts over (opened, or its source changed).
    fn restart_recorder(&mut self) {
        let len = match (self.options.source, self.adc) {
            (Source::Loopback, _) => RING as u32,
            (_, Some((i, _))) => Self::adc_at(i).1,
            _ => ADC_WORDS as u32,
        };
        self.recorder = Recorder::new(self.controls.effective_capture_rate(), len);
    }

    /// The input and rate the ADC should have now.
    fn adc_wanted(&self) -> Option<(adc::Input, u32)> {
        let rate = match self.capture {
            Some(_) => self.controls.effective_capture_rate(),
            None if self.options.monitor => self.controls.play_rate,
            None => return None,
        };
        match self.options.source {
            Source::Microphone => Some((adc::Input::Mic { differential: true }, rate)),
            Source::Radio => Some((adc::Input::Fm, rate)),
            Source::Loopback | Source::Off => None,
        }
    }
}

/// Carry a control's new value out.
fn apply(what: Change) {
    match what {
        // The card task's desk sets the DAC (`converters`).
        Change::PlayVolume | Change::PlayMute => {}
        Change::CaptureVolume => {
            with(|e| {
                if let Some((i, _)) = e.adc {
                    set_gain(i, e.controls.capture.volume);
                }
            });
        }
        Change::PlayRate => {
            with(|e| {
                dac::set_rate(e.controls.play_rate);
                e.feedback = Feedback::new(e.controls.play_rate, TARGET as i32);
                e.restart_recorder();
            });
        }
        // The card task sets the ADC up again (`run`).
        Change::CaptureRate | Change::CaptureClock => {
            with(Engine::restart_recorder);
        }
        // (In each packet.)
        Change::CaptureMute => {}
    }
}

/// The computer's volume as a DAC code.
fn computer_code(c: &Controls) -> u8 {
    dac_code(c.play.volume, c.play.mute)
}

/// The input's gain for the feature unit's (dB / 256).
fn set_gain(i: adc::Input, gain: i16) {
    if i == adc::Input::Fm {
        crate::rec::fm_front_end(crate::fm::tuner_volume(), (gain / 256) as i8);
    } else {
        let (a, d) = i.default_gain();
        adc::set_gain(a, adc_step(gain, d));
    }
}

/// Ask the card task for the memory; `None`: it did not get to it in time
/// (a long card operation). Then [`open`], and at the end [`give_back`],
/// then drop the lease.
pub async fn borrow() -> Option<pool::Lease> {
    REPLY.reset();
    TURN.reset();
    KEYS.clear();
    WANTED.store(true, Relaxed);
    let asked = async {
        crate::rec::REQ.send(crate::rec::Cmd::SoundCard).await;
        REPLY.wait().await;
    };
    let lease = match with_timeout(Duration::from_secs(8), asked).await {
        Ok(()) => pool::borrow(Use::SoundCard),
        Err(_) => None,
    };
    if lease.is_none() {
        log::line(b"uac: the card task is busy");
        give_back().await;
    }
    lease
}

/// The card's place in the block, for `usbdev::run_uac`.
pub struct Offer {
    /// For the builder's configuration descriptor.
    pub config: &'static mut [u8],
    pub card: Card,
    class: *mut Option<SoundCard<Port>>,
}

/// Put the block into the lent memory and have the converters started.
/// `None`: `mem` is too short (never).
///
/// # Safety
/// `mem` stays lent until [`give_back`] has returned, and everything the
/// result was used for is gone before that.
pub async unsafe fn open(mem: &mut [u8]) -> Option<Offer> {
    let pad = mem.as_ptr().align_offset(align_of::<Block>());
    let block = mem.get_mut(pad..)?.get_mut(..size_of::<Block>())?.as_mut_ptr().cast::<Block>();
    // SAFETY: aligned and inside the lent memory (checked), which is the
    // caller's; written before anybody reads it.
    let offer = unsafe {
        init(block);
        ENGINE.store(&raw mut (*block).engine, Relaxed);
        // These two fields are the USB task's alone.
        Offer { config: &mut (*block).config, card: (*block).engine.card, class: &raw mut (*block).class }
    };
    TURN.signal(());
    REPLY.wait().await;
    Some(offer)
}

/// The device is gone and no packet can come: the converters stop. After
/// this nobody but the lease's holder knows the memory.
pub async fn give_back() {
    WANTED.store(false, Relaxed);
    TURN.signal(());
    if !ENGINE.load(Relaxed).is_null() {
        REPLY.wait().await;
    }
}

/// The USB task waits for the converters to stop: the card task's long work
/// ends after its present piece.
#[must_use]
pub fn leaving() -> bool {
    !WANTED.load(Relaxed) && !ENGINE.load(Relaxed).is_null()
}

/// The personality ended for good.
pub fn ended() {
    ON.store(false, Relaxed);
}

/// The personality could not start: the screen says so until the next try.
pub fn failed() {
    FAILED.store(true, Relaxed);
    ended();
}

/// The packet handler, for the USB interrupt.
pub const HANDLER: fn(usize) = on_packet;

impl Offer {
    /// The class handler, once the descriptors are built.
    pub fn class(&mut self, map: Map) -> &'static mut SoundCard<Port> {
        with(|e| e.map = map);
        // SAFETY: called once per offer, before the device runs; the block
        // outlives the device (`open`'s contract).
        unsafe { (*self.class).insert(SoundCard::new(self.card, map, Port)) }
    }
}

/// Send the player's keys as media keys: pressed for 20 ms each.
pub async fn keys_pump(ep: &mut usb::EndpointIn) -> ! {
    ep.wait_enabled().await;
    loop {
        let k = KEYS.receive().await;
        for report in [k.report(), 0] {
            // A computer that does not ask for reports must not hold the
            // keys back for later.
            let _ = with_timeout(Duration::from_millis(200), ep.write_transfer(&[report], false)).await;
            Timer::after_millis(20).await;
        }
    }
}

// ------------------------------------------ memory, converters (card task)

/// The sound card, from the USB task's [`borrow`] to its [`give_back`]:
/// `lent` is the USB task's meanwhile, and comes back. Requests of the
/// screens for the card are served as during music, with `spare` for their
/// reads. The music player, a recording, the tape or the Jack tools started
/// meanwhile end the sound card and come after it.
pub async fn run(
    vol: &mut Volume<'static, SdCard>,
    srv: &mut crate::media::Server,
    lent: &'static mut [u8],
    spare: &mut [u8],
) -> &'static mut [u8] {
    pool::lend(Use::SoundCard, lent);
    REPLY.signal(());
    // Its block; or it gave up waiting for this task before (`borrow`).
    while WANTED.load(Relaxed) && ENGINE.load(Relaxed).is_null() {
        TURN.wait().await;
    }
    let after = match with(|e| e.mem) {
        Some(block) => convert(vol, srv, block, spare).await,
        None => None,
    };
    // (`None`: nothing was lent; never.)
    let lent = pool::reclaim().await.unwrap_or_default();
    if let Some(c) = after {
        crate::rec::request(c);
    }
    lent
}

/// The converters, from [`open`] to [`give_back`]. Returns what is to come
/// after the sound card (the recorder's).
async fn convert(
    vol: &mut Volume<'static, SdCard>,
    srv: &mut crate::media::Server,
    block: *mut Block,
    spare: &mut [u8],
) -> Option<Cmd> {
    // SAFETY: channel 5 is the card task's, which plays nothing now; the
    // ring is inside its PCM ring.
    let ch = unsafe { dma::Channel::steal(DAC_CH) };
    // The card task's half interrupt counts and clears halves of the whole
    // PCM ring: it would wipe this shorter ring, played or not. Nothing
    // here waits for it (`Engine::track` asks the DMA).
    ch.disable_irq();
    dac::set_rate(controls(|c| c.play_rate));
    ch.start(
        dac::DMA_MODE_S16 | dma::mode::RELOAD,
        orpheus_proto::mem::SRAM3_PCM_RING,
        dac::FIFO0_ADDR,
        (RING * 4) as u32,
    );
    crate::audio::uac_floor(true);
    log::line(b"uac: on");
    REPLY.signal(());
    let mut after = None;
    // The converters run until the requests are at an end: what is in hand
    // then (a file, a step of Books, which holds the shelf) is finished,
    // not cut off.
    select(Apart(converters(block)), async {
        after = requests(vol, srv, spare).await;
        while WANTED.load(Relaxed) {
            TURN.wait().await;
        }
    })
    .await;
    critical_section::with(|cs| {
        // SAFETY: as in `with`; from here nobody finds the engine.
        if let Some(e) = unsafe { ENGINE.swap(core::ptr::null_mut(), Relaxed).as_mut() } {
            CONTROLS.borrow(cs).set(e.controls);
        }
    });
    ch.abort();
    crate::audio::speech_end_over_computer();
    crate::audio::dac_irq();
    stop_adc();
    crate::audio::uac_floor(false);
    log::line(b"uac: off");
    REPLY.signal(());
    after
}

/// Serve requests, jobs and Books until the sound card ends, or until one
/// needs what it has. That one is left in `srv` for the idle loop, or
/// returned (the recorder's).
async fn requests(
    vol: &mut Volume<'static, SdCard>,
    srv: &mut crate::media::Server,
    spare: &mut [u8],
) -> Option<Cmd> {
    use crate::media::{PLAY, PlayReq, REQS};
    use crate::rec::REQ;
    use orpheus_player::Command;
    // Whether the last piece of work was a job's (`chore::books_first`).
    let mut job_ran = false;
    // This memory is not where the idle loop's was.
    crate::books::arena_taken();
    while WANTED.load(Relaxed) {
        // Work in pieces, with turns for `converters` and for requests
        // between them: a playlist's work may take minutes, a book's
        // preparation too.
        if REQS.is_empty() && PLAY.is_empty() && REQ.is_empty() {
            let books = crate::books::wants_idle();
            if orpheus_audio::chore::books_first(books, srv.has_job(), srv.long_job(), job_ran) {
                job_ran = false;
                Apart(crate::books::run_idle(vol, spare)).await;
                if srv.has_job() || work_waiting() {
                    continue;
                }
                // (Else it has done what it could: the next request.)
            } else if srv.has_job() {
                job_ran = true;
                crate::audio::job_piece(vol, srv, spare, true).await;
                // The scratch an EPUB's steps share lies there.
                crate::books::arena_taken();
                continue;
            }
        }
        match select4(REQS.receive(), PLAY.receive(), REQ.receive(), TURN.wait()).await {
            Either4::First(r) => {
                // (The card to a computer, a format: the personality that
                // follows ends this one.)
                if !srv.serve(vol, r, spare, false).await {
                    return None;
                }
                crate::books::arena_taken();
            }
            // The player is stopped already.
            Either4::Second(
                r @ (PlayReq::Stop
                | PlayReq::Cmd(Command::Stop | Command::Pause | Command::Shuffle(_) | Command::Repeat(_))),
            ) => {
                srv.play_req(r);
            }
            Either4::Second(r) => {
                srv.pending_play = Some(r);
                end();
                return None;
            }
            Either4::Third(c @ (Cmd::Start { .. } | Cmd::Tape(..))) => {
                end();
                return Some(c);
            }
            #[cfg(feature = "jack")]
            Either4::Third(Cmd::Jack) if crate::jack::on() => {
                end();
                return Some(Cmd::Jack);
            }
            // Meters, or a stop with nothing to stop.
            Either4::Third(_) => {}
            // `WANTED` says it.
            Either4::Fourth(()) => {}
        }
    }
    None
}

/// Something on the player wants the output or the microphone: the sound
/// card ends, the computer sees it unplugged.
pub fn end() {
    if ON.swap(false, Relaxed) {
        crate::usbdev::MODE.signal(crate::usbdev::Personality::Dev);
    }
}

/// # Safety
/// `b` is aligned and valid for a `Block`, and nobody else's.
#[inline(never)]
unsafe fn init(b: *mut Block) {
    let options = unpack(OPTIONS.load(Relaxed));
    let controls = critical_section::with(|cs| CONTROLS.borrow(cs).get());
    // SAFETY: the caller's; the PCM ring is the card task's, idle, word
    // aligned and longer than `RING` frames; the DAC's DMA and the engine
    // are its only users while the card runs.
    unsafe {
        b.cast::<u8>().write_bytes(0, core::mem::offset_of!(Block, class));
        (&raw mut (*b).class).write(None);
        // (The DAC gets the computer's volume with the ring's silence.)
        let code = computer_code(&controls);
        dac::set_volume(code, code);
        (&raw mut (*b).desk).write(Desk::new(code));
        let ring = core::slice::from_raw_parts(orpheus_proto::mem::SRAM3_PCM_RING as *const Cell<u32>, RING);
        (&raw mut (*b).engine).write(Engine {
            mem: b,
            options,
            card: options.card(),
            map: Map::default(),
            controls,
            player: Player::new(ring, TARGET),
            feedback: Feedback::new(controls.play_rate, TARGET as i32),
            recorder: Recorder::new(controls.effective_capture_rate(), ADC_WORDS as u32),
            play: None,
            capture: None,
            configured: false,
            asleep: false,
            adc: None,
            monitor_at: 0,
            hidden: options.source == Source::Microphone,
            peak: 0,
            levels: [Peaks::default(); 2],
            stats: Stats::default(),
        });
    }
}

/// Keep the ring, the ADC and the meters.
async fn converters(b: *mut Block) -> ! {
    // SAFETY: only the address is taken.
    let ring = unsafe { &raw mut (*b).adc };
    // SAFETY: written by `init`, used by this function alone.
    let desk = unsafe { &mut (*b).desk };
    let mut ms = 0;
    let mut beeps: Option<Beeps> = None;
    let mut dac_at = None;
    let mut under = FULL;
    loop {
        // The player's own voices, at its own volume: an alarm's beeps
        // instead of the computer's sound, the screen reader over it.
        let alarm = crate::audio::ALERT.load(Relaxed);
        let speech = crate::audio::speech_wanted();
        let rate = controls(|c| c.play_rate);
        if alarm != beeps.is_some() {
            beeps = alarm.then(|| Beeps::new(rate));
        }
        // (Resampled here, not in the critical section.)
        if let Some(more) = desk.wants() {
            if let Some(b) = beeps.as_mut() {
                more.iter_mut().for_each(|x| *x = b.next());
            }
            if speech {
                under = crate::audio::speech_over_computer(more, rate);
            }
        }
        let voice = match (alarm, speech) {
            (true, _) => Voice::Over(0),
            (false, true) => Voice::Over(under),
            _ => Voice::Quiet,
        };
        if voice == Voice::Quiet {
            under = FULL;
        }
        let (wanted, busy, code) = with(|e| {
            e.track();
            let code = desk.step(computer_code(&e.controls), USER_VOLUME.load(Relaxed), voice, &mut e.player);
            e.lay(desk);
            if ms >= 32 {
                e.meters(ms);
            }
            (e.adc_wanted(), e.play.is_some() || e.capture.is_some() || e.options.monitor, Some(code))
        })
        .unwrap_or_default();
        if let Some(code) = code.filter(|_| code != dac_at) {
            dac::set_volume(code, code);
            dac_at = Some(code);
        }
        if ms >= 32 {
            ms = 0;
        }
        if with(|e| e.adc != wanted).unwrap_or(false) {
            with(|e| e.adc = None);
            stop_adc();
            if let Some((i, rate)) = wanted {
                start_adc(i, rate, ring.cast()).await;
                with(|e| {
                    e.adc = wanted;
                    e.restart_recorder();
                });
            }
        }
        // Often enough to see the ring run low (3.5 ms before it is dry).
        // WAITS: hardware (the DAC's ring, the ADC)
        let step = if busy || voice != Voice::Quiet { 2 } else { 20 };
        Timer::after_millis(step).await;
        ms += step as u32;
    }
}

async fn start_adc(i: adc::Input, rate: u32, ring: *mut u32) {
    let (a, d) = i.default_gain();
    adc::start(i, rate, a, d, adc::Width::Bits32);
    set_gain(i, controls(|c| c.capture.volume));
    Timer::after_millis(adc::SETTLE_MS).await;
    // SAFETY: channel 6 is the recorder's, whose task this is; the ring is
    // the lent block's.
    unsafe { dma::Channel::steal(ADC_CH) }.start(
        adc::dma_mode(adc::Width::Bits32),
        adc::FIFO_ADDR,
        ring as u32,
        (ADC_WORDS * 4) as u32,
    );
}

fn stop_adc() {
    // SAFETY: as in `start_adc`.
    unsafe { dma::Channel::steal(ADC_CH) }.abort();
    adc::stop();
}

impl Engine {
    /// The player's voices over the next frames, and the microphone into
    /// the headphones, while it runs at the DAC's rate (the computer
    /// recording at another rate has it for itself).
    fn lay(&mut self, desk: &mut Desk) {
        let rate = self.controls.play_rate;
        let on = self.options.monitor && !self.controls.capture.mute;
        let Some((i, _)) = self.adc.filter(|a| on && a.1 == rate) else {
            return desk.lay(&mut self.player, None::<fn() -> i16>);
        };
        let (pos, len) = Self::adc_at(i);
        // SAFETY: the lent block's ring; only read here.
        let adc = unsafe { (&raw const (*self.mem).adc).cast::<u32>() };
        let at = &mut self.monitor_at;
        let next = || {
            // 4 ms behind the ADC; when it slips out of that, back to it.
            let behind = (pos + len - *at) % len;
            if behind == 0 || behind > len / 2 {
                *at = (pos + len - rate / 250) % len;
            }
            let x = Self::heard(adc, false, *at);
            *at = (*at + 1) % len;
            (x >> 16) as i16
        };
        desk.lay(&mut self.player, Some(next));
    }

    fn meters(&mut self, ms: u32) {
        let (p, i) = (core::mem::take(&mut self.player.peak), core::mem::take(&mut self.peak));
        self.levels[0].feed(&p, 2, ms);
        self.levels[1].feed(&[i], 1, ms);
    }
}

// ------------------------------------------------------------ the screen

#[must_use]
pub fn is_on() -> bool {
    ON.load(Relaxed)
}

/// The player's volume changed (a DAC code). True: the computer's volume
/// is the DAC's now, this one comes after the sound card (and is the
/// player's own voices' meanwhile).
pub fn user_volume(code: u8) -> bool {
    USER_VOLUME.store(code, Relaxed);
    is_on()
}

/// A computer would hear the microphone: the player has to show it.
#[must_use]
pub fn mic_wanted() -> bool {
    is_on()
        && with(|e| e.configured && !e.asleep && e.options.mic(e.capture.is_some(), e.controls.capture.mute))
            .unwrap_or(false)
}

/// Every UI loop, after its frame: the panel shows (or not) that the
/// microphone is recorded, and the screen reader said so if it is on.
pub fn mic_shown(shown: bool) {
    with(|e| e.hidden = e.options.source == Source::Microphone && !shown);
}

/// The radio is what the computer records.
#[must_use]
pub fn hears_radio() -> bool {
    unpack(OPTIONS.load(Relaxed)).source == Source::Radio
}

fn meter(p: &Peaks) -> Meter {
    let l = p.levels();
    let b = |v: [i16; 2]| v.map(|x| x.clamp(-60, 0) as i8);
    Meter { bar: b(l.bar), hold: b(l.hold), clip: l.clip }
}

/// What the screen shows; `cable`: a computer is connected.
#[inline(never)]
pub fn info(cable: bool) -> Info {
    if !is_on() {
        let phase = if FAILED.load(Relaxed) { Phase::Failed } else { Phase::Off };
        return Info { phase, controls: controls(|c| *c), ..Info::default() };
    }
    let i = with(|e| {
        let format = |rate, w: Option<Width>| w.map(|w| Format { rate, bits: w.bits() });
        let phase = match () {
            () if !cable || !e.configured => Phase::Waiting,
            () if e.asleep => Phase::Asleep,
            () if e.play.is_some() || e.capture.is_some() => Phase::Active,
            () => Phase::Ready,
        };
        let on = phase == Phase::Active;
        Info {
            phase,
            play: format(e.controls.play_rate, e.play).filter(|_| on),
            capture: format(e.controls.effective_capture_rate(), e.capture).filter(|_| on),
            controls: e.controls,
            out: meter(&e.levels[0]),
            input: meter(&e.levels[1]),
            gaps: e.player.dry.wrapping_add(e.player.overfull).wrapping_add(e.recorder.skipped),
        }
    });
    i.unwrap_or(Info { phase: Phase::Waiting, controls: controls(|c| *c), ..Info::default() })
}

/// A request of the screen. The personality itself is switched by
/// `UsbMode::Audio` and `ChargeOnly`.
pub fn request(r: Request, o: Options) {
    match r {
        Request::Start => {
            OPTIONS.store(pack(o), Relaxed);
            FAILED.store(false, Relaxed);
            ON.store(true, Relaxed);
        }
        Request::Stop => {
            FAILED.store(false, Relaxed);
            ON.store(false, Relaxed);
        }
        // (Full: the computer is not taking them.)
        Request::Key(k) => {
            let _ = KEYS.try_send(k);
        }
        Request::Volume(d) => {
            controls(|c| soundcard::volume_step(c, d));
        }
        Request::Gain(db) => {
            controls(|c| soundcard::set_gain(c, db));
            apply(Change::CaptureVolume);
        }
        Request::MuteOutput(m) => {
            controls(|c| c.play.mute = m);
        }
        Request::MuteInput(m) => controls(|c| c.capture.mute = m),
        Request::Apply => {
            let old = unpack(OPTIONS.swap(pack(o), Relaxed));
            if !is_on() {
                return;
            }
            if o.reconnects(&old) {
                crate::usbdev::MODE.signal(crate::usbdev::Personality::SoundCard);
            } else {
                with(|e| {
                    e.options = o;
                    // Until the next frame shows it.
                    e.hidden = o.source == Source::Microphone;
                    e.restart_recorder();
                });
            }
        }
    }
}

/// A volume key while the card is on: the computer's to act on. Returns
/// where the volume stands.
pub fn volume_key(delta: i8) -> (u8, u8) {
    request(
        Request::Key(if delta > 0 { MediaKey::VolumeUp } else { MediaKey::VolumeDown }),
        unpack(OPTIONS.load(Relaxed)),
    );
    volume()
}

#[must_use]
pub fn volume() -> (u8, u8) {
    controls(|c| soundcard::volume_level(c))
}

/// Developer channel: `usb audio [1] [stereo] [fm|loop|nomic] [monitor]` offers
/// the card (USB Audio 2.0, mono microphone without words), `usb audio
/// stats` reports, `usb audio key up|down|mute|play|next|prev`.
#[inline(never)]
pub fn test_command(rest: &[u8]) {
    let mut words = rest.split(|&b| b == b' ').filter(|w| !w.is_empty()).peekable();
    match words.peek() {
        Some(&b"stats") => stats_reply(),
        Some(&b"key") => {
            let k = match words.nth(1) {
                Some(b"up") => MediaKey::VolumeUp,
                Some(b"down") => MediaKey::VolumeDown,
                Some(b"mute") => MediaKey::Mute,
                Some(b"play") => MediaKey::PlayPause,
                Some(b"next") => MediaKey::Next,
                _ => MediaKey::Previous,
            };
            request(Request::Key(k), Options::default());
        }
        _ => {
            let mut o = Options::default();
            for w in words {
                match w {
                    b"1" => o.version = Version::Uac1,
                    b"stereo" => o.stereo = true,
                    b"fm" => o.source = Source::Radio,
                    b"loop" => o.source = Source::Loopback,
                    b"nomic" => o.source = Source::Off,
                    b"monitor" => o.monitor = true,
                    _ => {}
                }
            }
            crate::media::PLAY.clear();
            let _ = crate::media::PLAY.try_send(crate::media::PlayReq::Stop);
            request(Request::Start, o);
            crate::usbdev::MODE.signal(crate::usbdev::Personality::SoundCard);
        }
    }
}

#[inline(never)]
fn stats_reply() {
    let i = info(true);
    let s = with(|e| {
        (e.stats, e.player.dry, e.player.overfull, e.recorder.skipped, e.player.ring.fill(), e.feedback.ppm())
    });
    crate::audio::reply(|w| {
        w.s(b"uac phase=").u(i.phase as u64);
        let Some((s, dry, full, skipped, fill, ppm)) = s else { return };
        for (name, v) in [
            (&b" play="[..], i.play.map_or(0, |f| f.rate)),
            (b" capture=", i.capture.map_or(0, |f| f.rate)),
            (b" out=", s.out),
            (b" in=", s.input),
            (b" fb=", s.fb),
            (b" odd=", s.odd),
            (b" fail=", s.failed),
            (b" irq_us=", s.irq_us),
            (b" dry=", dry),
            (b" full=", full),
            (b" skipped=", skipped),
            (b" fill=", fill.max(0) as u32),
            (b" hs=", u32::from(usb::high_speed())),
        ] {
            w.s(name).u(u64::from(v));
        }
        w.s(if ppm < 0 { b" ppm=-" } else { b" ppm=" }).u(u64::from(ppm.unsigned_abs()));
        w.s(b" vol=").u(u64::from(dac_code(i.controls.play.volume, i.controls.play.mute)));
    });
}
