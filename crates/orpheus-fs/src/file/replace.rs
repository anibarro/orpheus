//! The one way to write a small file anew: the old content or the new one,
//! whole, wherever a power cut comes.
//!
//! The new content goes into free clusters. When it is on the card the
//! file's entry names it, one sector; when that is there the old clusters
//! are free. A cut leaves the old file or the new one, and at most lost
//! clusters: there is no second name, and nothing to put right when the file
//! is opened. The card needs room for both: on a full one the save fails and
//! the old file stays.
//!
//! Where the size stays and the bytes that change lie in one sector of the
//! file, they are written over the old ones: old or new too, and nothing is
//! allocated. The volume decides this from the offsets, not the caller. (A
//! card may still damage the sector it writes when the power goes: a file's
//! own check, a CRC, is not made needless.) If nothing else waits to be
//! written, a part goes over the old bytes with that one write: nothing of
//! the file system changes, not even the file's time.
//!
//! * [`Volume::save`], [`Volume::save_range`]: all at once.
//! * [`Volume::save_step`]: the same in steps of a write or two, for a save
//!   beside music.
//! * [`Volume::replace`]: content that comes in pieces.

use core::ops::Range;

use super::{CONTIG, DIRTY, File, MODIFIED, TWIN};
use crate::block::BlockDevice;
use crate::cache::Kind;
use crate::dir::{ATTR_ARCHIVE, ATTR_RO, DirEntry, EntryInfo, EntryLoc, NewEntry};
use crate::volume::Volume;
use crate::{Error, Result, SECTOR_SIZE};

/// New content on its way to the card ([`Volume::replace`]). No entry names
/// it yet: [`Volume::replace_done`] or [`Volume::replace_drop`] ends it (else
/// its clusters are lost until a file system check).
#[derive(Debug)]
#[must_use]
pub struct Replace(File);

impl Replace {
    /// Where the next write goes.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.0.pos
    }
    /// Go to `pos` (to write over what was written).
    pub fn set_position(&mut self, pos: u64) {
        self.0.pos = pos;
    }
}

/// Where a [`Volume::save_step`] is. It holds no entry: the next step may
/// come later, after other work on the volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Save {
    /// Nothing is done yet.
    #[default]
    Start,
    /// The volume is marked as being written.
    Marked,
    /// The new content goes to the card: its first cluster (0: it is
    /// empty), and whether it is in one piece (exFAT).
    Content(u32, bool),
    /// The entry names it (or it was written in place): the rest.
    Flush,
}

