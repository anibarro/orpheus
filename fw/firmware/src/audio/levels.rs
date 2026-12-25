//! Now Playing › Levels on the player (AU-6; 05 §7.1): read from the PCM
//! ring when the view draws (at most 15 times a second, only while it is
//! shown), so the audio path does nothing for it. What is measured is what
//! the DAC gets: after the chain, the stretch, speech and the key click.

use orpheus_dsp::spectrum;

use super::{HALF, Ordering, PAUSED, PCM_ADDR, PCM_FRAMES, PLAYING, PcmOut};

/// The peaks of the ring's next 64 ms and the spectrum of its next 256
/// frames, as readings 0–255 (`spectrum::reading`). Behind the writer the
/// ring is silent. Nothing plays: all 0.
#[inline(never)]
pub fn levels() -> ([u8; 2], [u8; spectrum::BANDS]) {
    if !PLAYING.load(Ordering::Relaxed) || PAUSED.load(Ordering::Relaxed) {
        return ([0; 2], [0; spectrum::BANDS]);
    }
    let r = PcmOut::reading();
    let at = (r.played % 2) as usize * HALF + r.at as usize;
    let frame = |k: usize| -> (i16, i16) {
        // SAFETY: a read inside the PCM ring in SRAM3 (plain RAM); a frame
        // the writer replaces meanwhile is one or the other.
        let f = unsafe { core::ptr::read_volatile((PCM_ADDR as *const u32).add((at + k) % PCM_FRAMES)) };
        (f as u16 as i16, (f >> 16) as u16 as i16)
    };
    let mut peak = [0u16; 2];
    // Every other frame: a peak between two is less than 1 dB higher below
    // 8 kHz.
    for k in (0..PCM_FRAMES).step_by(2) {
        let (l, r) = frame(k);
        peak = [peak[0].max(l.unsigned_abs()), peak[1].max(r.unsigned_abs())];
    }
    let mut x = [0i16; spectrum::WORK];
    for (k, x) in x.iter_mut().enumerate() {
        let (l, r) = frame(k);
        *x = ((i32::from(l) + i32::from(r)) / 2) as i16;
    }
    (peak.map(spectrum::reading), spectrum::bands(&mut x))
}
