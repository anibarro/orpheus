//! The sound card's clock arithmetic against simulated clocks (UAC-1,
//! UAC-2, UAC-3): a computer whose bus clock and a player whose crystal
//! differ by up to ±2,000 ppm, late interrupts, lost packets and lost
//! start-of-frame interrupts. The loop was also measured on the player at one
//! offset, 33 ppm (UAC-0); the others are simulation only.

use orpheus_usb::uac::adaptive::Adaptive;
use orpheus_usb::uac::feedback::Feedback;
use orpheus_usb::uac::packet::Packetiser;
use orpheus_usb::uac::ring::Player;
use orpheus_usb::uac::{MAX_FRAMES, PLAY_RATES, Version, Width};
use std::cell::Cell;

struct Rng(u32);
impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % n
    }
}

/// Conditions of a run.
#[derive(Clone, Copy, Debug)]
struct Bus {
    rate: u32,
    /// The player's clock against the computer's.
    ppm: f64,
    /// Interrupts are up to this late (µs).
    jitter: u32,
    /// One packet in this many never arrives (0: none). What is lost has to
    /// be made up within the ±1 % the value may move: one in 100 cannot.
    lose: u32,
    /// One start-of-frame reading in this many is missed (0: none): the
    /// data arrives, the feedback is not computed.
    miss: u32,
    version: Version,
}

const RING: u32 = 1024;
const TARGET: u32 = 384;
/// Bytes of a packet of `n` 16-bit stereo frames.
const PCM: [u8; MAX_FRAMES * 4] = [0x11; MAX_FRAMES * 4];

fn memory() -> Vec<Cell<u32>> {
    vec![Cell::new(0); RING as usize]
}
fn write(p: &mut Player, n: u32) {
    assert_eq!(p.packet(Version::Uac2, Width::S16, &PCM[..n as usize * 4]), n);
}

/// Frames of the packet a host sends for the feedback value it last read:
/// a fraction accumulator, as the specification's implicit rule.
struct HostRate {
    acc: f64,
}
impl HostRate {
    fn packet(&mut self, f: &Feedback, v: Version) -> u32 {
        let per_ms = match v {
            Version::Uac2 => f64::from(u32::from_le_bytes(f.high_speed())) / 65536.0 * 8.0,
            Version::Uac1 => {
                let b = f.full_speed();
                f64::from(u32::from_le_bytes([b[0], b[1], b[2], 0])) / 16384.0
            }
        };
        self.acc += per_ms;
        let n = self.acc.floor();
        self.acc -= n;
        n as u32
    }
}

struct Outcome {
    lo: i32,
    hi: i32,
    ppm_lo: i32,
    ppm_hi: i32,
    /// Gaps: dry, overfull.
    gaps: (u32, u32),
}

/// `seconds` of playback; the extremes are taken after `settle` seconds.
fn play(b: Bus, seconds: u32, settle: u32) -> Outcome {
    let mut rng = Rng(0x1234_5677);
    let mem = memory();
    let mut p = Player::new(&mem, TARGET);
    let mut fb = Feedback::new(b.rate, TARGET as i32);
    let mut host = HostRate { acc: 0.0 };
    let per_us = f64::from(b.rate) * (1.0 + b.ppm / 1e6) / 1e6;
    let mut o = Outcome { lo: i32::MAX, hi: i32::MIN, ppm_lo: i32::MAX, ppm_hi: i32::MIN, gaps: (0, 0) };
    let mut now = 0.0f64;
    for ms in 1..=seconds * 1000 {
        let n = host.packet(&fb, b.version);
        assert!(n as usize <= MAX_FRAMES, "{b:?}: packet of {n}");
        if b.lose > 0 && rng.below(b.lose) == 0 {
            // Neither the data nor an interrupt.
            continue;
        }
        let late = if b.jitter > 0 { rng.below(b.jitter) } else { 0 };
        // Later than the interrupt before it, however late that was.
        let t = now.max(f64::from(ms) * 1000.0 + f64::from(late));
        now = t;
        p.poll(((t * per_us) as u64 % u64::from(RING)) as u32);
        // The frame number read late may be the next one already.
        let frame = (t / 1000.0) as u32;
        if b.miss == 0 || rng.below(b.miss) != 0 {
            fb.update((frame & 0x7FF) as u16, p.ring.played(), p.ring.fill());
        }
        write(&mut p, n);
        if ms > settle * 1000 {
            o.lo = o.lo.min(p.ring.fill());
            o.hi = o.hi.max(p.ring.fill());
            o.ppm_lo = o.ppm_lo.min(fb.ppm());
            o.ppm_hi = o.ppm_hi.max(fb.ppm());
        }
    }
    o.gaps = (p.dry, p.overfull);
    o
}

