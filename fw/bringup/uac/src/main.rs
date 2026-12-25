//! `uac` — WP-UAC-0 bring-up image (milestone M16): is a USB sound card
//! possible on this controller? RAM only; nothing is written to NOR or the
//! card. Driven by `docs/status-inbox/UAC-0-device.md`.
//!
//! * **U-USB-12**: isochronous OUT (`0x01`), its feedback IN (`0x81`) and
//!   isochronous IN (`0x82`), one packet a millisecond, each packet one DMA
//!   started in the USB interrupt. The device is a minimal USB Audio 2.0
//!   card (48 or 44.1 kHz, S16, stereo out, mono in), so ALSA drives it;
//!   `tools/uac/iso_probe.py` drives it packet by packet.
//! * **U-USB-15**: the frame register (`sof run`, `sof`), and the feedback value
//!   computed from the DAC's DMA position once a packet.
//! * **U-AUD-14**: DAC and ADC run together from the start, both by DMA
//!   into RAM rings (`status`: both rates against T0, the FIFO error flags).
//! * **U-USB-16**: two interrupt IN endpoints on the one FIFO left
//!   (`share on`): `0x83` and `0x84`, the FIFO handed from one to the other.
//!
//! The DAC's digital volume is 0 (silent) unless `tone on`. The image
//! reboots into the installed firmware after 15 minutes without a command
//! or a stream.

#![no_std]
#![no_main]
#![allow(clippy::deref_addrof)]

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use atj2157_hal::dma::{self, Channel};
use atj2157_hal::usb::iso;
use atj2157_hal::{self as hal, adc, dac, executor, log, pac, time, usb, wdt};
use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_time::Timer;
use embassy_usb::control::{InResponse, OutResponse, Recipient, Request, RequestType};
use embassy_usb::descriptor::{SynchronizationType, UsageType};
use embassy_usb::types::InterfaceNumber;
use embassy_usb::{Builder, Config, Handler};
use embassy_usb_driver::{Direction, Endpoint, EndpointAddress, EndpointInfo, EndpointType};
use orpheus_proto::devchan::{self as dc, Info};
use orpheus_proto::{logring, mem};
use orpheus_usb::devchan::{DevChannel, Target};
use static_cell::{ConstStaticCell, StaticCell};

const DAC_CH: usize = 5;
const ADC_CH: usize = 6;
/// FIFOs, in allocation order.
const F_OUT: usize = 0;
const F_FB: usize = 1;
const F_IN: usize = 2;
const F_INT: usize = 3;
const EP_OUT: u8 = 0x01;
const EP_FB: u8 = 0x81;
const EP_IN: u8 = 0x82;
const EP_INT_A: u8 = 0x83;
const EP_INT_B: u8 = 0x84;
/// Room for 64 stereo frames (48 ± 1 expected) and 64 mono samples.
const OUT_MPS: u16 = 256;
const IN_MPS: u16 = 128;

/// DAC ring: 1,024 stereo frames (21 ms), and one packet more for a packet
/// that runs over the end.
const RING_FRAMES: usize = 1024;
const RING_BYTES: usize = RING_FRAMES * 4;
/// Frames between the DAC and the write position aimed at.
const TARGET: i32 = (RING_FRAMES / 2) as i32;
/// ADC ring: 1,024 mono samples.
const ADC_SAMPLES: usize = 1024;
/// Chain test: bytes per DMA (8 packets of 48 frames).
const CHAIN: usize = 1536;

#[repr(C, align(4))]
struct Aligned<const N: usize>([u8; N]);
static mut DAC_RING: Aligned<{ RING_BYTES + OUT_MPS as usize }> = Aligned([0; RING_BYTES + OUT_MPS as usize]);
static mut ADC_RING: Aligned<{ ADC_SAMPLES * 2 }> = Aligned([0; ADC_SAMPLES * 2]);
static mut IN_PKT: Aligned<{ IN_MPS as usize }> = Aligned([0; IN_MPS as usize]);
static mut FB_PKT: Aligned<4> = Aligned([0; 4]);
static mut CHAIN_BUF: Aligned<CHAIN> = Aligned([0; CHAIN]);
static mut INT_PKT: Aligned<8> = Aligned([0; 8]);

const SRC_MIC: u32 = 0;
const SRC_RAMP: u32 = 1;
const SRC_LOOP: u32 = 2;

static RATE: AtomicU32 = AtomicU32::new(48_000);
static SOURCE: AtomicU32 = AtomicU32::new(SRC_MIC);
static CHECK: AtomicBool = AtomicBool::new(false);
static HBW: AtomicU32 = AtomicU32::new(0);
static CHAIN_ON: AtomicBool = AtomicBool::new(false);
static SHARE: AtomicBool = AtomicBool::new(false);
static CONFIGURED: AtomicBool = AtomicBool::new(false);
static ALT_OUT: AtomicU32 = AtomicU32::new(0);
static ALT_IN: AtomicU32 = AtomicU32::new(0);
static LAST_USE_MS: AtomicU32 = AtomicU32::new(0);
/// What the supervisor does next: reboot target, re-attach, `sof`, rate.
static REBOOT: AtomicU32 = AtomicU32::new(NONE);
static ATTACH: AtomicU32 = AtomicU32::new(0); // 1 high speed, 2 full speed
static RESTART: AtomicBool = AtomicBool::new(false);
static SOF_RUN: AtomicBool = AtomicBool::new(false);
static NEW_RATE: AtomicU32 = AtomicU32::new(0);
/// The ADC's rate when it is not the DAC's (`arate`; 0 = the DAC's). Only
/// for reading `adc_hz`: the capture stream counts in the DAC's rate.
static ADC_RATE: AtomicU32 = AtomicU32::new(0);
const NONE: u32 = 0xFFFF_FFFF;

