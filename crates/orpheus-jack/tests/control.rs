//! JACK-3: the control signals decoded again: widths, periods, counts,
//! servo pulses, UART and FSK frames; what is refused.

use orpheus_jack::control::{BAUDS, Contact, Control, Doing, Line, Pulses, Serial, Signal};
use orpheus_jack::guard::Guard;
use orpheus_jack::limits::{Limits, Refused};
use orpheus_jack::{Frame, SILENCE};
use proptest::prelude::*;

const L: Limits = Limits::UNMEASURED;
const R: u32 = 48_000;

fn take(c: &mut Control, n: usize) -> Vec<Frame> {
    (0..n).map(|_| c.frame()).collect()
}

fn pulses(width_us: u32, period_us: u32, count: u16, tone: u16) -> Signal {
    Signal::Pulses(Pulses { width_us, period_us, count, tone, db10: -60 })
}

/// (start, length) of the stretches where contact `c` is not silent.
fn on(x: &[Frame], c: usize) -> Vec<(usize, usize)> {
    let mut v: Vec<(usize, usize)> = Vec::new();
    for (i, f) in x.iter().enumerate() {
        if f[c] != 0 {
            match v.last_mut() {
                Some(l) if l.0 + l.1 == i => l.1 += 1,
                _ => v.push((i, 1)),
            }
        }
    }
    v
}

#[test]
fn a_train_is_exact_and_ends() {
    let mut c = Control::new(R);
    c.set(Contact::Left, pulses(5_000, 50_000, 3, 0), &L).unwrap();
    assert_eq!(c.doing(0), Doing::Pulses);
    let x = take(&mut c, 48_000);
    assert_eq!(on(&x, 0), [(0, 240), (2400, 240), (4800, 240)]);
    assert!(x[..240].iter().all(|f| f[0] == 16_422), "a plain level at −6 dBFS");
    assert!(on(&x, 1).is_empty());
    assert!(c.quiet());
}

#[test]
fn a_gated_tone_has_the_pulse_s_length() {
    let mut c = Control::new(R);
    c.set(Contact::Both, pulses(200_000, 400_000, 1, 10_000), &L).unwrap();
    let x = take(&mut c, 48_000);
    // Never zero inside: 10 kHz at 48 kHz from half a step in.
    assert_eq!(on(&x, 0), [(0, 9600)]);
    assert!(x.iter().all(|f| f[0] == f[1]));
    let crossings = x[..9600].windows(2).filter(|w| (w[0][0] < 0) != (w[1][0] < 0)).count();
    assert!((3998..=4000).contains(&crossings), "{crossings}");
}

/// A servo's pulse widths, from the area under each pulse: 1/100 µs is
/// more than the 16 bits give.
#[test]
fn servo_pulse_widths() {
    let area = |x: &[Frame]| {
        let peak = 16_422.0;
        x.iter().map(|f| f64::from(f[0]) / peak).sum::<f64>() / f64::from(R) * 1e6
    };
    let mut c = Control::new(R);
    for us in [500u32, 1000, 1010, 1500, 1503, 2000, 2500] {
        c.set(Contact::Left, Signal::servo(us, -60), &L).unwrap();
        // A changed width counts from the next pulse on.
        take(&mut c, 960);
        for _ in 0..3 {
            let x = take(&mut c, 960);
            assert!((area(&x) - f64::from(us)).abs() < 0.1, "{us}: {}", area(&x));
            assert_eq!(on(&x, 0).len(), 1);
            assert_eq!(on(&x, 0)[0].0, 0, "every 20 ms exactly");
        }
    }
}

/// Moving a servo's slider while its pulse has just ended: one pulse a
/// period, no second part (`Ready::want`).
#[test]
fn a_changed_width_never_gives_a_second_pulse() {
    for at in 0..960 {
        let mut c = Control::new(R);
        c.set(Contact::Left, Signal::servo(1000, -60), &L).unwrap();
        let mut x = take(&mut c, at);
        c.set(Contact::Left, Signal::servo(2000, -60), &L).unwrap();
        x.extend(take(&mut c, 1920 - at));
        let first = if at == 0 { 96 } else { 48 };
        assert_eq!(on(&x, 0), [(0, first), (960, 96)], "changed at {at}");
    }
}

