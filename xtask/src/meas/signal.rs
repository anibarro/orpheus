//! The signals a run plays, and the markers before each step. What a
//! signal consists of is written down once ([`parts`]), for the generator
//! and for the analysis.
//!
//! Every signal: 50 ms of silence, a sync chirp of 100 ms, a reference
//! tone (997 Hz, −20 dBFS, 1 s), then its parts, 0.1 s apart.

use std::f64::consts::PI;

use anyhow::{Result, bail};

use super::dsp::undb;

pub const GAP: f64 = 0.1;
/// The reference tone.
pub const REF: Part = Part::Tone { hz: 997.0, db: -20.0, secs: 1.0, on: BOTH };
pub const BOTH: [bool; 2] = [true, true];
/// Fade in and out of a part.
const FADE: f64 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Silence {
        secs: f64,
    },
    Tone {
        hz: f64,
        db: f64,
        secs: f64,
        on: [bool; 2],
    },
    /// Two tones with these levels.
    Two {
        hz: [f64; 2],
        db: [f64; 2],
        secs: f64,
    },
    /// Logarithmic, from `hz[0]` to `hz[1]`.
    Sweep {
        hz: [f64; 2],
        db: f64,
        secs: f64,
    },
}

impl Part {
    #[must_use]
    pub fn secs(&self) -> f64 {
        match self {
            Part::Silence { secs }
            | Part::Tone { secs, .. }
            | Part::Two { secs, .. }
            | Part::Sweep { secs, .. } => *secs,
        }
    }

    /// Its value at `t` seconds, by channel.
    #[must_use]
    pub fn at(&self, t: f64) -> [f64; 2] {
        let secs = self.secs();
        if !(0.0..secs).contains(&t) {
            return [0.0; 2];
        }
        let edge = (t.min(secs - t) / FADE).min(1.0);
        let fade = 0.5 - 0.5 * (PI * edge).cos();
        let one = |v: f64| [v * fade; 2];
        match self {
            Part::Silence { .. } => [0.0; 2],
            Part::Tone { hz, db, on, .. } => {
                let v = fade * undb(*db) * (2.0 * PI * hz * t).sin();
                on.map(|on| if on { v } else { 0.0 })
            }
            Part::Two { hz, db, .. } => one((0..2).map(|i| undb(db[i]) * (2.0 * PI * hz[i] * t).sin()).sum()),
            Part::Sweep { hz: [a, b], db, .. } => {
                let l = secs / (b / a).ln();
                one(undb(*db) * (2.0 * PI * a * l * ((t / l).exp() - 1.0)).sin())
            }
        }
    }
}

/// The names [`parts`] knows, with what they are for.
pub const SIGNALS: [(&str, &str); 9] = [
    ("response", "a sweep: frequency response, channel balance"),
    ("thd-level", "997 Hz from -1 to -60 dBFS: THD+N against the level"),
    ("thd-frequency", "40 Hz to 10 kHz at -3 dBFS: THD+N against the frequency"),
    ("dynamic", "997 Hz at -60 dBFS: dynamic range (AES17)"),
    ("noise", "digital silence: noise floor, idle tones, clicks"),
    ("imd", "60 Hz + 7 kHz (SMPTE), 19 + 20 kHz (CCIF)"),
    ("crosstalk", "each contact alone at 100 Hz, 1 and 10 kHz"),
    ("clock", "3150 Hz: clock against the workstation's, flutter, clicks"),
    ("tone", "997 Hz at -12 dBFS: level, clicks"),
];

