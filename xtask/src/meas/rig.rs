//! `xtask meas rig-check` (MEAS-1): what the recording chain does by
//! itself, from a recording of the workstation's output on its own input
//! (or through the transformer), into a correction file. Every analysis
//! takes the chain's response out, and reports nothing better than the
//! chain can show.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::analyse::{Audio, Curve, at, sync};
use super::signal::{self, Part};
use super::wav::Wav;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Correction {
    /// The input it was made with, in the tool's words.
    pub input: String,
    pub date: String,
    pub rate: u32,
    /// dB against 1 kHz, by channel.
    pub response: Vec<Vec<(f64, f64)>>,
    /// Of the input's full scale, dBFS and dBFS(A), the worse channel.
    pub noise: f64,
    pub noise_a: f64,
    /// THD+N at the best level, dB, and the levels it was measured at
    /// (input's level, THD+N).
    pub thdn: f64,
    pub levels: Vec<(f64, f64)>,
    /// The input's level above which it distorts by 1 % (`None`: not
    /// reached).
    pub clip: Option<f64>,
    pub crosstalk: Option<f64>,
}

/// Figures that are a noise or distortion: smaller is better, and the
/// chain's own is their floor.
const FLOORED: [(&str, bool); 6] = [
    ("THD+N", false),
    ("THD+N worst from -10 dBFS", false),
    ("THD+N worst at -3 dBFS", false),
    ("noise", true),
    ("noise A", true),
    ("dynamic range A", true),
];

impl Correction {
    pub fn load(p: &Path) -> Result<Correction> {
        let t = std::fs::read_to_string(p).with_context(|| p.display().to_string())?;
        serde_json::from_str(&t).with_context(|| format!("{}: not a correction file", p.display()))
    }

    /// From a recording of the signal `rig` (`rig-check --signal`).
    pub fn measure(w: &mut Wav, input: &str, date: &str) -> Result<Correction> {
        let t0 = sync(w, 0, 30.0f64.min(w.secs()))?;
        let p = signal::parts("rig", 48_000, 0.0)?;
        let a = super::analyse::signal(w, t0, None, "rig", &p, None)?;
        // Of the figures here only the noise is relative to the reference
        // tone: back to the input's own full scale.
        let worst = |name: &str| {
            let full = |ch: &str| {
                a.figures.iter().find(|f| f.name == "full scale" && f.channel == ch).map_or(0.0, |f| f.value)
            };
            a.figures
                .iter()
                .filter(|f| f.name == name)
                .map(|f| f.value + full(&f.channel))
                .fold(f64::MIN, f64::max)
        };
        let fs = f64::from(w.rate);
        let mut levels = Vec::new();
        for (t, part) in signal::starts(&p) {
            if let Part::Tone { hz, secs, .. } = part {
                let x = w.read(t0 + ((t + 0.1) * fs) as i64, ((secs - 0.2) * fs) as usize)?;
                let both: Vec<(f64, f64)> =
                    x.iter().take(2).map(|x| super::analyse::level_and_thdn(x, fs, hz)).collect();
                let worse = both.into_iter().max_by(|a, b| a.1.total_cmp(&b.1));
                levels.extend(worse);
            }
        }
        ensure!(levels.len() > 2, "no tones");
        levels.sort_by(|a, b| a.0.total_cmp(&b.0));
        let clip = levels.iter().find(|l| l.1 > -40.0).map(|l| l.0);
        Ok(Correction {
            input: input.into(),
            date: date.into(),
            rate: w.rate,
            response: a
                .curves
                .iter()
                .filter(|c| c.name.starts_with("response"))
                .map(|c| c.points.clone())
                .collect(),
            noise: worst("noise"),
            noise_a: worst("noise A"),
            thdn: levels.iter().map(|l| l.1).fold(f64::MAX, f64::min),
            levels,
            clip,
            crosstalk: None,
        })
    }