/// Everything the interrupt and the tasks count (reset by `zero`).
#[derive(Clone, Copy)]
struct Counts {
    /// T0 µs and the position trackers' totals at the last `zero`.
    since_us: u32,
    dac_frames: u32,
    dac_cnt: u32,
    adc_samples: u32,
    dac_er: u32,
    dac_full: u32,
    adc_er: u32,
    pos_jumps: u32,
    // OUT
    out_pkts: u32,
    out_frames: u32,
    out_len: [u32; 4], // nominal - 1, nominal, nominal + 1, other
    out_zero: u32,
    out_fail: u32,
    out_odd: u32,
    out_gap_min: u32,
    out_gap_max: u32,
    out_dma_max: u32,
    out_bad: u32,
    xruns: u32,
    fill_min: i32,
    fill_max: i32,
    // feedback
    fb_pkts: u32,
    fb_fail: u32,
    fb_min: u32,
    fb_max: u32,
    // IN
    in_pkts: u32,
    in_samples: u32,
    in_len: [u32; 4],
    in_fail: u32,
    in_gap_min: u32,
    in_gap_max: u32,
    in_dma_max: u32,
    irq_max: u32,
    // chain test
    chain_done: u32,
    chain_fail: u32,
    chain_bad: u32,
    chain_us_max: u32,
    // shared FIFO
    int_a: u32,
    int_b: u32,
    int_drop: u32,
}

const ZERO: Counts = Counts {
    since_us: 0,
    dac_frames: 0,
    dac_cnt: 0,
    adc_samples: 0,
    dac_er: 0,
    dac_full: 0,
    adc_er: 0,
    pos_jumps: 0,
    out_pkts: 0,
    out_frames: 0,
    out_len: [0; 4],
    out_zero: 0,
    out_fail: 0,
    out_odd: 0,
    out_gap_min: u32::MAX,
    out_gap_max: 0,
    out_dma_max: 0,
    out_bad: 0,
    xruns: 0,
    fill_min: i32::MAX,
    fill_max: i32::MIN,
    fb_pkts: 0,
    fb_fail: 0,
    fb_min: u32::MAX,
    fb_max: 0,
    in_pkts: 0,
    in_samples: 0,
    in_len: [0; 4],
    in_fail: 0,
    in_gap_min: u32::MAX,
    in_gap_max: 0,
    in_dma_max: 0,
    irq_max: 0,
    chain_done: 0,
    chain_fail: 0,
    chain_bad: 0,
    chain_us_max: 0,
    int_a: 0,
    int_b: 0,
    int_drop: 0,
};

/// State behind the critical section (USB interrupt and tasks).
struct Shared {
    c: Counts,
    /// Last DAC / ADC DMA position in the ring (frames / samples).
    dac_pos: usize,
    adc_pos: usize,
    last_cnt: u32,
    /// OUT: write position in the ring (bytes), frames queued.
    w: usize,
    fill: i32,
    fb: u32,
    out_last_us: u32,
    in_last_us: u32,
    ramp_out: Option<u16>,
    ramp_in: u16,
    /// IN: read position in the source ring.
    rd: usize,
}

static SHARED: Mutex<RefCell<Shared>> = Mutex::new(RefCell::new(Shared {
    c: ZERO,
    dac_pos: 0,
    adc_pos: 0,
    last_cnt: 0,
    w: 0,
    fill: 0,
    fb: 6 << 16,
    out_last_us: 0,
    in_last_us: 0,
    ramp_out: None,
    ramp_in: 0,
    rd: 0,
}));

/// Results of the last `sof` run.
static SOF: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];

fn dac_ring() -> *mut u8 {
    (&raw mut DAC_RING).cast()
}
fn adc_ring() -> *mut u8 {
    (&raw mut ADC_RING).cast()
}

/// Read a ring sample. `p` in bytes.
fn rd16(base: *mut u8, p: usize) -> u16 {
    // SAFETY: callers pass a ring and a byte position inside it, even; the
    // DMA engines write whole halfwords.
    unsafe { core::ptr::read_volatile(base.add(p).cast::<u16>()) }
}

impl Shared {
    /// Follow the two DMA positions. Must run more often than a ring lasts
    /// (21 ms): the packet interrupt and the 5 ms sampler call it.
    fn track(&mut self) {
        let left = dma::remaining_of(DAC_CH) as usize;
        if left <= RING_BYTES {
            let pos = ((RING_BYTES - left) / 4) % RING_FRAMES;
            let d = (pos + RING_FRAMES - self.dac_pos) % RING_FRAMES;
            if d > RING_FRAMES * 3 / 4 {
                self.c.pos_jumps += 1;
            } else {
                self.dac_pos = pos;
                self.c.dac_frames = self.c.dac_frames.wrapping_add(d as u32);
                self.fill -= d as i32;
            }
        } else {
            self.c.pos_jumps += 1;
        }
        let left = dma::remaining_of(ADC_CH) as usize;
        if left <= ADC_SAMPLES * 2 {
            let pos = ((ADC_SAMPLES * 2 - left) / 2) % ADC_SAMPLES;
            let d = (pos + ADC_SAMPLES - self.adc_pos) % ADC_SAMPLES;
            if d > ADC_SAMPLES * 3 / 4 {
                self.c.pos_jumps += 1;
            } else {
                self.adc_pos = pos;
                self.c.adc_samples = self.c.adc_samples.wrapping_add(d as u32);
            }
        } else {
            self.c.pos_jumps += 1;
        }
        let cnt = pac::dac::FIFO0_CNT.read() & 0xFFFF;
        self.c.dac_cnt = self.c.dac_cnt.wrapping_add(cnt.wrapping_sub(self.last_cnt) & 0xFFFF);
        self.last_cnt = cnt;
        let s = pac::dac::FIFOSTA.read();
        self.c.dac_full += (s >> 6) & 1;
        if s & (1 << 8) != 0 {
            self.c.dac_er += 1;
            pac::dac::FIFOSTA.write(1 << 8);
        }
        let s = pac::adc::ADC01_FIFOSTA.read();
        if s & (1 << 8) != 0 {
            self.c.adc_er += 1;
            pac::adc::ADC01_FIFOSTA.write(1 << 8);
        }
    }

    /// Put the write position half a ring ahead of the DAC.
    fn centre(&mut self) {
        self.w = ((self.dac_pos + TARGET as usize) % RING_FRAMES) * 4;
        self.fill = TARGET;
    }