#[test]
fn contacts_are_independent() {
    let mut c = Control::new(R);
    c.set(Contact::Left, Signal::Tone { hz: 1000, db10: -60, part: 1000 }, &L).unwrap();
    c.set(Contact::Right, Signal::servo(1500, -60), &L).unwrap();
    let x = take(&mut c, 960);
    assert_eq!(on(&x, 1), [(0, 72)]);
    c.set(Contact::Left, Signal::Off, &L).unwrap();
    let y = take(&mut c, 960);
    assert!(on(&y, 0).is_empty());
    assert_eq!(on(&y, 1), [(0, 72)], "the right one goes on");
    // Half the level's amplitude.
    c.set(Contact::Left, Signal::Tone { hz: 1000, db10: -60, part: 500 }, &L).unwrap();
    let max = take(&mut c, 960).iter().map(|f| f[0]).max().unwrap();
    assert!((8_209..=8_213).contains(&max), "{max}");
}

/// A receiver: waits for the start bit, looks in the middle of each bit.
fn uart_decode(x: &[i16], baud: u32, invert: bool) -> Vec<u8> {
    let level = |i: usize| x.get(i).map(|v| (*v > 0) != invert);
    let spb = f64::from(R) / f64::from(baud);
    let mut out = Vec::new();
    let mut i = 0;
    // The line's idle state is its first one.
    while i < x.len() {
        if x[i] != 0 && level(i) == Some(false) {
            let bit = |k: usize| level(i + ((k as f64 + 0.5) * spb) as usize);
            let mut b = 0;
            for k in 0..8 {
                if bit(k + 1) == Some(true) {
                    b |= 1 << k;
                }
            }
            assert_eq!(bit(9), Some(true), "stop bit of byte {}", out.len());
            out.push(b);
            i += (9.5 * spb) as usize;
        } else {
            i += 1;
        }
    }
    out
}

/// A receiver: which tone is stronger over each bit.
fn fsk_decode(x: &[i16]) -> Vec<u8> {
    let power = |s: &[i16], f: f64| {
        let (mut a, mut b) = (0.0, 0.0);
        for (i, v) in s.iter().enumerate() {
            let p = std::f64::consts::TAU * f * i as f64 / f64::from(R);
            a += f64::from(*v) * p.sin();
            b += f64::from(*v) * p.cos();
        }
        a * a + b * b
    };
    let bits: Vec<bool> = x
        .chunks(40)
        .filter(|c| c.len() == 40 && c.iter().any(|v| *v != 0))
        .map(|c| power(c, 1200.0) > power(c, 2200.0))
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bits.len() {
        if bits[i] {
            i += 1;
            continue;
        }
        out.push((0..8).fold(0, |b, k| b | u8::from(bits[i + 1 + k]) << k));
        assert!(bits[i + 9], "stop bit");
        i += 10;
    }
    out
}

#[test]
fn serial_frames_decode() {
    for baud in BAUDS {
        for invert in [false, true] {
            let s = Serial { line: Line::Uart { baud, invert }, db10: -120 };
            let text: &[u8] = b"HELLO\r\n U\x00\xFF7";
            let mut c = Control::new(R);
            assert_eq!(c.send(Contact::Right, s, text, &L), Ok(true));
            assert_eq!(c.doing(1), Doing::Serial);
            assert_eq!(c.send(Contact::Right, s, text, &L), Ok(false), "one at a time");
            let x: Vec<i16> = take(&mut c, 24_000).iter().map(|f| f[1]).collect();
            assert_eq!(uart_decode(&x, u32::from(baud), invert), text, "{baud} {invert}");
            assert!(!c.sending());
            // To the sample: 3 bits of padding and 10 a byte.
            let n = x.iter().filter(|v| **v != 0).count();
            let want = (3 + 10 * text.len()) as f64 * f64::from(R) / f64::from(baud);
            assert!((n as f64 - want).abs() <= 0.5, "{baud}: {n} {want}");
        }
    }
}

#[test]
fn fsk_frames_decode() {
    let s = Serial { line: Line::Fsk, db10: 0 };
    let text = b"CQ \x00\xFF\x55\xAA end";
    let mut c = Control::new(R);
    c.send(Contact::Left, s, text, &L).unwrap();
    let x: Vec<i16> = take(&mut c, 24_000).iter().map(|f| f[0]).collect();
    assert_eq!(fsk_decode(&x), text);
}