/// The parts of signal `name` at sample rate `rate`; `secs`: the length of
/// the ones that have one.
pub fn parts(name: &str, rate: u32, secs: f64) -> Result<Vec<Part>> {
    let tone = |hz, db, secs| Part::Tone { hz, db, secs, on: BOTH };
    let top = (f64::from(rate) * 0.46).min(22_000.0);
    Ok(match name {
        "response" => {
            vec![Part::Sweep { hz: [10.0, top], db: -12.0, secs: 10.0 }, Part::Silence { secs: 0.4 }]
        }
        "thd-level" => {
            [-1.0, -3.0, -6.0, -10.0, -20.0, -30.0, -40.0, -50.0, -60.0].map(|l| tone(997.0, l, 1.5)).into()
        }
        "thd-frequency" => {
            [40.0, 100.0, 315.0, 997.0, 3150.0, 6300.0, 10_000.0].map(|f| tone(f, -3.0, 1.5)).into()
        }
        "dynamic" => vec![tone(997.0, -60.0, 5.0)],
        "noise" => vec![Part::Silence { secs }],
        "imd" => vec![
            // 4:1, and 1:1; peaks at -3 dBFS.
            Part::Two { hz: [60.0, 7000.0], db: [-4.94, -16.98], secs: 3.0 },
            Part::Two { hz: [19_000.0, 20_000.0], db: [-9.02, -9.02], secs: 3.0 },
        ],
        "crosstalk" => [100.0, 1000.0, 10_000.0]
            .iter()
            .flat_map(|&hz| {
                [[true, false], [false, true]].map(|on| Part::Tone { hz, db: -10.0, secs: 1.5, on })
            })
            .collect(),
        "clock" => vec![tone(3150.0, -12.0, secs)],
        "tone" => vec![tone(997.0, -12.0, secs)],
        // The workstation's own output into its own input (`rig-check`).
        "rig" => {
            let mut v =
                vec![Part::Silence { secs: 5.0 }, Part::Sweep { hz: [10.0, top], db: -12.0, secs: 10.0 }];
            v.push(Part::Silence { secs: 0.4 });
            v.extend([-12.0, -9.0, -6.0, -3.0, -2.0, -1.0, 0.0].map(|l| tone(997.0, l, 1.5)));
            v
        }
        _ => bail!("no signal `{name}`; there are {}", SIGNALS.map(|s| s.0).join(", ")),
    })
}

/// Up or down between 800 and 3200 Hz.
fn chirp(t: f64, secs: f64, up: bool) -> f64 {
    let (a, b) = if up { (800.0, 3200.0) } else { (3200.0, 800.0) };
    let edge = (t.min(secs - t) / 0.005).min(1.0);
    if t < 0.0 || t >= secs { 0.0 } else { edge * (2.0 * PI * (a + (b - a) * t / secs / 2.0) * t).sin() }
}

pub const BAND: (f64, f64) = (700.0, 3400.0);
const SYNC_AT: f64 = 0.05;
const SYNC: f64 = 0.1;

fn sampled(rate: f64, secs: f64, f: impl Fn(f64) -> f64) -> Vec<f64> {
    (0..(secs * rate).round() as usize).map(|i| f(i as f64 / rate)).collect()
}

/// A signal's sync chirp at `rate`.
pub fn sync(rate: f64) -> Vec<f64> {
    sampled(rate, SYNC, |t| chirp(t, SYNC, false))
}

/// When each part begins, after the sync chirp's beginning: the reference
/// tone, then `parts`.
#[must_use]
pub fn starts(parts: &[Part]) -> Vec<(f64, Part)> {
    let mut at = SYNC + GAP;
    std::iter::once(&REF)
        .chain(parts)
        .map(|p| {
            let s = (at, *p);
            at += p.secs() + GAP;
            s
        })
        .collect()
}

