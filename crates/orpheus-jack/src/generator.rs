//! The signal generator (05 §7.17): its configuration, the checks and the
//! render.
//!
//! Levels are peaks: a multi-tone's lines share the level, noise never
//! exceeds it. Frequencies are in hundredths of a hertz.
//!
//! Every wave has no constant part (a pulse's is taken out, pink noise
//! goes through a 10 Hz high-pass). Sines, triangles, saws, sweeps, steps
//! and multi-tones are dithered (one step of triangular noise), so a low
//! level has a noise floor and no distortion lines, and a slow quiet slope
//! does not stand still on a step.

use orpheus_dsp::math::{exp2, log2};
use orpheus_synth::math::{Rng, sin_phase};
use orpheus_synth::osc::{Osc, Waveform, inc_for};

use crate::Frame;
use crate::guard::wave_ok;
use crate::level::{gain, quantize};
use crate::limits::{Limits, Refused};

/// Lowest frequency, 1/100 Hz.
pub const MIN_CHZ: u32 = 100;
/// Most lines of a multi-tone.
pub const MAX_LINES: u8 = 8;
/// Highest impulse rate, 1/100 Hz.
pub const MAX_IMPULSE_CHZ: u32 = 100_000;

/// The highest frequency at `rate`, 1/100 Hz (just under 0.45 × rate).
#[must_use]
pub const fn max_chz(rate: u32) -> u32 {
    rate * 45 - 1
}

/// What a contact gives.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum Wave {
    #[default]
    Sine,
    Square,
    Triangle,
    Saw,
    /// [`Config::duty`].
    Pulse,
    White,
    Pink,
    /// [`Config::sweep`], a sine from one frequency to the other.
    Sweep,
    /// The sweep's range in [`Sweep::steps`] steady tones.
    Steps,
    /// [`Sweep::lines`] sines at once, over the sweep's range.
    Multi,
    /// One sample at the level, `freq` times a second.
    Impulse,
    Silence,
}

impl Wave {
    pub const ALL: [Wave; 12] = [
        Wave::Sine,
        Wave::Square,
        Wave::Triangle,
        Wave::Saw,
        Wave::Pulse,
        Wave::White,
        Wave::Pink,
        Wave::Sweep,
        Wave::Steps,
        Wave::Multi,
        Wave::Impulse,
        Wave::Silence,
    ];

    /// The wave has one frequency ([`Tone::chz`]).
    #[must_use]
    pub const fn has_freq(self) -> bool {
        matches!(self, Wave::Sine | Wave::Square | Wave::Triangle | Wave::Saw | Wave::Pulse | Wave::Impulse)
    }

    /// The wave covers the sweep's range.
    #[must_use]
    pub const fn has_range(self) -> bool {
        matches!(self, Wave::Sweep | Wave::Steps | Wave::Multi)
    }

    /// A signal at all.
    #[must_use]
    pub const fn sounds(self) -> bool {
        !matches!(self, Wave::Silence)
    }
}

/// One contact's signal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tone {
    pub wave: Wave,
    /// Frequency, 1/100 Hz.
    pub chz: u32,
    /// Peak level, 1/10 dBFS.
    pub db10: i16,
}

/// Which contacts give what.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum Channels {
    /// The same on both (the right with its phase and polarity).
    #[default]
    Both,
    Left,
    Right,
    /// The right has a signal of its own.
    Separate,
}

/// The range of sweeps, steps and multi-tones.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sweep {
    /// First and last frequency, 1/100 Hz (any order).
    pub from: u32,
    pub to: u32,
    /// How long one pass takes.
    pub secs: u16,
    /// Equal ratios (else equal differences) in equal times.
    pub log: bool,
    /// Again and again (else once, then the generator stops).
    pub repeat: bool,
    /// Tones of [`Wave::Steps`].
    pub steps: u8,
    /// Lines of [`Wave::Multi`].
    pub lines: u8,
}

/// What the generator makes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    pub left: Tone,
    /// With [`Channels::Separate`].
    pub right: Tone,
    pub channels: Channels,
    /// The right contact ahead by this many degrees (0–359).
    pub phase: u16,
    /// The right contact upside down.
    pub invert: bool,
    /// Per cent of the period a pulse is high (1–99).
    pub duty: u8,
    pub sweep: Sweep,
    /// Bursts: periods on (0: continuous), then periods off.
    pub burst_on: u16,
    pub burst_off: u16,
    pub rate: u32,
    /// Start and stop at once (else in 10 ms).
    pub hard: bool,
    /// Stop after this many seconds (0: run on).
    pub timer: u16,
}

