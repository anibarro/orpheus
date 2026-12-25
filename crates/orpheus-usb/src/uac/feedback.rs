//! The feedback value of asynchronous playback (USB 2.0 §5.12.4.2): how
//! many frames the DAC really plays per (micro)frame of the computer's bus
//! clock, so that the computer sends exactly that and nothing is
//! resampled.
//!
//! Two parts, summed:
//!
//! * **measured rate**: frames played between two moments about a second
//!   apart, over the bus frames between them (the start-of-frame number,
//!   11 bits, unwrapped). One frame of 48,000 is 21 ppm; a late reading
//!   shifts both numbers together, and a lost start of frame does not
//!   matter, for the number itself says how many passed;
//! * **ring correction**: proportional to the distance of the ring's fill
//!   from its target. It carries the value alone until the first
//!   measurement, takes up what the measurement cannot see (its
//!   resolution, packets lost on the bus) and brings the ring back after a
//!   disturbance with a time constant of about half a second.
//!
//! The sum is limited to ±1 % of the nominal rate: hosts ignore values far
//! off, and no crystal is.
//!
//! Whether the controller's frame number is usable for this is U-USB-15,
//! not measured yet.

/// Values are frames per millisecond with this many fraction bits.
const Q: u32 = 20;
/// Bus frames (ms) between two points of the measurement.
const SPACING_MS: u32 = 64;
/// Points kept: a window of about one second.
const POINTS: usize = 17;
/// Correction per frame of distance: 2 frames a second, 0.002 a ms.
const GAIN: i64 = 2 << Q >> 10;

/// The calculator. One per stream; [`Feedback::new`] again when a stream
/// opens or its rate changes.
#[derive(Clone, Debug)]
pub struct Feedback {
    nominal: i64,
    target: i32,
    /// Last frame number seen, and bus frames since the start.
    last: Option<u16>,
    ms: u32,
    points: [(u32, u32); POINTS],
    n: usize,
    head: usize,
    measured: Option<i64>,
    value: i64,
    /// Measurements thrown away as impossible.
    rejected: u32,
}

/// `x` kept within `limit` of `mid`. `i64::clamp` would panic on bounds the
/// wrong way round, and the interrupt's panics have to be resident.
#[allow(clippy::manual_clamp)]
fn near(x: i64, mid: i64, limit: i64) -> i64 {
    x.max(mid - limit).min(mid + limit)
}

impl Feedback {
    /// For a stream of `rate` Hz whose ring should hold `target` frames.
    #[must_use]
    pub const fn new(rate: u32, target: i32) -> Self {
        let nominal = ((rate as i64) << Q) / 1000;
        Self {
            nominal,
            target,
            last: None,
            ms: 0,
            points: [(0, 0); POINTS],
            n: 0,
            head: 0,
            measured: None,
            value: nominal,
            rejected: 0,
        }
    }

    /// A reading, about once a millisecond (a packet's arrival): the bus
    /// frame number (11 bits), the frames the DAC has played since any
    /// fixed moment (wrapping), the frames in the ring.
    pub fn update(&mut self, frame: u16, played: u32, fill: i32) {
        let frame = frame & 0x7FF;
        let d = match self.last {
            Some(l) => u32::from(frame.wrapping_sub(l) & 0x7FF),
            None => 0,
        };
        let first = self.last.is_none();
        self.last = Some(frame);
        self.ms = self.ms.wrapping_add(d);
        // The newest point is one before `head`.
        let newest = self.points[(self.head + POINTS - 1) % POINTS];
        if first || self.ms.wrapping_sub(newest.0) >= SPACING_MS {
            self.point(self.ms, played);
        }
        let error = i64::from(self.target.saturating_sub(fill));
        let limit = self.nominal / 100;
        let v = self.measured.unwrap_or(self.nominal) + near(error * GAIN, 0, limit);
        self.value = near(v, self.nominal, limit);
    }

    fn point(&mut self, ms: u32, played: u32) {
        // Every index is taken modulo its array: nothing here can panic
        // (`ring::wrap`).
        self.points[self.head % POINTS] = (ms, played);
        self.head = (self.head + 1) % POINTS;
        self.n = (self.n + 1).min(POINTS);
        if self.n < 5 {
            // Under a quarter of a second one frame is 80 ppm: the ring
            // correction does better alone.
            return;
        }
        let oldest = self.points[(self.head + POINTS - self.n) % POINTS];
        let span = ms.wrapping_sub(oldest.0);
        let frames = played.wrapping_sub(oldest.1);
        let v = (i64::from(frames) << Q) / i64::from(span.max(1));
        if (v - self.nominal).abs() <= self.nominal / 100 {
            self.measured = Some(v);
        } else {
            // A jump in one of the counters (bus reset, the DAC restarted):
            // start over from here.
            self.rejected = self.rejected.wrapping_add(1);
            self.measured = None;
            self.points[0] = (ms, played);
            self.head = 1;
            self.n = 1;
        }
    }

    /// The packet for a high-speed endpoint: 16.16 frames per microframe.
    #[must_use]
    pub const fn high_speed(&self) -> [u8; 4] {
        ((self.value >> (Q + 3 - 16)) as u32).to_le_bytes()
    }

    /// The packet for a full-speed endpoint: 10.14 frames per frame.
    #[must_use]
    pub const fn full_speed(&self) -> [u8; 3] {
        let v = ((self.value >> (Q - 14)) as u32).to_le_bytes();
        [v[0], v[1], v[2]]
    }

    /// The value against the nominal rate, in ppm (status screen, tests).
    #[must_use]
    pub const fn ppm(&self) -> i32 {
        ((self.value - self.nominal) * 1_000_000 / self.nominal) as i32
    }

    /// The measured rate alone against the nominal, in ppm.
    #[must_use]
    pub fn measured_ppm(&self) -> Option<i32> {
        self.measured.map(|m| ((m - self.nominal) * 1_000_000 / self.nominal) as i32)
    }

    #[must_use]
    pub const fn rejected(&self) -> u32 {
        self.rejected
    }
}