#[test]
fn what_the_output_is_not_measured_for_is_refused() {
    let r = |s: Signal| s.check(R, &L);
    assert_eq!(r(Signal::Level { db10: -400 }), Err(Refused::Dc));
    assert_eq!(r(Signal::Level { db10: 10 }), Err(Refused::Level));
    assert_eq!(r(Signal::Tone { hz: 1000, db10: 1, part: 1000 }), Err(Refused::Level));
    assert_eq!(r(Signal::Tone { hz: 10, db10: 0, part: 1000 }), Err(Refused::Frequency));
    assert_eq!(r(Signal::Tone { hz: 21_601, db10: 0, part: 1000 }), Err(Refused::Frequency));
    let p = |width_us, period_us, tone, db10| {
        r(Signal::Pulses(Pulses { width_us, period_us, count: 0, tone, db10 }))
    };
    assert_eq!(p(60_000, 1_000_000, 0, -400), Err(Refused::Dc), "stands longer than 50 ms");
    assert_eq!(p(60_000, 1_000_000, 10_000, 0), Ok(()), "as a gated tone");
    assert_eq!(p(500, 1_000, 0, 0), Err(Refused::Dc), "half of it a constant part");
    assert_eq!(p(500, 1_000, 0, -120), Ok(()));
    assert_eq!(p(1_000, 1_000, 0, -400), Err(Refused::Dc), "always on");
    assert_eq!(p(0, 1_000, 0, -120), Err(Refused::Timing));
    assert_eq!(p(1_001, 1_000, 0, -120), Err(Refused::Timing));
    assert_eq!(p(10, 20, 0, -120), Err(Refused::Timing), "under two samples");
    assert_eq!(r(Signal::servo(2500, 0)), Ok(()));
    // 64 zero bytes at 300 baud are almost only the 0 level.
    let s = Serial { line: Line::Uart { baud: 300, invert: false }, db10: 0 };
    assert_eq!(s.check(&[0; 64], R, &L), Err(Refused::Dc));
    assert_eq!(Serial { line: Line::Fsk, ..s }.check(&[0; 64], R, &L), Ok(()));
    assert_eq!(s.check(&[], R, &L), Err(Refused::TooLong));
    assert_eq!(s.check(&[b'U'; 65], R, &L), Err(Refused::TooLong));
    // Measured for constant levels, it would do them.
    let dc = Limits { dc: true, ..L };
    assert_eq!(Signal::Level { db10: 0 }.check(R, &dc), Ok(()));
    // A refused signal changes nothing.
    let mut c = Control::new(R);
    c.set(Contact::Both, Signal::servo(1500, -60), &L).unwrap();
    assert!(c.set(Contact::Left, Signal::Level { db10: -60 }, &L).is_err());
    assert_eq!((c.doing(0), c.doing(1)), (Doing::Pulses, Doing::Pulses));
    c.off();
    assert!(take(&mut c, 100).iter().all(|f| *f == SILENCE));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]
    /// Whatever is accepted never trips the guard.
    #[test]
    fn accepted_signals_pass_the_guard(
        width in 1u32..60_000, extra in 0u32..200_000, count in 0u16..5,
        tone in prop_oneof![Just(0u16), 20u16..21_600], db10 in -400i16..=0,
        bytes in prop::collection::vec(any::<u8>(), 1..64), baud in 0usize..6, invert in any::<bool>(),
    ) {
        let s = Signal::Pulses(Pulses { width_us: width, period_us: width + extra, count, tone, db10 });
        let mut c = Control::new(R);
        if c.set(Contact::Both, s, &L).is_ok() {
            let mut g = Guard::new(R, true);
            prop_assert!(g.pass(&take(&mut c, 48_000)), "{:?}", s);
        }
        let m = Serial { line: Line::Uart { baud: BAUDS[baud], invert }, db10 };
        let mut c = Control::new(R);
        if c.send(Contact::Left, m, &bytes, &L).is_ok() {
            let mut g = Guard::new(R, true);
            prop_assert!(g.pass(&take(&mut c, 110_000)), "{:?} {:?}", m, bytes);
        }
    }
}

/// 2026-12-25, found by the fuzz target `jack_profile` (`pulse 250s`, kept
/// in `tests/regress/jack_profile/`): the check of a plain pulse against
/// the longest constant level overflowed from 43 s on: a panic here, a
/// wrong answer in a release build.
#[test]
fn regress_a_very_long_plain_pulse_is_refused() {
    for s in [42, 43, 250, 3_599] {
        let us = s * 1_000_000;
        assert_eq!(pulses(us, us + 1_000_000, 1, 0).check(48_000, &L), Err(Refused::Dc), "{s} s");
    }
    // Just past the overflow: the wrapped product is small.
    assert_eq!(pulses(42_949_673, 3_600_000_000, 1, 0).check(48_000, &L), Err(Refused::Dc));
}
