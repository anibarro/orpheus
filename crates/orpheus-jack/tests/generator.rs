//! JACK-1: the generated signals measured: frequency, level, distortion,
//! phase, sweeps, bursts, and that nothing accepted trips the guard.

use orpheus_jack::generator::{Channels, Config, Gen, Tone, Wave, max_chz};
use orpheus_jack::guard::Guard;
use orpheus_jack::limits::{Limits, Refused};
use orpheus_jack::{Frame, SILENCE};
use proptest::prelude::*;
use std::f64::consts::TAU;

const L: Limits = Limits::UNMEASURED;

fn sine(chz: u32, db10: i16) -> Config {
    Config { left: Tone { wave: Wave::Sine, chz, db10 }, ..Config::DEFAULT }
}

fn render(cfg: &Config, n: usize) -> Vec<Frame> {
    cfg.check(&L).unwrap();
    let mut out = vec![SILENCE; n];
    let mut g = Gen::new(*cfg);
    // Uneven blocks: the sweep's looks need multiples of 16.
    for b in out.chunks_mut(336) {
        g.render(b);
    }
    out
}

fn ch(x: &[Frame], c: usize) -> Vec<f64> {
    x.iter().map(|f| f64::from(f[c]) / 32767.0).collect()
}

/// Amplitude and phase (turns) of `f` in `x` (sampled at `rate`), by
/// correlation over a Hann window.
fn line(x: &[f64], f: f64, rate: f64) -> (f64, f64) {
    let n = x.len() as f64;
    let (mut re, mut im) = (0.0, 0.0);
    for (i, v) in x.iter().enumerate() {
        let w = 1.0 - (TAU * (i as f64 + 0.5) / n).cos();
        let a = TAU * f * i as f64 / rate;
        re += v * w * a.sin();
        im += v * w * a.cos();
    }
    let (re, im) = (2.0 * re / n, 2.0 * im / n);
    (re.hypot(im), im.atan2(re) / TAU)
}

