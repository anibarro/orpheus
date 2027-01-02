//! The microphone in the headphones (AU-13c, 04 §5.2; `voice-rec`): the
//! capture ring read a few milliseconds behind the ADC into a short ring of
//! the DAC's, at the recording's rate, through `orpheus_rec::monitor` (quiet,
//! faded in, cut when it howls).
//!
//! The DAC's DMA interrupt does it ([`on_dac`], resident), so neither the
//! encoder nor the card holds it up. The card task has the DAC to itself
//! while it records: no player, no key clicks, no speech. The recorder
//! processes the capture ring in place, so it waits with each half until
//! this has read past it ([`let_by`]).
//!
//! Not tried on a player.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed};

use atj2157_hal::interrupt::Level;
use atj2157_hal::{dac, dma};
use critical_section::Mutex;
use embassy_time::Timer;
use orpheus_proto::mem::SRAM3_PCM_RING;
use orpheus_rec::monitor::{Monitor, State};

const DAC_CH: usize = 5;
const ADC_CH: usize = dma::RING_CH;
/// The DAC's ring: two halves of 128 frames (2.7 ms each at 48 kHz, 8 ms at
/// 16 kHz), at the start of the PCM ring.
const HALF: usize = 128;
/// How far behind the ADC a half is read: at least one half (all of it must
/// be there) and at most two and a half; outside of that back to between.
const LEAST: usize = HALF + 16;
const MOST: usize = HALF * 5 / 2;
const START: usize = HALF * 7 / 4;

#[derive(Clone, Copy)]
struct Tap {
    m: Monitor,
    /// The capture ring (mono, 16 bits), its length less one (a power of
    /// two), the next sample.
    ring: *const i16,
    mask: usize,
    at: usize,
}

// SAFETY: a pointer into the card task's arena, read by the interrupt only
// between `start` and `stop`.
unsafe impl Send for Tap {}

static TAP: Mutex<Cell<Option<Tap>>> = Mutex::new(Cell::new(None));
/// [`let_by`]'s wait in ms; 0 while the monitor is off.
static LET_BY: AtomicU8 = AtomicU8::new(0);
/// It howled: off until the setting is switched off and on, or the app left.
static CUT: AtomicBool = AtomicBool::new(false);

/// The alert's phase step a sample while it beeps ([`beep`]), else 0; its
/// phase.
static BEEP: AtomicU32 = AtomicU32::new(0);
static PHASE: AtomicU32 = AtomicU32::new(0);
/// The rate it plays at.
static HZ: AtomicU32 = AtomicU32::new(48_000);

/// The alert's tone in place of the microphone, or not. `false`: the monitor
/// is off, and has no part in it.
pub fn beep(on: bool) -> bool {
    let mine = LET_BY.load(Relaxed) != 0;
    let step = ((u64::from(orpheus_dsp::alert::HZ) << 32) / u64::from(HZ.load(Relaxed).max(1))) as u32;
    BEEP.store(if on && mine { step } else { 0 }, Relaxed);
    mine
}

pub fn state() -> State {
    if CUT.load(Relaxed) {
        State::Cut
    } else if LET_BY.load(Relaxed) != 0 {
        State::On
    } else {
        State::Off
    }
}

/// Off, and what it remembers forgotten.
pub fn reset() {
    stop();
    CUT.store(false, Relaxed);
}

/// Play the capture ring of `samples` (a power of two) at `rate`.
pub fn start(ring: *const i16, samples: usize, rate: u32) {
    if state() != State::Off || !samples.is_power_of_two() {
        return;
    }
    let tap = Tap { m: Monitor::new(rate), ring, mask: samples - 1, at: 0 };
    critical_section::with(|cs| TAP.borrow(cs).set(Some(tap)));
    HZ.store(rate, Relaxed);
    LET_BY.store((MOST as u32 * 1000 / rate + 2) as u8, Relaxed);
    // SAFETY: the PCM ring is the card task's, which plays nothing now.
    unsafe { (SRAM3_PCM_RING as *mut u32).write_bytes(0, HALF * 2) };
    dac::set_rate(rate);
    dma::clear(DAC_CH);
    // SAFETY: channel 5 is the card task's.
    let ch = unsafe { dma::Channel::steal(DAC_CH) };
    ch.enable_irq_with(on_dac, Level::Deadline);
    ch.start(dac::DMA_MODE_S16 | dma::mode::RELOAD, SRAM3_PCM_RING, dac::FIFO0_ADDR, (HALF * 2 * 4) as u32);
}

pub fn stop() {
    if LET_BY.swap(0, Relaxed) == 0 {
        return;
    }
    // SAFETY: as in `start`.
    unsafe { dma::Channel::steal(DAC_CH) }.abort();
    critical_section::with(|cs| TAP.borrow(cs).set(None));
    crate::audio::dac_irq();
}

/// Wait until the monitor has read past what the ADC has finished.
pub async fn let_by() {
    let ms = LET_BY.load(Relaxed);
    if ms != 0 {
        // WAITS: hardware (the DAC's DMA)
        Timer::after_millis(u64::from(ms)).await;
    }
}

/// A half of the DAC's ring was played: fill it again.
fn on_dac() {
    dma::clear(DAC_CH);
    let played = (HALF * 2 * 4).saturating_sub(dma::remaining_of(DAC_CH) as usize);
    let half = if played >= HALF * 4 { 0 } else { HALF };
    critical_section::with(|cs| {
        let tap = TAP.borrow(cs);
        let Some(mut t) = tap.get() else { return };
        let pos = (t.mask + 1).wrapping_sub(dma::remaining_of(ADC_CH) as usize / 2);
        if !(LEAST..=MOST).contains(&(pos.wrapping_sub(t.at) & t.mask)) {
            t.at = pos.wrapping_sub(START);
        }
        let step = BEEP.load(Relaxed);
        let mut phase = PHASE.load(Relaxed);
        for i in 0..HALF {
            // SAFETY: masked into the capture ring, which outlives the tap;
            // the other half of the DAC's ring is the DMA's.
            unsafe {
                let mut y = t.m.sample(t.ring.add(t.at & t.mask).read_volatile()) as u16;
                if step != 0 {
                    phase = phase.wrapping_add(step);
                    y = orpheus_dsp::alert::triangle(phase) as u16;
                }
                (SRAM3_PCM_RING as *mut u32).add(half + i).write_volatile(u32::from(y) | u32::from(y) << 16);
            }
            t.at = t.at.wrapping_add(1);
        }
        PHASE.store(phase, Relaxed);
        if t.m.state() == State::Cut {
            CUT.store(true, Relaxed);
        }
        tap.set(Some(t));
    });
}