/// A signal's samples, by channel.
#[must_use]
pub fn make(parts: &[Part], rate: u32) -> [Vec<f64>; 2] {
    let fs = f64::from(rate);
    let s = starts(parts);
    let secs = SYNC_AT + s.last().map_or(0.0, |(t, p)| t + p.secs()) + GAP;
    let mut out = [vec![0.0; (secs * fs) as usize], vec![0.0; (secs * fs) as usize]];
    let sync_at = (SYNC_AT * fs) as usize;
    for (i, v) in sync(fs).iter().enumerate() {
        for c in &mut out {
            c[sync_at + i] = v * undb(-20.0);
        }
    }
    for (t0, p) in s {
        // At exact times, not at the nearest sample.
        let first = ((SYNC_AT + t0) * fs) as usize;
        for i in first..first + (p.secs() * fs) as usize + 2 {
            let v = p.at((i as f64 - sync_at as f64) / fs - t0);
            for c in 0..2 {
                if let Some(x) = out[c].get_mut(i) {
                    *x += v[c];
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------ markers

/// 100 ms of silence, a rising chirp of 250 ms, 20 ms of silence, 32 bits
/// of 10 ms (2,000 Hz: 0, 2,800 Hz: 1), silence: step, run and a check.
pub const MARK_CHIRP: f64 = 0.25;
const BITS_AT: f64 = MARK_CHIRP + 0.02;
const BIT: f64 = 0.01;
const TONES: [f64; 2] = [2000.0, 2800.0];
/// From the chirp's beginning to the last bit's end.
pub const MARK: f64 = BITS_AT + 32.0 * BIT;

fn word(run: u16, step: u8) -> u32 {
    let w = u32::from(run) << 8 | u32::from(step);
    // CRC-8 (x^8 + x^2 + x + 1).
    let mut c = 0xA5u8;
    for b in w.to_be_bytes() {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { c << 1 ^ 7 } else { c << 1 };
        }
    }
    w << 8 | u32::from(c)
}

/// The marker of a step, one channel.
#[must_use]
pub fn marker(run: u16, step: u8, rate: u32) -> Vec<f64> {
    let w = word(run, step);
    sampled(f64::from(rate), 0.1 + MARK + 0.1, |t| {
        let t = t - 0.1;
        let b = (t - BITS_AT) / BIT;
        let v = if (0.0..32.0).contains(&b) {
            let bit = w >> (31 - b as u32) & 1;
            let edge = (b.fract().min(1.0 - b.fract()) * 10.0).min(1.0);
            edge * (2.0 * PI * TONES[bit as usize] * (t - BITS_AT)).sin()
        } else {
            chirp(t, MARK_CHIRP, true)
        };
        v * undb(-12.0)
    })
}

/// A marker's chirp at `rate`.
pub fn mark_chirp(rate: f64) -> Vec<f64> {
    sampled(rate, MARK_CHIRP, |t| chirp(t, MARK_CHIRP, true))
}

/// Run and step of the marker whose chirp begins `x`.
#[must_use]
pub fn decode(x: &[f64], rate: f64) -> Option<(u16, u8)> {
    let mut w = 0u32;
    for b in 0..32 {
        let a = ((BITS_AT + BIT * f64::from(b)) * rate) as usize;
        let s = x.get(a..a + (BIT * rate) as usize)?;
        let e = TONES.map(|f| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, v) in s.iter().enumerate() {
                let (si, co) = (2.0 * PI * f * i as f64 / rate).sin_cos();
                re += v * co;
                im += v * si;
            }
            re * re + im * im
        });
        w = w << 1 | u32::from(e[1] > e[0]);
    }
    let (run, step) = ((w >> 16) as u16, (w >> 8) as u8);
    (word(run, step) == w).then_some((run, step))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meas::dsp::find;
    use crate::meas::wav::Rng;

    #[test]
    fn markers() {
        let mut r = Rng::new(1);
        for (run, step, rate) in [(1, 0, 44_100), (65_535, 47, 48_000), (300, 9, 96_000)] {
            let fs = f64::from(rate);
            let m = marker(run, step, rate);
            // Half a second in, quiet, in noise 20 dB below it.
            let mut x: Vec<f64> = (0..rate as usize * 2).map(|_| 0.0003 * r.normal()).collect();
            for (i, v) in m.iter().enumerate() {
                x[rate as usize / 2 + i] += v * 0.02;
            }
            let (at, fit) = find(&x, &mark_chirp(fs), fs, BAND).unwrap();
            assert!((at as f64 / fs - 0.6).abs() < 1e-3 && fit > 0.7, "{at} {fit}");
            assert_eq!(decode(&x[at..], fs), Some((run, step)));
            // The signals' sync chirp is not taken for one.
            let mut y = vec![0.0; rate as usize];
            y[5000..5000 + sync(fs).len()].copy_from_slice(&sync(fs));
            let (at, fit) = find(&y, &mark_chirp(fs), fs, BAND).unwrap();
            assert!(fit < 0.5 && decode(&y[at..], fs).is_none(), "{fit}");
        }
        // Every single wrong bit is noticed.
        for b in 0..32 {
            let w = word(12, 3) ^ 1 << b;
            assert_ne!(word((w >> 16) as u16, (w >> 8) as u8), w);
        }
    }

    #[test]
    fn signals_stay_in_range() {
        for (name, _) in SIGNALS {
            for rate in [44_100, 48_000] {
                let p = parts(name, rate, 5.0).unwrap();
                let s = make(&p, rate);
                let peak = s.iter().flatten().fold(0f64, |m, v| m.max(v.abs()));
                assert!((0.09..=0.9).contains(&peak), "{name}: {peak}");
            }
        }
        assert!(parts("x", 44_100, 1.0).is_err());
    }
}
