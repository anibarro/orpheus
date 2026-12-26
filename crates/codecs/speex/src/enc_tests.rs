use std::vec::Vec;

use super::*;
use crate::bits::Bits;
use crate::modes::WB_MODE;
use crate::{nb::NbState, sb::Low, sb::SbState};

/// Decode packets with this crate's decoder layers.
struct Dec {
    nb: std::boxed::Box<NbState>,
    sb: std::boxed::Box<SbState>,
    scratch: Vec<f32>,
}

impl Dec {
    fn new() -> Dec {
        let mut d = Dec {
            nb: std::boxed::Box::new(NbState::zeroed()),
            sb: std::boxed::Box::new(SbState::zeroed()),
            scratch: std::vec![0.0; 2 * (160 + 32)],
        };
        d.nb.init(true);
        d.sb.init(&WB_MODE);
        d
    }

    /// `enhance`: as players do; without, the coded signal itself.
    fn frame(&mut self, pkt: &[u8], enhance: bool, out: &mut Vec<f32>) {
        crate::nb::PLAIN.set(!enhance);
        let mut bits = Bits::new(pkt.len());
        let mut o = [0.0f32; 320];
        let (lo, hi) = o.split_at_mut(160);
        assert_eq!(nb::decode(&mut self.nb, pkt, &mut bits, None, lo, Some(hi)), 0);
        crate::nb::PLAIN.set(false);
        let mut low = Low { pi_gain: self.nb.pi_gain, dtx: self.nb.dtx != 0, ..Low::default() };
        for i in 0..4 {
            low.exc_rms[i] = self.nb.exc_rms(i);
        }
        let r = sb::decode(&mut self.sb, &WB_MODE, &low, pkt, &mut bits, &mut o, None, &mut self.scratch);
        assert_eq!(r, 0);
        assert!(bits.remaining() < 8 && bits.remaining() >= 0, "{} bits left", bits.remaining());
        out.extend_from_slice(&o);
    }
}

fn noise(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*seed >> 16) as f32 / 32768.0 - 1.0
}

/// Speech-like: a gliding pulse train through moving formants, bursts of
/// noise ("s"), pauses with a little room noise.
pub(crate) fn speech(seconds: usize) -> Vec<i16> {
    let n = seconds * 16_000;
    let mut out = Vec::with_capacity(n);
    let mut seed = 7u32;
    let mut phase = 0.0f64;
    let mut m = [[0.0f64; 2]; 4];
    let mut last = 0.0f64;
    for i in 0..n {
        let t = i as f64 / 16_000.0;
        let part = (t * 2.5) as usize % 5;
        let f0 = 120.0 + 40.0 * (t * 2.1).sin();
        phase += f0 / 16_000.0;
        let pulse = if phase >= 1.0 {
            phase -= 1.0;
            1.0
        } else {
            0.0
        };
        let w = f64::from(noise(&mut seed));
        let (src, forms) = match part {
            0 | 2 => (pulse * 9000.0 + 60.0 * w, [700.0 - 200.0 * (t * 3.0).sin(), 1200.0, 2600.0, 3500.0]),
            1 => (pulse * 7000.0 + 40.0 * w, [300.0, 2200.0 + 200.0 * (t * 2.0).cos(), 3000.0, 3700.0]),
            3 => (0.0, [500.0, 1500.0, 2500.0, 3500.0]),
            _ => (12.0 * w, [500.0, 1500.0, 2500.0, 3500.0]),
        };
        let mut x = src;
        for (f, m) in forms.iter().zip(&mut m) {
            let r = (-std::f64::consts::PI * 90.0 / 16_000.0).exp();
            let c = 2.0 * r * (2.0 * std::f64::consts::PI * f / 16_000.0).cos();
            let y = x * (1.0 - c + r * r).abs().max(0.02) + c * m[0] - r * r * m[1];
            *m = [y, m[0]];
            x = y;
        }
        let hiss = if part == 3 { 1800.0 * (w - last) } else { 0.0 };
        last = w;
        out.push((x * 3.0 + hiss).clamp(-30_000.0, 30_000.0) as i16);
    }
    out
}

fn encode_all(rate: Rate, pcm: &[i16]) -> Vec<Vec<u8>> {
    let mut st = std::boxed::Box::new(State::zeroed());
    st.init();
    pcm.chunks(FRAME)
        .map(|c| {
            let mut p = std::vec![0u8; MAX_PACKET];
            let n = st.encode(rate, c, &mut p);
            assert_eq!(n, rate.packet());
            p.truncate(n);
            p
        })
        .collect()
}

