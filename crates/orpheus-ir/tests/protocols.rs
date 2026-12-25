//! The encoders against a decoder written from another source (`receiver`)
//! and against codes published as captured from real remotes.

use orpheus_ir::receiver::{Frame, decode, pairs};
use orpheus_ir::{Code, Protocol, Signal};

/// What a press with `reps` repeats sends, decoded.
fn sent(c: Code, toggle: bool, reps: usize) -> Vec<Frame> {
    let mut s = Signal::new();
    c.encode(toggle, &mut s).unwrap();
    let mut t = pairs(s.once());
    for _ in 0..reps.max(usize::from(s.min_repeats)) {
        t.extend(pairs(s.repeat()));
    }
    decode(&t).into_iter().map(|f| f.unwrap_or_else(|p| panic!("{c:?}: not a frame: {p:?}"))).collect()
}

fn code(p: Protocol, d: u16, sub: Option<u8>, f: u16) -> Code {
    Code::new(p, d, sub, f)
}

#[test]
fn nec_all_functions_and_devices() {
    for d in 0..=255u8 {
        for f in (0..=255u8).step_by(if d % 16 == 4 { 1 } else { 15 }) {
            let want = Frame::Nec([d, !d, f, !f]);
            let c = code(Protocol::Nec, d.into(), None, f.into());
            assert_eq!(sent(c, false, 2), [want, Frame::NecRepeat, Frame::NecRepeat]);
            let c = code(Protocol::Nec2, d.into(), Some(d ^ 0x5A), f.into());
            assert_eq!(sent(c, false, 2), [Frame::Nec([d, d ^ 0x5A, f, !f]); 2]);
        }
    }
    // A 16-bit address: its low byte first.
    let c = code(Protocol::Nec, 0x4E87, None, 0x3A);
    assert_eq!(sent(c, false, 0), [Frame::Nec([0x87, 0x4E, 0x3A, 0xC5])]);
}

#[test]
fn samsung_all() {
    for d in 0..=255u8 {
        for f in (0..=255u8).step_by(if d == 7 { 1 } else { 17 }) {
            let c = code(Protocol::Samsung, d.into(), None, f.into());
            assert_eq!(sent(c, false, 2), [Frame::Samsung([d, d, f, !f]); 2]);
        }
    }
}

#[test]
fn sirc_all() {
    for f in 0..=127u8 {
        for d in 0..=255u8 {
            if d < 32 {
                let c = code(Protocol::Sirc12, d.into(), None, f.into());
                assert_eq!(sent(c, false, 0), [Frame::Sirc { bits: 12, device: d, ext: 0, function: f }; 3]);
                let c = code(Protocol::Sirc20, d.into(), Some(f ^ 0xA5), f.into());
                let want = Frame::Sirc { bits: 20, device: d, ext: f ^ 0xA5, function: f };
                assert_eq!(sent(c, false, 0), [want; 3]);
            }
            let c = code(Protocol::Sirc15, d.into(), None, f.into());
            assert_eq!(sent(c, false, 0), [Frame::Sirc { bits: 15, device: d, ext: 0, function: f }; 3]);
        }
    }
}

#[test]
fn rc5_and_rc6_all() {
    for toggle in [false, true] {
        for function in 0..=127u8 {
            for device in 0..32u8 {
                let c = code(Protocol::Rc5, device.into(), None, function.into());
                assert_eq!(sent(c, toggle, 2), [Frame::Rc5 { toggle, device, function }; 2]);
            }
        }
        for function in 0..=255u8 {
            for device in (0..=255u8).step_by(if function % 32 == 12 { 1 } else { 51 }) {
                let c = code(Protocol::Rc6, device.into(), None, function.into());
                assert_eq!(sent(c, toggle, 2), [Frame::Rc6 { toggle, device, function }; 2]);
            }
        }
    }
}

#[test]
fn kaseikyo_and_panasonic() {
    for d in 0..=255u8 {
        for f in (0..=255u8).step_by(5) {
            let s = d.wrapping_mul(7) ^ f;
            let c = code(Protocol::Panasonic, d.into(), Some(s), f.into());
            assert_eq!(sent(c, false, 2), [Frame::Kaseikyo([0x02, 0x20, d, s, f, d ^ s ^ f]); 2]);
            // Any maker: X = M:4:0^M:4:4^N:4:0^N:4:4, C = D^S:4:0^S:4:4^F:4:0^F:4:4^E.
            let maker = u16::from(s) << 8 | u16::from(!d);
            let c = Code { maker, ..code(Protocol::Kaseikyo, u16::from(d & 15), Some(s), f.into()) };
            let [Frame::Kaseikyo(b), _] = sent(c, false, 2)[..] else { panic!() };
            assert_eq!(b[..2], maker.to_le_bytes());
            let nib = |x: u8| x >> 4 ^ x & 15;
            assert_eq!(b[2] & 15, nib(b[0]) ^ nib(b[1]));
            assert_eq!((b[2] >> 4, b[3], b[4]), (d & 15, s, f));
            assert_eq!(b[5] & 15, 0);
            assert_eq!(b[5] >> 4, b[2] >> 4 ^ nib(b[3]) ^ nib(b[4]));
        }
    }
}