impl<D: BlockDevice> Volume<'_, D> {
    /// Write `data` as the whole content of `path` (made if missing, and its
    /// folders) and flush. After a power cut, and after an error, it is the
    /// old file or the new one: the [module](self) says how. (After an error
    /// what was begun waits in the sector cache for the next flush.)
    pub async fn save(&mut self, path: &str, data: &[u8]) -> Result<(), D::Error> {
        self.save_range(path, data, 0..data.len()).await
    }

    /// [`Volume::save`] for a file of which only the bytes `changed` are new.
    pub async fn save_range(
        &mut self,
        path: &str,
        data: &[u8],
        changed: Range<usize>,
    ) -> Result<(), D::Error> {
        if self.overwrite(path, data, changed.clone()).await? {
            return Ok(());
        }
        let mut s = Save::Start;
        while !self.save_step(&mut s, path, data, changed.clone()).await? {}
        Ok(())
    }

    /// One step of [`Volume::save_range`], a card write or two (the entry of
    /// a file that is made may take more: its folder grows; a folder that is
    /// made is a cluster of zeros). `Ok(true)`: it
    /// is on the card. `path` and the length of `data` are the same in every
    /// step; its bytes are read in the step from [`Save::Marked`] only. An
    /// error is the end of it.
    pub async fn save_step(
        &mut self,
        s: &mut Save,
        path: &str,
        data: &[u8],
        changed: Range<usize>,
    ) -> Result<bool, D::Error> {
        match *s {
            Save::Start => {
                // What cannot be saved writes nothing.
                self.check_prefix(path)?;
                match self.walk(path).await {
                    Ok(_) => {
                        self.begin_write().await?;
                        *s = Save::Marked;
                    }
                    Err(Error::NotFound) => self.make_folder(path).await?,
                    Err(e) => return Err(e),
                }
            }
            Save::Marked => {
                *s = if self.save_in_place(path, data, changed).await? {
                    Save::Flush
                } else {
                    let mut r = self.replace();
                    if let Err(e) = self.replace_write(&mut r, data).await {
                        let _ = self.replace_drop(r).await;
                        return Err(e);
                    }
                    Save::Content(r.0.first, r.0.flags & CONTIG != 0)
                };
            }
            Save::Content(first, contig) => {
                match self.write_back_one().await {
                    Ok(true) => return Ok(false),
                    r => {
                        let mut f = self.replace().0;
                        f.first = first;
                        f.clusters = data.len().div_ceil(self.g.cluster_bytes() as usize) as u32;
                        f.size = data.len() as u64;
                        f.valid = f.size;
                        f.flags = if contig { f.flags | CONTIG } else { f.flags & !CONTIG };
                        if let Err(e) = r {
                            let _ = self.replace_drop(Replace(f)).await;
                            return Err(e);
                        }
                        self.replace_done(Replace(f), path).await?;
                    }
                }
                *s = Save::Flush;
            }
            Save::Flush => return self.flush_step().await,
        }
        Ok(false)
    }

    /// The first folder of `path` that is missing.
    async fn make_folder(&mut self, path: &str) -> Result<(), D::Error> {
        for (i, _) in path.match_indices('/') {
            let folder = path.get(..i).unwrap_or("");
            if folder.is_empty() || self.exists(folder).await? {
                continue;
            }
            return self.create_dir(folder).await;
        }
        Err(Error::NotFound)
    }

    /// The bytes `changed`, a part of `data`, over those of the file `path`
    /// if they lie in one sector and nothing waits to be written: that sector
    /// is all that is written. (The volume is as much in order with the new
    /// bytes as with the old, so it is not marked as in use: that and the
    /// file's time took five writes more.) False: nothing is done.
    async fn overwrite(&mut self, path: &str, data: &[u8], changed: Range<usize>) -> Result<bool, D::Error> {
        let waits = self.marked_dirty || self.fsinfo_dirty || self.cache.dirty_count() > 0;
        if waits || self.read_only || changed.len() >= data.len() {
            return Ok(false);
        }
        self.check_prefix(path)?;
        // (No such file, or no folder for it: `save_step` makes them.)
        let info = match self.walk(path).await {
            Ok(w) => w.info,
            Err(Error::NotFound) => None,
            Err(e) => return Err(e),
        };
        let Some(info) = info.filter(|i| !i.is_dir() && i.attr & ATTR_RO == 0) else {
            return Ok(false);
        };
        let mut f = File::from_info(&info, self.g.cbits(), self.g.is_exfat(), true, self.replaced.stamp);
        let whole = f.size == data.len() as u64 && f.valid == f.size && f.flags & TWIN == 0;
        let (at, n) = (changed.start, changed.len());
        let Some(part) = data.get(changed).filter(|p| !p.is_empty()) else {
            return Ok(false);
        };
        if !whole || at / SECTOR_SIZE != (at + n - 1) / SECTOR_SIZE {
            return Ok(false);
        }
        let Some(c) = self.cluster_at(&mut f, (at >> self.g.cbits()) as u32).await? else {
            return Ok(false);
        };
        let lba = self.g.cluster_lba(c) + (at / SECTOR_SIZE) as u32 % self.g.spc();
        let i = self.cache.load(&mut self.dev, lba, Kind::Data, false).await?;
        let o = at % SECTOR_SIZE;
        self.cache.data_mut(i)[o..o + n].copy_from_slice(part);
        self.cache.flush_range(&mut self.dev, lba, 1).await?;
        self.dev.sync().await.map_err(Error::Io)?;
        Ok(true)
    }

    /// The bytes `changed` of `data` over those of `path`, into the sector
    /// cache, if the file is as long and they lie in one sector of it. False: nothing is
    /// done.
    async fn save_in_place(
        &mut self,
        path: &str,
        data: &[u8],
        changed: Range<usize>,
    ) -> Result<bool, D::Error> {
        self.check_prefix(path)?;
        // (Its folder is missing: an error now, before anything is written.)
        let Some(info) = self.walk(path).await?.info else { return Ok(false) };
        if info.is_dir() || info.attr & ATTR_RO != 0 {
            return Ok(false);
        }
        let mut f = File::from_info(&info, self.g.cbits(), self.g.is_exfat(), true, self.replaced.stamp);
        let Some(part) = data.get(changed.clone()).filter(|p| !p.is_empty()) else { return Ok(false) };
        if changed.start / SECTOR_SIZE != (changed.end - 1) / SECTOR_SIZE {
            return Ok(false);
        }
        // All of it (the old sector is not read first), or a part: bytes that
        // were never written are not there to be written over, and two names
        // of a rename cut off have the content together.
        if part.len() == data.len() {
            if !self.rewrite(&mut f, data).await? {
                return Ok(false);
            }
        } else if f.size == data.len() as u64 && f.valid == f.size && f.flags & TWIN == 0 {
            f.pos = changed.start as u64;
            self.write(&mut f, part).await?;
        } else {
            return Ok(false);
        }
        self.write_entry(&mut f).await?;
        Ok(true)
    }

    /// Begin new content for a file, which [`Volume::replace_done`] names.
    /// Nothing is written.
    pub fn replace(&self) -> Replace {
        Replace(File::from_info(
            &EntryInfo::EMPTY,
            self.g.cbits(),
            self.g.is_exfat(),
            true,
            self.replaced.stamp,
        ))
    }

    /// Write `data` at the position of `r`.
    pub async fn replace_write(&mut self, r: &mut Replace, data: &[u8]) -> Result<(), D::Error> {
        self.write(&mut r.0, data).await.map(|_| ())
    }

    /// `r` is complete: it goes to the card, and is the content of `path`
    /// from then on (made if missing). After an error the old file stays,
    /// and `r` is given up. ([`Volume::flush`] for the rest: the old
    /// clusters, the volume's marks.)
    pub async fn replace_done(&mut self, r: Replace, path: &str) -> Result<(), D::Error> {
        let Replace(mut f) = r;
        let r = self.name_content(&mut f, path).await;
        if r.is_err() {
            let _ = self.replace_drop(Replace(f)).await;
        }
        r
    }

    /// With an error `f` has the clusters that are to be freed.
    async fn name_content(&mut self, f: &mut File, path: &str) -> Result<(), D::Error> {
        self.check_prefix(path)?;
        self.begin_write().await?;
        self.cache.flush(&mut self.dev).await?;
        let mut w = self.walk(path).await?;
        if w.name.is_empty() {
            return Err(Error::IsADirectory);
        }
        let Some(info) = w.info else {
            let now = self.now;
            let ne = NewEntry {
                attr: ATTR_ARCHIVE,
                first: f.first,
                size: f.size,
                valid: f.valid,
                contig: f.flags & CONTIG != 0 && f.first != 0,
                created: now,
                modified: now,
                twin: false,
            };
            let (made, e) = match self.create_entry(&mut w.parent, w.name, ne, EntryLoc::NONE).await {
                Ok(info) => match self.cache.flush(&mut self.dev).await {
                    Ok(()) => return Ok(()),
                    Err(e) => (Some(info), e),
                },
                // Before the first entry.
                Err(
                    e @ (Error::NoSpace | Error::DirectoryFull | Error::InvalidName | Error::NameTooLong),
                ) => {
                    return Err(e);
                }
                Err(e) => (None, e),
            };
            // The entry may be on the card, or whole in the cache.
            let gone = match &made {
                Some(info) => {
                    self.delete_entry(info).await.is_ok() && self.cache.flush(&mut self.dev).await.is_ok()
                }
                None => false,
            };
            if !gone {
                f.first = 0;
            }
            return Err(e);
        };
        if info.is_dir() {
            return Err(Error::IsADirectory);
        }
        if info.attr & ATTR_RO != 0 {
            return Err(Error::ReadOnly);
        }
        let exfat = self.g.is_exfat();
        f.loc = if exfat { info.start } else { info.main };
        f.flags |= DIRTY | MODIFIED;
        f.stamp = self.replaced.stamp;
        let mut before = if exfat {
            self.exfat_pair(f.loc).await?
        } else {
            [self.raw_at(f.loc.cluster, f.loc.off).await?, [0; 32]]
        };
        let r = match self.update_entry(f).await {
            Ok(()) => self.cache.flush(&mut self.dev).await,
            e => e,
        };
        if let Err(e) = r {
            // The card may have either. The old one again; the new clusters
            // are free only when that is there (else lost).
            let back = if exfat {
                self.exfat_put(f.loc, &mut before).await
            } else {
                self.modify_entry(f.loc, |d| d.copy_from_slice(&before[0])).await
            };
            if back.is_err() || self.cache.flush(&mut self.dev).await.is_err() {
                f.first = 0;
            }
            return Err(e);
        }
        // It is the new file from here on, whatever happens to the old
        // clusters. (Those of two names stay with the other.)
        self.replaced.note(&f.loc);
        let _ = self.free_entry_clusters(&info).await;
        Ok(())
    }

    /// Give up new content: its clusters are free again.
    pub async fn replace_drop(&mut self, r: Replace) -> Result<(), D::Error> {
        let Replace(f) = r;
        self.free_chain(f.first, (f.flags & CONTIG != 0).then_some(f.clusters)).await
    }

    /// `f` was opened before some file's content was replaced: refused if it
    /// was this one's (its clusters may be another file's by now).
    pub(super) fn still_there(&self, f: &mut File) -> Result<(), D::Error> {
        let newer = |stamp: u16| stamp.wrapping_sub(f.stamp).cast_signed() > 0;
        let r = &self.replaced;
        if newer(r.forgotten) || r.last.iter().any(|g| (g.cluster, g.entry) == at(&f.loc) && newer(g.stamp)) {
            return Err(Error::NotFound);
        }
        f.stamp = r.stamp;
        Ok(())
    }

    /// `f` is still wanted: for a handle held for long without being read
    /// (a song paused while the player saves other files), called now and
    /// then. Without it a handle is refused once [`REMEMBERED`] other files
    /// got new content since its last use. No card access. The same error as
    /// reading it: its own file was replaced.
    pub fn keep(&self, f: &mut File) -> Result<(), D::Error> {
        self.still_there(f)
    }
}

