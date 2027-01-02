//! Notes of equal temperament against a reference A4, and steps along
//! them: the generator's frequency by note.

use orpheus_dsp::math::{exp2, log2};

/// The names, from C.
pub const NAMES: [&str; 12] = ["C", "C♯", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B"];

/// A frequency as the nearest note.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Note {
    /// 69 is A4, 60 is C4.
    pub midi: i16,
    /// How far above (below) it, 1/100 semitone.
    pub cents: i8,
}

impl Note {
    #[must_use]
    pub fn name(self) -> &'static str {
        NAMES[usize::from(self.midi.rem_euclid(12).unsigned_abs()) % 12]
    }

    #[must_use]
    pub const fn octave(self) -> i16 {
        self.midi.div_euclid(12) - 1
    }
}

/// `v` rounded to the nearest whole number.
fn round(v: f32) -> i32 {
    (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i32
}

/// The note nearest to `chz` (1/100 Hz) with A4 at `a4` Hz.
#[must_use]
pub fn nearest(chz: u32, a4: u16) -> Note {
    let cents = round(1200.0 * log2(chz.max(1) as f32 / (100.0 * f32::from(a4.max(1)))));
    let semis = (cents + 50).div_euclid(100);
    Note { midi: (semis + 69) as i16, cents: (cents - 100 * semis) as i8 }
}

/// The frequency of a note, 1/100 Hz.
#[must_use]
pub fn chz(midi: i16, a4: u16) -> u32 {
    round(100.0 * f32::from(a4) * exp2(f32::from(midi - 69) / 12.0)).max(0).unsigned_abs()
}

/// The next note above (below) `now`: the nearest one if the frequency is
/// off it in that direction.
#[must_use]
pub fn step(now: u32, a4: u16, up: bool) -> u32 {
    let n = nearest(now, a4);
    let at = chz(n.midi, a4);
    match (up, at.cmp(&now)) {
        (true, core::cmp::Ordering::Greater) | (false, core::cmp::Ordering::Less) => at,
        (true, _) => chz(n.midi + 1, a4),
        (false, _) => chz(n.midi - 1, a4),
    }
}

/// The next of the standard third-octave frequencies above (below) `now`.
#[must_use]
pub fn third(now: u32, up: bool) -> u32 {
    /// One decade, 1/100 of it.
    const T: [u32; 10] = [100, 125, 160, 200, 250, 315, 400, 500, 630, 800];
    let all = (0..5u32).flat_map(|d| T.iter().map(move |t| t * 10u32.pow(d)));
    if up {
        all.into_iter().find(|f| *f > now).unwrap_or(now)
    } else {
        all.into_iter().take_while(|f| *f < now).last().unwrap_or(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_and_back() {
        assert_eq!(nearest(44_000, 440), Note { midi: 69, cents: 0 });
        let n = nearest(100_000, 440);
        assert_eq!((n.name(), n.octave(), n.cents), ("B", 5, 21));
        assert_eq!(nearest(43_200, 432), Note { midi: 69, cents: 0 });
        assert_eq!(chz(60, 440), 26_163);
        for m in 16..=135 {
            for a4 in [415, 432, 440, 466] {
                let f = chz(m, a4);
                let n = nearest(f, a4);
                assert_eq!(n.midi, m, "{m} {a4}");
                assert!(n.cents.abs() <= 1, "{m} {a4}: {n:?}");
                let want = 100.0 * f64::from(a4) * 2f64.powf(f64::from(m - 69) / 12.0);
                assert!((f64::from(f) / want - 1.0).abs() < 1e-3, "{m}: {f} {want}");
            }
        }
        for f in [0, 1, 100, u32::MAX] {
            let _ = nearest(f, 440).name();
        }
    }

    #[test]
    fn stepping_goes_through_every_note() {
        let mut f = chz(33, 440);
        for m in 34..=120 {
            f = step(f, 440, true);
            assert_eq!(f, chz(m, 440), "{m}");
        }
        for m in (33..120).rev() {
            f = step(f, 440, false);
            assert_eq!(f, chz(m, 440), "{m}");
        }
        assert_eq!(step(44_500, 440, false), 44_000, "to the note just below");
        assert_eq!(step(43_500, 440, true), 44_000);
    }

    #[test]
    fn thirds() {
        assert_eq!(third(100_000, true), 125_000);
        assert_eq!(third(100_000, false), 80_000);
        assert_eq!(third(100_001, false), 100_000);
        assert_eq!(third(100, false), 100);
        assert_eq!(third(8_000_000, true), 8_000_000);
        assert_eq!(third(1_600_000, true), 2_000_000);
    }
}