impl Config {
    /// 1 kHz, −20 dBFS, both contacts, 48 kHz.
    pub const DEFAULT: Config = Config {
        left: Tone { wave: Wave::Sine, chz: 100_000, db10: -200 },
        right: Tone { wave: Wave::Sine, chz: 100_000, db10: -200 },
        channels: Channels::Both,
        phase: 0,
        invert: false,
        duty: 25,
        sweep: Sweep { from: 2_000, to: 2_000_000, secs: 10, log: true, repeat: true, steps: 10, lines: 4 },
        burst_on: 0,
        burst_off: 10,
        rate: 48_000,
        hard: false,
        timer: 0,
    };

    /// The signal of contact `c` (0 left, 1 right).
    #[must_use]
    pub fn tone(&self, c: usize) -> Tone {
        let quiet = Tone { wave: Wave::Silence, ..self.left };
        match (self.channels, c) {
            (Channels::Both, _) | (Channels::Left, 0) | (Channels::Right, 1) | (Channels::Separate, 0) => {
                self.left
            }
            (Channels::Separate, _) => self.right,
            _ => quiet,
        }
    }

    /// The loudest contact's level, 1/10 dBFS.
    #[must_use]
    pub fn loudest(&self) -> i16 {
        (0..2)
            .map(|c| self.tone(c))
            .filter(|t| t.wave.sounds())
            .map(|t| t.db10)
            .max()
            .unwrap_or(crate::level::MIN_DB10)
    }

    /// Whether the output may give this.
    ///
    /// # Errors
    /// What is out of range or not allowed ([`Refused`]); `Refused::Low`:
    /// too loud, or a level standing too long, at a very low frequency.
    pub fn check(&self, l: &Limits) -> Result<(), Refused> {
        l.check_rate(self.rate)?;
        if self.phase >= 360 || !(1..=99).contains(&self.duty) || (self.burst_on > 0 && self.burst_off == 0) {
            return Err(Refused::Timing);
        }
        for c in 0..2 {
            let t = self.tone(c);
            if !t.wave.sounds() {
                continue;
            }
            l.check_level(t.db10)?;
            self.check_tone(&t, l)?;
        }
        Ok(())
    }

    fn check_tone(&self, t: &Tone, l: &Limits) -> Result<(), Refused> {
        let max = max_chz(self.rate);
        let range = |f: u32| if (MIN_CHZ..=max).contains(&f) { Ok(()) } else { Err(Refused::Frequency) };
        let g = gain(t.db10);
        let us = |chz: u32| 1e8 / chz as f32;
        let sine_area = core::f32::consts::FRAC_1_PI;
        let mut ok = true;
        if t.wave.has_freq() {
            range(t.chz)?;
            let d = f32::from(self.duty) / 100.0;
            let wide = d.max(1.0 - d);
            let (area, flat) = match t.wave {
                Wave::Sine => (sine_area, 0.0),
                Wave::Square => (0.5, 0.5),
                Wave::Pulse => (d * (1.0 - d) / wide, wide),
                Wave::Impulse => {
                    if t.chz > MAX_IMPULSE_CHZ {
                        return Err(Refused::Frequency);
                    }
                    (0.0, 0.0)
                }
                _ => (0.25, 0.0),
            };
            ok = wave_ok(g, us(t.chz), area, flat);
        } else if t.wave.has_range() {
            let s = &self.sweep;
            range(s.from)?;
            range(s.to)?;
            if s.secs == 0 || s.steps < 2 || !(2..=MAX_LINES).contains(&s.lines) {
                return Err(Refused::Timing);
            }
            // A multi-tone's lines share the level: the lowest one counts
            // least, but its neighbours may be as low.
            ok = wave_ok(g, us(s.from.min(s.to)), sine_area, 0.0);
        }
        if ok || l.dc { Ok(()) } else { Err(Refused::Low) }
    }
}

/// Samples between two looks at the frequency of a sweep.
const CHUNK: usize = 16;