/// Where the entry of a renamed file is now ([`Volume::follow`]).
#[derive(Clone, Copy, Debug)]
pub struct Moved {
    first: u32,
    loc: EntryLoc,
}

impl Moved {
    /// No file (all zero): [`Volume::follow`] does nothing with it.
    pub const NONE: Moved = Moved { first: 0, loc: EntryLoc { cluster: 0, off: 0, contig: false } };
}

impl<D: BlockDevice> Volume<'_, D> {
    /// The file `e` was renamed (`e`: its new entry).
    #[must_use]
    pub fn moved(&self, e: &DirEntry) -> Moved {
        let i = &e.info;
        Moved { first: i.first_cluster, loc: if self.g.is_exfat() { i.start } else { i.main } }
    }

    /// A handle from before a rename, if it is of the renamed file, goes to
    /// its new entry, position and all. Without this it reads on, but as
    /// the file of an entry that the next new file may take: that one's
    /// first save would refuse it. No card access.
    pub fn follow(&self, f: &mut File, m: &Moved) {
        if f.first != 0 && f.first == m.first && self.still_there(f).is_ok() {
            f.loc = m.loc;
        }
    }
}

/// So many files that got new content are remembered.
pub const REMEMBERED: usize = 12;

/// Which entries got new content, for the handles from before.
pub(crate) struct Replaced {
    /// Counts the replacements.
    pub stamp: u16,
    last: [Gone; REMEMBERED],
    /// The newest that `last` has no room for: handles from before it are
    /// refused, whatever their file is (one that nobody used while more
    /// different files were saved: [`Volume::keep`]).
    forgotten: u16,
}

