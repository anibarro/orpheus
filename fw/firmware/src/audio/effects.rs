//! The games' sound effects in the card task (GAME-SND, 05 §7.13): the
//! requests of the UI ([`ask`], [`lower`]) into the output, at the key
//! click's places.
//!
//! * **Over music** ([`mix_i16`], [`mix_i32`], after the DSP chain and
//!   before the speech): `orpheus_dsp::effects`, the music lowered while a
//!   game asks for it.
//! * **Alone** ([`alone`]: idle or paused): the DAC started for them, kept
//!   on for [`LINGER_MS`] of silence after the last one (a game's next
//!   effect then comes at once and the output does not start and stop with
//!   every one), then stopped as after a track. Work for the card task,
//!   an alert or speech ends it early: what sounds dies away in a few ms.
//! * Never while speech sounds.

use super::{PcmOut, RATE, dac, speech, work_waiting};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed};
use orpheus_dsp::effects::{Effects, Pending};

/// Silence after the last effect before the output stops.
const LINGER_MS: u32 = 1000;
/// Frames between two looks for new effects while they sound alone (3 ms).
const PIECE: u32 = 128;

static PENDING: Pending = Pending::new();
/// The effects' volume, with the last request.
static VOLUME: AtomicU8 = AtomicU8::new(0);
/// Mixing changes the output (`Effects::busy`).
static BUSY: AtomicBool = AtomicBool::new(false);
/// The music is lowered until this time ([`now_ms`], never 0); 0: it is
/// not.
static LOWER_UNTIL: AtomicU32 = AtomicU32::new(0);
/// [`alone`] runs: it needs no waking.
static ALONE: AtomicBool = AtomicBool::new(false);

static mut FX: Effects = Effects::new();

/// The synthesiser (the card task's).
fn fx() -> &'static mut Effects {
    // SAFETY: only the card task (one task on the RT executor) calls this,
    // and no caller holds it over an await.
    unsafe { &mut *(&raw mut FX) }
}

/// The uptime in ms ([`super::now32`] wraps after 71 minutes, in the
/// middle of a millisecond count).
fn now_ms() -> u32 {
    (atj2157_hal::time::now_us() / 1000) as u32
}

/// Sound the effects of `bits` (the UI decided that they may). `wake`:
/// nothing plays, the card task is woken for them.
pub fn ask(bits: u32, volume: u8, wake: bool) {
    VOLUME.store(volume, Relaxed);
    PENDING.ask(bits, now_ms());
    if wake && !ALONE.load(Relaxed) {
        let _ = crate::media::try_request(crate::media::Req::Alert);
    }
}

/// Keep the music lowered for the next `ms`; 0: not any more.
pub fn lower(ms: u16) {
    LOWER_UNTIL.store(if ms == 0 { 0 } else { now_ms().wrapping_add(u32::from(ms)).max(1) }, Relaxed);
}

/// Something to mix: a cheap test for every piece of music.
#[inline(always)]
pub(super) fn wanted() -> bool {
    PENDING.any() || BUSY.load(Relaxed) || LOWER_UNTIL.load(Relaxed) != 0
}

/// The requests taken (dropped under speech); the music is to be lowered.
#[inline(never)]
fn step() -> bool {
    let now = now_ms();
    let bits = PENDING.take(now);
    if speech::wanted() {
        fx().stop();
    } else {
        fx().start_all(bits, VOLUME.load(Relaxed));
    }
    let until = LOWER_UNTIL.load(Relaxed);
    if until != 0 && until.wrapping_sub(now) as i32 <= 0 {
        LOWER_UNTIL.store(0, Relaxed);
        return false;
    }
    until != 0
}

/// Mix into a piece of 16-bit music (`n` valid samples, `ch` a frame).
#[inline(never)]
pub(super) fn mix_i16(s: &mut [i16], n: usize, ch: usize) {
    let lower = step();
    let n = n.min(s.len());
    fx().mix_i16(&mut s[..n], ch, RATE.load(Relaxed), lower);
    BUSY.store(fx().busy(), Relaxed);
}

/// [`mix_i16`] for 32-bit pieces.
#[inline(never)]
pub(super) fn mix_i32(s: &mut [i32], n: usize, ch: usize) {
    let lower = step();
    let n = n.min(s.len());
    fx().mix_i32(&mut s[..n], ch, RATE.load(Relaxed), lower);
    BUSY.store(fx().busy(), Relaxed);
}

/// Effects wait and nothing plays.
#[inline(always)]
pub(super) fn waiting() -> bool {
    PENDING.any()
}

/// Something else needs the output or the card task now.
fn ends() -> bool {
    work_waiting() || speech::wanted() || super::ALERT.load(Relaxed)
}

/// The effects alone, on `out` (stopped): see the module documentation.
#[inline(never)]
pub(super) async fn alone(out: &mut PcmOut) {
    if ends() {
        PENDING.take(now_ms());
        return;
    }
    ALONE.store(true, Relaxed);
    let rate = match RATE.load(Relaxed) {
        0 => 44_100,
        r => r,
    };
    if !out.running {
        dac::set_rate(rate);
    }
    fx().set_rate(rate);
    fx().alone();
    let mut quiet = 0;
    let mut ending = false;
    loop {
        if !ending {
            step();
        }
        for _ in 0..PIECE {
            let s = u32::from(fx().sample() as u16);
            out.push(s | s << 16).await;
        }
        quiet = if fx().sounding() { 0 } else { quiet + PIECE };
        if quiet > 0 && (ending || quiet >= rate / 1000 * LINGER_MS || crate::drain::due()) {
            break;
        }
        if !ending && ends() {
            fx().stop();
            ending = true;
        }
    }
    out.finish().await;
    BUSY.store(false, Relaxed);
    ALONE.store(false, Relaxed);
}
