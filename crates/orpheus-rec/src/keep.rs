//! What the card gets between the ring's writes (04 §5.2, REC-FIX): room
//! ahead of the recording, and every few seconds what makes the file
//! readable after a power cut.
//!
//! Every one of these is a write of a single sector or two, and a card can
//! take a quarter of a second for one. So they come one at a time, and only
//! when the ring has nothing to write ([`Keep::next`] is asked then): the
//! ring is at its emptiest before each.
//!
//! * The header and the directory entry take turns, [`EVERY_MS`] apart, each
//!   every 10 s; both once after the first 5 s. The header goes ahead of the
//!   entry, never behind it by more than a turn: a cut costs at most 10 s and
//!   what the ring held.
//! * Each is followed by the sector cache's dirty sectors, one a time
//!   ([`Job::Back`], `Volume::write_back_one`: the FAT before the entry that
//!   needs it), and not by a flush: that would write the volume's "in use"
//!   mark off and on again (two sectors in two places) and the free count,
//!   for a file that is still open. The mark stays set until the recording
//!   is closed.

use crate::reserve::Reserve;

/// Finding room before the capture starts ends after this long, wherever it
/// is: the user waits for it ([`Keep::before`]). The rest comes between the
/// writes.
pub const BEFORE_MS: u64 = 500;

/// From the header to the entry and back.
pub const EVERY_MS: u64 = 5_000;

/// One small piece of card work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Job {
    /// The header with what is on the card (`Session::header`), at offset 0.
    Header,
    /// The file's directory entry (`Volume::write_entry`).
    Entry,
    /// One dirty sector (`Volume::write_back_one`).
    Back,
    /// Clusters for so many bytes in all (`Volume::reserve`).
    Room(u64),
}

#[derive(Clone, Copy, Debug)]
pub struct Keep {
    room: Reserve,
    next_ms: u64,
    /// Wanted now, and a dirty sector may be left.
    header: bool,
    entry: bool,
    back: bool,
    /// Bytes of the file that each of them knows of (0: not written yet).
    headed: u64,
    entered: u64,
    /// The header had the last turn.
    header_last: bool,
    /// The file's format has a header that never changes while it is written.
    fixed: bool,
    /// [`Keep::before`] has asked for the entry.
    begun: bool,
}

impl Keep {
    /// For a file that starts now, of `bytes_per_second`, on a card with
    /// `card_free` bytes in clusters of `cluster`.
    #[must_use]
    pub fn new(bytes_per_second: u32, card_free: u64, cluster: u32, now_ms: u64) -> Keep {
        Keep {
            room: Reserve::new(bytes_per_second, card_free, cluster),
            next_ms: now_ms + EVERY_MS,
            header: false,
            entry: false,
            back: false,
            headed: 0,
            entered: 0,
            header_last: false,
            fixed: false,
            begun: false,
        }
    }

    /// The header is the same until the end (`Format::fixed_header`): it is
    /// not written again meanwhile.
    #[must_use]
    pub fn fixed_header(self, fixed: bool) -> Keep {
        Keep { fixed, ..self }
    }

    /// What to do before the capture starts, `ms` after the file was made:
    /// the room, then the entry and the card's table, so that none of them is
    /// between the first sound. `None`: go, and [`Keep::go`].
    pub fn before(&mut self, ms: u64) -> Option<Job> {
        if self.back {
            return Some(Job::Back);
        }
        if self.begun {
            return None;
        }
        if ms < BEFORE_MS
            && let Some(len) = self.room.due(0)
        {
            return Some(Job::Room(len));
        }
        self.begun = true;
        Some(Job::Entry)
    }

    /// The capture starts now.
    pub fn go(&mut self, now_ms: u64) {
        self.next_ms = now_ms + EVERY_MS;
    }

    /// A turn: the one that did not have the last, unless it knows it all
    /// already (paused); both the first time.
    fn turn(&mut self, written: u64) {
        let (h, e) = (!self.fixed && self.headed != written, self.entered != written);
        let first = self.entered == 0;
        self.header = h && (first || !e || !self.header_last);
        self.entry = e && (first || !h || self.header_last);
        self.header_last = self.header && !first;
    }

    /// What to do now that the ring has nothing to write: `written` bytes of
    /// the file are on the card; `ready`: its header may be written
    /// (`Session::header_ready`).
    pub fn next(&mut self, now_ms: u64, written: u64, ready: bool) -> Option<Job> {
        if self.back {
            return Some(Job::Back);
        }
        if ready && now_ms >= self.next_ms {
            self.next_ms = now_ms + EVERY_MS;
            self.turn(written);
        }
        if ready && self.header {
            self.headed = written;
            return Some(Job::Header);
        }
        if ready && self.entry {
            self.entered = written;
            return Some(Job::Entry);
        }
        self.room.due(written).map(Job::Room)
    }