#[derive(Clone, Copy)]
struct Gone {
    cluster: u32,
    entry: u16,
    stamp: u16,
}

/// The entry's cluster and its number there. In clusters above 2 MB two
/// entries may have the same: then the handles of both are refused.
fn at(l: &EntryLoc) -> (u32, u16) {
    (l.cluster, (l.off / 32) as u16)
}

impl Replaced {
    pub const NEW: Replaced = Replaced {
        stamp: 0,
        last: [Gone { cluster: EntryLoc::NONE.cluster, entry: 0, stamp: 0 }; REMEMBERED],
        forgotten: 0,
    };

    /// The entry at `l` has new content.
    fn note(&mut self, l: &EntryLoc) {
        self.stamp = self.stamp.wrapping_add(1);
        let now = self.stamp;
        let age = |g: &Gone| {
            if (g.cluster, g.entry) == at(l) { u32::MAX } else { now.wrapping_sub(g.stamp).into() }
        };
        let Some(g) = self.last.iter_mut().max_by_key(|g| age(g)) else { return };
        if (g.cluster, g.entry) != at(l) && g.cluster != EntryLoc::NONE.cluster {
            self.forgotten = g.stamp;
        }
        let (cluster, entry) = at(l);
        *g = Gone { cluster, entry, stamp: now };
    }
}