    /// Take the chain's response out of `o`, and hold its noise and
    /// distortion figures at what the chain resolves.
    pub fn apply(&self, o: &mut Audio) {
        for c in &mut o.curves {
            let ch = usize::from(c.name.ends_with('R')).min(self.response.len().saturating_sub(1));
            if c.name.starts_with("response")
                && let Some(r) = self.response.get(ch)
            {
                for p in &mut c.points {
                    p.1 -= at(r, p.0);
                }
            }
        }
        let full = |o: &Audio, ch: &str| {
            o.figures.iter().find(|f| f.name == "full scale" && f.channel == ch).map_or(0.0, |f| f.value)
        };
        let mut limited = 0;
        for i in 0..o.figures.len() {
            let f = &o.figures[i];
            let Some((_, noise)) = FLOORED.iter().find(|n| n.0 == f.name) else { continue };
            let a_weighted = f.name.ends_with('A');
            // The chain's noise against the player's full scale at the input.
            let floor = match (noise, a_weighted) {
                (true, true) => self.noise_a - full(o, &f.channel),
                (true, false) => self.noise - full(o, &f.channel),
                _ => self.thdn,
            };
            let better = f.name.starts_with("dynamic");
            let v = if better { -f.value } else { f.value };
            // Within 3 dB of it, half of what is measured is the chain.
            if v < floor + 3.0 {
                let v = v.max(floor);
                let f = &mut o.figures[i];
                f.value = if better { -v } else { v };
                f.limited = true;
                limited += 1;
            }
        }
        if limited > 0 {
            o.notes.push(format!(
                "{limited} figures are the recording chain's own limit; the player is at least as good"
            ));
        }
        for f in o.figures.iter().filter(|f| f.name == "full scale") {
            if self.clip.is_some_and(|c| f.value > c - 1.0) {
                o.notes.push(format!(
                    "{}: the input clips near the player's full scale; use a lower volume",
                    f.channel
                ));
            }
        }
    }

    /// For the owner: is the chain good enough, and for what.
    #[must_use]
    pub fn text(&self) -> String {
        let mut s = format!("input {}, {} Hz, {}\n", self.input, self.rate, self.date);
        for (r, ch) in self.response.iter().zip(["left", "right"]) {
            s += &format!(
                "response {ch}: {:+.2} dB at 20 Hz, {:+.2} at 100 Hz, {:+.2} at 10 kHz, {:+.2} at {:.0} Hz\n",
                at(r, 20.0),
                at(r, 100.0),
                at(r, 10_000.0),
                r.last().map_or(0.0, |p| p.1),
                r.last().map_or(0.0, |p| p.0)
            );
        }
        s += &format!(
            "noise {:.1} dBFS, {:.1} dBFS(A)\nTHD+N {:.1} dB at best\n",
            self.noise, self.noise_a, self.thdn
        );
        s += &match self.clip {
            Some(c) => format!("distorts by 1 % from {c:.1} dBFS\n"),
            None => format!("does not clip up to {:.1} dBFS\n", self.levels.last().map_or(0.0, |l| l.0)),
        };
        if self.noise_a > -80.0 {
            s += "This input is too noisy for the noise and distortion figures (more than -80 dBFS(A)).\n";
        }
        s
    }
}