fn decode_all(pkts: &[Vec<u8>], enhance: bool) -> Vec<f32> {
    let mut d = Dec::new();
    let mut out = Vec::new();
    for p in pkts {
        d.frame(p, enhance, &mut out);
    }
    out
}

/// Mean over 20 ms segments with sound in them of the signal-to-noise
/// ratio in dB (each at most 35, at least −10), at the best delay.
fn seg_snr(x: &[i16], y: &[f32]) -> (f64, usize) {
    let at = |d: usize| {
        let (mut sum, mut n) = (0.0, 0);
        for (a, b) in x.chunks_exact(320).zip(y[d..].chunks_exact(320)) {
            let s: f64 = a.iter().map(|&v| f64::from(v).powi(2)).sum();
            if s < 320.0 * 100.0 * 100.0 {
                continue;
            }
            let e: f64 = a.iter().zip(b).map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2)).sum();
            sum += (10.0 * (s / e.max(1.0)).log10()).clamp(-10.0, 35.0);
            n += 1;
        }
        sum / f64::from(n.max(1))
    };
    (0..400).map(|d| (at(d), d)).max_by(|a, b| a.0.total_cmp(&b.0)).unwrap()
}

#[test]
fn speech_like_sound_survives() {
    let x = speech(8);
    // Measured 2026-12-25: 7.8, 9.5 and 10.1 dB (waveform match; libspeex
    // at the same rates is within 0.5 dB on synthetic speech).
    for (r, floor) in [(Rate::Low, 7.0), (Rate::Mid, 8.8), (Rate::High, 9.4)] {
        let p = encode_all(r, &x);
        let (snr, d) = seg_snr(&x, &decode_all(&p, false));
        assert!(snr > floor, "{r:?}: {snr:.1} dB");
        // Encoder and decoder delay: look-ahead and the decoder's 79.
        assert_eq!(d, LOOKAHEAD as usize + 79, "{r:?}");
        assert_eq!(p[0].len() * 8 * 50, (r.bits_per_second() as usize).next_multiple_of(400), "{r:?}");
    }
}

/// The high band is there: a hiss above 4 kHz comes back with its level.
#[test]
fn the_high_band_keeps_its_level() {
    let mut seed = 3;
    let mut last = [0.0f32; 2];
    let x: Vec<i16> = (0..32_000)
        .map(|_| {
            let w = noise(&mut seed) * 4000.0;
            let y = w - 2.0 * last[0] + last[1];
            last = [w, last[0]];
            y as i16
        })
        .collect();
    let level = |v: &[f32]| 10.0 * (v.iter().map(|v| v * v).sum::<f32>() / v.len() as f32).log10();
    let want = level(&x[4000..28_000].iter().map(|&v| f32::from(v)).collect::<Vec<_>>());
    for r in [Rate::Low, Rate::Mid, Rate::High] {
        let y = decode_all(&encode_all(r, &x), false);
        let got = level(&y[4000..28_000]);
        assert!((got - want).abs() < 5.0, "{r:?}: {got:.1} dB for {want:.1}");
    }
}

