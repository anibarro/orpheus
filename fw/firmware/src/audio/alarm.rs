//! The timer or an alarm beside the recorder's mode or the radio's tape
//! (05 §7.8): they keep the card task, whose idle loop otherwise sounds the
//! alert. A few periods of the tone lie at the start of the PCM ring and the
//! DAC's DMA repeats them by itself; ten times a second at most they are
//! exchanged for silence or the tone (`orpheus_dsp::alert`). The recording
//! goes on: neither the capture, the ring to the card nor the clock is
//! touched, and the radio stays connected to the amplifier.
//!
//! Volume and rate are the idle loop's (`alert_tone`): the DAC's volume as
//! the user set it, the rate it has. Afterwards the DMA is stopped and its
//! interrupt is the player's again.

use core::future::Future;
use core::sync::atomic::{AtomicU8, Ordering::Relaxed};

use atj2157_hal::{dac, dma, time};
use embassy_futures::select::{Either, select};
use embassy_time::Timer;
use orpheus_dsp::alert::{BEEP_MS, LOOP_MAX, Ringer, fill, loop_frames};

use super::{ALERT, CLICK_AT, DAC_CH, DmaCh, PCM_ADDR, RATE, dac_irq, speech};

/// Longer than one lap of the loop (12 ms at 8 kHz): silence has reached the
/// DAC before the DMA stops.
const LAP_MS: u64 = 20;

/// For `rec status`: 0 no alert, 1 between two beeps, 2 a beep, and 4 more
/// when the monitor carries it.
static NOW: AtomicU8 = AtomicU8::new(0);

/// `alarm=` of `rec status`: [`NOW`], and the bytes the DAC's DMA has left of
/// its lap (it changes while it runs).
pub(crate) fn state() -> (u8, u32) {
    (NOW.load(Relaxed), dma::remaining_of(DAC_CH))
}

struct Sound {
    ringer: Ringer,
    /// The loop's rate while the DMA repeats it, else 0.
    rate: u32,
    on: bool,
}

impl Sound {
    /// The tone or silence into the loop.
    fn put(&mut self, on: bool) {
        // SAFETY: the first `LOOP_MAX` words of the PCM ring in SRAM3, the
        // card task's; nothing else writes there while its mode runs
        // (`beside`). The DMA only reads them.
        let ring = unsafe { core::slice::from_raw_parts_mut(PCM_ADDR as *mut u32, loop_frames(self.rate)) };
        fill(ring, self.rate, on);
        self.on = on;
    }

    fn start(&mut self) {
        self.rate = match RATE.load(Relaxed) {
            0 => 44_100,
            r => r,
        };
        dac::set_rate(self.rate);
        self.put(false);
        // SAFETY: channel 5 is the card task's, which plays nothing now.
        let ch = unsafe { DmaCh::steal(DAC_CH) };
        // Its interrupt would clear halves of the ring, thousands of times a
        // second.
        ch.disable_irq();
        let bytes = (loop_frames(self.rate) * 4) as u32;
        ch.start(dac::DMA_MODE_S16 | dma::mode::RELOAD, PCM_ADDR, dac::FIFO0_ADDR, bytes);
    }

    fn stop(&mut self) {
        // SAFETY: as in `start`.
        unsafe { DmaCh::steal(DAC_CH) }.abort();
        dac_irq();
        self.rate = 0;
    }

    /// Do what is due; the milliseconds until the next look.
    #[inline(never)]
    fn tick(&mut self) -> u64 {
        let now = time::now_us() / 1000;
        let want = self.ringer.step(ALERT.load(Relaxed), now);
        let code = want.map_or(0, |on| 1 + u8::from(on));
        #[cfg(feature = "voice-rec")]
        if crate::rec::monitor::beep(want == Some(true)) {
            // The monitor has the DAC: the beeps go into what it plays.
            self.rate = 0;
            NOW.store(if code == 0 { 0 } else { code + 4 }, Relaxed);
            return self.ringer.wait_ms(now);
        }
        NOW.store(code, Relaxed);
        match want {
            Some(on) => {
                if self.rate == 0 {
                    self.start();
                }
                if on != self.on {
                    self.put(on);
                }
                self.ringer.wait_ms(now)
            }
            None if self.rate == 0 => BEEP_MS,
            None if self.on => {
                self.put(false);
                LAP_MS
            }
            None => {
                self.stop();
                BEEP_MS
            }
        }
    }

    async fn run(&mut self) -> ! {
        loop {
            let ms = if self.rate != 0 || ALERT.load(Relaxed) || NOW.load(Relaxed) != 0 {
                self.tick()
            } else {
                BEEP_MS
            };
            Timer::after_millis(ms).await;
        }
    }
}

/// Run `f`, the recorder's mode or the tape, with the alert audible beside
/// it. Speech that still sounds alone ends first: nobody would fill or stop
/// its ring until `f` is over.
pub(super) async fn beside<F: Future + Unpin>(f: F) -> F::Output {
    const { assert!(LOOP_MAX <= super::PCM_FRAMES) };
    speech::end_alone();
    let mut s = Sound { ringer: Ringer::new(), rate: 0, on: false };
    let out = match select(f, s.run()).await {
        Either::First(out) => out,
        Either::Second(never) => never,
    };
    if s.rate != 0 {
        // The idle loop goes on with the alert.
        s.put(false);
        Timer::after_millis(LAP_MS).await;
        s.stop();
    }
    NOW.store(0, Relaxed);
    // A key's click from meanwhile would come late.
    CLICK_AT.store(u32::MAX, Relaxed);
    out
}