/// One contact's oscillator.
#[derive(Clone, Copy, Debug)]
struct Voice {
    wave: Wave,
    osc: Osc,
    /// Amplitude now, and what it moves to.
    amp: f32,
    to: f32,
    /// Phase of the period counted for bursts and impulses.
    phase: u32,
    inc: u32,
    /// Periods since the start of this burst.
    periods: u32,
    lines: [(u32, u32); MAX_LINES as usize],
    /// The pink noise's low part.
    low: f32,
}

/// The generator running.
#[derive(Clone, Copy, Debug)]
pub struct Gen {
    cfg: Config,
    v: [Voice; 2],
    /// Samples into the sweep's pass.
    at: u32,
    pass: u32,
    /// Samples until the timer or a single pass ends it.
    left: Option<u64>,
    dither: Rng,
}

fn dt(chz: f32, rate: u32) -> f32 {
    chz / (100.0 * rate as f32)
}

fn waveform(w: Wave) -> Waveform {
    match w {
        Wave::Square | Wave::Pulse => Waveform::Pulse,
        Wave::Triangle => Waveform::Triangle,
        Wave::Saw => Waveform::Saw,
        Wave::White => Waveform::White,
        Wave::Pink => Waveform::Pink,
        _ => Waveform::Sine,
    }
}

impl Voice {
    fn new(c: usize, cfg: &Config) -> Voice {
        let t = cfg.tone(c);
        // Noise on both contacts is the same noise; apart, two noises.
        let seed = if c == 1 && cfg.channels == Channels::Separate { 0x5EED_0002 } else { 0x5EED_0001 };
        let turns = if c == 1 { f32::from(cfg.phase % 360) / 360.0 } else { 0.0 };
        let mut v = Voice {
            wave: t.wave,
            osc: Osc::new(waveform(t.wave), seed),
            amp: 0.0,
            to: 0.0,
            phase: 0,
            inc: 0,
            periods: 0,
            lines: [(0, 0); MAX_LINES as usize],
            low: 0.0,
        };
        v.osc.set_phase(turns);
        // The first impulse comes at once, the right one ahead by the
        // phase.
        v.phase = if t.wave == Wave::Impulse { inc_for(turns.min(0.999_999)).wrapping_neg() } else { 0 };
        if t.wave == Wave::Multi {
            let n = usize::from(cfg.sweep.lines.clamp(2, MAX_LINES));
            for (k, l) in v.lines[..n].iter_mut().enumerate() {
                let f = point(&cfg.sweep, k as f32 / (n - 1) as f32);
                // Phases spread as k², so that the peaks do not meet.
                let p = (k * k) as f32 / (2 * n) as f32 + turns;
                *l = (inc_for(p - (p as u32) as f32), inc_for(dt(f, cfg.rate)));
            }
        }
        v.tune(c, cfg);
        v.amp = v.to;
        v
    }

    /// Take frequency, level, duty and polarity from `cfg` (the same wave).
    fn tune(&mut self, c: usize, cfg: &Config) {
        let t = cfg.tone(c);
        let mut g = gain(t.db10);
        match t.wave {
            Wave::Silence => g = 0.0,
            Wave::Multi => g /= f32::from(cfg.sweep.lines.clamp(2, MAX_LINES)),
            Wave::Pulse => {
                // The oscillator takes the constant part out: the longer
                // side is then the smaller; the other one is the peak.
                let d = f32::from(cfg.duty.clamp(1, 99)) / 100.0;
                self.osc.set_width(d);
                g /= 2.0 * d.max(1.0 - d);
            }
            Wave::Square => self.osc.set_width(0.5),
            _ => {}
        }
        self.to = if c == 1 && cfg.invert { -g } else { g };
        if t.wave.has_freq() {
            self.freq(t.chz as f32, cfg.rate);
        }
    }

    fn freq(&mut self, chz: f32, rate: u32) {
        let dt = dt(chz, rate);
        self.osc.set_dt(dt);
        self.inc = inc_for(dt);
    }

    /// Whether the burst is on at this sample; counts its periods.
    fn gate(&mut self, cfg: &Config) -> bool {
        let on = self.periods < u32::from(cfg.burst_on);
        let (p, wrapped) = self.phase.overflowing_add(self.inc);
        self.phase = p;
        if wrapped {
            self.periods += 1;
            if self.periods >= u32::from(cfg.burst_on) + u32::from(cfg.burst_off) {
                self.periods = 0;
            }
        }
        on
    }

