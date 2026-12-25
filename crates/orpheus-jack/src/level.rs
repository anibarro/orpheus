//! Levels in tenths of a dB relative to full scale (dBFS): 0 is the
//! largest sample, −200 is −20.0 dBFS. The same number for a sine and for
//! a square is the same *peak*.

use orpheus_synth::math::clampf;

/// The lowest level that still gives a signal; below it: silence.
pub const MIN_DB10: i16 = -900;
/// Full scale.
pub const MAX_DB10: i16 = 0;

/// The peak amplitude (0..=1) of a level; 0 below [`MIN_DB10`].
#[must_use]
pub fn gain(db10: i16) -> f32 {
    if db10 < MIN_DB10 {
        return 0.0;
    }
    if db10 >= MAX_DB10 {
        return 1.0;
    }
    // 10^(dB/20) by squaring: exact to f32 rounding, no libm.
    let mut n = u32::from(db10.unsigned_abs());
    // 10^(-0.1/20)
    let mut base = 0.988_553_094_656_938_8_f64;
    let mut g = 1.0f64;
    while n != 0 {
        if n & 1 != 0 {
            g *= base;
        }
        base *= base;
        n >>= 1;
    }
    g as f32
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
