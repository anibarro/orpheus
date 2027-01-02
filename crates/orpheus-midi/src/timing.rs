//! Ticks to sample frames, exactly.
//!
//! A [`Clock`] maps a tick to the output frame on which an event lands:
//!
//! ```text
//! frame(t) = ⌊(acc0 + (t − tick0) · mul) / den⌋
//! metrical: mul = µs per quarter · rate,  den = ticks per quarter · 10⁶
//! SMPTE:    mul = rate · 1001 (29.97) or rate,  den = 30000 · tpf or fps · tpf
//! ```
//!
//! `den` is fixed by the division, so `acc0` (in units of 1/`den` frame,
//! 128 bits) carries the exact time of the last tempo change: every event
//! lands on the floor of its exact time in frames, however many tempo
//! changes came before (no rounding per change; the test computes the same
//! times independently). SMPTE files ignore tempo events (the division
//! fixes the time).
//!
//! A song is cut at [`MAX_SECONDS`]: an event later than that ends it (a
//! file of huge delta times is a day of silence at most, never an
//! overflow).

use crate::smf::Division;

/// Default tempo: 120 BPM.
pub const DEFAULT_TEMPO: u32 = 500_000;
/// A song ends at the first event after this many seconds.
pub const MAX_SECONDS: u64 = 24 * 3600;

/// Tick → frame conversion with the current tempo.
#[derive(bytemuck::Zeroable, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    rate: u32,
    division: Division,
    tick0: u64,
    acc0: u128,
    mul: u64,
    den: u64,
    tempo: u32,
}

impl Clock {
    /// A clock at `rate` Hz for `division`, at 120 BPM.
    #[must_use]
    pub fn new(rate: u32, division: Division) -> Self {
        let rate = rate.max(1);
        let (mul, den) = match division {
            Division::Metrical(tpq) => {
                (u64::from(DEFAULT_TEMPO) * u64::from(rate), u64::from(tpq.max(1)) * 1_000_000)
            }
            Division::Smpte { fps: 29, tpf } => (u64::from(rate) * 1001, 30_000 * u64::from(tpf.max(1))),
            Division::Smpte { fps, tpf } => (u64::from(rate), u64::from(fps.max(1)) * u64::from(tpf.max(1))),
        };
        Self { rate, division, tick0: 0, acc0: 0, mul, den, tempo: DEFAULT_TEMPO }
    }

    /// The frame of `tick` (ticks before the last tempo change are taken at
    /// the current tempo; callers go forward).
    #[must_use]
    pub fn frame(&self, tick: u64) -> u64 {
        // `den` ≥ 1 by construction (`max(1)`: no division panic path).
        u64::try_from(self.acc(tick) / u128::from(self.den.max(1))).unwrap_or(u64::MAX)
    }

    fn acc(&self, tick: u64) -> u128 {
        let dt = u128::from(tick.saturating_sub(self.tick0));
        self.acc0.saturating_add(dt * u128::from(self.mul))
    }

    /// Tempo `us` µs per quarter from `tick` (metrical files; 0 ignored).
    pub fn set_tempo(&mut self, tick: u64, us: u32) {
        if us == 0 {
            return;
        }
        if let Division::Metrical(_) = self.division
            && tick >= self.tick0
        {
            self.acc0 = self.acc(tick);
            self.tick0 = tick;
            self.tempo = us;
            self.mul = u64::from(us) * u64::from(self.rate);
        }
    }

    /// Current tempo, µs per quarter.
    #[must_use]
    pub fn tempo(&self) -> u32 {
        self.tempo
    }

    /// Current tempo in BPM.
    #[must_use]
    pub fn bpm(&self) -> f32 {
        60_000_000.0 / self.tempo as f32
    }

    /// The last frame a song may reach.
    #[must_use]
    pub fn max_frame(&self) -> u64 {
        MAX_SECONDS * u64::from(self.rate)
    }
}
