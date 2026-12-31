//! Files: open, read, write, seek, truncate/extend, flush, extents.

use crate::block::BlockDevice;
use crate::cache::Kind;
use crate::dir::{
    ATTR_ARCHIVE, ATTR_RO, DirEntry, DirSpec, EntryInfo, EntryLoc, Locator, NewEntry, TWIN_EXFAT, TWIN_FAT,
};
use crate::volume::{Link, Volume, ZERO};
use crate::{Error, Result, SECTOR_SIZE};

pub mod replace;

const CONTIG: u8 = 1;
const WRITE: u8 = 2;
const DIRTY: u8 = 4;
const MODIFIED: u8 = 8;
/// Another entry may name the same clusters ([`TWIN_FAT`]).
const TWIN: u8 = 16;

/// FAT file size limit.
const FAT_MAX: u64 = 0xFFFF_FFFF;

/// How to open a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpenMode {
    /// Existing file, read only.
    Read,
    /// Existing file, read and write.
    ReadWrite,
    /// Open, creating it empty if missing.
    Create,
    /// Create; fail with `AlreadyExists` if it exists.
    CreateNew,
    /// Open or create, then truncate to zero length.
    Truncate,
}

/// Seek origin for [`File::seek`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeekFrom {
    /// From the start.
    Start(u64),
    /// From the current position.
    Current(i64),
    /// From the end.
    End(i64),
}

/// An open file: a plain value (64 bytes) that does not borrow the volume.
///
/// Holds the position, the size, the location of its directory entry and a
/// one-run extent cache (`run_*`: the contiguous cluster run last used), so
/// sequential reads of a file walk the FAT once per fragment.
#[derive(Clone, Debug)]
pub struct File {
    first: u32,
    clusters: u32,
    size: u64,
    valid: u64,
    pos: u64,
    run_idx: u32,
    run_cluster: u32,
    run_len: u32,
    loc: EntryLoc,
    flags: u8,
    attr: u8,
    /// `Volume::replaced`'s stamp when the clusters above were known to be this file's.
    stamp: u16,
}

/// What a handle knows of its clusters: a run of them that lie together. For
/// a caller of [`Volume::read_near`] who opens or copies the handle anew
/// each time and would walk the FAT from the file's start again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Run {
    idx: u32,
    cluster: u32,
    len: u32,
}

impl Run {
    /// Nothing is known.
    pub const NONE: Run = Run { idx: 0, cluster: 0, len: 0 };
}

impl File {
    fn from_info(info: &EntryInfo, cbits: u32, exfat: bool, write: bool, stamp: u16) -> File {
        let mut clusters = info.size.div_ceil(1u64 << cbits).min(u64::from(u32::MAX)) as u32;
        if info.first_cluster != 0 && clusters == 0 {
            clusters = 1;
        }
        File {
            first: info.first_cluster,
            clusters: if info.first_cluster == 0 { 0 } else { clusters },
            size: info.size,
            valid: if exfat { info.valid.min(info.size) } else { info.size },
            pos: 0,
            run_idx: 0,
            run_cluster: 0,
            run_len: 0,
            loc: if exfat { info.start } else { info.main },
            flags: if exfat && (info.contig || info.first_cluster == 0) { CONTIG } else { 0 }
                | if write { WRITE } else { 0 }
                | if info.twin { TWIN } else { 0 },
            attr: info.attr,
            stamp,
        }
    }

    /// What the handle knows of its clusters.
    #[must_use]
    pub fn run(&self) -> Run {
        Run { idx: self.run_idx, cluster: self.run_cluster, len: self.run_len }
    }

    /// Go on with what another handle of the same file knew ([`File::run`]),
    /// both open since before the file last changed. [`Run::NONE`]: no change.
    pub fn go_on(&mut self, r: Run) {
        let fits = r.idx.checked_add(r.len).is_some_and(|e| e <= self.clusters);
        if r.len > 0 && fits && (r.idx > 0 || r.cluster == self.first) {
            (self.run_idx, self.run_cluster, self.run_len) = (r.idx, r.cluster, r.len);
        }
    }

    /// Size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }
    /// Current position.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.pos
    }
    /// Set the position (may lie beyond the end; a write there zero-fills).
    pub fn set_position(&mut self, pos: u64) {
        self.pos = pos;
    }
    /// Seek; returns the new position, or `None` if it would be negative.
    pub fn seek(&mut self, from: SeekFrom) -> Option<u64> {
        let p = match from {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.size.checked_add_signed(d),
        }?;
        self.pos = p;
        Some(p)
    }
    /// True if the file is open for writing.
    #[must_use]
    pub fn is_writable(&self) -> bool {
        self.flags & WRITE != 0
    }
    /// True if the directory entry needs updating (see [`Volume::flush_file`]).
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.flags & DIRTY != 0
    }
    /// First cluster (0 for an empty file).
    #[must_use]
    pub fn first_cluster(&self) -> u32 {
        self.first
    }
    /// FAT attribute bits as found when the file was opened.
    #[must_use]
    pub fn attributes(&self) -> u8 {
        self.attr
    }
    /// exFAT: bytes that are valid data (beyond it the file reads as zeros).
    /// FAT: the size.
    #[must_use]
    pub fn valid_length(&self) -> u64 {
        self.valid
    }
}