    /// Feedback, 16.16 frames per microframe: the nominal rate plus what
    /// brings the fill back to the target in about half a second.
    fn feedback(&mut self) {
        let nominal = (u64::from(RATE.load(Relaxed)) * 65_536 / 8_000) as i32;
        let corr = ((TARGET - self.fill) * 16).clamp(-nominal / 100, nominal / 100);
        self.fb = (nominal + corr) as u32;
        self.c.fb_min = self.c.fb_min.min(self.fb);
        self.c.fb_max = self.c.fb_max.max(self.fb);
    }

    fn out_packet(&mut self) {
        let now = time::now_us_raw();
        if self.c.out_pkts != 0 {
            let gap = now.wrapping_sub(self.out_last_us);
            self.c.out_gap_min = self.c.out_gap_min.min(gap);
            self.c.out_gap_max = self.c.out_gap_max.max(gap);
        }
        self.out_last_us = now;
        self.track();
        let n = iso::count(F_OUT);
        if n == 0 {
            self.c.out_zero += 1;
            iso::flush(F_OUT);
            return;
        }
        if n > usize::from(OUT_MPS) || !n.is_multiple_of(4) {
            self.c.out_odd += 1;
            iso::flush(F_OUT);
            return;
        }
        // SAFETY: `w < RING_BYTES` and a packet fits behind the ring's end.
        let ok = unsafe { iso::start(F_OUT, dac_ring().add(self.w), n, false) } && iso::finish(F_OUT, 300);
        self.c.out_dma_max = self.c.out_dma_max.max(time::now_us_raw().wrapping_sub(now));
        if !ok {
            self.c.out_fail += 1;
            return;
        }
        if CHECK.load(Relaxed) {
            self.check(self.w, n);
        }
        let end = self.w + n;
        if end > RING_BYTES {
            // SAFETY: the overhang lies behind the ring, its place at the
            // start; both inside DAC_RING, not overlapping.
            unsafe {
                core::ptr::copy_nonoverlapping(dac_ring().add(RING_BYTES), dac_ring(), end - RING_BYTES)
            };
        }
        self.w = end % RING_BYTES;
        let frames = (n / 4) as u32;
        self.fill += frames as i32;
        self.c.out_pkts += 1;
        self.c.out_frames = self.c.out_frames.wrapping_add(frames);
        bucket(&mut self.c.out_len, frames);
        self.c.fill_min = self.c.fill_min.min(self.fill);
        self.c.fill_max = self.c.fill_max.max(self.fill);
        if self.fill < 64 || self.fill > RING_FRAMES as i32 - 64 {
            self.c.xruns += 1;
            self.centre();
        }
        self.feedback();
    }

    /// The host's ramp: left counts frames, right is its complement.
    fn check(&mut self, at: usize, n: usize) {
        for i in (0..n).step_by(4) {
            let (l, r) = (rd16(dac_ring(), at + i), rd16(dac_ring(), at + i + 2));
            if r != !l || self.ramp_out.is_some_and(|e| e != l) {
                self.c.out_bad += 1;
            }
            self.ramp_out = Some(l.wrapping_add(1));
        }
    }

    fn fb_packet(&mut self) {
        let p = (&raw mut FB_PKT).cast::<u8>();
        // SAFETY: only this handler uses FB_PKT, and the previous DMA from
        // it has ended (`finish`).
        let ok = unsafe {
            p.cast::<u32>().write_volatile(self.fb.to_le());
            iso::start(F_FB, p, 4, true)
        } && iso::finish(F_FB, 300);
        if ok { self.c.fb_pkts += 1 } else { self.c.fb_fail += 1 }
    }

    fn in_packet(&mut self) {
        let now = time::now_us_raw();
        if self.c.in_pkts != 0 {
            let gap = now.wrapping_sub(self.in_last_us);
            self.c.in_gap_min = self.c.in_gap_min.min(gap);
            self.c.in_gap_max = self.c.in_gap_max.max(gap);
        }
        self.in_last_us = now;
        self.track();
        let src = SOURCE.load(Relaxed);
        let (pos, len) =
            if src == SRC_LOOP { (self.dac_pos, RING_FRAMES) } else { (self.adc_pos, ADC_SAMPLES) };
        let nominal = RATE.load(Relaxed) / 1000;
        let avail = (pos + len - self.rd) % len;
        // One packet's worth stays behind; what came since goes out.
        let n = (avail as u32).saturating_sub(nominal).clamp(nominal - 1, nominal + 2);
        if avail as u32 > 8 * nominal || (avail as u32) < nominal {
            // Too far off (stream start, lost interrupts): start behind.
            self.rd = (pos + len - 2 * nominal as usize) % len;
        }
        let p = (&raw mut IN_PKT).cast::<u8>();
        for i in 0..n as usize {
            let at = (self.rd + i) % len;
            let v = match src {
                SRC_RAMP => {
                    self.ramp_in = self.ramp_in.wrapping_add(1);
                    self.ramp_in
                }
                SRC_LOOP => rd16(dac_ring(), at * 4),
                _ => rd16(adc_ring(), at * 2),
            };
            // SAFETY: `n` ≤ 50 samples fit IN_PKT; its last DMA has ended.
            unsafe { p.cast::<u16>().add(i).write_volatile(v.to_le()) };
        }
        self.rd = (self.rd + n as usize) % len;
        // SAFETY: as above.
        let ok = unsafe { iso::start(F_IN, p, n as usize * 2, true) } && iso::finish(F_IN, 300);
        self.c.in_dma_max = self.c.in_dma_max.max(time::now_us_raw().wrapping_sub(now));
        if ok {
            self.c.in_pkts += 1;
            self.c.in_samples = self.c.in_samples.wrapping_add(n);
            bucket(&mut self.c.in_len, n);
        } else {
            self.c.in_fail += 1;
        }
    }
}

/// Packet lengths: one below the nominal, nominal, one above, others.
fn bucket(h: &mut [u32; 4], frames: u32) {
    let nominal = RATE.load(Relaxed) / 1000;
    let i = (frames + 1).wrapping_sub(nominal) as usize;
    h[i.min(3)] += 1;
}

