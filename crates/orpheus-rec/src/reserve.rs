//! Room on the card ahead of a recording (AU-13c, 04 §5.2): the file's
//! clusters are found before its writes need them, in small steps between
//! the writes, so that the file stays in one piece and no write waits for a
//! search. What is left over is given back at the end.

use crate::session::CARD_RESERVE;

/// The most kept ahead.
pub const MOST: u64 = 8 << 20;
/// Smallest step, the first one: it falls into the recording's first moments.
pub const LEAST: u64 = 64 << 10;

/// How far the file's clusters reach.
#[derive(Clone, Copy, Debug)]
pub struct Reserve {
    upto: u64,
    ahead: u64,
    limit: u64,
}

impl Reserve {
    /// For a stream of `bytes_per_second` on a card with `card_free` bytes:
    /// a minute ahead, at most [`MOST`], and never into the
    /// [`CARD_RESERVE`].
    #[must_use]
    pub fn new(bytes_per_second: u32, card_free: u64) -> Reserve {
        Reserve {
            upto: 0,
            ahead: (u64::from(bytes_per_second) * 60).clamp(LEAST, MOST),
            limit: card_free.saturating_sub(CARD_RESERVE),
        }
    }

    /// With `written` bytes on the card: reserve this many bytes in all now?
    /// (Each step as much as there is, up to an eighth of the minute.)
    #[must_use]
    pub fn due(&self, written: u64) -> Option<u64> {
        let goal = (written + self.ahead).min(self.limit);
        let step = self.upto.min(self.ahead / 8).max(LEAST);
        (self.upto < goal).then(|| (self.upto + step).min(self.limit))
    }

    /// `len` was reserved, or not (no more is tried then: the writes find
    /// their clusters themselves, or the card is full).
    pub fn done(&mut self, len: u64, ok: bool) {
        if ok {
            self.upto = self.upto.max(len);
        } else {
            self.limit = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minute_ahead_in_small_steps() {
        let mut r = Reserve::new(88_200, 1 << 30);
        let mut steps = 0;
        while let Some(l) = r.due(0) {
            r.done(l, true);
            steps += 1;
        }
        // 64, 64, 128, 256 and 512 KiB, then eighths.
        let eighth = 88_200 * 60 / 8;
        assert_eq!((steps, r.upto), (12, (1 << 20) + 7 * eighth));
        assert_eq!(r.due(0), None);
        let left = r.upto - 88_200 * 60;
        assert_eq!((r.due(left), r.due(left + 1)), (None, Some(r.upto + eighth)));
        assert_eq!(Reserve::new(192_000, 1 << 30).ahead, MOST);
        assert_eq!(Reserve::new(2_700, 1 << 30).due(0), Some(LEAST));
    }

    #[test]
    fn never_the_last_mebibyte_and_no_more_after_a_failure() {
        let mut r = Reserve::new(88_200, CARD_RESERVE + 100_000);
        assert_eq!(r.due(0), Some(LEAST));
        r.done(LEAST, true);
        assert_eq!(r.due(0), Some(100_000));
        r.done(100_000, true);
        assert_eq!(r.due(90_000), None);
        assert_eq!(Reserve::new(88_200, 5).due(0), None);
        let mut r = Reserve::new(88_200, 1 << 30);
        r.done(1, false);
        assert_eq!(r.due(1 << 22), None);
    }
}