    fn render(&mut self, cfg: &Config, buf: &mut [f32]) {
        buf.fill(0.0);
        let bursts = cfg.burst_on > 0 && self.wave.has_freq();
        match self.wave {
            Wave::Silence => {}
            Wave::Impulse => {
                for o in buf.iter_mut() {
                    // The sample where a period starts.
                    let start = self.phase < self.inc;
                    let on = !bursts || self.periods < u32::from(cfg.burst_on);
                    if start && on {
                        *o = 1.0;
                    }
                    self.gate(cfg);
                }
            }
            Wave::Multi => {
                for (p, inc) in self.lines.iter_mut().filter(|l| l.1 != 0) {
                    for o in buf.iter_mut() {
                        *o += sin_phase(*p);
                        *p = p.wrapping_add(*inc);
                    }
                }
            }
            Wave::Pink => {
                self.osc.add_to(buf, 1.0);
                // 10 Hz at 48 kHz.
                for o in buf.iter_mut() {
                    self.low += (*o - self.low) * 0.0013;
                    *o -= self.low;
                }
            }
            _ => {
                self.osc.add_to(buf, 1.0);
                if bursts {
                    for o in buf.iter_mut() {
                        if !self.gate(cfg) {
                            *o = 0.0;
                        }
                    }
                }
            }
        }
        for o in buf.iter_mut() {
            // A level change takes a few ms.
            self.amp += (self.to - self.amp) * 0.02;
            *o *= self.amp;
        }
    }
}

/// The sweep's frequency (1/100 Hz) at `x` (0..=1) of its way.
#[must_use]
pub fn point(s: &Sweep, x: f32) -> f32 {
    let (a, b) = (s.from as f32, s.to as f32);
    if x <= 0.0 {
        a
    } else if x >= 1.0 {
        b
    } else if s.log && a > 0.0 && b > 0.0 {
        a * exp2(x * log2(b / a))
    } else {
        a + (b - a) * x
    }
}

impl Gen {
    /// A generator for a configuration that passed [`Config::check`].
    #[must_use]
    pub fn new(cfg: Config) -> Gen {
        let pass = (u32::from(cfg.sweep.secs).max(1)).saturating_mul(cfg.rate);
        let swept = (0..2).any(|c| matches!(cfg.tone(c).wave, Wave::Sweep | Wave::Steps));
        let once = (swept && !cfg.sweep.repeat).then_some(u64::from(pass));
        let timer = (cfg.timer > 0).then(|| u64::from(cfg.timer) * u64::from(cfg.rate));
        let left = match (once, timer) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let v = [Voice::new(0, &cfg), Voice::new(1, &cfg)];
        Gen { cfg, v, at: 0, pass, left, dither: Rng::new(0xD17E_0001) }
    }

    /// The configuration running.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Take a changed configuration without a break, when only
    /// frequencies, levels, duty or polarity differ. False: it must be
    /// started anew.
    pub fn update(&mut self, cfg: &Config) -> bool {
        let same =
            Config { left: cfg.left, right: cfg.right, duty: cfg.duty, invert: cfg.invert, ..self.cfg };
        if same != *cfg || (0..2).any(|c| cfg.tone(c).wave != self.v[c].wave) {
            return false;
        }
        self.cfg = *cfg;
        for (c, v) in self.v.iter_mut().enumerate() {
            v.tune(c, cfg);
        }
        true
    }

    /// Samples until it ends by itself (the engine fades out over the last
    /// ones).
    #[must_use]
    pub fn left(&self) -> Option<u64> {
        self.left
    }

    /// The sweep's (or steps') frequency now, 1/100 Hz.
    #[must_use]
    pub fn swept(&self) -> Option<u32> {
        let w = self.v.iter().find(|v| matches!(v.wave, Wave::Sweep | Wave::Steps))?.wave;
        Some(self.freq_at(w) as u32)
    }

    fn freq_at(&self, w: Wave) -> f32 {
        let s = &self.cfg.sweep;
        if w == Wave::Steps {
            let n = u32::from(s.steps.max(2));
            let k = (u64::from(self.at) * u64::from(n) / u64::from(self.pass)) as u32;
            point(s, k.min(n - 1) as f32 / (n - 1) as f32)
        } else {
            point(s, self.at as f32 / self.pass as f32)
        }
    }