fn on_packet(k: usize) {
    let t = time::now_us_raw();
    critical_section::with(|cs| {
        let mut s = SHARED.borrow(cs).borrow_mut();
        match k {
            F_OUT => s.out_packet(),
            F_FB => s.fb_packet(),
            F_IN => s.in_packet(),
            _ => iso::close(k),
        }
        s.c.irq_max = s.c.irq_max.max(time::now_us_raw().wrapping_sub(t));
    });
}

/// (Re)start DAC and ADC at `rate`, both by DMA in reload mode, no
/// interrupts: the positions are read from the channels.
fn start_audio(rate: u32) {
    // SAFETY: channels 5 and 6 are this image's (01-hardware §6).
    let (d, a) = unsafe { (Channel::steal(DAC_CH), Channel::steal(ADC_CH)) };
    d.abort();
    a.abort();
    dac::set_rate(rate);
    adc::stop();
    let input = adc::Input::Mic { differential: true };
    let (analog, digital) = input.default_gain();
    let adc_rate = match ADC_RATE.load(Relaxed) {
        0 => rate,
        r => r,
    };
    adc::start(input, adc_rate, analog, digital, adc::Width::Bits16);
    pac::dac::FIFO0_CNT.write(0);
    pac::dac::FIFO0_CNT.write(1 << 16);
    critical_section::with(|cs| {
        let mut s = SHARED.borrow(cs).borrow_mut();
        d.start(dac::DMA_MODE_S16 | dma::mode::RELOAD, dac_ring() as u32, dac::FIFO0_ADDR, RING_BYTES as u32);
        a.start(
            adc::dma_mode(adc::Width::Bits16),
            adc::FIFO_ADDR,
            adc_ring() as u32,
            (ADC_SAMPLES * 2) as u32,
        );
        RATE.store(rate, Relaxed);
        s.dac_pos = 0;
        s.adc_pos = 0;
        s.last_cnt = 0;
        s.centre();
        s.feedback();
        s.c = ZERO;
        s.c.since_us = time::now_us_raw();
    });
}

fn zero_counts() {
    critical_section::with(|cs| {
        let mut s = SHARED.borrow(cs).borrow_mut();
        s.track();
        s.c = ZERO;
        s.c.since_us = time::now_us_raw();
        s.ramp_out = None;
    });
    let _ = iso::take_events();
}

// --------------------------------------------------------------- the class

struct Uac {
    /// Interface numbers of the two streams.
    play: u8,
    capture: u8,
}

const CLOCK_ID: u8 = 1;

fn open_out() {
    iso::open(&iso::Setup { fifo: F_FB, ep: EP_FB, max_packet: 4, transactions: HBW.load(Relaxed) as u8 });
    if CHAIN_ON.load(Relaxed) {
        // The chain task runs the FIFO's DMA; no interrupt.
        iso::open(&iso::Setup { fifo: F_OUT, ep: EP_OUT, max_packet: OUT_MPS, transactions: 0 });
        iso::mask(F_OUT);
    } else {
        iso::open(&iso::Setup { fifo: F_OUT, ep: EP_OUT, max_packet: OUT_MPS, transactions: 0 });
    }
}

fn silence() {
    // SAFETY: inside DAC_RING; the DAC's DMA only reads it, and the OUT
    // FIFO is closed.
    unsafe { core::ptr::write_bytes(dac_ring(), 0, RING_BYTES) };
}

impl Handler for Uac {
    fn reset(&mut self) {
        ALT_OUT.store(0, Relaxed);
        ALT_IN.store(0, Relaxed);
        CONFIGURED.store(false, Relaxed);
        silence();
    }
    fn configured(&mut self, on: bool) {
        CONFIGURED.store(on, Relaxed);
    }
    fn set_alternate_setting(&mut self, iface: InterfaceNumber, alt: u8) {
        let i: u8 = iface.into();
        if i == self.play {
            iso::close(F_OUT);
            iso::close(F_FB);
            ALT_OUT.store(u32::from(alt), Relaxed);
            critical_section::with(|cs| {
                let mut s = SHARED.borrow(cs).borrow_mut();
                s.track();
                s.centre();
                s.feedback();
                s.ramp_out = None;
            });
            if alt == 1 { open_out() } else { silence() }
        } else if i == self.capture {
            iso::close(F_IN);
            ALT_IN.store(u32::from(alt), Relaxed);
            if alt == 1 {
                iso::open(&iso::Setup {
                    fifo: F_IN,
                    ep: EP_IN,
                    max_packet: IN_MPS,
                    transactions: HBW.load(Relaxed) as u8,
                });
            }
        }
    }
    fn control_out(&mut self, r: Request, data: &[u8]) -> Option<OutResponse> {
        if r.request_type != RequestType::Class || r.recipient != Recipient::Interface {
            return None;
        }
        // SET CUR of the clock's frequency (UAC2 §5.2.5.1.1).
        let f = <[u8; 4]>::try_from(data).map(u32::from_le_bytes);
        Some(match (r.index >> 8, r.request, r.value, f) {
            (e, 1, 0x0100, Ok(f @ (44_100 | 48_000))) if e == u16::from(CLOCK_ID) => {
                NEW_RATE.store(f, Relaxed);
                OutResponse::Accepted
            }
            _ => OutResponse::Rejected,
        })
    }
    fn control_in<'a>(&'a mut self, r: Request, buf: &'a mut [u8]) -> Option<InResponse<'a>> {
        if r.request_type != RequestType::Class || r.recipient != Recipient::Interface {
            return None;
        }
        if r.index >> 8 != u16::from(CLOCK_ID) {
            return Some(InResponse::Rejected);
        }
        let n = match (r.request, r.value) {
            (1, 0x0100) => {
                let new = NEW_RATE.load(Relaxed);
                let v = if new != 0 { new } else { RATE.load(Relaxed) };
                buf[..4].copy_from_slice(&v.to_le_bytes());
                4
            }
            (1, 0x0200) => {
                buf[0] = 1;
                1
            }
            (2, 0x0100) => {
                buf[..2].copy_from_slice(&2u16.to_le_bytes());
                for (i, f) in [44_100u32, 48_000].into_iter().enumerate() {
                    let at = 2 + 12 * i;
                    buf[at..at + 4].copy_from_slice(&f.to_le_bytes());
                    buf[at + 4..at + 8].copy_from_slice(&f.to_le_bytes());
                    buf[at + 8..at + 12].copy_from_slice(&0u32.to_le_bytes());
                }
                26
            }
            _ => return Some(InResponse::Rejected),
        };
        Some(InResponse::Accepted(&buf[..n.min(usize::from(r.length))]))
    }
}

