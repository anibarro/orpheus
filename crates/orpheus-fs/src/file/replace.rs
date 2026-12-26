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
//! own check, a CRC, is not made needless.)
//!
//! * [`Volume::save`], [`Volume::save_range`]: all at once.
//! * [`Volume::save_step`]: the same in steps of a write or two, for a save
//!   beside music.
//! * [`Volume::replace`]: content that comes in pieces.

use core::ops::Range;

use super::{CONTIG, DIRTY, File, MODIFIED, TWIN};
use crate::block::BlockDevice;
use crate::dir::{ATTR_ARCHIVE, ATTR_RO, EntryInfo, EntryLoc, NewEntry};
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
    /// Write `data` as the whole content of `path` (made if missing; its
    /// folder must be there) and flush. After a power cut, and after an
    /// error, it is the old file or the new one: the [module](self) says
    /// how.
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
        let mut s = Save::Start;
        while !self.save_step(&mut s, path, data, changed.clone()).await? {}
        Ok(())
    }

    /// One step of [`Volume::save_range`], a card write or two (the entry of
    /// a file that is made may take more: its folder grows). `Ok(true)`: it
    /// is on the card. `path` and `data` are the same in every step. An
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
                self.walk(path).await?;
                self.begin_write().await?;
                *s = Save::Marked;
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

    /// The bytes `changed` of `data` over those of `path`, into the sector
    /// cache, if the file is as long and they lie in one sector of it. False:
    /// nothing is done.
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
        let mut f = File::from_info(&info, self.g.cbits(), self.g.is_exfat(), true, self.stamp);
        let Some(part) = data.get(changed.clone()).filter(|p| !p.is_empty()) else { return Ok(false) };
        if changed.start / SECTOR_SIZE != (changed.end - 1) / SECTOR_SIZE {
            return Ok(false);
        }
        // (Two names of a rename cut off have the content together; bytes
        // that were never written are not there to be written over.)
        if f.size != data.len() as u64 || f.valid != f.size || f.flags & TWIN != 0 {
            return Ok(false);
        }
        f.pos = changed.start as u64;
        self.write(&mut f, part).await?;
        self.write_entry(&mut f).await?;
        Ok(true)
    }

    /// Begin new content for a file, which [`Volume::replace_done`] names.
    /// Nothing is written.
    pub fn replace(&self) -> Replace {
        Replace(File::from_info(&EntryInfo::EMPTY, self.g.cbits(), self.g.is_exfat(), true, self.stamp))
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
        self.stamp = self.stamp.wrapping_add(1);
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
    pub(super) async fn still_there(&mut self, f: &mut File) -> Result<(), D::Error> {
        if f.loc.cluster != EntryLoc::NONE.cluster {
            let (first, size) = if self.g.is_exfat() {
                let [_, s] = self.exfat_pair(f.loc).await?;
                (word(&s, 20), u64::from(word(&s, 24)) | u64::from(word(&s, 28)) << 32)
            } else {
                let e = self.raw_at(f.loc.cluster, f.loc.off).await?;
                let first = (word(&e, 18) & 0xFFFF_0000) | (word(&e, 26) & 0xFFFF);
                (first, u64::from(word(&e, 28)))
            };
            let same = first == f.first && size == f.size;
            // Its own writes are not in the entry yet.
            let ahead = f.flags & DIRTY != 0 && (first == f.first || first == 0);
            if !(same || ahead) {
                return Err(Error::NotFound);
            }
        }
        f.stamp = self.stamp;
        Ok(())
    }
}

fn word(e: &[u8; 32], at: usize) -> u32 {
    let mut b = [0; 4];
    b.copy_from_slice(&e[at..at + 4]);
    u32::from_le_bytes(b)
}
