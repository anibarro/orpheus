//! What comes out of the jack for a code: carrier frequency, spectrum,
//! light duty, edges. Measured on the samples of `orpheus_jack::keyed`.

use std::f64::consts::{PI, TAU};

use orpheus_ir::carrier::{JackCode, RATE, fill, reachable};
use orpheus_ir::receiver::{Demod, Frame, decode, pairs};
use orpheus_ir::signal::MAX_DURS;
use orpheus_ir::{Code, Protocol, Signal};
use orpheus_jack::keyed::Keyed;
use orpheus_jack::limits::{Limits, Refused};

const LIMITS: Limits = Limits::UNMEASURED;

fn code(s: &Signal, level_db10: i16, limits: &Limits) -> Result<JackCode, Refused> {
    let mut c = JackCode::empty();
    fill(&mut c, s, level_db10, limits).map(|()| c)
}

/// A short press of `s`, rendered in blocks of an odd size.
fn render(s: &Signal) -> Vec<[i16; 2]> {
    let mut k = Keyed::new(code(s, 0, &LIMITS).unwrap(), false);
    let mut out = Vec::new();
    while !k.finished() {
        let mut b = [[0i16; 2]; 331];
        let n = k.render(&mut b);
        out.extend_from_slice(&b[..n]);
    }
    out
}

/// A mark of `us` at `hz`.
fn mark(hz: u32, us: u32) -> Vec<[i16; 2]> {
    let mut s = Signal::new();
    s.clear(hz);
    s.push(true, us).unwrap();
    s.end_once().unwrap();
    s.finish().unwrap();
    render(&s)
}

#[test]
fn every_protocol_through_the_samples() {
    for p in Protocol::ALL {
        for (d, f) in [(1, 21), (0, 0), (15, 127), (4, 85)] {
            let mut s = Signal::new();
            Code::new(p, d, None, f).encode(false, &mut s).unwrap();
            let pcm = render(&s);
            let mut m = Demod::new(RATE);
            m.push(&pcm);
            m.flush();
            assert_eq!(m.unbalanced, 0, "{p:?}: right is not exactly −left");
            // The same frames as from the exact times.
            let mut t = pairs(s.once());
            for _ in 0..s.min_repeats {
                t.extend(pairs(s.repeat()));
            }
            let want: Vec<Frame> = decode(&t).into_iter().map(Result::unwrap).collect();
            let got: Vec<Frame> = decode(&m.train).into_iter().map(Result::unwrap).collect();
            assert_eq!(got, want, "{p:?} {d} {f}");
            assert!((m.carrier() - f64::from(s.carrier)).abs() < 60.0, "{p:?}: {} Hz", m.carrier());
            // Edges: never more than one sample from the times (the
            // demodulator adds one at a zero crossing).
            for (a, b) in m.train.iter().zip(&t).take(t.len() - 1) {
                assert!(a.0.abs_diff(b.0) <= 45 && a.1.abs_diff(b.1) <= 45, "{p:?}: {a:?} for {b:?}");
            }
        }
    }
}

/// The phase after a long mark gives the frequency to better than 0.01 Hz.
#[test]
fn carrier_frequency_error() {
    let mut worst = 0.0f64;
    for hz in [30_000, 33_000, 36_000, 36_700, 37_000, 38_000, 38_400, 40_000, 43_200] {
        let pcm = mark(hz, 1_000_000);
        // The tone at hz/2: phase over blocks at both ends, one second apart
        // less a block.
        let n = 4800;
        let phase = |at: usize| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, f) in pcm[at..at + n].iter().enumerate() {
                let w = TAU * f64::from(hz) / 2.0 / f64::from(RATE) * (at + i) as f64;
                let win = 0.5 - 0.5 * (TAU * i as f64 / n as f64).cos();
                re += win * f64::from(f[0]) * w.cos();
                im -= win * f64::from(f[0]) * w.sin();
            }
            im.atan2(re)
        };
        let far = pcm.len() - n;
        let d = (phase(far) - phase(0) + PI).rem_euclid(TAU) - PI;
        let error = 2.0 * d / TAU / (far as f64 / f64::from(RATE));
        worst = worst.max(error.abs());
    }
    eprintln!("carrier error at 48 kHz: {worst:.6} Hz at most");
    assert!(worst < 0.001, "{worst} Hz");
}

#[test]
fn highest_carrier() {
    let max = (1..100_000).filter(|&hz| reachable(hz, &LIMITS)).max().unwrap();
    assert_eq!(max, 43_200);
    for hz in [43_201, 56_000, 455_000] {
        let mut s = Signal::new();
        s.clear(hz);
        s.pair(500, 500).unwrap();
        s.finish().unwrap();
        assert_eq!(code(&s, 0, &LIMITS).unwrap_err(), Refused::Frequency);
    }
}