/// The frequency of a sine: the phase's advance between two halves.
fn freq(x: &[f64], near: f64, rate: f64) -> f64 {
    let h = x.len() / 2;
    let (_, a) = line(&x[..h], near, rate);
    let (_, b) = line(&x[h..], near, rate);
    // The second half's phase against a sine that started with it.
    let want = near * h as f64 / rate;
    let mut d = b - a - want;
    d -= d.round();
    near + d * rate / h as f64
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

#[test]
fn sine_frequency_level_and_distortion() {
    for (chz, db10, rate) in [
        (44_000, -200, 48_000u32),
        (100_000, -200, 48_000),
        (100_000, 0, 48_000),
        (99_737, -60, 44_100),
        (1_000_000, -200, 48_000),
        (2_000_000, -10, 48_000),
        (2_000, 0, 48_000),
    ] {
        let cfg = Config { rate, ..sine(chz, db10) };
        let n = rate as usize * 2;
        let x = ch(&render(&cfg, n), 0);
        let (f, r) = (f64::from(chz) / 100.0, f64::from(rate));
        let (a, _) = line(&x, f, r);
        assert!((db(a) - f64::from(db10) / 10.0).abs() < 0.01, "{f} Hz: level {} dB", db(a));
        let got = freq(&x, f, r);
        assert!((got - f).abs() < f * 1e-6 + 1e-4, "{f} Hz: {got}");
        // THD: harmonics below half the rate, against the line.
        let mut h2 = 0.0;
        for k in 2..=9 {
            if f * f64::from(k) < r / 2.0 {
                h2 += line(&x, f * f64::from(k), r).0.powi(2);
            }
        }
        let thd = db((h2.sqrt() / a).max(1e-12));
        assert!(thd < -100.0, "{f} Hz at {db10}: THD {thd:.1} dB");
        // THD+N: everything but the line, over the same Hann window.
        let (a0, p0) = line(&x, got, r);
        let rest: f64 = x
            .iter()
            .enumerate()
            .map(|(i, v)| (v - a0 * (TAU * (got * i as f64 / r + p0)).sin()).powi(2))
            .sum::<f64>()
            / x.len() as f64;
        let noise = db(rest.sqrt() * 2f64.sqrt());
        assert!(noise < -92.0, "{f} Hz: noise {noise:.1} dBFS");
        eprintln!("{f} Hz {db10}: level {:.3} dB, {got:.5} Hz, THD {thd:.1} dB, N {noise:.1} dBFS", db(a));
    }
}

#[test]
fn right_contact_phase_and_polarity() {
    for deg in [0u16, 1, 90, 180, 270, 359] {
        for invert in [false, true] {
            let cfg = Config { phase: deg, invert, ..sine(100_000, -60) };
            let x = render(&cfg, 48_000);
            let (al, pl) = line(&ch(&x, 0), 1000.0, 48_000.0);
            let (ar, pr) = line(&ch(&x, 1), 1000.0, 48_000.0);
            assert!((al - ar).abs() < 1e-4);
            let want = f64::from(deg) / 360.0 + if invert { 0.5 } else { 0.0 };
            let mut d = pr - pl - want;
            d -= d.round();
            assert!(d.abs() * 360.0 < 0.01, "{deg}° {invert}: off by {}°", d * 360.0);
        }
    }
}

#[test]
fn channels() {
    let own = Tone { wave: Wave::Sine, chz: 30_000, db10: -300 };
    let base = Config { right: own, ..sine(100_000, -200) };
    let x = |channels| render(&Config { channels, ..base }, 48_000);
    let both = x(Channels::Both);
    assert!(both.iter().all(|f| (i32::from(f[0]) - i32::from(f[1])).abs() <= 2), "equal but for the dither");
    assert!(x(Channels::Left).iter().all(|f| f[1] == 0));
    assert!(x(Channels::Right).iter().all(|f| f[0] == 0));
    let s = x(Channels::Separate);
    assert!((db(line(&ch(&s, 0), 1000.0, 48e3).0) + 20.0).abs() < 0.01);
    assert!((db(line(&ch(&s, 1), 300.0, 48e3).0) + 30.0).abs() < 0.01);
    assert!(line(&ch(&s, 1), 1000.0, 48e3).0 < 1e-5);
}

fn wave(w: Wave, chz: u32, db10: i16) -> Config {
    Config { left: Tone { wave: w, chz, db10 }, ..Config::DEFAULT }
}

/// Harmonic amplitudes of the classic waves against their Fourier series.
#[test]
fn shapes_have_their_harmonics() {
    let x = |w| ch(&render(&wave(w, 20_000, -60), 48_000), 0);
    let g = 10f64.powf(-0.3);
    let h = |x: &[f64], k: u32| line(x, 200.0 * f64::from(k), 48e3).0 / g;
    let sq = x(Wave::Square);
    let tri = x(Wave::Triangle);
    let saw = x(Wave::Saw);
    let pi = std::f64::consts::PI;
    for k in 1..=9u32 {
        let kf = f64::from(k);
        let odd = k % 2 == 1;
        let want = if odd { 4.0 / pi / kf } else { 0.0 };
        assert!((h(&sq, k) - want).abs() < 0.01, "square {k}: {} {want}", h(&sq, k));
        let want = if odd { 8.0 / pi / pi / kf / kf } else { 0.0 };
        assert!((h(&tri, k) - want).abs() < 0.01, "triangle {k}: {} {want}", h(&tri, k));
        let want = 2.0 / pi / kf;
        assert!((h(&saw, k) - want).abs() < 0.01, "saw {k}: {} {want}", h(&saw, k));
    }
}

#[test]
fn pulse_width_and_peak() {
    for duty in [1u8, 10, 25, 50, 75, 99] {
        let x = ch(&render(&Config { duty, ..wave(Wave::Pulse, 10_000, -60) }, 48_000), 0);
        let max = x.iter().fold(f64::MIN, |a, b| a.max(*b));
        let min = x.iter().fold(f64::MAX, |a, b| a.min(*b));
        let mid = (max + min) / 2.0;
        let high = x.iter().filter(|v| **v > mid).count() as f64 / x.len() as f64;
        assert!((high - f64::from(duty) / 100.0).abs() < 0.003, "{duty}: {high}");
        assert!((db(max.max(-min)) + 6.0).abs() < 0.1, "{duty}: peak {}", db(max.max(-min)));
        let mean = x.iter().sum::<f64>() / x.len() as f64;
        assert!(mean.abs() < 1e-3, "{duty}: mean {mean}");
    }
}

#[test]
fn noise_levels_and_slopes() {
    let band = |x: &[f64], f0: f64, f1: f64| {
        // Mean power of lines spread over a band.
        let n = 60;
        (0..n).map(|k| line(x, f0 + (f1 - f0) * f64::from(k) / f64::from(n), 48e3).0.powi(2)).sum::<f64>()
            / f64::from(n)
    };
    for (w, slope) in [(Wave::White, 0.0), (Wave::Pink, -3.0)] {
        let x = ch(&render(&wave(w, 100, -60), 480_000), 0);
        assert!(x.iter().all(|v| v.abs() <= 0.502), "{w:?} within its level");
        let got = 10.0 * (band(&x, 4000.0, 8000.0) / band(&x, 250.0, 500.0)).log10() / 4.0;
        assert!((got - slope).abs() < 0.7, "{w:?}: {got} dB an octave");
        let rms = db((x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt());
        eprintln!("{w:?} at -6 dBFS peak: {rms:.1} dBFS RMS");
        assert!((-24.0..-8.0).contains(&rms));
    }
}

/// The instantaneous frequency at each tenth of a pass.
#[test]
fn sweeps_follow_their_law() {
    for log in [true, false] {
        let mut cfg = wave(Wave::Sweep, 100, -60);
        cfg.sweep.log = log;
        cfg.sweep.from = 10_000;
        cfg.sweep.to = 1_000_000;
        let x = ch(&render(&cfg, 480_000), 0);
        for k in 1..10 {
            let at = k * 48_000;
            let z = f64::from(k as u32) / 10.0;
            let want = if log { 100.0 * 100f64.powf(z) } else { 100.0 + 9900.0 * z };
            // Zero crossings around the point.
            let w = 2400;
            let c = x[at - w..at + w].windows(2).filter(|p| (p[0] < 0.0) != (p[1] < 0.0)).count();
            let got = c as f64 / 2.0 / (2 * w) as f64 * 48e3;
            assert!((got - want).abs() < want * 0.01 + 12.0, "log {log} at {k}: {got} {want}");
        }
    }
}

#[test]
fn a_single_sweep_and_the_timer_end_it() {
    let mut cfg = wave(Wave::Sweep, 100, -60);
    cfg.sweep.repeat = false;
    cfg.sweep.secs = 2;
    let mut g = Gen::new(cfg);
    assert_eq!(g.left(), Some(96_000));
    let mut b = [SILENCE; 480];
    g.render(&mut b);
    assert_eq!(g.left(), Some(95_520));
    cfg.timer = 1;
    assert_eq!(Gen::new(cfg).left(), Some(48_000));
    assert_eq!(Gen::new(Config { timer: 10, ..Config::DEFAULT }).left(), Some(480_000));
    assert_eq!(Gen::new(Config::DEFAULT).left(), None);
}

#[test]
fn steps_and_lines() {
    let mut cfg = wave(Wave::Steps, 100, -60);
    cfg.sweep = orpheus_jack::generator::Sweep {
        from: 10_000,
        to: 80_000,
        secs: 4,
        log: true,
        repeat: true,
        steps: 4,
        lines: 4,
    };
    let x = ch(&render(&cfg, 192_000), 0);
    for (k, f) in [100.0, 200.0, 400.0, 800.0].into_iter().enumerate() {
        let (a, _) = line(&x[k * 48_000 + 480..(k + 1) * 48_000 - 480], f, 48e3);
        assert!((db(a) + 6.0).abs() < 0.02, "step {k}: {}", db(a));
    }
    cfg.left.wave = Wave::Multi;
    let x = ch(&render(&cfg, 48_000), 0);
    for f in [100.0, 200.0, 400.0, 800.0] {
        let (a, _) = line(&x, f, 48e3);
        assert!((db(a) + 6.0 + 12.04).abs() < 0.02, "line {f}: {}", db(a));
    }
    assert!(x.iter().all(|v| v.abs() <= 0.502), "the sum stays within the level");
}

#[test]
fn bursts_have_whole_periods() {
    let cfg = Config { burst_on: 3, burst_off: 5, ..sine(100_000, -60) };
    let x = render(&cfg, 48_000);
    // 144 samples on, 240 off, from the start.
    for (i, f) in x.iter().enumerate() {
        let on = i % 384 < 144;
        // Zero crossings are near zero in the burst too.
        assert!(on || f[0] == 0, "sample {i}");
        if i % 384 == 12 {
            assert!(f[0] > 16_000);
        }
    }
}

#[test]
fn impulses_are_single_samples() {
    let x = render(&wave(Wave::Impulse, 10_000, -60), 4800);
    let at: Vec<usize> = x.iter().enumerate().filter(|(_, f)| f[0] != 0).map(|(i, _)| i).collect();
    assert_eq!(at, (0..10).map(|k| k * 480).collect::<Vec<_>>());
    assert!(at.iter().all(|&i| (x[i][0] - 16_422).abs() <= 1));
}

#[test]
fn changes_while_running_have_no_break() {
    let mut g = Gen::new(sine(100_000, -60));
    let mut a = vec![SILENCE; 1000];
    g.render(&mut a);
    assert!(g.update(&sine(110_000, -120)));
    let mut b = vec![SILENCE; 4800];
    g.render(&mut b);
    a.extend(b);
    let step = a.windows(2).map(|w| (i32::from(w[1][0]) - i32::from(w[0][0])).abs()).max().unwrap();
    // The largest step of a 1.1 kHz sine at −6 dBFS.
    assert!(step < 2400, "{step}");
    assert!((db(line(&ch(&a[1960..], 0), 1100.0, 48e3).0) + 12.0).abs() < 0.05);
    // Another wave, contact or time is a new start.
    assert!(!g.update(&wave(Wave::Square, 100_000, -60)));
    assert!(!g.update(&Config { phase: 90, ..sine(110_000, -120) }));
    assert!(!g.update(&Config { channels: Channels::Left, ..sine(110_000, -120) }));
}

#[test]
fn refuses_what_it_cannot_or_may_not_do() {
    let e = |c: Config| c.check(&L).unwrap_err();
    assert_eq!(e(Config { rate: 96_000, ..Config::DEFAULT }), Refused::Rate);
    assert_eq!(sine(max_chz(48_000), -200).check(&L), Ok(()));
    assert_eq!(e(sine(max_chz(48_000) + 1, -200)), Refused::Frequency);
    assert_eq!(e(Config { rate: 44_100, ..sine(2_000_000, -200) }), Refused::Frequency);
    assert_eq!(e(sine(99, -200)), Refused::Frequency);
    assert_eq!(e(sine(100_000, 1)), Refused::Level);
    let quieter = L.with_volume_limit(25);
    assert_eq!(sine(100_000, -74).check(&quieter), Err(Refused::Level));
    assert_eq!(sine(100_000, -75).check(&quieter), Ok(()));
    // Very low frequencies: only quietly (the output is not measured).
    assert_eq!(e(sine(200, 0)), Refused::Low);
    assert_eq!(sine(100, -240).check(&L), Ok(()));
    assert_eq!(e(wave(Wave::Square, 900, -600)), Refused::Low, "a level standing over 50 ms");
    assert_eq!(e(Config { duty: 0, ..Config::DEFAULT }), Refused::Timing);
    assert_eq!(e(Config { phase: 360, ..Config::DEFAULT }), Refused::Timing);
    // A silent contact's tone does not matter.
    let mut c = sine(100_000, -200);
    c.right.chz = 0;
    assert_eq!(c.check(&L), Ok(()));
}

fn any_config() -> impl Strategy<Value = Config> {
    let tone = (0usize..12, prop_oneof![100u32..5_000, 100u32..3_000_000], -900i16..=0)
        .prop_map(|(w, chz, db10)| Tone { wave: Wave::ALL[w], chz, db10 });
    let sweep = (100u32..30_000, 100u32..2_160_000, 1u16..5, any::<bool>(), any::<bool>(), 2u8..40, 2u8..=8)
        .prop_map(|(from, to, secs, log, repeat, steps, lines)| orpheus_jack::generator::Sweep {
            from,
            to,
            secs,
            log,
            repeat,
            steps,
            lines,
        });
    (
        tone.clone(),
        tone,
        0usize..4,
        0u16..360,
        any::<bool>(),
        1u8..100,
        sweep,
        (0u16..5, 1u16..9),
        any::<bool>(),
    )
        .prop_map(|(left, right, ch, phase, invert, duty, sweep, (on, off), low)| Config {
            left,
            right,
            channels: [Channels::Both, Channels::Left, Channels::Right, Channels::Separate][ch],
            phase,
            invert,
            duty,
            sweep,
            burst_on: on,
            burst_off: off,
            rate: if low { 44_100 } else { 48_000 },
            hard: false,
            timer: 0,
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]
    /// Whatever the checks let through never trips the guard and never
    /// passes its level.
    #[test]
    fn accepted_signals_pass_the_guard(cfg in any_config()) {
        if cfg.check(&L).is_ok() {
            let mut g = Gen::new(cfg);
            let mut guard = Guard::new(cfg.rate, true);
            let mut b = vec![SILENCE; 4800];
            let peak = [0, 1].map(|c| i32::from(orpheus_jack::level::peak(cfg.tone(c).db10)));
            for _ in 0..30 {
                g.render(&mut b);
                prop_assert!(guard.pass(&b), "{:?}", cfg);
                for f in &b {
                    for c in 0..2 {
                        // Band-limited edges ring a little.
                        prop_assert!(i32::from(f[c]).abs() <= peak[c] + peak[c] / 8 + 3, "{:?} {:?}", f, cfg);
                    }
                }
            }
        }
    }
}

/// 2026-12-25, found by `accepted_signals_pass_the_guard`: a sawtooth or a
/// triangle of 1 Hz near −70 dBFS stood 50 ms on each of its few sample
/// steps, and the guard took that for a constant level: a signal the checks
/// had let through went silent. Only the sines were dithered.
#[test]
fn regress_a_slow_quiet_slope_is_no_constant_level() {
    for wave in [Wave::Sine, Wave::Triangle, Wave::Saw] {
        for db10 in [-900, -800, -704, -600, -500] {
            let tone = Tone { wave, chz: 100, db10 };
            let cfg = Config { left: tone, right: tone, ..Config::DEFAULT };
            assert_eq!(cfg.check(&L), Ok(()));
            let mut g = Gen::new(cfg);
            let mut guard = Guard::new(cfg.rate, true);
            let mut b = vec![SILENCE; 48_000];
            for s in 0..3 {
                g.render(&mut b);
                assert!(guard.pass(&b), "{wave:?} {db10} second {s}");
            }
        }
    }
}

/// The drawing stays in its box for every wave, side and position, and
/// differs between waves.
#[test]
fn pictures_fit_their_box() {
    use orpheus_jack::generator::picture;
    let mut seen = Vec::new();
    for w in Wave::ALL {
        let cfg = Config {
            left: Tone { wave: w, ..Config::DEFAULT.left },
            phase: 359,
            invert: true,
            ..Config::DEFAULT
        };
        let line: Vec<i32> = (0..120).map(|x| (picture(&cfg, 0, x as f32 / 120.0) * 100.0) as i32).collect();
        assert!(line.iter().all(|y| (-100..=100).contains(y)), "{w:?}");
        for x in 0..=120 {
            let y = picture(&cfg, 1, x as f32 / 120.0);
            assert!((-1.0..=1.0).contains(&y), "{w:?}");
        }
        assert!(!seen.contains(&line), "{w:?} looks like another");
        seen.push(line);
    }
}