#[test]
fn feedback_holds_the_ring_over_the_whole_clock_range() {
    for version in [Version::Uac2, Version::Uac1] {
        for rate in PLAY_RATES {
            for ppm in [-2000.0, -500.0, -30.0, 0.0, 30.0, 500.0, 2000.0] {
                let b = Bus { rate, ppm, jitter: 0, lose: 0, miss: 0, version };
                let o = play(b, 30, 5);
                assert_eq!(o.gaps, (0, 0), "{b:?}");
                // One packet, and a few frames around the target.
                assert!(
                    o.lo > TARGET as i32 - 60 && o.hi < TARGET as i32 + 110,
                    "{b:?}: fill {}..{}",
                    o.lo,
                    o.hi
                );
                // The value is the true rate within 150 ppm at any moment.
                assert!(
                    f64::from(o.ppm_lo) > ppm - 150.0 && f64::from(o.ppm_hi) < ppm + 150.0,
                    "{b:?}: {}..{} ppm",
                    o.ppm_lo,
                    o.ppm_hi
                );
            }
        }
    }
}

#[test]
fn feedback_survives_jitter_and_lost_frames() {
    for version in [Version::Uac2, Version::Uac1] {
        for rate in PLAY_RATES {
            for ppm in [-2000.0, 0.0, 2000.0] {
                for (jitter, lose, miss) in
                    [(300, 0, 0), (1500, 0, 0), (0, 0, 2), (0, 2000, 0), (700, 2000, 3)]
                {
                    let b = Bus { rate, ppm, jitter, lose, miss, version };
                    let o = play(b, 30, 5);
                    assert_eq!(o.gaps, (0, 0), "{b:?}");
                    assert!(o.lo > 64 && o.hi < 800, "{b:?}: fill {}..{}", o.lo, o.hi);
                }
            }
        }
    }
}

/// A stall of 100 ms (a long critical section, a host hiccup) is one
/// underrun; afterwards the stream is back at its target.
#[test]
fn a_gap_is_one_underrun_and_the_loop_recovers() {
    let mem = memory();
    let mut p = Player::new(&mem, TARGET);
    let mut fb = Feedback::new(48_000, TARGET as i32);
    let mut host = HostRate { acc: 0.0 };
    for ms in 1..=20_000u32 {
        p.poll(ms * 48 % RING);
        if (8000..8100).contains(&ms) {
            // The ring's reader is still polled (a timer), nothing arrives.
            continue;
        }
        fb.update((ms & 0x7FF) as u16, p.ring.played(), p.ring.fill());
        let n = host.packet(&fb, Version::Uac2);
        write(&mut p, n);
    }
    assert_eq!((p.dry, p.overfull), (1, 0));
    assert!((p.ring.fill() - TARGET as i32).abs() < 60, "{}", p.ring.fill());
    assert!(fb.ppm().abs() < 100, "{}", fb.ppm());
}

