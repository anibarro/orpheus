//! What a card write leaves behind when the driver does not wait for the
//! card to finish it (BOOK-GAP, 2026-12-26).
//!
//! A card takes a write's data in less than a millisecond and may then be
//! busy for 200 ms. The driver can return after the first part ("a late
//! write"), so that the playback loop decodes meanwhile; the wait and the
//! card's verdict (CMD13) come with the next command. This is the state
//! between the two, without the hardware: `atj2157_hal::sd` drives it.
//!
//! **What `Ok` from a late write means:** the card has the data, not that it
//! is stored. Writes still reach the card strictly one after the other (the
//! next command waits for this one), so the order the file system writes in
//! holds; but a power cut may lose the last one although it returned `Ok`.
//! Only `sync` promises.

/// A write the card did not finish well: its first block, its blocks, why.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Failed<E> {
    pub lba: u32,
    pub blocks: u32,
    pub why: E,
}

/// The card counts as busy for this long after a write at the most: past
/// it the next command finds out (the driver's own limit for a wait).
pub const BUSY_MS: u32 = 1_000;

/// See the module's documentation.
#[derive(Debug)]
pub struct Late<E> {
    /// The write whose end is not known: first block, blocks, when (ms).
    open: Option<(u32, u32, u32)>,
    /// The first write that failed, until a `sync` has returned it.
    failed: Option<Failed<E>>,
    /// A `write` has returned it.
    told: bool,
}

impl<E> Default for Late<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> Late<E> {
    #[must_use]
    pub const fn new() -> Self {
        Self { open: None, failed: None, told: false }
    }
}

impl<E: Copy> Late<E> {
    /// The card took the data of a write of `blocks` blocks at `lba`; its
    /// end was not waited for.
    pub fn left(&mut self, lba: u32, blocks: u32, now_ms: u32) {
        self.open = Some((lba, blocks, now_ms));
    }

    /// Is the card busy with a late write? `line_low`: DAT0 reads low. A
    /// hint for who can do something else meanwhile, never the word that
    /// the write is done (a line of a card pulled out reads high): that is
    /// the status asked for before the next command. And never "busy" for
    /// longer than [`BUSY_MS`], whatever the line does.
    #[must_use]
    pub fn busy(&self, line_low: bool, now_ms: u32) -> bool {
        line_low && self.open.is_some_and(|(_, _, t)| now_ms.wrapping_sub(t) < BUSY_MS)
    }

    /// The card is ready again, or not: what the wait and the card's status
    /// said. The first failure is kept.
    pub fn settled(&mut self, r: Result<(), E>) {
        if let (Some((lba, blocks, _)), Err(why)) = (self.open.take(), r)
            && self.failed.is_none()
        {
            self.failed = Some(Failed { lba, blocks, why });
            self.told = false;
        }
    }

    /// Before the next write: a failure not returned yet, once (nothing is
    /// written then); a `sync` returns it all the same.
    pub fn before_write(&mut self) -> Result<(), Failed<E>> {
        match self.failed {
            Some(f) if !self.told => {
                self.told = true;
                Err(f)
            }
            _ => Ok(()),
        }
    }

    /// `sync`, after the wait: every write since the last one is stored,
    /// or the first that is not.
    pub fn sync(&mut self) -> Result<(), Failed<E>> {
        match self.failed.take() {
            Some(f) => Err(f),
            None => Ok(()),
        }
    }
}