/// Hostile input: no frame may take the encoder's state out of the finite,
/// and a second of speech after it must come out as if nothing had been.
#[test]
fn adversarial_input_leaves_a_working_encoder() {
    let n = 16_000;
    let mut seed = 99;
    let cases: Vec<(&str, Vec<i16>)> = std::vec![
        ("silence", std::vec![0; n]),
        ("full scale", std::vec![i16::MAX; n]),
        ("negative full scale", std::vec![i16::MIN; n]),
        ("nyquist", (0..n).map(|i| if i % 2 == 0 { i16::MAX } else { i16::MIN }).collect()),
        ("square at 200 Hz", (0..n).map(|i| if i / 40 % 2 == 0 { i16::MAX } else { i16::MIN }).collect()),
        ("white noise", (0..n).map(|_| (noise(&mut seed) * 32_767.0) as i16).collect()),
        ("one click", (0..n).map(|i| if i == 5000 { i16::MIN } else { 0 }).collect()),
        ("least bit", (0..n).map(|i| (i % 2) as i16).collect()),
        ("pure tone", (0..n).map(|i| ((i as f32 * 0.7).sin() * 32_000.0) as i16).collect()),
        (
            "on and off",
            (0..n).map(|i| if i / 320 % 2 == 0 { 0 } else { (noise(&mut seed) * 3e4) as i16 }).collect()
        ),
    ];
    let speech = speech(2);
    for r in [Rate::Low, Rate::Mid, Rate::High] {
        for (name, x) in &cases {
            let mut st = std::boxed::Box::new(State::zeroed());
            st.init();
            let mut d = Dec::new();
            let mut y = Vec::new();
            for c in x.chunks(FRAME).chain(speech.chunks(FRAME)) {
                let mut p = [0u8; MAX_PACKET];
                assert_eq!(st.encode(r, c, &mut p), r.packet());
                d.frame(&p[..r.packet()], false, &mut y);
                let f: &[f32] = bytemuck::cast_slice(bytemuck::bytes_of(&st.low));
                assert!(f.iter().chain(&st.exc).all(|v| v.is_finite()), "{name} {r:?}");
                let f: &[f32] = bytemuck::cast_slice(bytemuck::bytes_of(&st.high));
                assert!(f.iter().all(|v| v.is_finite()), "{name} {r:?}");
            }
            assert!(y.iter().all(|v| v.abs() < 1e6), "{name} {r:?}");
            if *name == "silence" {
                assert!(y[..n].iter().all(|v| v.abs() < 8.0), "{r:?}: silence is not silent");
            }
            let (snr, _) = seg_snr(&speech[3200..], &y[n + 3200..]);
            assert!(snr > 5.0, "after {name}, {r:?}: {snr:.1} dB");
        }
    }
}

/// The work per frame, which the recorder's deadline rests on (04 §5.2):
/// counted multiply-accumulates of the worst frame.
#[test]
fn the_work_per_frame_is_bounded() {
    let mut x = speech(4);
    let mut seed = 5;
    x.extend((0..32_000).map(|_| (noise(&mut seed) * 32_767.0) as i16));
    x.extend((0..16_000).map(|i| if i % 97 == 0 { i16::MAX } else { 0 }));
    for (r, most) in [(Rate::Low, 210_000), (Rate::Mid, 215_000), (Rate::High, 290_000)] {
        let mut st = std::boxed::Box::new(State::zeroed());
        st.init();
        let (mut worst, mut sum) = (0, 0);
        for c in x.chunks(FRAME) {
            ops::MACS.set(0);
            st.encode(r, c, &mut [0; MAX_PACKET]);
            worst = worst.max(ops::MACS.get());
            sum += ops::MACS.get();
        }
        std::eprintln!("{r:?}: worst {worst}, mean {} per frame", sum / (x.len() / FRAME) as u64);
        assert!(worst <= most, "{r:?}: {worst}");
    }
    assert!(size_of::<State>() <= 6_500);
}

#[test]
fn a_short_buffer_and_a_short_frame() {
    let mut st = std::boxed::Box::new(State::zeroed());
    st.init();
    assert_eq!(st.encode(Rate::Mid, &[1; FRAME], &mut [0; 51]), 0);
    assert_eq!(st.encode(Rate::Mid, &[1; 7], &mut [0; 52]), 52);
    assert_eq!(st.encode(Rate::Low, &[], &mut [0; 200]), 32);
}

/// `ENC_IN` (raw 16 kHz `s16le`, else [`speech`]) through the encoder and
/// decoder to `ENC_OUT.<rate>.<enhance>` (a development aid).
#[test]
#[ignore = "development aid: needs ENC_OUT"]
fn dump() {
    let out = std::env::var("ENC_OUT").unwrap();
    let x: Vec<i16> = match std::env::var("ENC_IN") {
        Ok(f) => {
            std::fs::read(f).unwrap().chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
        }
        Err(_) => speech(8),
    };
    let write = |name: &str, x: &[i16]| {
        let b: Vec<u8> = x.iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(std::format!("{out}.{name}"), b).unwrap();
    };
    write("in", &x);
    for (r, n) in [(Rate::Low, "low"), (Rate::Mid, "mid"), (Rate::High, "high")] {
        let p = encode_all(r, &x);
        let y: Vec<i16> = decode_all(&p, true).iter().map(|&v| math::to_i16(v)).collect();
        write(n, &y);
        let (snr, d) = seg_snr(&x, &decode_all(&p, false));
        std::eprintln!("{n}: {snr:.1} dB at delay {d}");
    }
}
