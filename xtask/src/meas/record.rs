//! A whole run: its log and its recording brought together. The markers
//! say which step is where in the recording; from then on every step has
//! both its figures of the output and what the player did meanwhile.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::analyse::{self, Audio, Curve, Figure};
use super::battery::{self, Log, Use};
use super::dsp;
use super::plan::Compiled;
use super::rig::Correction;
use super::signal::{self, Part};
use super::wav::Wav;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub name: String,
    pub volume: u8,
    pub figures: Vec<Figure>,
    #[serde(default)]
    pub curves: Vec<Curve>,
    pub used: Option<Use>,
    pub notes: Vec<String>,
}

/// `result.json` of a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub run: u16,
    pub title: String,
    pub date: String,
    pub build: String,
    /// How it ended; `None`: cut off.
    pub end: Option<String>,
    pub last_start: String,
    /// Recording chain, or that there is no correction file.
    pub chain: String,
    pub steps: Vec<Step>,
    /// Battery voltage over the hours, thinned for the picture.
    pub voltage: Vec<(f64, f64)>,
    pub notes: Vec<String>,
}

/// The best match of the run's marker chirp in `secs` from `from`: where it
/// begins, and what the code after it says.
fn mark(w: &mut Wav, from: i64, secs: f64, run: u16) -> Result<Option<(i64, u8)>> {
    let fs = f64::from(w.rate);
    let x = analyse::mono(&w.read(from, (secs * fs) as usize)?);
    let Some((at, how)) = dsp::find(&x, &signal::mark_chirp(fs), fs, signal::BAND) else { return Ok(None) };
    if how < 0.6 {
        return Ok(None);
    }
    Ok(signal::decode(&x[at..], fs).filter(|(r, _)| *r == run).map(|(_, step)| (from + at as i64, step)))
}

/// Sample of the recording at which the player's clock was 0.
fn anchor(w: &mut Wav, log: &Log) -> Result<Option<f64>> {
    let fs = f64::from(w.rate);
    let (part, over) = (20.0, 1.0);
    let mut from = 0.0;
    while from < w.secs() {
        if let Some((at, step)) = mark(w, (from * fs) as i64, part, log.run)?
            && let Some(ms) = log.time(step, "mark")
        {
            return Ok(Some(at as f64 - f64::from(ms) / 1000.0 * fs));
        }
        from += part - over;
    }
    Ok(None)
}

