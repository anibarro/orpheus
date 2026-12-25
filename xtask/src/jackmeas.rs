//! `cargo xtask jack-measure REC.wav [--fs-volts V]`: the host's side of
//! the output measurement U-AUD-15 (WP JACK-0; 07 §5.11): a recording of
//! `tests/jack/output.txt` ("Measure") made at a line input with the
//! player's USB unplugged, cut into its bursts, each measured: level of
//! both contacts, level against the first burst and what it should be,
//! frequency, phase between the contacts, crosstalk, and for the pulses
//! how much of a held level is left after 37.5 ms.
//!
//! It reads a file only and talks to no player. **Written, not run**: no
//! recording of a player exists. The tests run it on the engine's own
//! output, also through a high-pass, whose droop it has to find.

use std::f64::consts::PI;
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use crate::args::Args;

/// The bursts of the sequence: name, tone (Hz; 0: the pulses), level
/// (dBFS), contacts.
const BURSTS: [(&str, f64, f64, [bool; 2]); 11] = [
    ("1 kHz", 1000.0, -20.0, [true, true]),
    ("1 kHz, left", 1000.0, -20.0, [true, false]),
    ("1 kHz, right", 1000.0, -20.0, [false, true]),
    ("20 Hz", 20.0, -20.0, [true, true]),
    ("50 Hz", 50.0, -20.0, [true, true]),
    ("10 kHz", 10_000.0, -20.0, [true, true]),
    ("19 kHz", 19_000.0, -20.0, [true, true]),
    ("40 ms pulses", 0.0, -20.0, [true, true]),
    ("1 kHz", 1000.0, -12.0, [true, true]),
    ("1 kHz", 1000.0, -6.0, [true, true]),
    ("1 kHz", 1000.0, 0.0, [true, true]),
];

/// A stereo recording, full scale 1.
struct Rec {
    rate: f64,
    s: Vec<[f64; 2]>,
}

/// PCM WAV: 16, 24 or 32 bits, two channels.
fn wav(b: &[u8]) -> Result<Rec> {
    ensure!(b.get(..4) == Some(b"RIFF") && b.get(8..12) == Some(b"WAVE"), "not a WAV file");
    let (mut at, mut fmt) = (12, None);
    while let Some(h) = b.get(at..at + 8) {
        let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
        let body = &b[at + 8..b.len().min(at + 8 + len)];
        match &h[..4] {
            b"fmt " if body.len() >= 16 => {
                let w = |i: usize| u16::from_le_bytes([body[i], body[i + 1]]);
                let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                ensure!(matches!(w(0), 1 | 0xFFFE), "not PCM");
                ensure!(w(2) == 2, "two channels are needed, this has {}", w(2));
                fmt = Some((f64::from(rate), usize::from(w(14)) / 8));
            }
            b"data" => {
                let (rate, n) = fmt.context("no format before the data")?;
                ensure!((2..=4).contains(&n), "{} bits a sample are not read", n * 8);
                let v = |s: &[u8]| {
                    let mut x = [0u8; 4];
                    x[4 - n..].copy_from_slice(s);
                    f64::from(i32::from_le_bytes(x)) / 2f64.powi(31)
                };
                let s = body.chunks_exact(2 * n).map(|f| [v(&f[..n]), v(&f[n..])]).collect();
                return Ok(Rec { rate, s });
            }
            _ => {}
        }
        at += 8 + len + len % 2;
    }
    bail!("no samples in it")
}

/// The parts that are not silence: 10 ms windows louder than 40 dB below
/// the loudest one (the first bursts are 20 dB below it), joined over gaps
/// up to 0.3 s.
fn bursts(r: &Rec) -> Vec<(usize, usize)> {
    let win = (r.rate / 100.0) as usize;
    let peak = |w: &[[f64; 2]]| w.iter().flatten().fold(0f64, |m, v| m.max(v.abs()));
    let p: Vec<f64> = r.s.chunks(win).map(peak).collect();
    let limit = p.iter().copied().fold(0.0, f64::max) / 100.0;
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (i, _) in p.iter().enumerate().filter(|(_, v)| **v > limit) {
        match out.last_mut() {
            Some(l) if i - l.1 <= 30 => l.1 = i + 1,
            _ => out.push((i, i + 1)),
        }
    }
    out.iter().map(|(a, b)| (a * win, (b * win).min(r.s.len()))).collect()
}