/// Every signal a file can hold fits a code of the jack's engine, whether
/// it is all in one part or in two, with the longest spaces.
#[test]
fn the_longest_signals_fit() {
    for once in [0, 160, 320] {
        let mut s = Signal::new();
        s.clear(38_000);
        for i in 0..320u32 {
            if i == once {
                s.end_once().unwrap();
            }
            s.pair(500 + i, 65_535 - i).unwrap();
        }
        s.finish().unwrap();
        assert_eq!(s.once().len() + s.repeat().len(), MAX_DURS);
        let (first, repeat) = code(&s, 0, &LIMITS).unwrap().samples();
        // Each part ends on the nearest sample.
        assert!((first + repeat).abs_diff(320 * 66_035 * 48 / 1000) <= 1);
    }
}

/// Everything in the band of the DAC besides the tone.
#[test]
fn spectrum_of_a_mark() {
    for hz in [36_000u32, 38_000, 40_000] {
        let pcm = mark(hz, 100_000);
        let n = 4800; // Bins of 10 Hz: the tone is on one.
        let power = |bin: usize| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, f) in pcm[..n].iter().enumerate() {
                let a = TAU * (bin * i % n) as f64 / n as f64;
                re += f64::from(f[0]) * a.cos();
                im += f64::from(f[0]) * a.sin();
            }
            re * re + im * im
        };
        let tone = (hz / 2 / 10) as usize;
        let p: Vec<f64> = (0..n / 2).map(power).collect();
        let rest: f64 = p.iter().enumerate().filter(|&(i, _)| i != tone).map(|(_, x)| x).sum();
        let worst = p.iter().enumerate().filter(|&(i, _)| i != tone).map(|(_, &x)| x).fold(0.0, f64::max);
        let (thd, spur) = (10.0 * (rest / p[tone]).log10(), 10.0 * (worst / p[tone]).log10());
        eprintln!("{hz} Hz: rest {thd:.1} dB, highest spur {spur:.1} dB");
        assert!(thd < -80.0 && spur < -85.0, "{hz}: {thd} {spur}");
    }
}

/// The light: the pair sees 2·v(t) after the DAC's reconstruction filter
/// (here an ideal one, 32 points a sample); an LED conducts above its
/// forward voltage. The duty follows 1 − (2/π)·asin(1/r), and there is one
/// flash in each half wave: the full carrier.
#[test]
fn light_duty_and_flashes() {
    const OVER: usize = 32;
    let hz = 38_000u32;
    let pcm = mark(hz, 20_000);
    let peak = pcm.iter().map(|f| i32::from(f[0]) - i32::from(f[1])).max().unwrap();
    // Samples do not fall on the tone's very peak.
    assert!(peak >= 65_300, "both contacts swing fully: {peak}");
    let x: Vec<f64> = pcm.iter().map(|f| (f64::from(f[0]) - f64::from(f[1])) / 65_534.0).collect();
    let taps = 48isize;
    let wave: Vec<f64> = (200 * OVER..700 * OVER)
        .map(|k| {
            let t = k as f64 / OVER as f64;
            let c = t.floor() as isize;
            (c - taps..=c + taps)
                .map(|i| {
                    let d = t - i as f64;
                    let sinc = if d.abs() < 1e-9 { 1.0 } else { (PI * d).sin() / (PI * d) };
                    let win = 0.5 + 0.5 * (PI * d / (taps as f64 + 1.0)).cos();
                    x[i as usize] * sinc * win
                })
                .sum()
        })
        .collect();
    for r in [1.15f64, 1.5, 2.0, 3.0] {
        let lit: Vec<bool> = wave.iter().map(|v| v.abs() > 1.0 / r).collect();
        let duty = lit.iter().filter(|&&l| l).count() as f64 / lit.len() as f64;
        let want = 1.0 - 2.0 / PI * (1.0 / r).asin();
        let flashes = lit.windows(2).filter(|w| !w[0] && w[1]).count() as f64;
        let rate = flashes * f64::from(RATE) / 500.0;
        eprintln!("peak {r} x forward voltage: duty {duty:.3} (theory {want:.3}), {rate:.0} flashes/s");
        assert!((duty - want).abs() < 0.02, "{r}: {duty} for {want}");
        assert!((rate - f64::from(hz)).abs() <= 200.0, "{r}: {rate}");
    }
}
