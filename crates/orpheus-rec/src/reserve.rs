//! Room on the card ahead of a recording (AU-13c, 04 §5.2): the file's
//! clusters are found before its writes need them, in small steps between
//! the writes, so that the file stays in one piece and no write waits for a
//! search. What is left over is given back at the end.
//!
//! All of it before the capture starts, and then again only when half is used
//! up: whenever clusters were found, the card's table is due on the card (two
//! copies), and an old card takes 0.2 s for each such sector.

use crate::session::CARD_RESERVE;

/// The most kept ahead.
pub const MOST: u64 = 8 << 20;
/// Smallest step, the first one: it falls into the recording's first moments.
pub const LEAST: u64 = 64 << 10;

/// The most clusters found in one go. Their table is in the cache, so nothing
/// waits for the card: it is one stretch of work, and a half of the capture
/// ring, 35 ms, is due meanwhile (`tests/room.rs`). The caller gives the
/// capture its turn after each.
pub const PIECE: u32 = 8;

/// How far the file's clusters reach.
#[derive(Clone, Copy, Debug)]
pub struct Reserve {
    upto: u64,
    ahead: u64,
    limit: u64,
    /// It is being filled up to here (`upto` reached it: not now).
    goal: u64,
    /// The largest step.
    piece: u64,
}

impl Reserve {
    /// For a stream of `bytes_per_second` on a card with `card_free` bytes:
    /// a minute ahead, at most [`MOST`], and never into the
    /// [`CARD_RESERVE`]; `cluster`: bytes of one.
    #[must_use]
    pub fn new(bytes_per_second: u32, card_free: u64, cluster: u32) -> Reserve {
        Reserve {
            upto: 0,
            ahead: (u64::from(bytes_per_second) * 60).clamp(LEAST, MOST),
            limit: card_free.saturating_sub(CARD_RESERVE),
            goal: 0,
            piece: u64::from(cluster.max(1)) * u64::from(PIECE),
        }
    }

    /// With `written` bytes on the card: reserve this many bytes in all now?
    /// (Each step as much as there is, up to an eighth of the minute and
    /// [`PIECE`] clusters.)
    #[must_use]
    pub fn due(&mut self, written: u64) -> Option<u64> {
        if self.upto >= self.goal && self.upto <= written + self.ahead / 2 {
            self.goal = (written + self.ahead).min(self.limit);
        }
        let step = self.upto.min(self.ahead / 8).max(LEAST).min(self.piece);
        (self.upto < self.goal).then(|| (self.upto + step).min(self.limit))
    }

    /// `len` was reserved, or not (no more is tried then: the writes find
    /// their clusters themselves, or the card is full).
    pub fn done(&mut self, len: u64, ok: bool) {
        if ok {
            self.upto = self.upto.max(len);
        } else {
            (self.limit, self.goal) = (0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clusters so large that a piece is no limit.
    const BIG: u32 = 1 << 20;

    #[test]
    fn a_minute_ahead_in_small_steps() {
        let mut r = Reserve::new(88_200, 1 << 30, BIG);
        let mut steps = 0;
        while let Some(l) = r.due(0) {
            r.done(l, true);
            steps += 1;
        }
        // 64, 64, 128, 256 and 512 KiB, then eighths.
        let eighth = 88_200 * 60 / 8;
        assert_eq!((steps, r.upto), (12, (1 << 20) + 7 * eighth));
        assert_eq!(r.due(0), None);
        // Again when half is used up, and then all of it.
        let used = r.upto - 88_200 * 30;
        assert_eq!(r.due(used - 1), None);
        let had = r.upto;
        while let Some(l) = r.due(used) {
            r.done(l, true);
        }
        assert!(r.upto >= used + 88_200 * 60 && r.upto > had);
        assert_eq!(Reserve::new(192_000, 1 << 30, BIG).ahead, MOST);
        assert_eq!(Reserve::new(2_700, 1 << 30, BIG).due(0), Some(LEAST));
    }

    #[test]
    fn never_the_last_mebibyte_and_no_more_after_a_failure() {
        let mut r = Reserve::new(88_200, CARD_RESERVE + 100_000, BIG);
        assert_eq!(r.due(0), Some(LEAST));
        r.done(LEAST, true);
        assert_eq!(r.due(0), Some(100_000));
        r.done(100_000, true);
        assert_eq!(r.due(90_000), None);
        assert_eq!(Reserve::new(88_200, 5, BIG).due(0), None);
        let mut r = Reserve::new(88_200, 1 << 30, BIG);
        r.done(1, false);
        assert_eq!(r.due(1 << 22), None);
    }

    /// (What it is for: `tests/room.rs`.)
    #[test]
    fn no_step_is_larger_than_a_piece() {
        for cluster in [512, 4 << 10, 16 << 10, 32 << 10, 128 << 10] {
            let mut r = Reserve::new(176_400, 1 << 30, cluster);
            let mut had = 0;
            while let Some(l) = r.due(0) {
                assert!(l > had && l - had <= u64::from(PIECE * cluster), "{cluster}: {had} {l}");
                had = l;
                r.done(l, true);
            }
            assert!(had >= MOST, "{cluster}: still a minute ahead");
        }
    }
}
