//! Levels in tenths of a dB relative to full scale (dBFS): 0 is the
//! largest sample, −200 is −20.0 dBFS. The same number for a sine and for
//! a square is the same *peak*.

use orpheus_synth::math::clampf;

/// The lowest level that still gives a signal; below it: silence.
pub const MIN_DB10: i16 = -900;
/// Full scale.
pub const MAX_DB10: i16 = 0;

/// 10^(−2^k ⁄ 200): −0.1 dB, −0.2 dB, −0.4 dB … −51.2 dB.
const POWERS: [f32; 10] = [
    0.988_553_1,
    0.977_237_2,
    0.954_992_6,
    0.912_010_84,
    0.831_763_77,
    0.691_831,
    0.478_630_1,
    0.229_086_77,
    0.052_480_746,
    0.002_754_228_7,
];

/// The peak amplitude (0..=1) of a level; 0 below [`MIN_DB10`].
#[must_use]
pub fn gain(db10: i16) -> f32 {
    if db10 < MIN_DB10 {
        return 0.0;
    }
    if db10 >= MAX_DB10 {
        return 1.0;
    }
    // 10^(dB/20) from the powers its bits name: single precision only (the
    // player's double-precision multiplication is 1.1 KB of resident code).
    let n = db10.unsigned_abs();
    let mut g = 1.0f32;
    for (k, p) in POWERS.iter().enumerate() {
        if n >> k & 1 != 0 {
            g *= p;
        }
    }
    g
}

/// The peak sample of a level (32767 at 0 dBFS).
#[must_use]
pub fn peak(db10: i16) -> i16 {
    quantize(gain(db10))
}

/// A sample in −1..=1 as `i16`, rounded, saturated (not a number: 0).
#[must_use]
#[inline]
pub fn quantize(x: f32) -> i16 {
    if x.is_nan() {
        return 0;
    }
    let v = clampf(x, -1.0, 1.0) * 32767.0;
    (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_within_a_thousandth_of_a_db() {
        for db10 in MIN_DB10..=MAX_DB10 {
            let want = 10f64.powf(f64::from(db10) / 200.0);
            let err = 20.0 * (f64::from(gain(db10)) / want).log10();
            assert!(err.abs() < 0.001, "{db10}: {err} dB");
        }
        assert_eq!(peak(0), 32767);
        assert_eq!(peak(-200), 3277);
        assert_eq!(peak(MIN_DB10 - 1), 0);
        assert_eq!(peak(100), 32767, "never above full scale");
        assert_eq!((quantize(-1.0), quantize(f32::NAN), quantize(9.0)), (-32767, 0, 32767));
    }
}