/// Impossible readings (a counter that jumps, a frame number standing
/// still) never take the value out of ±1 %, and are recovered from.
#[test]
fn feedback_never_leaves_its_limits() {
    let mut rng = Rng(99);
    let mut fb = Feedback::new(44_100, TARGET as i32);
    let ok = |f: &Feedback| {
        let v = f64::from(u32::from_le_bytes(f.high_speed())) / 65536.0 * 8.0;
        assert!((43.65..=44.55).contains(&v), "{v}");
        let b = f.full_speed();
        let v = f64::from(u32::from_le_bytes([b[0], b[1], b[2], 0])) / 16384.0;
        assert!((43.65..=44.55).contains(&v), "{v}");
    };
    for _ in 0..200_000 {
        fb.update(rng.below(0x1_0000) as u16, rng.below(u32::MAX), rng.below(4000) as i32 - 2000);
        ok(&fb);
    }
    for fill in [i32::MIN, i32::MAX] {
        fb.update(0, 0, fill);
        ok(&fb);
    }
    assert!(fb.rejected() > 0);
    // Real readings again.
    let mut played = 0u32;
    for ms in 0..3000u32 {
        played = (u64::from(ms) * 441 / 10) as u32;
        fb.update((ms & 0x7FF) as u16, played, TARGET as i32);
    }
    assert!(played > 0 && fb.ppm().abs() < 60, "{}", fb.ppm());
}

/// The feedback formats at the nominal rate: 6 frames a microframe in
/// 16.16, 48 a frame in 10.14.
#[test]
fn feedback_formats() {
    let f = Feedback::new(48_000, 0);
    assert_eq!(f.high_speed(), 0x0006_0000u32.to_le_bytes());
    assert_eq!(f.full_speed(), [0x00, 0x00, 0x0C]);
    let f = Feedback::new(44_100, 0);
    assert_eq!(f.high_speed(), 0x0005_8333u32.to_le_bytes());
    assert_eq!(f.full_speed(), [0x66, 0x06, 0x0B]);
}

/// Capture: over 60 s at every clock offset, everything recorded is sent
/// but for the reserve, in packets of the nominal size give or take one
/// frame.
#[test]
fn capture_packets_follow_the_adc_to_the_frame() {
    for rate in [16_000u32, 44_100, 48_000] {
        for ppm in [-2000.0, -30.0, 0.0, 30.0, 2000.0] {
            for jitter in [0u32, 400] {
                let mut p = Packetiser::new(rate, rate / 1000);
                let mut rng = Rng(7);
                let (mut sent, mut had) = (0u64, 0u64);
                let base = rate / 1000;
                for ms in 1..=60_000u32 {
                    let late = if jitter > 0 { rng.below(jitter) } else { 0 };
                    let t = f64::from(ms) * 1000.0 + f64::from(late);
                    had = (t * f64::from(rate) * (1.0 + ppm / 1e6) / 1e6) as u64;
                    let waiting = (had - sent) as u32;
                    let n = p.next(waiting);
                    assert!(n <= waiting);
                    if ms > 200 {
                        assert!(
                            (base.saturating_sub(1)..=Packetiser::largest(rate)).contains(&n),
                            "{rate} {ppm} {jitter}: {n}"
                        );
                    }
                    sent += u64::from(n);
                }
                let left = (had - sent) as u32;
                assert!(left <= base * 3, "{rate} {ppm} {jitter}: {left} left");
                assert!(p.short() < 100, "{rate} {ppm} {jitter}: {} short", p.short());
            }
        }
    }
}