fn info(ep: u8, ep_type: EndpointType, max_packet_size: u16, interval_ms: u8) -> EndpointInfo {
    EndpointInfo { addr: EndpointAddress::from(ep), ep_type, max_packet_size, interval_ms }
}

/// The descriptors (USB Audio 2.0 §4): clock 1; USB stream 2 → headphones
/// 3; microphone 4 → USB stream 5. Then a vendor interface with the two
/// interrupt endpoints.
fn interfaces(b: &mut Builder<'static, usb::Driver>) -> Uac {
    const CS_IF: u8 = 0x24;
    const CS_EP: u8 = 0x25;
    let mut f = b.function(1, 0, 0x20);
    let ac_body: [&[u8]; 5] = [
        &[0x0A, CLOCK_ID, 0x03, 0x07, 0, 0],
        &[0x02, 2, 0x01, 0x01, 0, CLOCK_ID, 2, 3, 0, 0, 0, 0, 0, 0, 0],
        &[0x03, 3, 0x02, 0x03, 0, 2, CLOCK_ID, 0, 0, 0],
        &[0x02, 4, 0x01, 0x02, 0, CLOCK_ID, 1, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x03, 5, 0x01, 0x01, 0, 4, CLOCK_ID, 0, 0, 0],
    ];
    let total: usize = 9 + ac_body.iter().map(|d| d.len() + 2).sum::<usize>();
    {
        let mut i = f.interface();
        let mut a = i.alt_setting(1, 1, 0x20, None);
        a.descriptor(CS_IF, &[1, 0x00, 0x02, 0x08, total as u8, (total >> 8) as u8, 0]);
        for d in ac_body {
            a.descriptor(CS_IF, d);
        }
    }
    let stream = |terminal: u8, channels: u8, config: u8| {
        ([1, terminal, 0, 1, 1, 0, 0, 0, channels, config, 0, 0, 0, 0], [2u8, 1, 2, 16])
    };
    let (play, capture);
    {
        let mut i = f.interface();
        play = i.interface_number().into();
        let _ = i.alt_setting(1, 2, 0x20, None);
        let mut a = i.alt_setting(1, 2, 0x20, None);
        let (general, format) = stream(2, 2, 3);
        a.descriptor(CS_IF, &general);
        a.descriptor(CS_IF, &format);
        let ep = a.alloc_endpoint_out(EndpointType::Isochronous, Some(EP_OUT.into()), OUT_MPS, 4);
        a.endpoint_descriptor(ep.info(), SynchronizationType::Asynchronous, UsageType::DataEndpoint, &[]);
        a.descriptor(CS_EP, &[1, 0, 0, 0, 0, 0]);
        let ep = a.alloc_endpoint_in(EndpointType::Isochronous, Some(EP_FB.into()), 4, 4);
        a.endpoint_descriptor(
            ep.info(),
            SynchronizationType::NoSynchronization,
            UsageType::FeedbackEndpoint,
            &[],
        );
    }
    {
        let mut i = f.interface();
        capture = i.interface_number().into();
        let _ = i.alt_setting(1, 2, 0x20, None);
        let mut a = i.alt_setting(1, 2, 0x20, None);
        let (general, format) = stream(5, 1, 0);
        a.descriptor(CS_IF, &general);
        a.descriptor(CS_IF, &format);
        let ep = a.alloc_endpoint_in(EndpointType::Isochronous, Some(EP_IN.into()), IN_MPS, 4);
        a.endpoint_descriptor(ep.info(), SynchronizationType::Asynchronous, UsageType::DataEndpoint, &[]);
        a.descriptor(CS_EP, &[1, 0, 0, 0, 0, 0]);
    }
    drop(f);
    let mut f = b.function(0xFF, 0, 0);
    let mut i = f.interface();
    let mut a = i.alt_setting(0xFF, 0, 0, None);
    let ep = a.alloc_endpoint_in(EndpointType::Interrupt, Some(EP_INT_A.into()), 8, 5);
    debug_assert!(ep.info().addr.direction() == Direction::In);
    let none = SynchronizationType::NoSynchronization;
    a.endpoint_descriptor(ep.info(), none, UsageType::DataEndpoint, &[]);
    // The second one has no FIFO of its own (the driver has none left).
    a.endpoint_descriptor(&info(EP_INT_B, EndpointType::Interrupt, 8, 5), none, UsageType::DataEndpoint, &[]);
    Uac { play, capture }
}

// ------------------------------------------------------ developer channel

static REPLY: Mutex<RefCell<Reply>> = Mutex::new(RefCell::new(Reply { b: [0; 1024], n: 0 }));

struct Reply {
    b: [u8; 1024],
    n: usize,
}

impl Reply {
    fn s(&mut self, s: &str) -> &mut Self {
        for &c in s.as_bytes() {
            self.c(c);
        }
        self
    }
    fn c(&mut self, c: u8) {
        if let Some(d) = self.b.get_mut(self.n) {
            *d = c;
            self.n += 1;
        }
    }
    fn u(&mut self, v: u32) -> &mut Self {
        log::decimal(v, |c| self.c(c));
        self
    }
    fn i(&mut self, v: i32) -> &mut Self {
        if v < 0 {
            self.c(b'-');
        }
        self.u(v.unsigned_abs())
    }
    fn h(&mut self, v: u32) -> &mut Self {
        for i in (0..8).rev() {
            self.c(b"0123456789abcdef"[((v >> (4 * i)) & 15) as usize]);
        }
        self
    }
    /// ` name=value`
    fn kv(&mut self, k: &str, v: u32) -> &mut Self {
        self.s(" ").s(k).s("=").u(v)
    }
    /// Per second × 10, over `us`.
    fn rate(&mut self, k: &str, n: u32, us: u32) -> &mut Self {
        let v = (u64::from(n) * 10_000_000 / u64::from(us.max(1))) as u32;
        self.kv(k, v / 10).s(".").u(v % 10)
    }
}

