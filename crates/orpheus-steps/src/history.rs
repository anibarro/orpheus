//! Daily totals: today and the 29 days before it (05 §7.7, SENS-1, GAPS-1),
//! and their file `/.orpheus/steps.bin`.
//!
//! Days are keyed by their number since 2000-01-01 ([`crate::day_number`]).
//! While the clock is not valid (U-RTC: it can stop after some resets) the
//! counter keeps counting into the current entry but no day changes, and
//! the firmware does not save (a stopped clock would put the day's steps on
//! 2000-01-01).
//!
//! File format, little-endian, [`FILE_LEN`] bytes:
//!
//! ```text
//! "OSTP" | u8 version (1) | u8 days (7) | u16 0
//!        | 7 × (u32 day number, u32 steps), newest first
//!        | u32 CRC-32 of everything before it
//!        | 23 × u32 steps, the days before those
//!        | u32 CRC-32 of everything before it
//! ```
//!
//! The part up to the first CRC is the whole file of the firmware before
//! 2026-12-30: that file reads here as seven days, and that firmware reads
//! this one as its own. A newer version, a bad first CRC or a short file
//! reads as no history (the counter starts at zero, nothing else breaks); a
//! bad second CRC as seven days.

use orpheus_proto::hash::crc32;

/// Days kept.
pub const DAYS: usize = 30;
/// Current file version.
pub const VERSION: u8 = 1;
/// Days in the file's first part.
const WEEK: usize = 7;
/// Bytes of the first part, a file of its own.
pub const WEEK_LEN: usize = 8 + WEEK * 8 + 4;
/// Bytes of the file.
pub const FILE_LEN: usize = WEEK_LEN + (DAYS - WEEK) * 4 + 4;
/// The file (only `/.orpheus/` is writable; CLAUDE.md rule 5).
pub const FILE: &str = "/.orpheus/steps.bin";

const MAGIC: [u8; 4] = *b"OSTP";
/// Day number while no day is known.
const NONE: u32 = u32::MAX;