/// Clicks over all repeats of a signal, as the player's time in ms.
fn click_times(w: &mut Wav, t0: i64, zero: f64, parts: &[Part], until: f64) -> Result<Vec<u32>> {
    let fs = f64::from(w.rate);
    let s = signal::starts(parts);
    let Some(&(at, part)) = s.last() else { return Ok(Vec::new()) };
    let long = at + part.secs();
    let (mut t, mut out) = (t0, Vec::new());
    loop {
        // In pieces: a repeat may be ten minutes.
        let mut a = at + 0.1;
        while a + 1.0 < long - 0.1 {
            let secs = (long - 0.1 - a).min(10.0);
            let from = t + (a * fs) as i64;
            let x = w.read(from, (secs * fs) as usize)?;
            for x in x.iter().take(2) {
                let rest = match part {
                    Part::Tone { hz, .. } => analyse::rest(x, fs, hz),
                    _ => x.clone(),
                };
                for c in analyse::clicks(&rest, fs).0 {
                    let ms = ((from as f64 + c * fs - zero) / fs * 1000.0) as u32;
                    // Both channels have it: one click.
                    if out.iter().rev().take(200).all(|o: &u32| o.abs_diff(ms) > 5) {
                        out.push(ms);
                    }
                }
            }
            a += secs;
        }
        let next = t + ((long - 0.1) * fs) as i64;
        if (next as f64 - zero) / fs + long > until {
            break;
        }
        match analyse::sync(w, next, 4.0) {
            Ok(n) => t = n,
            Err(_) => break,
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// All of a run's figures.
pub fn outcome(
    c: &Compiled,
    log: &Log,
    mut rec: Option<&mut Wav>,
    chain: Option<&Correction>,
) -> Result<Outcome> {
    ensure!(
        log.run == c.header.run && log.plan == c.crc,
        "the log is of run {} with plan {:08x}, not of run {} with {:08x}",
        log.run,
        log.plan,
        c.header.run,
        c.crc
    );
    let mut o = Outcome {
        run: log.run,
        title: c.title.clone(),
        end: log.end.clone(),
        chain: chain.map_or_else(
            || "no correction file, so its own faults are in the figures".into(),
            |c| format!("{}, measured {}", c.input, c.date),
        ),
        ..Outcome::default()
    };
    if log.lost > 0 {
        o.notes.push(format!("{} log lines were lost: the card did not take them in time", log.lost));
    }
    let mut zero = None;
    if let Some(w) = rec.as_deref_mut() {
        zero = anchor(w, log)?;
        if zero.is_none() {
            o.notes.push(
                "no marker of this run is in the recording: was the audio cable in the line input, the input's level \
                 up, the right input recorded?"
                    .into(),
            );
        }
    }
    let end = log.events.last().map_or(0, |e| e.ms);
    for (i, s) in c.steps.iter().enumerate() {
        let i = i as u8;
        let mut step =
            Step { name: s.name.clone(), volume: s.volume, used: battery::usage(log, i), ..Step::default() };
        match (log.time(i, "begin"), log.events.iter().any(|e| e.step == i && e.what == "failed")) {
            (_, true) => {
                step.notes.push("the player could not do this step (file missing, no connection)".into());
            }
            (None, _) => step.notes.push("the run ended before this step".into()),
            _ => {}
        }
        if let (Some((name, parts)), Some(w), Some(z)) = (&s.signal, rec.as_deref_mut(), zero.as_mut())
            && let Some(begin) = log.time(i, "begin")
        {
            let over = log.time(i, "over").unwrap_or(end);
            match sound(w, z, log, i, begin, over, name, parts, chain) {
                Ok((a, clicks)) => {
                    step.figures = a.figures;
                    step.curves = a.curves;
                    // (Once for the whole run, not in every step.)
                    step.notes.extend(a.notes.into_iter().filter(|n| !n.starts_with("no correction file")));
                    if let Some((what, r)) =
                        battery::goes_with(log, i, &clicks).first().filter(|(_, r)| r.abs() > 0.7)
                    {
                        step.notes.push(format!("the clicks go with {what} (correlation {r:.2})"));
                    }
                }
                Err(e) => step.notes.push(format!("not measured: {e:#}")),
            }
        }
        o.steps.push(step);
    }
    volumes(&mut o);
    let zero_s = log.rows.first().map_or(0, |r| r.t_s);
    let every = log.rows.len().div_ceil(600).max(1);
    o.voltage = log
        .rows
        .iter()
        .step_by(every)
        .map(|r| (f64::from(r.t_s - zero_s) / 3600.0, f64::from(r.mv)))
        .collect();
    Ok(o)
}

#[allow(clippy::too_many_arguments)]
fn sound(
    w: &mut Wav,
    zero: &mut f64,
    log: &Log,
    i: u8,
    begin: u32,
    over: u32,
    name: &str,
    parts: &[Part],
    chain: Option<&Correction>,
) -> Result<(Audio, Vec<u32>)> {
    let fs = f64::from(w.rate);
    let at = |zero: f64, ms: u32| (zero + f64::from(ms) / 1000.0 * fs) as i64;
    let mut missing = false;
    let mut marked = None;
    if let Some(ms) = log.time(i, "mark") {
        match mark(w, at(*zero, ms) - (3.0 * fs) as i64, 7.0, log.run)? {
            Some((m, step)) if step == i => {
                // The clocks drift apart over a long run: from here on by
                // this marker.
                *zero = m as f64 - f64::from(ms) / 1000.0 * fs;
                marked = Some(m + (signal::MARK * fs) as i64);
            }
            _ => missing = true,
        }
    }
    let from = marked.unwrap_or(0).max(at(*zero, begin) - (2.0 * fs) as i64);
    let t0 = analyse::sync(w, from, 6.0)?;
    let mut a = analyse::signal(w, t0, marked, name, parts, chain)?;
    if missing {
        a.notes.push("its marker is not in the recording; placed by the log's times".into());
    }
    let clicks = if matches!(name, "tone" | "noise" | "clock") {
        click_times(w, t0, *zero, parts, f64::from(over) / 1000.0)?
    } else {
        Vec::new()
    };
    Ok((a, clicks))
}

/// Volumes against the loudest step's, when the plan has several.
fn volumes(o: &mut Outcome) {
    let full = |s: &Step, ch: &str| {
        s.figures.iter().find(|f| f.name == "full scale" && f.channel == ch).map(|f| f.value)
    };
    let Some(top) = o.steps.iter().filter(|s| full(s, "L").is_some()).max_by_key(|s| s.volume).cloned()
    else {
        return;
    };
    for s in o.steps.iter_mut().filter(|s| s.volume != top.volume) {
        for ch in ["L", "R"] {
            if let (Some(a), Some(b)) = (full(s, ch), full(&top, ch)) {
                s.figures.push(Figure {
                    name: format!("level against volume {}", top.volume),
                    channel: ch.into(),
                    value: a - b,
                    unit: "dB".into(),
                    limited: false,
                });
            }
        }
    }
}

/// One signal in any recording (the reference player's, played by hand).
pub fn single(w: &mut Wav, name: &str, rate: u32, secs: f64, chain: Option<&Correction>) -> Result<Audio> {
    let parts = signal::parts(name, rate, secs)?;
    let fs = f64::from(w.rate);
    let mut from = 0.0;
    while from < w.secs() {
        if let Ok(t0) = analyse::sync(w, (from * fs) as i64, 20.0) {
            return analyse::signal(w, t0, None, name, &parts, chain);
        }
        from += 19.0;
    }
    anyhow::bail!("the signal's beginning is not in the recording")
}