/// The resampler fallback: a computer that sends exactly nominal packets,
/// a DAC up to 2,000 ppm off; the ring holds.
#[test]
fn the_adaptive_fallback_holds_the_ring() {
    for rate in PLAY_RATES {
        for ppm in [-2000.0, -100.0, 0.0, 100.0, 2000.0] {
            let mem = memory();
            let mut p = Player::new(&mem, TARGET);
            let mut a = Adaptive::new(TARGET as i32);
            let mut acc = 0;
            let per_ms = f64::from(rate) * (1.0 + ppm / 1e6) / 1000.0;
            let (mut lo, mut hi) = (i32::MAX, i32::MIN);
            for ms in 1..=60_000u32 {
                acc += rate;
                let n = (acc / 1000) as usize;
                acc %= 1000;
                p.poll(((f64::from(ms) * per_ms) as u64 % u64::from(RING)) as u32);
                a.update(p.ring.fill());
                let input = [[0i16; 2]; MAX_FRAMES];
                let mut out = [[0i16; 2]; MAX_FRAMES + 2];
                let k = a.process(&input[..n], &mut out);
                assert!(k.abs_diff(n) <= 1);
                write(&mut p, k as u32);
                if ms > 20_000 {
                    lo = lo.min(p.ring.fill());
                    hi = hi.max(p.ring.fill());
                }
            }
            assert_eq!((p.dry, p.overfull), (0, 0), "{rate} {ppm}");
            assert!((lo - 384).abs() < 70 && (hi - 384).abs() < 70, "{rate} {ppm}: {lo}..{hi}");
            assert!((f64::from(a.ppm()) + ppm).abs() < 600.0, "{rate} {ppm}: {}", a.ppm());
        }
    }
}

/// The resampler's sound: a sine through it at a fixed small ratio keeps
/// its level and carries little else.
#[test]
fn the_adaptive_fallback_is_clean() {
    for (hz, floor) in [(997.0, 75.0), (10_000.0, 70.0), (15_000.0, 55.0)] {
        let mut a = Adaptive::new(0);
        // A constant distance, then held: about 1,000 ppm.
        for _ in 0..100 {
            a.update(80);
        }
        let step = 1.0 + f64::from(a.ppm()) / 1e6;
        let w = std::f64::consts::TAU * hz / 48_000.0;
        let input: Vec<[i16; 2]> = (0..48_000)
            .map(|i| {
                let s = (f64::from(i) * w).sin() * 16_000.0;
                [s.round() as i16, -s.round() as i16]
            })
            .collect();
        let mut out = vec![[0i16; 2]; 49_000];
        let n = a.process(&input, &mut out);
        // Least squares against the frequency the ratio makes of it: the
        // ratio's own resolution (1 ppm above) needs a small search.
        let y: Vec<f64> = out[1000..n - 1000].iter().map(|f| f64::from(f[0])).collect();
        // Signal to everything else, and the level, for a trial frequency.
        let fit = |w: f64| {
            let (mut s, mut c) = (0.0, 0.0);
            for (i, v) in y.iter().enumerate() {
                s += v * (i as f64 * w).sin();
                c += v * (i as f64 * w).cos();
            }
            let m = y.len() as f64;
            let (s, c) = (2.0 * s / m, 2.0 * c / m);
            let rest = y
                .iter()
                .enumerate()
                .map(|(i, v)| (v - s * (i as f64 * w).sin() - c * (i as f64 * w).cos()).powi(2))
                .sum::<f64>()
                / m;
            let power = s * s + c * c;
            (10.0 * (power / 2.0 / rest).log10(), 20.0 * (power.sqrt() / 16_000.0).log10())
        };
        let (mut at, mut span, mut best, mut level) = (step, 1e-6, f64::NEG_INFINITY, 0.0);
        while span > 1e-11 {
            let from = at;
            for k in -10..=10 {
                let f = from + span * f64::from(k) / 10.0;
                let (snr, l) = fit(w * f);
                if snr > best {
                    (best, level, at) = (snr, l, f);
                }
            }
            span /= 5.0;
        }
        eprintln!("{hz} Hz: {best:.1} dB, level {level:.2} dB");
        assert!(level.abs() < 1.0, "{hz} Hz: level {level:.2} dB");
        assert!(best > floor, "{hz} Hz: {best:.1} dB");
        assert!(out[..n].iter().all(|f| (i32::from(f[0]) + i32::from(f[1])).abs() <= 1));
    }
}