/// The last thirty days.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct History {
    /// The current day, since 2000-01-01.
    day: u32,
    /// Its steps, then those of the days before it.
    steps: [u32; DAYS],
    /// Changed since the last save.
    dirty: bool,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    pub const EMPTY: History = History { day: NONE, steps: [0; DAYS], dirty: false };

    #[must_use]
    pub const fn new() -> History {
        History::EMPTY
    }

    /// Make `today` the current day: older entries move down (days with no
    /// steps in between become zero entries), entries from the future (the
    /// clock was set back) are dropped.
    pub fn roll(&mut self, today: u32) {
        if self.day == today {
            return;
        }
        // Nothing dated yet: steps counted before the clock was known belong
        // to today.
        if self.day != NONE {
            let was = *self;
            for (k, slot) in self.steps.iter_mut().enumerate() {
                *slot = today.checked_sub(k as u32).map_or(0, |d| was.on(d));
            }
        }
        self.day = today;
        self.dirty = true;
    }

    /// The steps of day `d`.
    fn on(&self, d: u32) -> u32 {
        self.day.checked_sub(d).map_or(0, |ago| self.steps_ago(ago as usize))
    }

    /// Add steps to the current day.
    pub fn add(&mut self, steps: u32) {
        if steps > 0 {
            self.steps[0] = self.steps[0].saturating_add(steps);
            self.dirty = true;
        }
    }

    /// The current day's count.
    #[must_use]
    pub const fn today(&self) -> u32 {
        self.steps[0]
    }

    /// The current day's number, if dated.
    #[must_use]
    pub const fn current_day(&self) -> Option<u32> {
        if self.day == NONE { None } else { Some(self.day) }
    }

    /// Steps `ago` days before the current day (0 = today); 0 for days
    /// before the history.
    #[must_use]
    pub fn steps_ago(&self, ago: usize) -> u32 {
        self.steps.get(ago).copied().unwrap_or(0)
    }

    /// Reset today's count (Steps › Reset today).
    pub fn reset_today(&mut self) {
        self.steps[0] = 0;
        self.dirty = true;
    }

    #[must_use]
    pub const fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Steps counted before the file was read (at mount) are added to the
    /// file's current day.
    pub fn merge_loaded(&mut self, loaded: History) {
        let extra = self.steps[0];
        let today = self.day;
        *self = loaded;
        if today != NONE {
            self.roll(today);
        }
        self.add(extra);
        self.dirty = extra > 0 || self.dirty;
    }

    /// The file's bytes.
    #[must_use]
    pub fn encode(&self) -> [u8; FILE_LEN] {
        let mut b = [0u8; FILE_LEN];
        b[..4].copy_from_slice(&MAGIC);
        b[4] = VERSION;
        b[5] = WEEK as u8;
        let (week, older) = self.steps.split_at(WEEK);
        let (first, second) = b.split_at_mut(WEEK_LEN);
        for (i, (e, s)) in first[8..].chunks_exact_mut(8).zip(week).enumerate() {
            let day = self.day.checked_sub(i as u32).unwrap_or(NONE);
            e[..4].copy_from_slice(&day.to_le_bytes());
            e[4..].copy_from_slice(&s.to_le_bytes());
        }
        for (e, s) in second.chunks_exact_mut(4).zip(older) {
            e.copy_from_slice(&s.to_le_bytes());
        }
        for end in [WEEK_LEN, FILE_LEN] {
            let crc = crc32(&b[..end - 4]);
            b[end - 4..end].copy_from_slice(&crc.to_le_bytes());
        }
        b
    }

    /// Read the file; `None` if it is not a valid version-1 file.
    #[must_use]
    pub fn decode(b: &[u8]) -> Option<History> {
        let rd =
            |o: usize| -> Option<u32> { Some(u32::from_le_bytes(*b.get(o..o + 4)?.first_chunk::<4>()?)) };
        let sound = |end: usize| Some(rd(end - 4)? == crc32(b.get(..end - 4)?));
        if b.get(..4)? != MAGIC
            || *b.get(4)? != VERSION
            || usize::from(*b.get(5)?) != WEEK
            || !sound(WEEK_LEN)?
        {
            return None;
        }
        let mut h = History::new();
        h.day = rd(8)?;
        let older = sound(FILE_LEN) == Some(true);
        for (k, s) in h.steps.iter_mut().enumerate() {
            if k >= WEEK {
                if older {
                    *s = rd(WEEK_LEN + (k - WEEK) * 4)?;
                }
            } else if k == 0 || h.day.checked_sub(k as u32) == rd(8 + k * 8) {
                *s = rd(12 + k * 8)?;
            }
        }
        Some(h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::day_number;

    #[test]
    fn day_rollover() {
        let mut h = History::new();
        h.add(120);
        assert_eq!(h.current_day(), None);
        let d = day_number(2026, 11, 23);
        h.roll(d);
        assert_eq!((h.current_day(), h.today()), (Some(d), 120), "undated steps belong to today");
        h.add(5000);
        h.roll(d);
        assert_eq!(h.today(), 5120);
        // Midnight.
        h.roll(d + 1);
        assert_eq!((h.today(), h.steps_ago(1)), (0, 5120));
        h.add(10);
        // Three days without the player: zero days in between.
        h.roll(d + 4);
        assert_eq!([h.steps_ago(0), h.steps_ago(1), h.steps_ago(2), h.steps_ago(3)], [0, 0, 0, 10]);
        assert_eq!(h.steps_ago(4), 5120);
        // A month later everything has gone.
        h.roll(d + 20);
        assert_eq!(h.steps_ago(20), 5120, "kept for a month");
        h.roll(d + 40);
        assert!((0..DAYS).all(|k| h.steps_ago(k) == 0));
        assert_eq!(h.steps_ago(99), 0);
    }

    #[test]
    fn clock_set_back() {
        let mut h = History::new();
        let d = day_number(2026, 11, 24);
        h.roll(d);
        h.add(300);
        h.roll(d - 1);
        assert_eq!(h.today(), 0, "the clock went back a day: a new current day");
        h.roll(d);
        assert_eq!(h.today(), 0, "the dropped future day is not restored");
    }

    #[test]
    fn file_roundtrip_and_rejection() {
        let mut h = History::new();
        h.roll(day_number(2026, 11, 20));
        h.add(7000);
        h.roll(day_number(2026, 11, 24));
        h.add(6482);
        let b = h.encode();
        assert_eq!(b.len(), FILE_LEN);
        let back = History::decode(&b).unwrap();
        assert_eq!((back.today(), back.steps_ago(4)), (6482, 7000));
        assert!(!back.dirty());
        // A flipped bit, a newer version, a short file.
        let mut bad = b;
        bad[20] ^= 1;
        assert!(History::decode(&bad).is_none());
        let mut newer = b;
        newer[4] = 2;
        assert!(History::decode(&newer).is_none());
        assert!(History::decode(&b[..WEEK_LEN - 1]).is_none());
        assert!(History::decode(b"").is_none());
    }

    #[test]
    fn steps_before_the_file_was_read_are_kept() {
        let d = day_number(2026, 11, 24);
        let mut file = History::new();
        file.roll(d);
        file.add(4000);
        let mut ram = History::new();
        ram.roll(d);
        ram.add(25);
        ram.merge_loaded(History::decode(&file.encode()).unwrap());
        assert_eq!(ram.today(), 4025);
        assert!(ram.dirty());
        // Undated RAM steps go to the file's day.
        let mut ram = History::new();
        ram.add(3);
        ram.merge_loaded(file);
        assert_eq!((ram.today(), ram.current_day()), (4003, Some(d)));
    }

    /// The file of the firmware before 2026-12-30 is the first part of this
    /// one, in both directions; damage behind it costs the older days only.
    #[test]
    fn the_seven_day_file_reads_both_ways() {
        let mut h = History::new();
        let d = day_number(2026, 12, 1);
        for k in 0..30 {
            h.roll(d + k);
            h.add(1000 + k);
        }
        let b = h.encode();
        assert_eq!((b[5], b.len()), (7, 164));
        assert_eq!(History::decode(&b).map(|r| r.steps), Some(h.steps));
        let mut damaged = b;
        damaged[100] ^= 1;
        for file in [&b[..68], &b[..120], &damaged[..]] {
            let r = History::decode(file).unwrap();
            assert_eq!((r.current_day(), r.today(), r.steps_ago(6)), (Some(d + 29), 1029, 1023));
            assert!((7..DAYS).all(|k| r.steps_ago(k) == 0));
        }
    }
}