fn reply(f: impl FnOnce(&mut Reply)) {
    critical_section::with(|cs| {
        let mut r = REPLY.borrow(cs).borrow_mut();
        r.n = 0;
        f(&mut r);
    });
}

fn status() {
    let (c, fill, fb, us) = critical_section::with(|cs| {
        let mut s = SHARED.borrow(cs).borrow_mut();
        s.track();
        let us = time::now_us_raw().wrapping_sub(s.c.since_us);
        (s.c, s.fill, s.fb, us)
    });
    let ev = iso::take_events();
    let lens = |r: &mut Reply, h: &[u32; 4]| {
        r.s(" len-1/0/+1/x=").u(h[0]).s("/").u(h[1]).s("/").u(h[2]).s("/").u(h[3]);
    };
    reply(|r| {
        r.s("run rate=").u(RATE.load(Relaxed)).kv("us", us).kv("hs", u32::from(usb::high_speed()));
        r.kv("alt_out", ALT_OUT.load(Relaxed)).kv("alt_in", ALT_IN.load(Relaxed));
        r.kv("src", SOURCE.load(Relaxed)).kv("hbw", HBW.load(Relaxed)).kv("irq_max_us", c.irq_max);
        r.s("\nduplex").rate("dac_hz", c.dac_frames, us).rate("dac_cnt_hz", c.dac_cnt / 2, us);
        r.rate("adc_hz", c.adc_samples, us);
        r.kv("dac_er", c.dac_er).kv("dac_full", c.dac_full).kv("adc_er", c.adc_er).kv("jumps", c.pos_jumps);
        r.s("\nout").kv("pkts", c.out_pkts).kv("frames", c.out_frames);
        lens(r, &c.out_len);
        r.kv("zero", c.out_zero).kv("odd", c.out_odd).kv("fail", c.out_fail).kv("bad", c.out_bad);
        r.kv("gap_min", c.out_gap_min).kv("gap_max", c.out_gap_max).kv("dma_us", c.out_dma_max);
        r.s("\nfill now=").i(fill).s(" min=").i(c.fill_min).s(" max=").i(c.fill_max).kv("xruns", c.xruns);
        r.s("\nfb").kv("pkts", c.fb_pkts).kv("fail", c.fb_fail).s(" now=").h(fb);
        r.s(" min=").h(c.fb_min).s(" max=").h(c.fb_max);
        r.s("\nin").kv("pkts", c.in_pkts).kv("samples", c.in_samples);
        lens(r, &c.in_len);
        r.kv("fail", c.in_fail).kv("gap_min", c.in_gap_min).kv("gap_max", c.in_gap_max);
        r.kv("dma_us", c.in_dma_max);
        r.s("\niso").kv("seq_err", ev[0]).kv("abort", ev[1]).kv("zlp_tx", ev[2]).kv("zlp_rx", ev[3]);
        r.s("\nchain").kv("done", c.chain_done).kv("fail", c.chain_fail).kv("bad", c.chain_bad);
        r.kv("us_max", c.chain_us_max);
        r.s("\nshare").kv("a", c.int_a).kv("b", c.int_b).kv("dropped", c.int_drop);
    });
}

struct Fw;

/// `on` / `off`.
fn onoff(w: &[u8]) -> Option<bool> {
    match w {
        b"on" => Some(true),
        b"off" => Some(false),
        _ => None,
    }
}

fn command(cmd: &[u8]) -> bool {
    let (verb, arg) = match cmd.iter().position(|&b| b == b' ') {
        Some(i) => (&cmd[..i], &cmd[i + 1..]),
        None => (cmd, &b""[..]),
    };
    let done = |a: Option<bool>, f: &dyn Fn(bool)| a.map(f).is_some();
    let ok = match verb {
        b"status" => {
            status();
            return true;
        }
        b"zero" => {
            zero_counts();
            true
        }
        b"rate" => {
            let f = match arg {
                b"44100" => 44_100,
                b"48000" => 48_000,
                _ => 0,
            };
            NEW_RATE.store(f, Relaxed);
            f != 0
        }
        b"arate" => {
            let f = arg
                .iter()
                .filter(|c| c.is_ascii_digit())
                .fold(0u32, |n, c| n.saturating_mul(10).saturating_add(u32::from(c - b'0')));
            let ok = f == 0 || adc::rate_supported(f);
            if ok {
                ADC_RATE.store(f, Relaxed);
                RESTART.store(true, Relaxed);
            }
            ok
        }
        b"in" => {
            let s = match arg {
                b"mic" => Some(SRC_MIC),
                b"ramp" => Some(SRC_RAMP),
                b"loop" => Some(SRC_LOOP),
                _ => None,
            };
            s.map(|s| SOURCE.store(s, Relaxed)).is_some()
        }
        b"check" => done(onoff(arg), &|on| CHECK.store(on, Relaxed)),
        // The three below take effect when the host opens the stream next.
        b"hbw" => match arg {
            [d @ b'0'..=b'3'] => {
                HBW.store(u32::from(d - b'0'), Relaxed);
                true
            }
            _ => false,
        },
        b"chain" => done(onoff(arg), &|on| CHAIN_ON.store(on, Relaxed)),
        b"share" => done(onoff(arg), &|on| SHARE.store(on, Relaxed)),
        b"tone" => done(onoff(arg), &|on| {
            // −30 dB: 80 steps of 0.375 dB below full scale.
            let v = if on { dac::VOL_0DB - 80 } else { 0 };
            dac::set_volume(v, v);
        }),
        b"fs" => done(onoff(arg), &|on| ATTACH.store(if on { 2 } else { 1 }, Relaxed)),
        b"sof" if arg == b"run" => {
            SOF_RUN.store(true, Relaxed);
            true
        }
        b"sof" => {
            let v: [u32; 8] = core::array::from_fn(|i| SOF[i].load(Relaxed));
            reply(|r| {
                r.s("sof first=").h(v[0]).s(" last=").h(v[1]).s(" bits=").h(v[2]);
                r.kv("changes", v[3]).kv("us", v[4]).kv("dt_min", v[5]).kv("dt_max", v[6]);
                r.kv("frames", v[7]);
            });
            return true;
        }
        b"regs" => {
            let (i, d, a) = (iso::regs(), dac::regs(), adc::regs());
            reply(|r| {
                r.s("fifocf fifomap epmap gimr1 gisr1 gisr2 dmastat isoeasr\n");
                for v in i {
                    r.h(v).s(" ");
                }
                r.s("\ndac digctl fifoctl pa vol; adc clk ctl ch0 mic fifoctl fifosta aux\n");
                for v in d.into_iter().chain(a) {
                    r.h(v).s(" ");
                }
            });
            return true;
        }
        _ => false,
    };
    reply(|r| {
        r.s(if ok { "ok" } else { "bad command" });
    });
    ok
}