    /// The next frames.
    pub fn render(&mut self, out: &mut [Frame]) {
        let mut buf = [[0f32; CHUNK]; 2];
        for piece in out.chunks_mut(CHUNK) {
            let n = piece.len();
            for (c, b) in buf.iter_mut().enumerate() {
                if matches!(self.v[c].wave, Wave::Sweep | Wave::Steps) {
                    let f = self.freq_at(self.v[c].wave);
                    self.v[c].freq(f, self.cfg.rate);
                }
                self.v[c].render(&self.cfg, &mut b[..n]);
            }
            for (i, f) in piece.iter_mut().enumerate() {
                for c in 0..2 {
                    let mut x = buf[c][i];
                    if matches!(
                        self.v[c].wave,
                        Wave::Sine | Wave::Triangle | Wave::Saw | Wave::Sweep | Wave::Steps | Wave::Multi
                    ) && x != 0.0
                    {
                        let r = self.dither.next_u32();
                        let tri = (r & 0xFFFF) as f32 - (r >> 16) as f32;
                        x += tri * (1.0 / (65536.0 * 32767.0));
                    }
                    f[c] = quantize(x);
                }
            }
            self.at += n as u32;
            if self.at >= self.pass {
                // One look a chunk: the pass's end is on one.
                self.at -= self.pass;
            }
            if let Some(l) = &mut self.left {
                *l = l.saturating_sub(n as u64);
            }
        }
    }
}

/// The waveform as a drawing: contact `c`'s value (−1..=1) at `x` (0..1
/// across the picture). Not the signal: two periods of it, a sweep that
/// closes up, a few lines of noise.
#[must_use]
pub fn picture(cfg: &Config, c: usize, x: f32) -> f32 {
    let t = cfg.tone(c);
    let turn = if c == 1 { f32::from(cfg.phase % 360) / 360.0 } else { 0.0 };
    let frac = |v: f32| v - (v as i32) as f32;
    let sine = |p: f32| sin_phase(inc_for(frac(p).min(0.999_999)));
    let p = frac(2.0 * x + turn);
    let tri = if p < 0.25 {
        4.0 * p
    } else if p < 0.75 {
        2.0 - 4.0 * p
    } else {
        4.0 * p - 4.0
    };
    let noise =
        |n: u32| (n.wrapping_mul(2_654_435_761).rotate_left(13).wrapping_mul(0x9E37_79B1) >> 16) as f32;
    let y = match t.wave {
        Wave::Sine => sine(2.0 * x + turn),
        Wave::Square => {
            if p < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        Wave::Pulse => {
            if p < f32::from(cfg.duty) / 100.0 {
                1.0
            } else {
                -1.0
            }
        }
        Wave::Triangle => tri,
        Wave::Saw => 2.0 * p - 1.0,
        Wave::White => noise((x * 128.0) as u32) / 32768.0 - 1.0,
        Wave::Pink => {
            let k = (x * 128.0) as u32;
            (noise(k) + noise(1000 + k / 4) + noise(2000 + k / 16)) / 98304.0 - 1.0 + 0.5
        }
        Wave::Sweep => {
            let u = if cfg.sweep.from <= cfg.sweep.to { x } else { 1.0 - x };
            sine(1.0 * u + 7.0 * u * u + turn)
        }
        Wave::Steps => {
            let u = if cfg.sweep.from <= cfg.sweep.to { x } else { 1.0 - x };
            let k = (u * 4.0) as u32;
            sine(4.0 * u * (1 << k) as f32 / 2.0 + turn)
        }
        Wave::Multi => {
            let n = u32::from(cfg.sweep.lines.clamp(2, MAX_LINES));
            (0..n)
                .map(|k| sine((k + 1) as f32 * 2.0 * x + (k * k) as f32 / (2 * n) as f32 + turn))
                .sum::<f32>()
                / (n as f32 * 0.7)
        }
        Wave::Impulse => {
            if p < 0.02 {
                1.0
            } else {
                0.0
            }
        }
        Wave::Silence => 0.0,
    };
    let y = if c == 1 && cfg.invert { -y } else { y };
    y.clamp(-1.0, 1.0)
}