/// Amplitude and phase of `hz` on channel `c` (whole periods).
fn tone(s: &[[f64; 2]], c: usize, hz: f64, rate: f64) -> (f64, f64) {
    let n = ((s.len() as f64 * hz / rate).floor() * rate / hz) as usize;
    let (mut re, mut im) = (0.0, 0.0);
    for (i, f) in s[..n].iter().enumerate() {
        let p = 2.0 * PI * hz * i as f64 / rate;
        re += f[c] * p.cos();
        im += f[c] * p.sin();
    }
    ((re * re + im * im).sqrt() * 2.0 / n as f64, re.atan2(im))
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-9).log10()
}

/// The measured frequency: the phase's advance between two halves.
fn frequency(s: &[[f64; 2]], c: usize, hz: f64, rate: f64) -> f64 {
    let half = ((s.len() as f64 / 2.0 * hz / rate).floor() * rate / hz) as usize;
    let (_, a) = tone(&s[..half], c, hz, rate);
    let (_, b) = tone(&s[half..], c, hz, rate);
    let turn = 2.0 * PI * hz * half as f64 / rate;
    let d = (b - a - turn).rem_euclid(2.0 * PI);
    let d = if d > PI { d - 2.0 * PI } else { d };
    hz + d * rate / half as f64 / (2.0 * PI)
}

/// Milliseconds between the two looks at a pulse's level.
const HOLD_MS: f64 = 37.5;

/// What is left of a pulse's level [`HOLD_MS`] after its start (mean of
/// all pulses), of channel `c`; `zero`: the input's own offset.
fn held(s: &[[f64; 2]], c: usize, zero: f64, rate: f64) -> Option<f64> {
    let ms = |x: f64| (x * rate / 1000.0) as usize;
    let top = s.iter().map(|f| f[c]).fold(0.0, f64::max);
    let (mut at, mut sum, mut n) = (0, 0.0, 0);
    while let Some(i) = s.get(at..).and_then(|s| s.iter().position(|f| f[c] > top / 2.0)) {
        let i = at + i;
        let mean = |a: f64| {
            let w = s.get(i + ms(a)..i + ms(a + 1.0))?;
            Some(w.iter().map(|f| f[c]).sum::<f64>() / w.len() as f64 - zero)
        };
        if let (Some(a), Some(b)) = (mean(0.5), mean(0.5 + HOLD_MS)) {
            sum += b / a;
            n += 1;
        }
        at = i + ms(100.0);
    }
    (n > 0).then(|| sum / f64::from(n))
}

/// The report; volts when the input's full scale is known.
fn report(r: &Rec, fs_volts: Option<f64>) -> Result<String> {
    let found = bursts(r);
    ensure!(
        found.len() == BURSTS.len(),
        "{} bursts found, the sequence has {}: is the whole sequence in the recording, is anything else?",
        found.len(),
        BURSTS.len()
    );
    let mut t = String::from("burst            left dBFS  right dBFS  off by     Hz         phase\n");
    let mut first = None;
    for ((name, hz, level, on), (a, b)) in BURSTS.iter().zip(&found) {
        // Without 100 ms at each end (ramps, the input's own settling).
        let cut = (r.rate / 10.0) as usize;
        let s = r.s.get(a + cut..b - cut).with_context(|| format!("{name}: too short"))?;
        if *hz == 0.0 {
            let quiet = &r.s[a.saturating_sub(2 * cut)..a.saturating_sub(cut / 10)];
            let part = |c: usize| {
                let zero = quiet.iter().map(|f| f[c]).sum::<f64>() / quiet.len().max(1) as f64;
                held(&r.s[*a..*b], c, zero, r.rate).unwrap_or(f64::NAN)
            };
            let (l, right) = (part(0), part(1));
            writeln!(
                t,
                "{name:<16} {:.1} % and {:.1} % of the level left {HOLD_MS} ms later",
                l * 100.0,
                right * 100.0
            )?;
            // One RC high-pass that would do this (the input's is in it).
            if l > 0.0 && l < 0.999 {
                writeln!(t, "{:<16} as a time constant of {:.0} ms", "", -HOLD_MS / l.ln())?;
            }
            continue;
        }
        let ((l, pl), (right, pr)) = (tone(s, 0, *hz, r.rate), tone(s, 1, *hz, r.rate));
        let loud = if on[0] { l } else { right };
        let base = *first.get_or_insert(loud);
        let off = db(loud / base) - (level - BURSTS[0].2);
        let f = frequency(s, usize::from(!on[0]), *hz, r.rate);
        let phase = (pr - pl).to_degrees().rem_euclid(360.0);
        write!(t, "{name:<16} {:>9.2}  {:>10.2}  {off:>+6.2} dB  {f:<10.3}", db(l), db(right))?;
        if on[0] && on[1] {
            write!(t, " {phase:.1}°")?;
        } else {
            write!(t, " crosstalk {:.1} dB", db(if on[0] { right / l } else { l / right }))?;
        }
        if let Some(v) = fs_volts {
            write!(t, "  {:.3} V peak", loud * v)?;
        }
        t.push('\n');
    }
    Ok(t)
}

