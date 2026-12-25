//! Playback without a feedback endpoint (the fallback of 06 §2.7, should
//! the controller not serve one or give no frame timing): the computer
//! sends at its own clock, and the player stretches the sound by the few
//! parts per million the two clocks differ, so that the ring neither runs
//! dry nor over.
//!
//! * **Interpolator**: polyphase windowed sinc, 16 taps, 64 table phases
//!   with linear interpolation between them; cutoff 0.92 of the input's
//!   half rate, Kaiser window with β = 7; integers only.
//! * **Ratio**: a proportional-integral controller on the ring's fill, 10
//!   ppm per frame of distance, critically damped with a time constant of
//!   about two seconds, held within ±0.5 %.

const TAPS: usize = 16;
const PHASES: usize = 64;
const HALF: usize = TAPS / 2;
/// One input sample in phase units.
const ONE: u32 = 1 << 24;
const PHASE_SHIFT: u32 = 24 - 6;
/// ±0.5 %.
const LIMIT: i32 = (ONE / 200) as i32;
/// 10 ppm of [`ONE`].
const KP: i32 = 168;
/// Per update (1 ms), in 1/65,536 units: `KP² · 48 / 4` over [`ONE`].
const KI: i64 = 1_323;

const fn sin(x: f64) -> f64 {
    // |x| ≤ 9π here: reduce, then Taylor to y^27.
    let tau = core::f64::consts::TAU;
    let mut y = x;
    while y > core::f64::consts::PI {
        y -= tau;
    }
    while y < -core::f64::consts::PI {
        y += tau;
    }
    let (y2, mut term, mut sum, mut k) = (y * y, y, y, 1);
    while k < 14 {
        term = -term * y2 / ((2 * k) as f64 * (2 * k + 1) as f64);
        sum += term;
        k += 1;
    }
    sum
}

/// I0(√z).
const fn bessel(z: f64) -> f64 {
    let (mut term, mut sum, mut k) = (1.0, 1.0, 1);
    while k < 40 {
        term = term * (z / 4.0) / ((k * k) as f64);
        sum += term;
        k += 1;
    }
    sum
}

const fn kernel(u: f64) -> f64 {
    const FC: f64 = 0.92;
    const BETA: f64 = 7.0;
    let r = u / HALF as f64;
    if r <= -1.0 || r >= 1.0 {
        return 0.0;
    }
    let w = bessel(BETA * BETA * (1.0 - r * r)) / bessel(BETA * BETA);
    let x = core::f64::consts::PI * FC * u;
    let s = if x < 1e-9 && x > -1e-9 { 1.0 } else { sin(x) / x };
    FC * s * w
}

/// Q15, each phase summing to 1.
const fn build() -> [[i16; TAPS]; PHASES + 1] {
    let mut t = [[0i16; TAPS]; PHASES + 1];
    let mut p = 0;
    while p <= PHASES {
        let mut c = [0.0f64; TAPS];
        let mut sum = 0.0;
        let mut j = 0;
        while j < TAPS {
            c[j] = kernel(p as f64 / PHASES as f64 + (HALF - 1) as f64 - j as f64);
            sum += c[j];
            j += 1;
        }
        j = 0;
        while j < TAPS {
            let v = c[j] / sum * 32768.0;
            t[p][j] = (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i16;
            j += 1;
        }
        p += 1;
    }
    t
}

static TABLE: [[i16; TAPS]; PHASES + 1] = build();

/// The resampler of one stereo stream.
#[derive(Clone, Debug)]
pub struct Adaptive {
    /// The last [`TAPS`] frames, twice, so they are contiguous.
    hist: [[i16; 2]; 2 * TAPS],
    at: usize,
    phase: u32,
    target: i32,
    integral: i64,
    adjust: i32,
}

impl Adaptive {
    /// For a ring to be kept at `target` frames.
    #[must_use]
    pub const fn new(target: i32) -> Self {
        Self { hist: [[0; 2]; 2 * TAPS], at: 0, phase: 0, target, integral: 0, adjust: 0 }
    }

    /// The ring's fill, once per packet: sets the ratio.
    pub fn update(&mut self, fill: i32) {
        let e = fill.saturating_sub(self.target).clamp(-4096, 4096);
        let max = i64::from(LIMIT) << 16;
        self.integral = (self.integral + i64::from(e) * KI).clamp(-max, max);
        self.adjust = (e * KP + (self.integral >> 16) as i32).clamp(-LIMIT, LIMIT);
    }

    /// Input frames consumed per output frame, less one, in ppm.
    #[must_use]
    pub fn ppm(&self) -> i32 {
        (i64::from(self.adjust) * 1_000_000 / i64::from(ONE)) as i32
    }

    /// Resample `input` into `out`; returns the frames written: as many as
    /// came in, one more or one less for a packet. What does not fit in
    /// `out` is dropped: give it two frames more than `input`.
    pub fn process(&mut self, input: &[[i16; 2]], out: &mut [[i16; 2]]) -> usize {
        let step = ONE.wrapping_add_signed(self.adjust);
        let mut n = 0;
        for f in input {
            self.hist[self.at] = *f;
            self.hist[self.at + TAPS] = *f;
            self.at = (self.at + 1) % TAPS;
            while self.phase < ONE {
                if let Some(o) = out.get_mut(n) {
                    *o = self.frame();
                    n += 1;
                }
                self.phase += step;
            }
            self.phase -= ONE;
        }
        n
    }

    fn frame(&self) -> [i16; 2] {
        let i = (self.phase >> PHASE_SHIFT) as usize;
        let mix = i64::from((self.phase >> (PHASE_SHIFT - 12)) & 0xFFF);
        let x = &self.hist[self.at..self.at + TAPS];
        let (a, b) = (&TABLE[i], &TABLE[i + 1]);
        core::array::from_fn(|ch| {
            let (mut y0, mut y1) = (0i32, 0i32);
            for ((s, a), b) in x.iter().zip(a).zip(b) {
                y0 += i32::from(s[ch]) * i32::from(*a);
                y1 += i32::from(s[ch]) * i32::from(*b);
            }
            let y = (i64::from(y0) << 12) + (i64::from(y1) - i64::from(y0)) * mix;
            ((y + (1 << 26)) >> 27).clamp(-32768, 32767) as i16
        })
    }
}