    /// `job` was done. `more`: for [`Job::Back`], there may be another dirty
    /// sector; for [`Job::Room`], there was room.
    pub fn done(&mut self, job: Job, more: bool) {
        match job {
            Job::Header => (self.header, self.back) = (false, true),
            Job::Entry => (self.entry, self.back) = (false, true),
            Job::Back => self.back = more,
            Job::Room(len) => self.room.done(len, more),
        }
    }
}

/// The longest of the writer's steps of one kind, in one word (the firmware
/// had 24 B to spare for all five): ms in bits 31–20, how many took
/// [`Longest::LONG_MS`] and more in 19–14, and how long the file was at the
/// longest, in 64 KiB, in 13–0. Each stops at its largest value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Longest(pub u32);

impl Longest {
    pub const LONG_MS: u64 = 100;

    /// One more step: `ms` long, the file `at` bytes.
    #[must_use]
    pub fn with(self, ms: u64, at: u64) -> Longest {
        let many = (self.many() + u32::from(ms >= Self::LONG_MS)).min(0x3F);
        let ms = ms.min(0xFFF) as u32;
        let (ms, place) =
            if ms > self.ms() { (ms, (at >> 16).min(0x3FFF) as u32) } else { (self.ms(), self.0 & 0x3FFF) };
        Longest(ms << 20 | many << 14 | place)
    }

    #[must_use]
    pub fn ms(self) -> u32 {
        self.0 >> 20
    }

    #[must_use]
    pub fn many(self) -> u32 {
        self.0 >> 14 & 0x3F
    }

    #[must_use]
    pub fn kib(self) -> u32 {
        (self.0 & 0x3FFF) * 64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{vec, vec::Vec};

    /// The turns of a recording of `s` seconds, paused from `pause` on.
    fn turns(s: u64, pause: u64) -> Vec<(u64, Job)> {
        let mut k = Keep::new(10_000, 1 << 30, 16 << 10, 0);
        let mut out = Vec::new();
        for ms in (0..s * 1000).step_by(20) {
            let written = ms.min(pause * 1000) * 10;
            while let Some(j) = k.next(ms, written, true) {
                k.done(j, !matches!(j, Job::Back));
                if matches!(j, Job::Header | Job::Entry) {
                    assert_eq!(k.next(ms, written, true), Some(Job::Back), "to the card at once");
                    out.push((ms / 1000, j));
                }
            }
        }
        out
    }

    #[test]
    fn header_and_entry_take_turns() {
        use Job::{Entry, Header};
        assert_eq!(
            turns(26, 99),
            [(5, Header), (5, Entry), (10, Header), (15, Entry), (20, Header), (25, Entry)]
        );
    }

    #[test]
    fn the_longest_step_and_how_many() {
        let l = Longest(0).with(99, 1 << 20).with(1_136, 763_904).with(100, 9 << 20);
        assert_eq!((l.ms(), l.many(), l.kib()), (1_136, 2, 704));
        let l = (0..99).fold(l, |l, _| l.with(9_999, u64::MAX));
        assert_eq!((l.ms(), l.many(), l.kib()), (4_095, 63, 0x3FFF * 64));
    }

    #[test]
    fn a_fixed_header_is_left_alone() {
        let mut k = Keep::new(10_000, 1 << 30, 16 << 10, 0).fixed_header(true);
        let mut entries = vec![];
        for ms in (0..26_000).step_by(20) {
            while let Some(j) = k.next(ms, ms * 10, true) {
                assert_ne!(j, Job::Header);
                k.done(j, !matches!(j, Job::Back));
                if j == Job::Entry {
                    entries.push(ms / 1000);
                }
            }
        }
        assert_eq!(entries, [5, 10, 15, 20, 25]);
    }

    #[test]
    fn before_the_capture_room_then_the_entry() {
        for (step_ms, all) in [(1, true), (200, false)] {
            let mut k = Keep::new(176_400, 1 << 30, 32 << 10, 0);
            let (mut ms, mut jobs) = (0, vec![]);
            while let Some(j) = k.before(ms) {
                k.done(j, matches!(j, Job::Room(_)));
                jobs.push(j);
                ms += step_ms;
            }
            assert_eq!(jobs[jobs.len() - 2..], [Job::Entry, Job::Back]);
            assert_eq!(k.next(ms, 0, false).is_none(), all, "{jobs:?}");
        }
    }

    #[test]
    fn a_pause_lets_the_card_rest() {
        use Job::{Entry, Header};
        // Both know all of it, then nothing more.
        assert_eq!(turns(60, 12), [(5, Header), (5, Entry), (10, Header), (15, Entry), (20, Header)]);
    }
}