/// The response as a curve for the report.
#[must_use]
pub fn curves(c: &Correction) -> Vec<Curve> {
    c.response
        .iter()
        .zip(["L", "R"])
        .map(|(r, ch)| Curve {
            name: format!("chain {ch}"),
            x: "Hz".into(),
            y: "dB".into(),
            log_x: true,
            points: r.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meas::analyse;
    use crate::meas::dsp::db;
    use crate::meas::wav::{Rng, write};

    /// A chain with a gain, noise, one pole at `hz` and a clip level.
    fn chain(x: &[Vec<f64>], fs: f64, gain: f64, noise: f64, hz: f64, clip: f64) -> Wav {
        let mut r = Rng::new(5);
        let k = 1.0 - (-2.0 * std::f64::consts::PI * hz / fs).exp();
        let y: Vec<Vec<f64>> = x
            .iter()
            .map(|x| {
                let mut s = 0.0;
                x.iter()
                    .map(|v| {
                        s += k * (v - s);
                        (s * gain + noise * r.normal()).clamp(-clip, clip)
                    })
                    .collect()
            })
            .collect();
        Wav::bytes(write(fs as u32, 24, &y)).unwrap()
    }

    fn rig(noise: f64, clip: f64) -> Correction {
        let p = signal::parts("rig", 48_000, 0.0).unwrap();
        let mut w = chain(&signal::make(&p, 48_000), 48_000.0, 0.8, noise, 8000.0, clip);
        Correction::measure(&mut w, "a test", "2026-12-25").unwrap()
    }

    #[test]
    fn the_chain_is_measured() {
        let c = rig(3e-5, 0.7);
        let want = db(3e-5 * (19_980f64 / 24_000.0).sqrt() * 2f64.sqrt());
        assert!((c.noise - want).abs() < 0.2, "{} {want}", c.noise);
        assert!(c.noise_a < c.noise);
        // Full scale leaves the pole at 0.8 less 0.07 dB: over 0.7.
        assert!(c.clip.is_some_and(|l| (-4.0..-1.0).contains(&l)), "{:?}", c.clip);
        assert!((-3.3..-2.0).contains(&at(&c.response[0], 8000.0)), "{}", at(&c.response[0], 8000.0));
        assert!(rig(1e-4, 1.0).clip.is_none());
        assert!(c.text().contains("distorts by 1 %") && !c.text().contains("too noisy"));
        assert!(rig(1e-3, 1.0).text().contains("too noisy"));
        // There and back as a file.
        let t = serde_json::to_string(&c).unwrap();
        let d = serde_json::from_str::<Correction>(&t).unwrap();
        assert_eq!((d.text(), d.response[1].len()), (c.text(), c.response[1].len()));
    }

    /// A flat, silent player through the same chain: flat again, and its
    /// noise given as the chain's limit.
    #[test]
    fn the_correction_is_applied() {
        let c = rig(1e-4, 1.0);
        let run = |name: &str, gain: f64| {
            let p = signal::parts(name, 48_000, 5.0).unwrap();
            let x = signal::make(&p, 48_000).map(|c| c.iter().map(|v| v * gain).collect::<Vec<_>>());
            let mut w = chain(&x, 48_000.0, 0.8, 1e-4, 8000.0, 1.0);
            let t0 = analyse::sync(&mut w, 0, 1.0).unwrap();
            analyse::signal(&mut w, t0, None, name, &p, Some(&c)).unwrap()
        };
        let a = run("response", 0.5);
        assert!(a.get("response 20 kHz", "L").abs() < 0.1, "{:?}", a.figures);
        assert!(a.get("response 40 Hz to 16 kHz, most", "R") < 0.1);
        let a = run("noise", 0.5);
        let f = a.figures.iter().find(|f| f.name == "noise A").unwrap();
        assert!(f.limited && a.notes.iter().any(|n| n.contains("at least as good")));
        // Noise far above the chain's is the player's.
        let p = signal::parts("noise", 48_000, 5.0).unwrap();
        let mut r = Rng::new(11);
        let x = signal::make(&p, 48_000)
            .map(|c| c.iter().map(|v| v * 0.5 + 2e-3 * r.normal()).collect::<Vec<_>>());
        let mut w = chain(&x, 48_000.0, 0.8, 1e-4, 8000.0, 1.0);
        let t0 = analyse::sync(&mut w, 0, 1.0).unwrap();
        let a = analyse::signal(&mut w, t0, None, "noise", &p, Some(&c)).unwrap();
        assert!(a.figures.iter().filter(|f| f.name.starts_with("noise")).all(|f| !f.limited));
    }
}
