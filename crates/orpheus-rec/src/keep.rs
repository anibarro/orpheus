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
        }
    }

    /// A turn: the one that did not have the last, unless it knows it all
    /// already (paused); both the first time.
    fn turn(&mut self, written: u64) {
        let (h, e) = (self.headed != written, self.entered != written);
        let first = self.headed == 0;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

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
    fn a_pause_lets_the_card_rest() {
        use Job::{Entry, Header};
        // Both know all of it, then nothing more.
        assert_eq!(turns(60, 12), [(5, Header), (5, Entry), (10, Header), (15, Entry), (20, Header)]);
    }
}
