//! The card's folders, walked in bounded steps: every file of the card in
//! turn (to find the playlists), or the way down to one folder (a file's
//! [`Locator`] names its folder by cluster only, and exFAT folders hold no
//! link to their parent).

use orpheus_fs::{BlockDevice, DirCursor, DirEntry, Error, Locator, Volume};

use crate::card::Card;
use crate::path::Path;

/// Folder levels looked into, the root's included.
pub const DEPTH: usize = 10;
/// Entries read before a walk gives up: a damaged card whose folders
/// contain each other must not keep it busy for ever. A full 512 GB card of
/// music has some 50,000.
pub const MAX_SETS: u32 = 400_000;

/// What a step came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visit {
    /// Nothing yet.
    More,
    /// A file, in the entry buffer.
    File,
    /// The folder looked for: [`Tree::chain`] leads to it.
    Found,
    /// Every folder was seen.
    End,
}

/// A folder below `limit` was left out.
const CUT: u8 = 1;
/// Hidden folders too: the second time round for a goal that the others do
/// not hold.
const ALL: u8 = 2;

/// A walk (about 500 bytes; keep it between steps).
#[derive(Debug, Clone)]
pub struct Tree {
    /// The place in each open folder, the root's first.
    cur: [DirCursor; DEPTH],
    /// The entries of the open folders below the root.
    chain: [Locator; DEPTH],
    depth: u8,
    /// Levels looked into this time round.
    limit: u8,
    /// [`CUT`], [`ALL`].
    flags: u8,
    goal: Option<u32>,
    sets: u32,
}

impl Tree {
    /// Every file.
    pub fn files<D: BlockDevice>(vol: &Volume<'_, D>) -> Self {
        Self::start(vol, None, DEPTH as u8 - 1)
    }

    /// The way to the folder whose first cluster is `dir`. Goes through the
    /// card level by level, and knows the folder when it reads its parent:
    /// the many files of the level below are never read. The file browser
    /// can show hidden folders, so the goal may be in one: they are looked
    /// into when no other holds it.
    pub fn to<D: BlockDevice>(vol: &Volume<'_, D>, dir: u32) -> Self {
        Self::start(vol, Some(dir), 0)
    }

    /// Start again where it is (no second walk on the stack): the way to
    /// `goal`, or every file.
    pub fn restart<D: BlockDevice>(&mut self, vol: &Volume<'_, D>, goal: Option<u32>) {
        self.cur[0] = vol.root();
        self.depth = 0;
        self.limit = if goal.is_some() { 0 } else { DEPTH as u8 - 1 };
        self.flags = 0;
        self.goal = goal;
        self.sets = 0;
    }

    fn start<D: BlockDevice>(vol: &Volume<'_, D>, goal: Option<u32>, limit: u8) -> Self {
        Self {
            cur: [vol.root(); DEPTH],
            chain: [Locator { dir: 0, index: 0 }; DEPTH],
            depth: 0,
            limit,
            flags: 0,
            goal,
            sets: 0,
        }
    }

    /// The entries of the folders on the way to where the walk is.
    #[must_use]
    pub fn chain(&self) -> &[Locator] {
        &self.chain[..usize::from(self.depth)]
    }

    /// Read at most `sets` entries on.
    pub fn step<D: BlockDevice>(
        &mut self,
        vol: &mut Card<'_, '_, '_, D>,
        e: &mut DirEntry,
        sets: u32,
    ) -> Result<Visit, Error<D::Error>> {
        if self.depth == 0 && self.goal == Some(self.cur[0].dir_cluster()) {
            return Ok(Visit::Found);
        }
        for _ in 0..sets {
            if self.sets >= MAX_SETS {
                return Ok(Visit::End);
            }
            self.sets += 1;
            let d = usize::from(self.depth);
            let more = match vol.read_dir(&mut self.cur[d], e) {
                Ok(m) => m,
                Err(x @ Error::Io(_)) => return Err(x),
                // A damaged folder: the others are still good.
                Err(_) => false,
            };
            if !more {
                if d > 0 {
                    self.depth -= 1;
                } else if self.goal.is_some() && self.flags & CUT != 0 && usize::from(self.limit) + 1 < DEPTH
                {
                    self.limit += 1;
                    self.flags &= !CUT;
                    self.cur[0] = vol.root();
                } else if self.goal.is_some() && self.flags & ALL == 0 {
                    (self.flags, self.limit) = (ALL, 0);
                    self.cur[0] = vol.root();
                } else {
                    return Ok(Visit::End);
                }
                continue;
            }
            if self.flags & ALL == 0 && hidden(e.name()) {
                continue;
            }
            if !e.is_dir() {
                if self.goal.is_none() {
                    return Ok(Visit::File);
                }
                continue;
            }
            let there = self.goal == Some(e.first_cluster());
            if d == usize::from(self.limit) && !there {
                self.flags |= CUT;
                continue;
            }
            let Ok(c) = vol.dir_cursor(e) else { continue };
            // (`limit` stays below `DEPTH`.)
            self.chain[d] = e.locator();
            self.depth += 1;
            if there {
                return Ok(Visit::Found);
            }
            self.cur[d + 1] = c;
        }
        Ok(Visit::More)
    }
}

/// Folders and files that are no one's music (the names the file browser
/// hides).
fn hidden(name: &str) -> bool {
    name.starts_with('.')
        || ["System Volume Information", "$RECYCLE.BIN", "RECYCLER", "FOUND.000", "LOST.DIR"]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n))
}

/// The path a chain of folder entries (and, last, perhaps a file) spells.
/// One entry read each. `Ok(false)`: longer than a [`Path`].
pub fn spell<D: BlockDevice>(
    vol: &mut Card<'_, '_, '_, D>,
    chain: &[Locator],
    e: &mut DirEntry,
    out: &mut Path,
) -> Result<bool, Error<D::Error>> {
    out.clear();
    for l in chain {
        vol.open_locator(*l, e)?;
        if !out.push(e.name()) {
            return Ok(false);
        }
    }
    Ok(true)
}