impl Target for Fw {
    fn info(&mut self) -> Info {
        Info {
            version: dc::VERSION,
            uptime_ms: (time::now_us() / 1000) as u32,
            flags: u16::from(usb::high_speed()),
            build_id: *b"bringup-uac\0\0\0\0\0",
            reserved: usb::SETUPS.load(Relaxed),
            ..Info::default()
        }
    }
    fn read_mem(&mut self, addr: u32, buf: &mut [u8]) -> bool {
        // Words where possible: several blocks read as 0 by byte.
        let words = addr.is_multiple_of(4) && buf.len().is_multiple_of(4);
        for (i, w) in buf.chunks_mut(4).enumerate() {
            let a = addr as usize + 4 * i;
            if words {
                // SAFETY: development PEEK: the host names the address;
                // aligned reads on this SoC do not fault.
                w.copy_from_slice(&unsafe { core::ptr::read_volatile(a as *const u32) }.to_le_bytes());
            } else {
                for (j, b) in w.iter_mut().enumerate() {
                    // SAFETY: as above.
                    *b = unsafe { core::ptr::read_volatile((a + j) as *const u8) };
                }
            }
        }
        true
    }
    fn read_frame(&mut self, offset: u32, buf: &mut [u8]) -> usize {
        let n = buf.len().min((mem::FB_SIZE.saturating_sub(offset)) as usize);
        self.read_mem(mem::FB_BASE + offset, &mut buf[..n]);
        n
    }
    fn read_log(&mut self, offset: u32, buf: &mut [u8]) -> usize {
        let n = buf.len().min(logring::SIZE.saturating_sub(offset as usize));
        self.read_mem(logring::ALT_BASE + offset, &mut buf[..n]);
        n
    }
    fn stats(&mut self, _group: u16, out: &mut [u32]) -> usize {
        out[0] = usb::RESETS.load(Relaxed);
        out[1] = usb::SETUPS.load(Relaxed);
        out[2] = usb::DMA_ERRORS.load(Relaxed);
        out[3] = executor::idle_us();
        4
    }
    fn keys(&mut self, _events: &[(u8, bool)]) {}
    fn request_reboot(&mut self, target: u16) {
        REBOOT.store(u32::from(target), Relaxed);
    }
    fn development(&self) -> bool {
        true
    }
    fn test_command(&mut self, data: &[u8]) -> bool {
        LAST_USE_MS.store((time::now_us() / 1000) as u32, Relaxed);
        command(data)
    }
    fn test_reply(&mut self, buf: &mut [u8]) -> usize {
        critical_section::with(|cs| {
            let r = REPLY.borrow(cs).borrow();
            let n = r.n.min(buf.len());
            buf[..n].copy_from_slice(&r.b[..n]);
            n
        })
    }
}

// ----------------------------------------------------------------- tasks

type UsbDev = embassy_usb::UsbDevice<'static, usb::Driver>;

#[embassy_executor::task]
async fn usb_task(mut dev: UsbDev) -> ! {
    dev.run().await
}

/// Watch the frame register for a quarter of a second, spinning (the USB
/// interrupt still runs): which bits move, how often, how evenly.
fn sof_run() {
    let t0 = time::now_us_raw();
    let first = iso::frame_raw();
    let (mut last, mut bits, mut changes) = (first, 0, 0u32);
    let (mut at, mut lo, mut hi, mut frames) = (t0, u32::MAX, 0, 0u32);
    loop {
        let now = time::now_us_raw();
        if now.wrapping_sub(t0) >= 250_000 {
            break;
        }
        let v = iso::frame_raw();
        if v != last {
            bits |= v ^ last;
            frames += (v.wrapping_sub(last)) & 0x7FF;
            if changes > 0 {
                let dt = now.wrapping_sub(at);
                lo = lo.min(dt);
                hi = hi.max(dt);
            }
            at = now;
            changes += 1;
            last = v;
        }
    }
    for (s, v) in SOF.iter().zip([first, last, bits, changes, 250_000, lo, hi, frames]) {
        s.store(v, Relaxed);
    }
}

#[embassy_executor::task]
async fn supervisor() {
    loop {
        Timer::after_millis(5).await;
        critical_section::with(|cs| SHARED.borrow(cs).borrow_mut().track());
        let f = NEW_RATE.load(Relaxed);
        if f != 0 {
            if f != RATE.load(Relaxed) {
                start_audio(f);
            }
            NEW_RATE.store(0, Relaxed);
        }
        if RESTART.swap(false, Relaxed) {
            start_audio(RATE.load(Relaxed));
        }
        if SOF_RUN.swap(false, Relaxed) {
            Timer::after_millis(20).await;
            sof_run();
        }
        match ATTACH.swap(0, Relaxed) {
            0 => {}
            how => {
                Timer::after_millis(50).await;
                usb::set_attached(false);
                iso::force_full_speed(how == 2);
                Timer::after_millis(300).await;
                usb::set_attached(true);
            }
        }
        let now = (time::now_us() / 1000) as u32;
        if ALT_OUT.load(Relaxed) + ALT_IN.load(Relaxed) != 0 {
            LAST_USE_MS.store(now, Relaxed);
        }
        let idle = now.wrapping_sub(LAST_USE_MS.load(Relaxed)) > 15 * 60_000;
        let r = REBOOT.load(Relaxed);
        if r != NONE || idle {
            Timer::after_millis(50).await;
            dac::set_volume(0, 0);
            log::line(if idle { b"uac: idle, rebooting" } else { b"uac: reboot requested" });
            let adfu = r == u32::from(dc::REBOOT_ADFU);
            wdt::reboot(if adfu { wdt::Target::Adfu } else { wdt::Target::Normal });
        }
    }
}

