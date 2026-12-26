//! A text too long for its line (05 §4 "Rows"): it goes round
//! [`ROUNDS`] times, then stands still at its beginning, ending in "…".
//! The only place that decides whether a text moves; the lists, the mini
//! player and the screens with a line of their own keep a [`Marquee`] each.
//!
//! While it moves the UI loop wakes 30 times a second, and with the screen
//! on that cost 288 MHz instead of 96, playing or paused (measured on the
//! player, 2026-12-26). So a text at rest asks for no tick.

use crate::event::Instant;
use crate::gfx::Gfx;

/// Before the text first moves (ms).
const START_MS: u64 = 800;
/// It stands this long at each end (ms).
const PAUSE_MS: u64 = 1000;
/// Its speed (pixels a second).
const PX_S: u64 = 30;
/// So often it goes to its end and back.
pub const ROUNDS: u64 = 3;

/// A text's identity for [`Marquee::show`]; never 0.
#[must_use]
pub fn text_id(s: &str) -> u32 {
    s.bytes().fold(0x811C_9DC5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193)) | 1
}

/// How far to the left a text that overflows by `over` px is drawn `ms`
/// after it began to be shown, or `None` when it has come to rest.
#[must_use]
pub fn marquee_offset(ms: u64, over: i16) -> Option<i16> {
    let px = u64::try_from(over).ok().filter(|&o| o > 0)?;
    let Some(t) = ms.checked_sub(START_MS) else { return Some(0) };
    let travel = px * 1000 / PX_S;
    let cycle = 2 * (travel + PAUSE_MS);
    // The last round has no pause at the beginning after it.
    if t + PAUSE_MS >= ROUNDS * cycle {
        return None;
    }
    let t = t % cycle;
    let x = if t < travel {
        t * PX_S / 1000
    } else if t < travel + PAUSE_MS {
        px
    } else {
        px.saturating_sub((t - travel - PAUSE_MS) * PX_S / 1000)
    };
    i16::try_from(x).ok()
}

/// One text line's state.
#[derive(Clone, Copy, Debug, Default)]
pub struct Marquee {
    since: Instant,
    text: u32,
    over: i16,
    runs: bool,
}

impl Marquee {
    #[must_use]
    pub const fn new() -> Marquee {
        Marquee { since: Instant(0), text: 0, over: 0, runs: false }
    }

    /// From the beginning again (the focus came, the screen was entered).
    pub fn restart(&mut self, now: Instant) {
        self.since = now;
    }

    /// The line shows `text` (a [`text_id`]), too long by `over` px: where
    /// to draw it. Another text than before starts from the beginning.
    pub fn show(&mut self, g: &Gfx<'_>, text: u32, over: i16, now: Instant) -> i16 {
        if self.text != text {
            self.text = text;
            self.since = now;
        }
        self.over = over;
        #[cfg(feature = "text-trace")]
        if over > 0 {
            crate::trace::moves();
        }
        self.step(g, now)
    }

    /// Where to draw the text shown last, now.
    pub fn step(&mut self, g: &Gfx<'_>, now: Instant) -> i16 {
        // A key that woke the screen starts it again.
        let since = self.since.max(g.woke);
        let off = marquee_offset(now.since(since), self.over).filter(|_| g.motion);
        self.runs = off.is_some() && !g.still;
        off.unwrap_or(0)
    }

    /// The line shows nothing that could move.
    pub fn rest(&mut self) {
        self.over = 0;
        self.runs = false;
    }

    /// It moves, or will after its pause: the screen needs ticks.
    #[must_use]
    pub const fn runs(&self) -> bool {
        self.runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_rounds() {
        assert_eq!(marquee_offset(500, 30), Some(0));
        assert_eq!(marquee_offset(800 + 500, 30), Some(15));
        assert_eq!(marquee_offset(800 + 1000 + 500, 30), Some(30));
        assert_eq!(marquee_offset(800 + 2000 + 500, 30), Some(15));
        // A round is 4 s: out, a pause, back, a pause.
        assert_eq!(marquee_offset(800 + 8000 + 500, 30), Some(15));
        assert_eq!(marquee_offset(800 + 11_000 - 34, 30), Some(2));
        assert_eq!(marquee_offset(800 + 11_000, 30), None);
        assert_eq!(marquee_offset(u64::MAX / 2, 30), None);
        assert_eq!(marquee_offset(800 + 1000, 0), None);
        assert_eq!(marquee_offset(0, -4), None);
    }
}
