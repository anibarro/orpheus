//! What a recorded signal says about the player (07 §5.11 "Audio
//! figures"). Levels are relative to the player's full scale, taken from
//! the reference tone every signal begins with.

use std::f64::consts::PI;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::dsp::{
    C, a_weight, band_rms, db, fft, filter, find, fit, frequency, mul, norm, spectrum, without,
};
use super::rig::Correction;
use super::signal::{self, BAND, Part};
use super::wav::Wav;

/// Audible band of every noise figure.
pub const LOW: f64 = 20.0;
pub const HIGH: f64 = 20_000.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Figure {
    pub name: String,
    /// `L`, `R` or empty.
    pub channel: String,
    pub value: f64,
    pub unit: String,
    /// The recording chain is no better: the player is at least as good.
    #[serde(default)]
    pub limited: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Curve {
    pub name: String,
    pub x: String,
    pub y: String,
    pub log_x: bool,
    pub points: Vec<(f64, f64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Audio {
    pub figures: Vec<Figure>,
    pub curves: Vec<Curve>,
    pub notes: Vec<String>,
}

impl Audio {
    fn put(&mut self, name: &str, channel: &str, value: f64, unit: &str) {
        self.figures.push(Figure {
            name: name.into(),
            channel: channel.into(),
            value,
            unit: unit.into(),
            limited: false,
        });
    }

    #[cfg(test)]
    pub fn get(&self, name: &str, channel: &str) -> f64 {
        let f = self.figures.iter().find(|f| f.name == name && f.channel == channel);
        f.unwrap_or_else(|| panic!("no figure {name} {channel}: {:?}", self.figures)).value
    }
}

const NAMES: [&str; 2] = ["L", "R"];

/// The fundamental and what is left of `x` without it.
struct Tone {
    hz: f64,
    amp: f64,
    phase: f64,
    rest: Vec<f64>,
}

fn tone(x: &[f64], fs: f64, near: f64) -> Tone {
    let hz = frequency(x, fs, near);
    let a = fit(x, fs, &[hz]);
    let c = a.first().copied().unwrap_or_default();
    Tone { hz, amp: norm(c).sqrt(), phase: c.0.atan2(c.1), rest: without(x, fs, &[hz], &a) }
}

/// `x` without its tone near `hz`.
pub fn rest(x: &[f64], fs: f64, hz: f64) -> Vec<f64> {
    tone(x, fs, hz).rest
}

/// Distortion and noise of a tone in the audible band, dB below it; and the
/// distortion alone (harmonics 2 to 10).
fn thd_n(t: &Tone, fs: f64) -> (f64, f64) {
    let top = HIGH.min(fs * 0.49);
    let rms = t.amp / 2f64.sqrt();
    let n = band_rms(&t.rest, fs, LOW, top, |_| 1.0);
    let h: Vec<f64> = (2..=10).map(|k| f64::from(k) * t.hz).filter(|f| *f < top).collect();
    let p: f64 = fit(&t.rest, fs, &h).iter().map(|a| norm(*a)).sum();
    (db(n / rms), db(p.sqrt() / t.amp))
}

/// Level (dBFS of `x`) and THD+N of the tone near `hz`.
pub fn level_and_thdn(x: &[f64], fs: f64, hz: f64) -> (f64, f64) {
    let t = tone(x, fs, hz);
    (db(t.amp), thd_n(&t, fs).0)
}

/// Something short that does not belong: times in `x` (s) and the
/// strongest one's height. Looked for above 2 kHz, where music's and
/// hum's slopes are not, ten times over the usual noise.
pub fn clicks(rest: &[f64], fs: f64) -> (Vec<f64>, f64) {
    let y = filter(rest, fs, |f| if f > 2000.0 { 1.0 } else { 0.0 });
    let mut a: Vec<f64> = y.iter().map(|v| v.abs()).collect();
    let mid = a.len() / 2;
    if a.is_empty() {
        return (Vec::new(), 0.0);
    }
    let sigma = *a.select_nth_unstable_by(mid, f64::total_cmp).1 / 0.6745;
    let limit = (10.0 * sigma).max(3e-6);
    let (mut at, mut last, mut top) = (Vec::new(), f64::MIN, 0f64);
    for (i, v) in y.iter().enumerate().filter(|(_, v)| v.abs() > limit) {
        let t = i as f64 / fs;
        if t - last > 0.005 {
            at.push(t);
        }
        last = t;
        top = top.max(v.abs());
    }
    (at, top)
}

/// Discrete tones in noise: peaks of the averaged spectrum 12 dB over their
/// surroundings: frequency and level (dBFS of `x`).
fn idle_tones(x: &[f64], fs: f64) -> Vec<(f64, f64)> {
    const N: usize = 1 << 15;
    let mut p = vec![0.0; N / 2];
    let mut n = 0.0;
    for w in x.windows(N).step_by(N / 2) {
        let y: Vec<f64> = w
            .iter()
            .enumerate()
            .map(|(i, v)| v * (0.5 - 0.5 * (2.0 * PI * i as f64 / N as f64).cos()))
            .collect();
        for (p, s) in p.iter_mut().zip(spectrum(&y, N)) {
            *p += norm(s);
        }
        n += 1.0;
    }
    let mut v = Vec::new();
    for k in 40..N / 2 - 40 {
        if (k - 2..=k + 2).any(|j| p[j] > p[k]) || k as f64 * fs / N as f64 > HIGH {
            continue;
        }
        let mut around: Vec<f64> = (k - 40..k - 4).chain(k + 5..k + 40).map(|j| p[j]).collect();
        let m = around.len() / 2;
        let base = *around.select_nth_unstable_by(m, f64::total_cmp).1;
        if n > 0.0 && p[k] > base * 16.0 {
            // A sine's peak through a Hann window: (A·N/4)².
            v.push((k as f64 * fs / N as f64, db((p[k] / n).sqrt() * 4.0 / N as f64)));
        }
    }
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    v.truncate(8);
    v
}

/// Frequencies of a response curve: 24 an octave between 20 Hz and `top`.
fn grid(top: f64) -> Vec<f64> {
    (0..).map(|i| 20.0 * 2f64.powf(f64::from(i) / 24.0)).take_while(|f| *f <= top).collect()
}

/// Response to a sweep, dB, not normalised: the recording divided by the
/// signal, the impulse response cut to what is not distortion (which comes
/// before it) nor noise.
pub fn response(x: &[f64], reference: &[f64], fs: f64, top: f64) -> Vec<(f64, f64)> {
    let n = (x.len() + reference.len()).next_power_of_two();
    let (a, b) = (spectrum(x, n), spectrum(reference, n));
    let peak = b.iter().map(|v| norm(*v)).fold(0.0, f64::max);
    let mut h: Vec<C> = a
        .iter()
        .zip(&b)
        .map(|(a, b)| {
            let p = mul(*a, (b.0, -b.1));
            let d = norm(*b) + peak * 1e-8;
            (p.0 / d, p.1 / d)
        })
        .collect();
    fft(&mut h, true);
    // The alignment is good to a millisecond.
    let (before, after) = ((0.05 * fs) as usize, (0.35 * fs) as usize);
    let half = |d: usize, of: usize| 0.5 + 0.5 * (PI * d as f64 / of as f64).cos();
    for (i, v) in h.iter_mut().enumerate() {
        let w = if i < after {
            half(i, after)
        } else if n - i < before {
            half(n - i, before)
        } else {
            0.0
        };
        *v = (v.0 * w / n as f64, 0.0);
    }
    fft(&mut h, false);
    grid(top)
        .into_iter()
        .map(|f| {
            let k = f * n as f64 / fs;
            let (i, r) = (k as usize, k.fract());
            (f, 10.0 * ((1.0 - r) * norm(h[i]) + r * norm(h[i + 1])).max(1e-24).log10())
        })
        .collect()
}

/// The value of a curve at `x`, between its points.
pub fn at(points: &[(f64, f64)], x: f64) -> f64 {
    let i = points.partition_point(|p| p.0 < x);
    match (i.checked_sub(1).and_then(|i| points.get(i)), points.get(i)) {
        (Some(a), Some(b)) => a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0),
        (Some(a), None) => a.1,
        (None, Some(b)) => b.1,
        (None, None) => 0.0,
    }
}

/// Where in the recording a signal lies: the sample its sync chirp begins
/// at, searched for in `secs` from sample `from`.
pub fn sync(w: &mut Wav, from: i64, secs: f64) -> Result<i64> {
    let fs = f64::from(w.rate);
    let x = mono(&w.read(from, (secs * fs) as usize)?);
    let (at, how) = find(&x, &signal::sync(fs), fs, BAND).unwrap_or((0, 0.0));
    ensure!(how > 0.6, "the signal's beginning is not in the recording (best match {how:.2})");
    Ok(from + at as i64)
}

pub fn mono(x: &[Vec<f64>]) -> Vec<f64> {
    let n = x.len().max(1) as f64;
    (0..x.first().map_or(0, Vec::len)).map(|i| x.iter().map(|c| c[i]).sum::<f64>() / n).collect()
}

/// Analyse the signal `name` whose sync chirp begins at sample `t0`; `mark`:
/// where the step's marker ends (for what sounds between the two).
pub fn signal(
    w: &mut Wav,
    t0: i64,
    mark: Option<i64>,
    name: &str,
    parts: &[Part],
    c: Option<&Correction>,
) -> Result<Audio> {
    let fs = f64::from(w.rate);
    let stereo = w.channels.min(2);
    let mut o = Audio::default();
    let mut piece = |from: f64, secs: f64| -> Result<Vec<Vec<f64>>> {
        let mut x = w.read(t0 + (from * fs).round() as i64, (secs * fs) as usize)?;
        x.truncate(2);
        Ok(x)
    };
    let starts = signal::starts(parts);
    // The reference: what the player's full scale is in the recording.
    let r = piece(starts[0].0 + 0.15, 0.8)?;
    let full: Vec<f64> = r.iter().map(|x| tone(x, fs, 997.0).amp / super::dsp::undb(-20.0)).collect();
    for (c, f) in full.iter().enumerate() {
        ensure!(db(*f) > -80.0, "the reference tone is not there ({}: {:.0} dBFS)", NAMES[c], db(*f) - 20.0);
        o.put("full scale", NAMES[c], db(*f), "dBFS in");
    }
    if stereo == 2 {
        o.put("balance", "", db(full[0] / full[1]), "dB");
    }
    if let Some(m) = mark {
        // From the marker's end to the sync chirp: silence, or a pop.
        let gap = (t0 - m) as f64 / fs;
        if gap > 0.2 {
            let x = piece(-gap + 0.1, gap - 0.12)?;
            for (c, x) in x.iter().enumerate() {
                let mean = x.iter().sum::<f64>() / x.len() as f64;
                let top = x.iter().fold(0f64, |m, v| m.max((v - mean).abs()));
                o.put("start pop", NAMES[c], db(top / full[c]), "dBFS");
            }
        }
    }
    let mut thd_curve: Vec<Vec<(f64, f64)>> = vec![Vec::new(); stereo];
    let mut talk: Vec<Vec<(f64, f64)>> = vec![Vec::new(); stereo];
    for (t, p) in &starts[1..] {
        match *p {
            Part::Silence { secs } if secs >= 1.0 => {
                for (c, x) in piece(t + 0.1, secs - 0.2)?.iter().enumerate() {
                    let top = HIGH.min(fs * 0.49);
                    o.put(
                        "noise",
                        NAMES[c],
                        db(band_rms(x, fs, LOW, top, |_| 1.0) * 2f64.sqrt() / full[c]),
                        "dBFS",
                    );
                    let a = band_rms(x, fs, LOW, top, a_weight) * 2f64.sqrt();
                    o.put("noise A", NAMES[c], db(a / full[c]), "dBFS(A)");
                    let tones = idle_tones(x, fs);
                    o.put("idle tones", NAMES[c], tones.len() as f64, "");
                    for (f, l) in tones {
                        o.notes.push(format!(
                            "{}: idle tone {f:.0} Hz, {:.1} dBFS",
                            NAMES[c],
                            l - db(full[c])
                        ));
                    }
                    click_figures(&mut o, NAMES[c], x, fs, full[c]);
                }
            }
            Part::Silence { .. } => {}
            Part::Tone { hz, db: level, secs, on } => {
                let x = piece(t + 0.1, secs - 0.2)?;
                let tones: Vec<Option<Tone>> =
                    x.iter().zip(on).map(|(x, on)| on.then(|| tone(x, fs, hz))).collect();
                for (c, tn) in tones.iter().enumerate() {
                    if let Some(tn) = tn {
                        let (n, h) = thd_n(tn, fs);
                        match name {
                            "thd-level" => {
                                thd_curve[c].push((level, n));
                                if level == -1.0 {
                                    o.put("level at -1 dBFS", NAMES[c], db(tn.amp / full[c]), "dBFS");
                                }
                            }
                            "thd-frequency" => thd_curve[c].push((hz, n)),
                            "dynamic" => {
                                // AES17: noise and distortion under a -60 dBFS tone.
                                let a =
                                    band_rms(&tn.rest, fs, LOW, HIGH.min(fs * 0.49), a_weight) * 2f64.sqrt();
                                o.put("dynamic range A", NAMES[c], -db(a / full[c]), "dB(A)");
                            }
                            "crosstalk" => {
                                let other = 1 - c;
                                if stereo == 2 {
                                    let a = fit(&x[other], fs, &[tn.hz]);
                                    talk[c]
                                        .push((hz, db(norm(a[0]).sqrt() / tn.amp * full[c] / full[other])));
                                }
                            }
                            "clock" | "tone" => {
                                o.put("THD+N", NAMES[c], n, "dB");
                                o.put("THD", NAMES[c], h, "dB");
                                click_figures(&mut o, NAMES[c], &tn.rest, fs, full[c]);
                                if name == "clock" && c == 0 {
                                    o.put("clock", "", (tn.hz / hz - 1.0) * 1e6, "ppm");
                                    o.put("flutter", "", flutter(&x[c], fs, tn), "%");
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Part::Two { hz, secs, .. } => {
                for (c, x) in piece(t + 0.1, secs - 0.2)?.iter().enumerate() {
                    // The player's clock is off by the same factor for both.
                    let k = frequency(x, fs, hz[1]) / hz[1];
                    let (f1, f2) = (hz[0] * k, hz[1] * k);
                    if hz[0] < 100.0 {
                        let f = [f2, f1, f2 - f1, f2 + f1, f2 - 2.0 * f1, f2 + 2.0 * f1];
                        let a: Vec<f64> = fit(x, fs, &f).iter().map(|a| norm(*a).sqrt()).collect();
                        o.put(
                            "IMD SMPTE",
                            NAMES[c],
                            db(a[2..].iter().map(|a| a * a).sum::<f64>().sqrt() / a[0]),
                            "dB",
                        );
                    } else {
                        let f = [f2, f1, f2 - f1, 2.0 * f1 - f2, 2.0 * f2 - f1];
                        let a: Vec<f64> = fit(x, fs, &f).iter().map(|a| norm(*a).sqrt()).collect();
                        let p = a[2..].iter().map(|a| a * a).sum::<f64>().sqrt();
                        o.put("IMD CCIF", NAMES[c], db(p / (a[0] + a[1])), "dB");
                    }
                }
            }
            Part::Sweep { hz, secs, .. } => {
                let n = (secs * fs) as usize;
                let reference: Vec<f64> = (0..n).map(|i| p.at(i as f64 / fs)[0]).collect();
                let top = (hz[1] / 1.05).min(fs * 0.46).min(HIGH);
                let mut by_channel = Vec::new();
                for (c, x) in piece(*t, secs + 0.4)?.iter().enumerate() {
                    let raw = response(x, &reference, fs, top);
                    let mid = at(&raw, 1000.0);
                    by_channel.push(raw.iter().map(|(f, v)| (*f, v - db(full[c]))).collect::<Vec<_>>());
                    let points = raw.iter().map(|(f, v)| (*f, v - mid)).collect();
                    o.curves.push(Curve {
                        name: format!("response {}", NAMES[c]),
                        x: "Hz".into(),
                        y: "dB".into(),
                        log_x: true,
                        points,
                    });
                }
                if let [l, r] = by_channel.as_slice() {
                    let d = l
                        .iter()
                        .zip(r)
                        .filter(|(p, _)| p.0 >= 40.0)
                        .map(|(a, b)| (a.1 - b.1).abs())
                        .fold(0.0, f64::max);
                    o.put("channels apart", "", d, "dB");
                }
            }
        }
    }
    let freq = name == "thd-frequency";
    for (c, mut points) in thd_curve.into_iter().enumerate().filter(|(_, p)| !p.is_empty()) {
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        let worst = points.iter().filter(|p| freq || p.0 >= -10.0).map(|p| p.1).fold(f64::MIN, f64::max);
        o.put(
            if freq { "THD+N worst at -3 dBFS" } else { "THD+N worst from -10 dBFS" },
            NAMES[c],
            worst,
            "dB",
        );
        o.curves.push(Curve {
            name: format!("THD+N {}", NAMES[c]),
            x: if freq { "Hz" } else { "dBFS" }.into(),
            y: "dB".into(),
            log_x: freq,
            points,
        });
    }
    for (c, points) in talk.into_iter().enumerate().filter(|(_, p)| !p.is_empty()) {
        for (f, v) in points {
            o.put(&format!("crosstalk {f:.0} Hz"), if c == 0 { "L" } else { "R" }, v, "dB");
        }
    }
    if let Some(c) = c {
        c.apply(&mut o);
    } else {
        o.notes.push("no correction file: the recording chain's own faults are in these figures".into());
    }
    // Only now: what the chain does to the response is out of it.
    let mut ends = Vec::new();
    for c in o.curves.iter().filter(|c| c.name.starts_with("response")) {
        let ch = c.name.trim_start_matches("response ").to_string();
        for (n, f) in [("response 20 Hz", 20.0), ("response 20 kHz", c.points.last().map_or(0.0, |p| p.0))] {
            ends.push((n, ch.clone(), at(&c.points, f)));
        }
        let within = c.points.iter().filter(|p| (40.0..=16_000.0).contains(&p.0)).map(|p| p.1.abs());
        ends.push(("response 40 Hz to 16 kHz, most", ch, within.fold(0.0, f64::max)));
    }
    for (n, ch, v) in ends {
        o.put(n, &ch, v, "dB");
    }
    Ok(o)
}

fn click_figures(o: &mut Audio, ch: &str, rest: &[f64], fs: f64, full: f64) {
    let (at, top) = clicks(rest, fs);
    o.put("clicks", ch, at.len() as f64 / (rest.len() as f64 / fs) * 60.0, "a minute");
    if !at.is_empty() {
        o.put("loudest click", ch, db(top / full), "dBFS");
    }
    let mut d: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    if d.len() >= 4 {
        d.sort_by(f64::total_cmp);
        let m = d[d.len() / 2];
        let regular = d.iter().filter(|x| (*x / m - 1.0).abs() < 0.05).count();
        if regular * 10 >= d.len() * 8 {
            o.notes.push(format!("{ch}: the clicks come every {m:.3} s"));
        }
    }
}

/// Peak deviation of the frequency, %, 0.2 to 200 Hz.
fn flutter(x: &[f64], fs: f64, t: &Tone) -> f64 {
    // Phase against the fitted tone in steps of 2 ms.
    let step = (fs * 0.002) as usize;
    let mut last: Option<f64> = None;
    let mut p = Vec::new();
    for (i, w) in x.chunks_exact(step).enumerate() {
        let (mut re, mut im) = (0.0, 0.0);
        for (k, v) in w.iter().enumerate() {
            let h = 0.5 - 0.5 * (2.0 * PI * k as f64 / step as f64).cos();
            let (s, c) = (2.0 * PI * t.hz * (i * step + k) as f64 / fs + t.phase).sin_cos();
            re += h * v * s;
            im += h * v * c;
        }
        let a = im.atan2(re);
        if let Some(l) = last {
            let d = (a - l + PI).rem_euclid(2.0 * PI) - PI;
            p.push(d / (2.0 * PI) / (step as f64 / fs) / t.hz * 100.0);
        }
        last = Some(a);
    }
    let rate = fs / step as f64;
    filter(&p, rate, |f| if (0.2..=200.0).contains(&f) { 1.0 } else { 0.0 })
        .iter()
        .fold(0f64, |m, v| m.max(v.abs()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meas::dsp::undb;
    use crate::meas::wav::{Rng, write};

    /// A recording at `rate` of a signal with known faults.
    struct Fault {
        gain: f64,
        noise: f64,
        /// Second harmonic by squaring: `a·x²`.
        square: f64,
        ppm: f64,
        talk: f64,
        click_every: f64,
        low: f64,
        right_db: f64,
    }

    const CLEAN: Fault = Fault {
        gain: 0.5,
        noise: 1e-6,
        square: 0.0,
        ppm: 0.0,
        talk: 0.0,
        click_every: 0.0,
        low: 0.0,
        right_db: 0.0,
    };

    fn record(name: &str, secs: f64, rate: u32, f: &Fault) -> (Wav, i64, Vec<Part>) {
        let p = signal::parts(name, 44_100, secs).unwrap();
        let s = signal::starts(&p);
        let fs = f64::from(rate);
        let lead = 0.7;
        let total = lead + s.last().map(|(t, p)| t + p.secs()).unwrap() + 0.5;
        let sync = signal::sync(fs);
        let mut r = Rng::new(9);
        let mut out = vec![Vec::new(), Vec::new()];
        let mut lp = [0.0; 2];
        for i in 0..(total * fs) as usize {
            let t = (i as f64 / fs - lead) * (1.0 + f.ppm * 1e-6);
            let mut v = [0.0; 2];
            for (at, p) in &s {
                let x = p.at(t - at);
                v = [v[0] + x[0], v[1] + x[1]];
            }
            // (A few samples off, as any recording.)
            if let Some(c) = i.checked_sub((lead * fs) as usize).and_then(|i| sync.get(i)) {
                v = [v[0] + 0.1 * c, v[1] + 0.1 * c];
            }
            v = [v[0] + f.talk * v[1], (v[1] + f.talk * v[0]) * undb(f.right_db)];
            for c in 0..2 {
                let mut y = v[c] + f.square * v[c] * v[c];
                if f.low > 0.0 {
                    // First-order high-pass at `low` Hz (bilinear).
                    let k = (PI * f.low / fs).tan();
                    lp[c] += 2.0 * k / (1.0 + k) * (y - lp[c]);
                    y -= lp[c];
                }
                if f.click_every > 0.0 && i % (f.click_every * fs) as usize == 0 {
                    y += 0.02;
                }
                out[c].push(y * f.gain + f.noise * r.normal());
            }
        }
        (Wav::bytes(write(rate, 24, &out)).unwrap(), (lead * fs) as i64, p)
    }

    fn figures(name: &str, secs: f64, rate: u32, f: &Fault) -> Audio {
        let (mut w, want, p) = record(name, secs, rate, f);
        let t0 = sync(&mut w, 0, 2.0).unwrap();
        assert!((t0 - want).abs() <= 48, "{t0} {want}");
        signal(&mut w, t0, None, name, &p, None).unwrap()
    }

    fn near(a: f64, b: f64, by: f64) {
        assert!((a - b).abs() <= by, "{a}, expected {b} ± {by}");
    }

    #[test]
    fn levels_and_distortion() {
        // x + a·x²: a second harmonic of a·A/2.
        let a = figures("thd-level", 0.0, 48_000, &Fault { square: 0.002, right_db: -0.5, ..CLEAN });
        near(a.get("full scale", "L"), db(0.5), 0.02);
        near(a.get("balance", ""), 0.5, 0.01);
        near(a.get("level at -1 dBFS", "L"), -1.0, 0.02);
        let c = &a.curves[0].points;
        near(at(c, -1.0), db(0.001 * undb(-1.0)), 0.1);
        near(at(c, -20.0), db(0.001 * undb(-20.0)), 0.3);
        near(a.get("THD+N worst from -10 dBFS", "L"), db(0.001 * undb(-1.0)), 0.1);
        let a = figures("thd-frequency", 0.0, 96_000, &Fault { square: 0.002, ..CLEAN });
        for (f, v) in &a.curves[0].points {
            // At 10 kHz the harmonic is at the band's edge, 20 kHz.
            assert!(*f > 9000.0 || (v - db(0.001 * undb(-3.0))).abs() < 0.1, "{f} {v}");
        }
        assert!(a.notes.iter().any(|n| n.contains("no correction file")));
    }

    #[test]
    fn noise_and_dynamic_range() {
        // σ = 1e-4 over 24 kHz, of which 20 Hz to 20 kHz; full scale 0.5.
        let f = Fault { noise: 1e-4, ..CLEAN };
        let want = db(1e-4 * (19_980f64 / 24_000.0).sqrt() * 2f64.sqrt() / 0.5);
        let a = figures("noise", 8.0, 48_000, &f);
        near(a.get("noise", "L"), want, 0.15);
        assert!(a.get("noise A", "R") < want - 1.0);
        assert_eq!((a.get("clicks", "L"), a.get("idle tones", "L")), (0.0, 0.0));
        let d = figures("dynamic", 0.0, 48_000, &f);
        near(d.get("dynamic range A", "L"), -a.get("noise A", "L"), 0.2);
    }

    #[test]
    fn clicks_are_found_and_timed() {
        let f = Fault { noise: 1e-5, click_every: 0.1, ..CLEAN };
        for (name, rate) in [("noise", 44_100), ("tone", 48_000)] {
            let a = figures(name, 10.0, rate, &f);
            near(a.get("clicks", "L"), 600.0, 7.0);
            // One sample, without its part below 2 kHz.
            near(a.get("loudest click", "L"), db(0.02), 1.5);
            assert!(a.notes.iter().any(|n| n.contains("every 0.100 s")), "{:?}", a.notes);
        }
        assert_eq!(figures("tone", 10.0, 48_000, &CLEAN).get("clicks", "L"), 0.0);
    }

    #[test]
    fn idle_tones_are_named() {
        let (mut w, _, p) = record("noise", 8.0, 48_000, &Fault { noise: 1e-5, ..CLEAN });
        let mut x = w.all().unwrap();
        for (i, v) in x[0].iter_mut().enumerate() {
            *v += 0.5 * undb(-90.0) * (2.0 * PI * 5512.5 * i as f64 / 48_000.0).sin();
        }
        let mut w = Wav::bytes(write(48_000, 24, &x)).unwrap();
        let t0 = sync(&mut w, 0, 2.0).unwrap();
        let a = signal(&mut w, t0, None, "noise", &p, None).unwrap();
        assert_eq!((a.get("idle tones", "L"), a.get("idle tones", "R")), (1.0, 0.0));
        let n = a.notes.iter().find(|n| n.contains("idle tone")).unwrap();
        assert!(n.contains("551") && (n.contains("-90.") || n.contains("-91.")), "{n}");
    }

    #[test]
    fn response_and_channels() {
        let f = Fault { low: 20.0, square: 0.01, right_db: 1.0, ..CLEAN };
        for rate in [44_100, 48_000, 96_000] {
            let a = figures("response", 0.0, rate, &f);
            for ch in ["L", "R"] {
                near(a.get("response 20 Hz", ch), -3.01, 0.15);
                assert!(a.get("response 20 kHz", ch).abs() < 0.1, "{:?}", a.figures);
                near(a.get("response 40 Hz to 16 kHz, most", ch), 0.97, 0.05);
            }
            // The channels' levels differ by the balance, not the response.
            near(a.get("balance", ""), -1.0, 0.02);
            assert!(a.get("channels apart", "") < 0.05);
        }
    }

    #[test]
    fn crosstalk_intermodulation_clock() {
        let a = figures("crosstalk", 0.0, 48_000, &Fault { talk: undb(-60.0), ..CLEAN });
        for f in ["100", "1000", "10000"] {
            near(a.get(&format!("crosstalk {f} Hz"), "L"), -60.0, 0.1);
            near(a.get(&format!("crosstalk {f} Hz"), "R"), -60.0, 0.1);
        }
        // a·(A sin + B sin)²: sidebands of a·A·B each; a difference tone too.
        let a = figures("imd", 0.0, 48_000, &Fault { square: 0.01, ppm: 60.0, ..CLEAN });
        near(a.get("IMD SMPTE", "L"), db(0.01 * undb(-4.94) * 2f64.sqrt()), 0.2);
        near(a.get("IMD CCIF", "L"), db(0.01 * undb(-9.02) / 2.0), 0.2);
        let a = figures("clock", 20.0, 48_000, &Fault { ppm: -47.0, ..CLEAN });
        near(a.get("clock", ""), -47.0, 0.05);
        assert!(a.get("flutter", "") < 0.002, "{}", a.get("flutter", ""));
    }

    #[test]
    fn nothing_there() {
        let mut w = Wav::bytes(write(48_000, 16, &[vec![0.0; 200_000], vec![0.0; 200_000]])).unwrap();
        assert!(sync(&mut w, 0, 3.0).is_err());
        let p = signal::parts("tone", 44_100, 2.0).unwrap();
        assert!(signal(&mut w, 0, None, "tone", &p, None).is_err());
    }

    /// One input channel only: what needs two is left out.
    #[test]
    fn a_mono_input() {
        let (mut w, t0, p) = record("crosstalk", 0.0, 48_000, &CLEAN);
        let x = w.all().unwrap().remove(0);
        let mut w = Wav::bytes(write(48_000, 24, &[x])).unwrap();
        let a = signal(&mut w, t0, None, "crosstalk", &p, None).unwrap();
        assert!(a.figures.iter().all(|f| f.name == "full scale"), "{:?}", a.figures);
    }
}