/// `chain on`: one DMA over many packets, as the bulk data phases use it:
/// does the controller pack isochronous packets one behind the other?
#[embassy_executor::task]
async fn chain() {
    let buf = (&raw mut CHAIN_BUF).cast::<u8>();
    let mut expect: Option<u16> = None;
    loop {
        Timer::after_millis(1).await;
        if !CHAIN_ON.load(Relaxed) || ALT_OUT.load(Relaxed) == 0 {
            expect = None;
            continue;
        }
        let t0 = time::now_us_raw();
        // SAFETY: only this task uses CHAIN_BUF; the DMA ends (or is
        // stopped) below before the buffer is read or used again.
        if !unsafe { iso::start(F_OUT, buf, CHAIN, false) } {
            continue;
        }
        let ok = loop {
            match iso::state(F_OUT) {
                iso::Dma::Done => break true,
                iso::Dma::Failed => break false,
                iso::Dma::Busy if time::now_us_raw().wrapping_sub(t0) > 50_000 => break false,
                iso::Dma::Busy => Timer::after_micros(200).await,
            }
        };
        let us = time::now_us_raw().wrapping_sub(t0);
        if !ok {
            let _ = iso::finish(F_OUT, 0);
        }
        let mut bad = 0;
        if ok {
            for i in (0..CHAIN).step_by(4) {
                // SAFETY: inside CHAIN_BUF, whose DMA has ended.
                let (l, r) = unsafe {
                    (buf.add(i).cast::<u16>().read_volatile(), buf.add(i + 2).cast::<u16>().read_volatile())
                };
                if r != !l || expect.is_some_and(|e| e != l) {
                    bad += 1;
                }
                expect = Some(l.wrapping_add(1));
            }
        }
        critical_section::with(|cs| {
            let c = &mut SHARED.borrow(cs).borrow_mut().c;
            if ok {
                c.chain_done += 1
            } else {
                c.chain_fail += 1
            }
            c.chain_bad += bad;
            c.chain_us_max = c.chain_us_max.max(us);
        });
    }
}

/// `share on`: a report on `0x83`, one on `0x84`, and so on, every 20 ms,
/// all through FIFO 3. A report's first byte is its endpoint, the second a
/// counter per endpoint: the host sees at once if one came the wrong way.
#[embassy_executor::task]
async fn share() {
    let buf = (&raw mut INT_PKT).cast::<u8>();
    let mut seq = [0u8; 2];
    let mut turn = 0usize;
    loop {
        Timer::after_millis(20).await;
        if !SHARE.load(Relaxed) || !CONFIGURED.load(Relaxed) {
            continue;
        }
        let ep = [EP_INT_A, EP_INT_B][turn];
        iso::share_in(F_INT, ep, 8);
        // SAFETY: only this task uses INT_PKT, and its last DMA has ended.
        let mut ok = unsafe {
            for i in 0..8 {
                buf.add(i).write_volatile(if i == 0 { ep } else { seq[turn] });
            }
            iso::start(F_INT, buf, 8, true)
        } && iso::finish(F_INT, 300);
        // The host has it when the FIFO is empty again.
        let mut waited = 0;
        while ok && !iso::fifo_empty(F_INT) {
            Timer::after_millis(1).await;
            waited += 1;
            if waited > 200 {
                iso::flush(F_INT);
                ok = false;
            }
        }
        critical_section::with(|cs| {
            let c = &mut SHARED.borrow(cs).borrow_mut().c;
            match (ok, turn) {
                (false, _) => c.int_drop += 1,
                (true, 0) => c.int_a += 1,
                (true, _) => c.int_b += 1,
            }
        });
        if ok {
            seq[turn] = seq[turn].wrapping_add(1);
        }
        turn ^= 1;
    }
}

static MAIN: StaticCell<executor::MainExecutor> = StaticCell::new();
static CONFIG_DESC: ConstStaticCell<[u8; 512]> = ConstStaticCell::new([0; 512]);
static BOS_DESC: ConstStaticCell<[u8; 256]> = ConstStaticCell::new([0; 256]);
static MSOS_DESC: ConstStaticCell<[u8; 256]> = ConstStaticCell::new([0; 256]);
static CONTROL_BUF: ConstStaticCell<[u8; 4096]> = ConstStaticCell::new([0; 4096]);
static DEVCHAN: StaticCell<DevChannel<Fw>> = StaticCell::new();
static UAC: StaticCell<Uac> = StaticCell::new();

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    log::init();
    log::line(b"uac: start");
    hal::init();
    wdt::start(pac::rtc::wd::PERIOD_5S6);
    wdt::feed_from_idle(true);

    // Silent: digital volume 0 (`tone on` raises it to -30 dB).
    dac::power_up(48_000, 0);
    start_audio(48_000);
    iso::set_handler(on_packet);

    let driver = usb::Driver::new();
    let mut config = Config::new(dc::DEV_VID, dc::DEV_PID);
    config.manufacturer = Some("orpheus");
    config.product = Some("YM03 bring-up (uac)");
    config.serial_number = Some("0001");
    config.max_power = 100;
    config.max_packet_size_0 = 64;
    config.composite_with_iads = true;
    config.device_class = 0xEF;
    config.device_sub_class = 0x02;
    config.device_protocol = 0x01;
    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESC.take(),
        BOS_DESC.take(),
        MSOS_DESC.take(),
        CONTROL_BUF.take(),
    );
    let class = interfaces(&mut builder);
    builder.handler(DEVCHAN.init(DevChannel::new(Fw)));
    builder.handler(UAC.init(class));
    let dev = builder.build();

    MAIN.init(executor::MainExecutor::new()).run(|s: Spawner| {
        s.spawn(usb_task(dev).unwrap());
        s.spawn(supervisor().unwrap());
        s.spawn(chain().unwrap());
        s.spawn(share().unwrap());
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    hal::panic(info)
}