#[test]
fn jvc_and_sharp() {
    for device in 0..=255u8 {
        for function in (0..=255u8).step_by(5) {
            let c = code(Protocol::Jvc, device.into(), None, function.into());
            let f = |header| Frame::Jvc { header, device, function };
            assert_eq!(sent(c, false, 2), [f(true), f(false), f(false)]);
            if device < 32 {
                let c = code(Protocol::Sharp, device.into(), None, function.into());
                let f = |inverted| Frame::Sharp { inverted, device, function };
                assert_eq!(sent(c, false, 0), [f(false), f(true)]);
            }
        }
    }
}

/// Codes published as received from real remotes (the Tasmota
/// documentation, "Codes for IR Remotes", highest bit first in the order
/// of transmission; the LG ones are also in LG's owner's manuals).
#[test]
fn published_captures() {
    let bits = |b: &[u8]| b.iter().fold(0u64, |a, x| a << 8 | u64::from(x.reverse_bits()));
    let c = |p, d, f| code(p, d, None, f);
    for (code, want) in [
        (c(Protocol::Samsung, 7, 2), 0xE0E0_40BF),
        (c(Protocol::Samsung, 7, 7), 0xE0E0_E01F),
        (c(Protocol::Samsung, 7, 11), 0xE0E0_D02F),
        (c(Protocol::Samsung, 7, 15), 0xE0E0_F00F),
        (c(Protocol::Samsung, 7, 18), 0xE0E0_48B7),
        (c(Protocol::Samsung, 7, 96), 0xE0E0_06F9),
        (c(Protocol::Samsung, 7, 104), 0xE0E0_16E9),
        (c(Protocol::Nec, 4, 8), 0x20DF_10EF),
        (c(Protocol::Panasonic, 128, 61), 0x4004_0100_BCBD),
        (c(Protocol::Panasonic, 128, 32), 0x4004_0100_0405),
        (c(Protocol::Panasonic, 128, 50), 0x4004_0100_4C4D),
        (c(Protocol::Panasonic, 128, 73), 0x4004_0100_9293),
    ] {
        let got = match sent(code, false, 0)[0] {
            Frame::Nec(b) | Frame::Samsung(b) => bits(&b),
            Frame::Kaseikyo(b) => bits(&b),
            f => panic!("{f:?}"),
        };
        assert_eq!(got, want, "{code:?}: {got:X}");
    }
    // Sony's television power, 0xA90 in the same notation.
    let Frame::Sirc { bits: 12, device, function, .. } = sent(c(Protocol::Sirc12, 1, 21), false, 0)[0] else {
        panic!()
    };
    let v = u16::from(function) | u16::from(device) << 7;
    assert_eq!(v.reverse_bits() >> 4, 0xA90);
}

/// From the start of a frame to the start of the next, against the IRP
/// notation of the JP1 wiki, µs (NEC1, NECx2, Sony, RC5, RC6 fixed; the
/// others are the frame and its fixed gap).
#[test]
fn frame_periods() {
    use Protocol as P;
    for (p, d, period) in [
        (P::Nec, 4, 108_000),
        (P::Nec2, 4, 108_000),
        (P::Samsung, 7, 108_000),
        (P::Sirc12, 1, 45_000),
        (P::Sirc15, 1, 45_000),
        (P::Sirc20, 1, 45_000),
        (P::Rc5, 0, 114_000),
        (P::Rc6, 0, 107_000),
    ] {
        let mut s = Signal::new();
        code(p, d, None, 21).encode(false, &mut s).unwrap();
        assert_eq!(Signal::us(s.repeat()), period, "{p:?}");
        assert!(s.once().is_empty() || Signal::us(s.once()) == period);
    }
    let mut s = Signal::new();
    code(P::Panasonic, 128, None, 61).encode(false, &mut s).unwrap();
    // 100 marks and spaces of 432 µs units: header 12, 48 bits (24 of them
    // ones here counted by the frame), trail 1, gap 173.
    let ones = [0x02u32, 0x20, 128, 0, 61, 128 ^ 61].iter().map(|b| b.count_ones()).sum::<u32>();
    assert_eq!(Signal::us(s.repeat()), u64::from(432 * (12 + 2 * 48 + 2 * ones + 1 + 173)));
}

#[test]
fn out_of_range_is_refused() {
    let mut s = Signal::new();
    for c in [
        code(Protocol::Nec, 256, Some(1), 0),
        code(Protocol::Nec, 0, None, 256),
        code(Protocol::Samsung, 256, None, 0),
        code(Protocol::Sirc12, 32, None, 0),
        code(Protocol::Sirc12, 1, Some(0), 0),
        code(Protocol::Sirc15, 1, None, 128),
        code(Protocol::Rc5, 32, None, 0),
        code(Protocol::Rc5, 0, None, 128),
        code(Protocol::Rc6, 256, None, 0),
        code(Protocol::Kaseikyo, 16, None, 0),
        code(Protocol::Sharp, 32, None, 0),
        code(Protocol::Jvc, 0, Some(1), 0),
    ] {
        assert!(c.encode(false, &mut s).is_err(), "{c:?}");
    }
}

/// Every protocol's first frame and repeat fit the 256 segments the jack
/// tools' service takes (`CODE_SEGMENTS`); only long raw codes need more.
#[test]
fn protocols_fit_the_jack_service() {
    let mut longest = 0;
    for p in Protocol::ALL {
        for (d, f) in [(0, 0), (1, 1), (5, 0x2A), (0xF, 0x3F)] {
            let mut s = Signal::new();
            code(p, d, None, f).encode(false, &mut s).unwrap();
            longest = longest.max(s.once().len() + s.repeat().len());
        }
    }
    assert!((100..=256).contains(&longest), "{longest} segments");
    println!("longest: {longest} segments");
}