pub fn cmd(args: &mut Args) -> Result<String> {
    let volts = args.value("fs-volts").map(|v| v.parse()).transpose().context("--fs-volts")?;
    let path = args.positional("RECORDING.wav")?;
    let b = std::fs::read(&path).with_context(|| path.clone())?;
    report(&wav(&b)?, volts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_jack::limits::Limits;
    use orpheus_jack::{Engine, SILENCE};

    /// The sequence as the engine plays it, `gain` applied, each contact
    /// through a one-pole high-pass of `tau_ms` (0: none).
    fn played(gain: f64, tau_ms: f64) -> Rec {
        let text = std::fs::read(crate::util::root().join("tests/jack/output.txt")).unwrap();
        let mut e: Box<Engine<8>> = Box::new(Engine::new(48_000, Limits::UNMEASURED));
        e.rig.profile.parse(&text, 48_000, &Limits::UNMEASURED).unwrap();
        e.open_rig();
        let i = e.rig.profile.controls().len() - 1;
        let mut s = vec![SILENCE; 24_000];
        assert!(e.rig.press(i).unwrap());
        let mut b = [SILENCE; 480];
        for _ in 0..2900 {
            e.render(&mut b);
            s.extend_from_slice(&b);
        }
        assert!(!e.sounding(), "the sequence is over");
        let k = if tau_ms > 0.0 { (-1000.0 / (tau_ms * 48_000.0)).exp() } else { 1.0 };
        let mut last = [[0.0; 2]; 2];
        let s = s
            .iter()
            .map(|f| {
                let mut o = [0.0; 2];
                for c in 0..2 {
                    let x = f64::from(f[c]) / 32768.0 * gain;
                    o[c] = k * (last[1][c] + x - last[0][c]);
                    last[0][c] = x;
                    last[1][c] = o[c];
                }
                o
            })
            .collect();
        Rec { rate: 48_000.0, s }
    }

    /// The numbers of a line of the report.
    fn numbers(line: &str) -> Vec<f64> {
        line.split(|c: char| !(c.is_ascii_digit() || "+-.".contains(c)))
            .filter_map(|w| w.parse().ok())
            .collect()
    }

    #[test]
    fn the_engines_own_output_measures_as_asked() {
        let t = report(&played(0.5, 0.0), Some(2.0)).unwrap();
        let l: Vec<&str> = t.lines().collect();
        assert_eq!(l.len(), 1 + BURSTS.len(), "{t}");
        for (line, (name, hz, ..)) in l[1..].iter().zip(&BURSTS).filter(|(_, b)| b.1 > 0.0) {
            let n = numbers(line.strip_prefix(name).unwrap());
            assert!(n[2].abs() < 0.05, "level: {line}");
            assert!((n[3] - hz).abs() < 0.01 * hz.max(100.0) / 100.0, "frequency: {line}");
        }
        assert!(l[1].contains("0.100 V peak"), "{}", l[1]);
        assert!(l[2].contains("crosstalk -"), "{}", l[2]);
        let kept = numbers(l[8].strip_prefix("40 ms pulses").unwrap())[0];
        assert!((kept - 100.0).abs() < 0.5, "{}", l[8]);
    }

    /// An output that lets a level go with 50 ms: found within 10 %.
    #[test]
    fn a_droop_is_found() {
        let t = report(&played(1.0, 50.0), None).unwrap();
        let line = t.lines().find(|l| l.contains("time constant")).unwrap();
        let ms = numbers(line)[0];
        assert!((45.0..=55.0).contains(&ms), "{t}");
    }

    #[test]
    fn other_recordings_are_refused() {
        let mut r = played(1.0, 0.0);
        r.s.truncate(r.s.len() / 2);
        assert!(report(&r, None).is_err());
        assert!(wav(b"RIFF").is_err());
        assert!(wav(b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0").is_err());
        // 24 bits, one frame: half of full scale, and minus full scale.
        let mut b = b"RIFF\x2a\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
        b.extend(96_000u32.to_le_bytes());
        b.extend((96_000u32 * 6).to_le_bytes());
        b.extend([6, 0, 24, 0]);
        b.extend(b"data\x06\0\0\0\0\0\x40\0\0\x80");
        let r = wav(&b).unwrap();
        assert_eq!((r.rate, r.s), (96_000.0, vec![[0.5, -1.0]]));
    }
}