/// One contiguous run of a file on the device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Extent {
    /// Absolute LBA on the block device (partition offset included).
    pub lba: u32,
    /// Sectors in the run (the last run is cut to the file size).
    pub sectors: u32,
    /// File offset of the run's first byte.
    pub offset: u64,
}

/// Iterator state for [`Volume::next_extent`].
#[derive(Clone, Copy, Debug)]
pub struct ExtentIter {
    first: u32,
    clusters: u32,
    size: u64,
    contig: bool,
    next_cluster: u32,
    next_idx: u32,
}

/// How much of `left` bytes goes into a sector from byte `at` on. Compared
/// as 64 bits: a `usize` of the player has 32, and what is left of a gap
/// can be 4 GiB.
fn in_sector(at: usize, left: u64) -> usize {
    left.min(SECTOR_SIZE as u64 - at as u64) as usize
}

impl<D: BlockDevice> Volume<'_, D> {
    /// Open a file by path.
    pub async fn open(&mut self, path: &str, mode: OpenMode) -> Result<File, D::Error> {
        let write = mode != OpenMode::Read;
        if write {
            self.check_prefix(path)?;
            if self.read_only {
                return Err(Error::ReadOnly);
            }
        }
        let w = self.walk(path).await?;
        if w.name.is_empty() {
            return Err(Error::IsADirectory);
        }
        let cbits = self.g.cbits();
        let exfat = self.g.is_exfat();
        match (w.info, mode) {
            (Some(_), OpenMode::CreateNew) => Err(Error::AlreadyExists),
            (Some(info), _) => {
                if info.is_dir() {
                    return Err(Error::IsADirectory);
                }
                if write && info.attr & ATTR_RO != 0 {
                    return Err(Error::ReadOnly);
                }
                let mut f = File::from_info(&info, cbits, exfat, write, self.replaced.stamp);
                if mode == OpenMode::Truncate && f.size != 0 {
                    self.set_len(&mut f, 0).await?;
                }
                Ok(f)
            }
            (None, OpenMode::Read | OpenMode::ReadWrite) => Err(Error::NotFound),
            (None, _) => self.create_file(w.parent, w.name).await,
        }
    }

    /// An empty file `name` in `parent`.
    async fn create_file(&mut self, mut parent: DirSpec, name: &str) -> Result<File, D::Error> {
        self.begin_write().await?;
        let now = self.now;
        let ne = NewEntry {
            attr: ATTR_ARCHIVE,
            first: 0,
            size: 0,
            valid: 0,
            contig: false,
            created: now,
            modified: now,
            twin: false,
        };
        let info = self.create_entry(&mut parent, name, ne, EntryLoc::NONE).await?;
        Ok(File::from_info(&info, self.g.cbits(), self.g.is_exfat(), true, self.replaced.stamp))
    }

    /// Open a file by path, read-only, and say where its entry is: a
    /// [`Locator`] that [`Volume::open_at`] reopens it from later without
    /// the path walk.
    pub async fn open_located(&mut self, path: &str) -> Result<(File, Locator), D::Error> {
        let w = self.walk(path).await?;
        if w.name.is_empty() {
            return Err(Error::IsADirectory);
        }
        let info = w.info.ok_or(Error::NotFound)?;
        if info.is_dir() {
            return Err(Error::IsADirectory);
        }
        let loc =
            Locator { dir: w.parent.first, index: info.index | if w.parent.contig { 1 << 31 } else { 0 } };
        Ok((File::from_info(&info, self.g.cbits(), self.g.is_exfat(), false, self.replaced.stamp), loc))
    }

    /// Open, read-only, the file whose entry `loc` points at, if it is
    /// still there and still named `name` (compared as a path walk does);
    /// `NotFound` otherwise (removed, renamed, its slot taken by another
    /// file, another volume). The entry is read again, so a file rewritten
    /// in place opens with its new clusters and size. Costs the seek to the
    /// entry (one step per directory cluster) and its sectors, where a path
    /// walk searches every directory on the way (a large root folder is
    /// tens to hundreds of sector reads).
    pub async fn open_at(&mut self, loc: Locator, name: &str) -> Result<File, D::Error> {
        let info = self.find_at(loc, name).await?;
        if info.is_dir() {
            return Err(Error::IsADirectory);
        }
        Ok(File::from_info(&info, self.g.cbits(), self.g.is_exfat(), false, self.replaced.stamp))
    }

    /// Open a file found by `read_dir`/`stat`, read-only.
    pub fn open_entry(&self, e: &DirEntry) -> Result<File, D::Error> {
        if e.is_dir() {
            return Err(Error::IsADirectory);
        }
        Ok(File::from_info(&e.info, self.g.cbits(), self.g.is_exfat(), false, self.replaced.stamp))
    }

    /// Cluster holding file cluster index `idx`; updates the run cache.
    async fn cluster_at(&mut self, f: &mut File, idx: u32) -> Result<Option<u32>, D::Error> {
        if f.first == 0 || idx >= f.clusters {
            return Ok(None);
        }
        if f.flags & CONTIG != 0 {
            let c = f.first.checked_add(idx).ok_or(Error::Corrupt)?;
            return if self.g.valid_cluster(c) { Ok(Some(c)) } else { Err(Error::Corrupt) };
        }
        if f.run_len > 0 && idx >= f.run_idx && idx - f.run_idx < f.run_len {
            return Ok(Some(f.run_cluster + (idx - f.run_idx)));
        }
        let (mut i, mut c) =
            if f.run_len > 0 && idx >= f.run_idx { (f.run_idx, f.run_cluster) } else { (0, f.first) };
        let mut steps = 0u32;
        loop {
            let mut len = 1u32;
            let mut next = None;
            while i + len < f.clusters {
                steps += 1;
                if steps > self.g.cluster_count + 1 {
                    return Err(Error::Corrupt);
                }
                match self.fat_get(c + len - 1).await? {
                    Link::Next(n) if n == c + len => len += 1,
                    Link::Next(n) => {
                        next = Some(n);
                        break;
                    }
                    Link::End => break,
                    Link::Free | Link::Bad => return Err(Error::Corrupt),
                }
            }
            if idx - i < len {
                let r = c + (idx - i);
                if !self.g.valid_cluster(r) {
                    return Err(Error::Corrupt);
                }
                f.run_idx = i;
                f.run_cluster = c;
                f.run_len = len;
                return Ok(Some(r));
            }
            match next {
                Some(n) => {
                    i += len;
                    c = n;
                }
                None => return Err(Error::Corrupt),
            }
        }
    }

    /// Clusters from `idx` to the end of its contiguous run (after `cluster_at`).
    fn run_left(f: &File, idx: u32) -> u32 {
        if f.flags & CONTIG != 0 {
            f.clusters - idx
        } else if f.run_len > 0 && idx >= f.run_idx && idx - f.run_idx < f.run_len {
            f.run_idx + f.run_len - idx
        } else {
            1
        }
    }

    /// Grow the chain until it has more than `upto` clusters; past `least` only
    /// while it stays in one piece. (A write needs `least` next. Taking a
    /// cluster elsewhere before it is written moved the run cache on, and the
    /// chain was walked from the file's start for it: on a fragmented card one
    /// sector read for each written, 2026-12-26.)
    async fn extend(&mut self, f: &mut File, least: u32, upto: u32) -> Result<(), D::Error> {
        let exfat = self.g.is_exfat();
        while f.clusters <= upto {
            let idx = f.clusters;
            let last = if idx == 0 || f.first == 0 {
                None
            } else {
                Some(self.cluster_at(f, idx - 1).await?.ok_or(Error::Corrupt)?)
            };
            if let Some(l) = last
                && idx > least
                && !self.is_free(l + 1).await?
            {
                break;
            }
            let contig = f.flags & CONTIG != 0;
            let chain = !(exfat && (contig || last.is_none()));
            let near = last.map_or(self.next_free, |l| l + 1);
            let new = self.alloc_cluster(near, chain).await?;
            match last {
                None => {
                    f.first = new;
                    if exfat {
                        f.flags |= CONTIG;
                    }
                }
                Some(l) => {
                    if exfat && contig {
                        if new != l + 1 {
                            for k in 0..idx - 1 {
                                self.fat_set(f.first + k, f.first + k + 1).await?;
                            }
                            self.fat_set(l, new).await?;
                            self.fat_set(new, self.g.eoc()).await?;
                            f.flags &= !CONTIG;
                            f.run_idx = 0;
                            f.run_cluster = f.first;
                            f.run_len = idx;
                        }
                    } else {
                        self.link(l, new).await?;
                    }
                }
            }
            if f.run_len > 0 && f.run_idx + f.run_len == idx && f.run_cluster + f.run_len == new {
                f.run_len += 1;
            } else {
                f.run_idx = idx;
                f.run_cluster = new;
                f.run_len = 1;
            }
            f.clusters += 1;
            f.flags |= DIRTY;
        }
        Ok(())
    }

    /// Read at the current position; returns bytes read (0 at the end).
    /// `NotFound`: the file's content was replaced ([`Volume::save`]) since
    /// it was opened; open it again.
    pub async fn read(&mut self, f: &mut File, buf: &mut [u8]) -> Result<usize, D::Error> {
        if f.stamp != self.replaced.stamp {
            self.still_there(f)?;
        }
        if f.pos >= f.size {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(f.size - f.pos) as usize;
        let cbits = self.g.cbits();
        let cmask = (1u64 << cbits) - 1;
        let spc = u64::from(self.g.spc());
        let mut done = 0usize;
        while done < n {
            let pos = f.pos;
            if pos >= f.valid {
                buf[done..n].fill(0);
                f.pos += (n - done) as u64;
                break;
            }
            let lim = ((n - done) as u64).min(f.valid - pos);
            let idx = u32::try_from(pos >> cbits).map_err(|_| Error::Corrupt)?;
            let c = self.cluster_at(f, idx).await?.ok_or(Error::Corrupt)?;
            let in_cl = pos & cmask;
            let sec = (in_cl >> 9) as u32;
            let byte = (in_cl & 511) as usize;
            let lba = self.g.cluster_lba(c) + sec;
            let adv = if byte == 0 && lim >= 512 {
                let avail = u64::from(Self::run_left(f, idx)) * spc - u64::from(sec);
                let k = (lim / 512).min(avail).min(u64::from(u32::MAX >> 9)) as u32;
                let len = k as usize * 512;
                self.cache.flush_range(&mut self.dev, lba, k).await?;
                let (chunks, _) = buf[done..done + len].as_chunks_mut::<512>();
                self.dev.read(lba, chunks).await.map_err(Error::Io)?;
                len
            } else {
                let m = in_sector(byte, lim);
                let i = self.cache.load(&mut self.dev, lba, Kind::Data, false).await?;
                buf[done..done + m].copy_from_slice(&self.cache.data(i)[byte..byte + m]);
                m
            };
            f.pos += adv as u64;
            done += adv;
        }
        Ok(n)
    }

    /// Read `buf` full (or to the file's end) from the position of `f`, but
    /// look at `sectors` sectors of the FAT at most to find the place, for
    /// a caller who must give way. `None`: not there yet, or only just: the
    /// way there and the data are never one step ([`Volume::far`] says which
    /// is next). The handle knows how far it came, ask again with it (or
    /// with a copy of it).
    ///
    /// [`Volume::read`] finds out first how far the clusters lie together
    /// behind the position, for the sake of long reads; here the run in the
    /// handle ends with what is read. So this is only for the one caller
    /// that looks at a few places of a file while music plays (the
    /// firmware's `prepare`), until `cluster_at` itself gives way: a file
    /// read on from here with [`Volume::read`] costs shorter commands.
    pub async fn read_near(
        &mut self,
        f: &mut File,
        buf: &mut [u8],
        sectors: u32,
    ) -> Result<Option<usize>, D::Error> {
        if f.stamp != self.replaced.stamp {
            self.still_there(f)?;
        }
        let n = (buf.len() as u64).min(f.size.saturating_sub(f.pos)) as usize;
        let cbits = self.g.cbits();
        let far = self.far(f);
        let mut done = 0;
        while done < n {
            let want = (n - done) as u64;
            // The first piece takes what steps it needs; the next cluster
            // after a run that is known is one look away.
            let max = if done == 0 { sectors } else { u32::MAX };
            if !self.approach(f, want, max).await? || (far && done == 0) {
                return Ok(None);
            }
            let idx = u32::try_from(f.pos >> cbits).map_err(|_| Error::Corrupt)?;
            let left = (u64::from(Self::run_left(f, idx)) << cbits) - (f.pos & ((1 << cbits) - 1));
            let to = done + want.min(left) as usize;
            let got = self.read(f, &mut buf[done..to]).await?;
            if got == 0 {
                break;
            }
            done += got;
        }
        Ok(Some(done))
    }

    /// Whether the FAT must be read to find the position of `f`: the next
    /// [`Volume::read_near`] reads no data. No card access.
    #[must_use]
    pub fn far(&self, f: &File) -> bool {
        f.pos >> self.g.cbits() != 0 && self.known(f, 1) == 0
    }

    /// How many of the next `n` bytes of `f` lie in the run its handle
    /// knows: all of them when the file ends in it. No card access.
    ///
    /// For a reader of a stream beside music. [`Volume::read`] walks a run
    /// it comes to in one go, to its end: 29 card commands in one refill at
    /// a break of a 65 MB file. Read no more than this at once, and
    /// [`Volume::find_on`] when it is less than wanted: then each read finds
    /// its place known, and is as long as the file's pieces allow.
    #[must_use]
    #[inline]
    pub fn known(&self, f: &File, n: usize) -> usize {
        if f.flags & CONTIG != 0 || f.first == 0 {
            return n;
        }
        let end = f.run_idx + f.run_len;
        let idx = (f.pos >> self.g.cbits()) as u32;
        if idx < f.run_idx || idx >= end {
            // (At the file's end: a read of nothing.)
            return if f.pos >= f.size { n } else { 0 };
        }
        if end >= f.clusters {
            return n;
        }
        n.min(((u64::from(end) << self.g.cbits()) - f.pos).min(1 << 30) as usize)
    }

    /// Look the next `n` bytes of `f` up in the FAT, as far as they lie
    /// together, and what else the sectors read for it say. Then as
    /// [`Volume::known`], more than 0 if `n` is.
    pub async fn find_on(&mut self, f: &mut File, n: usize) -> Result<usize, D::Error> {
        if f.stamp != self.replaced.stamp {
            self.still_there(f)?;
        }
        if f.pos < f.size {
            self.approach(f, n as u64, u32::MAX).await?;
        }
        Ok(self.known(f, n))
    }

    /// Walk the FAT towards the position of `f`, `sectors` of its sectors at
    /// most, and from there on as far as `want` bytes lie together, and to
    /// the end of the last sector looked at. True: the run in the handle
    /// holds the position. The run never claims a cluster whose link was not
    /// read.
    async fn approach(&mut self, f: &mut File, want: u64, sectors: u32) -> Result<bool, D::Error> {
        if f.flags & CONTIG != 0 || f.first == 0 {
            return Ok(true);
        }
        let cbits = self.g.cbits();
        let last = (f.pos + want.max(1) - 1).min(f.size.saturating_sub(1));
        let idx = u32::try_from(f.pos >> cbits).map_err(|_| Error::Corrupt)?;
        let end = u32::try_from(last >> cbits).map_err(|_| Error::Corrupt)?;
        let (mut i, mut c, mut len) = if f.run_len > 0 && idx >= f.run_idx {
            (f.run_idx, f.run_cluster, f.run_len)
        } else {
            (0, f.first, 1)
        };
        let (mut at, mut left) = (u32::MAX, sectors.max(1));
        while i + len < f.clusters {
            let (there, enough) = (idx - i < len, end - i < len);
            let sector = self.g.fat_sector(c + len - 1);
            if sector != at {
                // (What a sector read for it says is used up.)
                if enough || (left == 0 && !there) {
                    break;
                }
                at = sector;
                left = left.saturating_sub(1);
            }
            match self.fat_get(c + len - 1).await? {
                Link::Next(n) if n == c + len => len += 1,
                _ if there => break,
                Link::Next(n) => (i, c, len) = (i + len, n, 1),
                Link::End | Link::Free | Link::Bad => return Err(Error::Corrupt),
            }
        }
        if !self.g.valid_cluster(c) || !self.g.valid_cluster(c + len - 1) {
            return Err(Error::Corrupt);
        }
        (f.run_idx, f.run_cluster, f.run_len) = (i, c, len);
        Ok(idx - i < len)
    }

    /// Read until `buf` is full or the end of the file.
    pub async fn read_exact_or_eof(&mut self, f: &mut File, buf: &mut [u8]) -> Result<usize, D::Error> {
        let mut got = 0;
        while got < buf.len() {
            let n = self.read(f, &mut buf[got..]).await?;
            if n == 0 {
                break;
            }
            got += n;
        }
        Ok(got)
    }

    /// Write `data` (or zeros if `None`) of `len` bytes at the position.
    async fn write_data(&mut self, f: &mut File, data: Option<&[u8]>, len: u64) -> Result<(), D::Error> {
        let cbits = self.g.cbits();
        let cmask = (1u64 << cbits) - 1;
        let spc = u64::from(self.g.spc());
        let mut done = 0u64;
        while done < len {
            let pos = f.pos;
            let idx = u32::try_from(pos >> cbits).map_err(|_| Error::FileTooLarge)?;
            if idx >= f.clusters || f.first == 0 {
                let last_needed =
                    u32::try_from((pos + (len - done) - 1) >> cbits).map_err(|_| Error::FileTooLarge)?;
                let upto = last_needed.min(idx.saturating_add(255));
                self.extend(f, idx, upto).await?;
            }
            let c = self.cluster_at(f, idx).await?.ok_or(Error::Corrupt)?;
            let in_cl = pos & cmask;
            let sec = (in_cl >> 9) as u32;
            let byte = (in_cl & 511) as usize;
            let lba = self.g.cluster_lba(c) + sec;
            let rem = len - done;
            let adv: u64 = if byte == 0 && rem >= 512 {
                let avail = u64::from(Self::run_left(f, idx)) * spc - u64::from(sec);
                let k = (rem / 512).min(avail).min(u64::from(u32::MAX >> 9)) as u32;
                match data {
                    Some(d) => {
                        let s = done as usize;
                        let (chunks, _) = d[s..s + k as usize * 512].as_chunks::<512>();
                        self.dev.write(lba, chunks).await.map_err(Error::Io)?;
                    }
                    None => {
                        for j in 0..k {
                            self.dev.write(lba + j, core::slice::from_ref(&ZERO)).await.map_err(Error::Io)?;
                        }
                    }
                }
                self.cache.writes += if data.is_some() { 1 } else { k };
                self.cache.invalidate_range(lba, k);
                u64::from(k) * 512
            } else {
                let m = in_sector(byte, rem);
                let fresh = pos - byte as u64 >= f.valid;
                let i = self.cache.load(&mut self.dev, lba, Kind::Data, fresh).await?;
                let s = self.cache.data_mut(i);
                match data {
                    Some(d) => {
                        let o = done as usize;
                        s[byte..byte + m].copy_from_slice(&d[o..o + m]);
                    }
                    None => s[byte..byte + m].fill(0),
                }
                m as u64
            };
            f.pos += adv;
            done += adv;
            if f.pos > f.size {
                f.size = f.pos;
            }
            if f.pos > f.valid {
                f.valid = f.pos;
            }
            f.flags |= DIRTY | MODIFIED;
        }
        Ok(())
    }

    /// Write at the current position (zero-filling any gap after the end).
    /// Returns `buf.len()`.
    pub async fn write(&mut self, f: &mut File, buf: &[u8]) -> Result<usize, D::Error> {
        if f.flags & WRITE == 0 {
            return Err(Error::ReadOnly);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        // (New content that no entry names yet is nobody else's.)
        if f.stamp != self.replaced.stamp && f.loc != EntryLoc::NONE {
            self.still_there(f)?;
        }
        let end = f.pos.checked_add(buf.len() as u64).ok_or(Error::FileTooLarge)?;
        if !self.g.is_exfat() && end > FAT_MAX {
            return Err(Error::FileTooLarge);
        }
        self.begin_write().await?;
        if f.pos > f.valid {
            let target = f.pos;
            f.pos = f.valid;
            self.write_data(f, None, target - f.valid).await?;
        }
        self.write_data(f, Some(buf), buf.len() as u64).await?;
        Ok(buf.len())
    }

    /// Write `data` over the whole content of `f`, if that is safe: it is as
    /// long and lies in one sector, so a power cut leaves the old content or
    /// the new one. (A card may still damage the sector it writes when the
    /// power goes: the file's own check, a CRC, stays needed.) Nothing is
    /// freed or allocated, and the old sector is not read. The entry (the
    /// time) changes in `f` only: [`Volume::write_entry`] or
    /// [`Volume::close`] after it. `Ok(false)`, with nothing changed, when it
    /// would not be safe: [`Volume::save`].
    ///
    /// Where new content takes new clusters (on a large, full card a search
    /// of the allocation table: a games save was 452 bitmap reads on the
    /// owner's card, 2026-11-25), this costs the data sector and the entry.
    pub async fn rewrite(&mut self, f: &mut File, data: &[u8]) -> Result<bool, D::Error> {
        if f.flags & WRITE == 0 {
            return Err(Error::ReadOnly);
        }
        // (Two names of a rename cut off have the content together.)
        let same = f.size == data.len() as u64 && f.flags & TWIN == 0;
        if !same || data.len() > SECTOR_SIZE || f.first == 0 {
            return Ok(false);
        }
        self.begin_write().await?;
        f.pos = 0;
        // Nothing of the old content is valid any more: every sector the
        // write touches is fresh (filled, not read).
        f.valid = 0;
        let r = self.write_data(f, Some(data), data.len() as u64).await;
        f.size = f.pos;
        f.valid = f.pos;
        f.flags |= DIRTY | MODIFIED;
        r.map(|()| true)
    }

    /// Allocate clusters for the first `len` bytes ahead of writing them, so
    /// that a stream (a recording) stays in one piece and its writes find
    /// their clusters ready; the size does not change. A full card is an
    /// error, and what was found so far stays reserved. [`Volume::set_len`]
    /// to [`File::size`] gives back what was not used: do that before
    /// closing. A power cut in between: on FAT the spare clusters stay with
    /// the file (gone when it is deleted), on exFAT they are marked used
    /// until a file system check.
    pub async fn reserve(&mut self, f: &mut File, len: u64) -> Result<(), D::Error> {
        if f.flags & WRITE == 0 {
            return Err(Error::ReadOnly);
        }
        if len == 0 || (!self.g.is_exfat() && len > FAT_MAX) {
            return Err(Error::FileTooLarge);
        }
        let need = u32::try_from(len.div_ceil(1 << self.g.cbits())).map_err(|_| Error::FileTooLarge)?;
        self.begin_write().await?;
        self.extend(f, need - 1, need - 1).await
    }

    /// Truncate or extend. Clusters past the new end are released, also
    /// those of [`Volume::reserve`] if the length does not change. exFAT extends by allocation only (the new range
    /// reads as zeros through the valid-data length); FAT zero-fills.
    pub async fn set_len(&mut self, f: &mut File, len: u64) -> Result<(), D::Error> {
        self.resize(f, len, true).await
    }

    /// Open a file to add to its end, creating it empty if missing.
    ///
    /// For the player's own logs. On exFAT a file can be longer than what
    /// was ever written of it (its valid-data length); the player's logs
    /// never are, so such an entry is damaged or another system's. The file
    /// then ends where its content does, and that is where the next write
    /// goes: filling a gap of gigabytes with zeros would hold the card for
    /// minutes. The clusters behind are not freed: by a damaged length they
    /// may be other files' (at worst they stay marked used until a file
    /// system check). FAT has no such length.
    pub async fn open_append(&mut self, path: &str) -> Result<File, D::Error> {
        let mut f = self.open(path, OpenMode::Create).await?;
        if f.valid < f.size {
            let end = f.valid;
            self.resize(&mut f, end, false).await?;
        }
        f.pos = f.size;
        Ok(f)
    }

    /// [`Volume::set_len`]; without `free` a shorter file's last clusters
    /// stay marked used.
    async fn resize(&mut self, f: &mut File, len: u64, free: bool) -> Result<(), D::Error> {
        if f.flags & WRITE == 0 {
            return Err(Error::ReadOnly);
        }
        let exfat = self.g.is_exfat();
        if !exfat && len > FAT_MAX {
            return Err(Error::FileTooLarge);
        }
        self.begin_write().await?;
        let cbits = self.g.cbits();
        if len > f.size {
            if exfat {
                let need = u32::try_from(len.div_ceil(1 << cbits)).map_err(|_| Error::FileTooLarge)?;
                if need > 0 {
                    self.extend(f, need - 1, need - 1).await?;
                }
                f.size = len;
                f.flags |= DIRTY | MODIFIED;
            } else {
                let save = f.pos;
                f.pos = f.size;
                let gap = len - f.size;
                let r = self.write_data(f, None, gap).await;
                f.pos = save;
                r?;
            }
            return Ok(());
        }
        let keep = len.div_ceil(1 << cbits) as u32;
        if len == f.size && f.clusters <= keep {
            return Ok(());
        }
        let old = f.clusters;
        let contig = f.flags & CONTIG != 0;
        f.size = len;
        f.valid = f.valid.min(len);
        f.flags |= DIRTY | MODIFIED;
        if keep >= old || f.first == 0 {
            return Ok(());
        }
        let (last, tail) = if keep == 0 {
            (0, f.first)
        } else {
            let last = self.cluster_at(f, keep - 1).await?.ok_or(Error::Corrupt)?;
            let tail = if contig {
                last + 1
            } else {
                match self.fat_get(last).await? {
                    Link::Next(n) => n,
                    _ => return Err(Error::Corrupt),
                }
            };
            (last, tail)
        };
        // Another name may have these clusters too (a rename cut off): none
        // is freed, and with none left this entry shares nothing.
        let twin = f.flags & TWIN != 0;
        if keep == 0 {
            f.first = 0;
            f.flags &= !TWIN;
        }
        f.clusters = keep;
        f.run_len = 0;
        // Entry first (on disk), then release: a cut leaks, never cross-links.
        self.update_entry(f).await?;
        self.cache.flush(&mut self.dev).await?;
        if twin {
            return Ok(());
        }
        if keep > 0 && !contig {
            self.fat_set(last, self.g.eoc()).await?;
            // The new end on the card before any of the tail is free: the
            // two can be in different FAT sectors, written in either order.
            self.fat_sync(last).await?;
        }
        if !free {
            return Ok(());
        }
        if contig {
            self.free_chain(tail, Some(old - keep)).await?;
        } else {
            self.free_chain(tail, None).await?;
        }
        Ok(())
    }

    /// exFAT: declare the whole allocated size valid without writing it
    /// (valid-data length := size). For raw-LBA scratch files filled through
    /// [`Volume::extents`]: whatever the clusters hold becomes file content,
    /// so only use it on files whose every sector the caller writes. FAT:
    /// no effect (FAT has no valid-data length).
    pub async fn mark_valid(&mut self, f: &mut File) -> Result<(), D::Error> {
        if f.flags & WRITE == 0 {
            return Err(Error::ReadOnly);
        }
        if self.g.is_exfat() && f.valid != f.size {
            self.begin_write().await?;
            f.valid = f.size;
            f.flags |= DIRTY | MODIFIED;
        }
        Ok(())
    }

    /// Write the file's directory entry (size, first cluster, flags, time).
    async fn update_entry(&mut self, f: &mut File) -> Result<(), D::Error> {
        if f.stamp != self.replaced.stamp {
            self.still_there(f)?;
        }
        if f.flags & DIRTY == 0 {
            return Ok(());
        }
        let (d, t) = self.now.to_fat();
        let modified = f.flags & MODIFIED != 0;
        let first = f.first;
        let size = f.size;
        if self.g.is_exfat() {
            let valid = f.valid;
            let contig = f.flags & CONTIG != 0;
            let ts = (u32::from(d) << 16) | u32::from(t);
            let tenms = self.now.tenms();
            let mut pair = self.exfat_pair(f.loc).await?;
            let [e, s] = &mut pair;
            s[1] = (s[1] & !3) | u8::from(first != 0) | if contig && first != 0 { 2 } else { 0 };
            s[8..16].copy_from_slice(&valid.to_le_bytes());
            s[20..24].copy_from_slice(&first.to_le_bytes());
            s[24..32].copy_from_slice(&size.to_le_bytes());
            if f.flags & TWIN == 0 {
                e[6] &= !TWIN_EXFAT;
            }
            if modified {
                e[4] |= ATTR_ARCHIVE;
                e[12..16].copy_from_slice(&ts.to_le_bytes());
                e[16..20].copy_from_slice(&ts.to_le_bytes());
                e[21] = tenms;
            }
            self.exfat_put(f.loc, &mut pair).await?;
        } else {
            let size32 = size.min(FAT_MAX) as u32;
            let twin = f.flags & TWIN != 0;
            self.modify_entry(f.loc, |e| {
                if !twin {
                    e[12] &= !TWIN_FAT;
                }
                e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
                e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
                e[28..32].copy_from_slice(&size32.to_le_bytes());
                if modified {
                    e[11] |= ATTR_ARCHIVE;
                    e[18..20].copy_from_slice(&d.to_le_bytes());
                    e[22..24].copy_from_slice(&t.to_le_bytes());
                    e[24..26].copy_from_slice(&d.to_le_bytes());
                }
            })
            .await?;
        }
        f.flags &= !(DIRTY | MODIFIED);
        Ok(())
    }

    /// `fsync`: write the file's entry, then flush the whole volume.
    pub async fn flush_file(&mut self, f: &mut File) -> Result<(), D::Error> {
        if f.flags & WRITE != 0 {
            self.update_entry(f).await?;
            self.flush().await?;
        }
        Ok(())
    }

    /// The file's directory entry written into the sector cache (size,
    /// first cluster, time), without flushing the volume: with
    /// [`Volume::flush_step`] after it, [`Volume::close`] in steps.
    pub async fn write_entry(&mut self, f: &mut File) -> Result<(), D::Error> {
        if f.flags & WRITE != 0 {
            self.update_entry(f).await?;
        }
        Ok(())
    }

    /// Flush and drop a file handle.
    pub async fn close(&mut self, mut f: File) -> Result<(), D::Error> {
        self.flush_file(&mut f).await
    }

    // ---------------------------------------------------------- extents

    /// Start mapping a file to device runs.
    pub fn extents(&self, f: &File) -> ExtentIter {
        ExtentIter {
            first: f.first,
            clusters: f.clusters,
            size: f.size,
            contig: f.flags & CONTIG != 0,
            next_cluster: f.first,
            next_idx: 0,
        }
    }

    /// Where the clusters of `f` begin, those of [`Volume::reserve`] too:
    /// the first sector and the number of sectors in one piece there (for
    /// measurements that write inside a file they made). `None`: no cluster.
    pub async fn first_run(&mut self, f: &File) -> Result<Option<(u32, u32)>, D::Error> {
        let mut it = self.extents(f);
        it.size = u64::from(f.clusters) << self.g.cbits();
        Ok(self.next_extent(&mut it).await?.map(|e| (e.lba, e.sectors)))
    }

    /// Next contiguous run, or `None` after the last.
    pub async fn next_extent(&mut self, it: &mut ExtentIter) -> Result<Option<Extent>, D::Error> {
        if it.first == 0 || it.next_idx >= it.clusters {
            return Ok(None);
        }
        let spc_shift = self.g.spc_shift;
        let total_sectors = it.size.div_ceil(512);
        let i = it.next_idx;
        let start_sector = u64::from(i) << spc_shift;
        if start_sector >= total_sectors {
            it.next_idx = it.clusters;
            return Ok(None);
        }
        let c = it.next_cluster;
        if !self.g.valid_cluster(c) {
            return Err(Error::Corrupt);
        }
        let mut len = 1u32;
        if it.contig {
            len = it.clusters - i;
            if !self.g.valid_cluster(c + len - 1) {
                return Err(Error::Corrupt);
            }
        } else {
            let mut steps = 0u32;
            while i + len < it.clusters {
                steps += 1;
                if steps > self.g.cluster_count {
                    return Err(Error::Corrupt);
                }
                match self.fat_get(c + len - 1).await? {
                    Link::Next(n) if n == c + len => len += 1,
                    Link::Next(n) => {
                        it.next_cluster = n;
                        break;
                    }
                    _ => return Err(Error::Corrupt),
                }
            }
        }
        it.next_idx = i + len;
        let sectors = (u64::from(len) << spc_shift).min(total_sectors - start_sector);
        Ok(Some(Extent {
            lba: self.g.cluster_lba(c),
            sectors: u32::try_from(sectors).map_err(|_| Error::FileTooLarge)?,
            offset: u64::from(i) << self.g.cbits(),
        }))
    }

    /// True if the file occupies one contiguous run (or none).
    pub async fn is_contiguous(&mut self, f: &File) -> Result<bool, D::Error> {
        if f.flags & CONTIG != 0 {
            return Ok(true);
        }
        let mut it = self.extents(f);
        let mut n = 0;
        while self.next_extent(&mut it).await?.is_some() {
            n += 1;
            if n > 1 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Compile-time checks that also run for the device target.
const _: () = assert!(core::mem::size_of::<File>() <= 64);
const _: () = assert!(core::mem::size_of::<crate::DirCursor>() <= 48);

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{BlockDevice, CacheSlot, DirCursor, DirEntry, MountOptions, Sector, Volume};
    use core::mem::{size_of, size_of_val};

    struct NullDev;
    impl BlockDevice for NullDev {
        type Error = ();
        async fn read(&mut self, _: u32, _: &mut [Sector]) -> core::result::Result<(), ()> {
            Ok(())
        }
        async fn write(&mut self, _: u32, _: &[Sector]) -> core::result::Result<(), ()> {
            Ok(())
        }
        fn sector_count(&self) -> u32 {
            0
        }
    }

    /// VER-5, 2026-12-26: writing far behind a file's valid end on exFAT
    /// fills the gap with zeros; begun inside a sector with exactly 4 GiB
    /// (or a multiple) left, the length taken as `usize` was 0 on the
    /// player, and the loop never went on. Found by reading. Without the fix
    /// it fails where `usize` has 32 bits (i686, 07 §3.5), not on a 64-bit
    /// host.
    #[test]
    fn regress_a_gap_of_4_gib_was_filled_for_ever() {
        for left in [1 << 32, (1 << 32) + 1, 3 << 32, u64::MAX] {
            assert_eq!(in_sector(100, left), 412, "{left:#x}");
        }
        assert_eq!(
            (in_sector(0, 511), in_sector(500, 12), in_sector(500, 13), in_sector(511, 0)),
            (511, 12, 12, 0)
        );
    }

    /// RAM figures quoted in the README (host build; pointers are 8 bytes
    /// here and 4 on the device, so the device figures are at most these).
    #[test]
    fn ram_figures() {
        assert!(size_of::<File>() <= 64, "File {}", size_of::<File>());
        assert!(size_of::<DirCursor>() <= 48, "DirCursor {}", size_of::<DirCursor>());
        let vol = size_of::<Volume<'_, NullDev>>();
        assert!(vol <= 256, "Volume {vol}");
        let mut slots = [CacheSlot::EMPTY, CacheSlot::EMPTY];
        let m = Volume::mount(NullDev, &mut slots, MountOptions::default());
        let mount_fut = size_of_val(&m);
        drop(m);
        std::println!(
            "File {} B, DirCursor {} B, DirEntry {} B, CacheSlot {} B, Volume (w/o device) {} B",
            size_of::<File>(),
            size_of::<DirCursor>(),
            size_of::<DirEntry>(),
            size_of::<CacheSlot>(),
            vol
        );
        std::println!("future sizes: mount {mount_fut} B");
    }
}
