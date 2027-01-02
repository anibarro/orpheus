//! What the card task does for Pictures (AU-14b): thumbnails made one at a
//! time into the cache files of `orpheus_img::thumb`, remembered rotations,
//! the wallpaper's file. The files are the real ones of the card
//! (`/.orpheus/…`), read when the card mounts and written back as time
//! passes: a service call that shows a picture cannot borrow the volume.

use std::collections::{BTreeMap, BTreeSet};

use orpheus_apps::photos::{THUMB_H, THUMB_W};
use orpheus_fs::BlockDevice;
use orpheus_fs::host::block_on;
use orpheus_fs::{DirEntry, OpenMode, Volume};
use orpheus_img::marks::RowMarks;
use orpheus_img::thumb::{CacheFile, CacheKind, THUMBS, TURNS, ThumbKey, ThumbMeta, VIEWS};
use orpheus_img::{Fit, Placement, exif, wall};

use crate::pictures::{self, Show};

/// Time one thumbnail takes here.
const THUMB_MS: u64 = 40;

/// A file in memory, as the cache formats see it.
#[derive(Default, Clone)]
pub struct Mem(pub Vec<u8>);

impl CacheFile for Mem {
    type Error = ();
    fn read_at(&mut self, off: u32, buf: &mut [u8]) -> Result<usize, ()> {
        let off = (off as usize).min(self.0.len());
        let n = buf.len().min(self.0.len() - off);
        buf[..n].copy_from_slice(&self.0[off..off + n]);
        Ok(n)
    }
    fn write_at(&mut self, off: u32, data: &[u8]) -> Result<(), ()> {
        let end = off as usize + data.len();
        self.0.resize(self.0.len().max(end), 0);
        self.0[off as usize..end].copy_from_slice(data);
        Ok(())
    }
}

/// A picture to make a thumbnail of.
#[derive(Clone)]
pub struct Todo {
    pub key: ThumbKey,
    pub path: String,
}

pub struct Photos {
    files: BTreeMap<String, Mem>,
    changed: BTreeSet<String>,
    pub todo: Vec<Todo>,
    since: u64,
    pub marks: RowMarks,
    /// Thumbnails made so far, and how many of them from an EXIF thumbnail.
    pub made: (u32, u32),
}

impl Default for Photos {
    fn default() -> Self {
        Photos {
            files: BTreeMap::new(),
            changed: BTreeSet::new(),
            todo: Vec::new(),
            since: 0,
            marks: bytemuck::Zeroable::zeroed(),
            made: (0, 0),
        }
    }
}

fn sized(key: ThumbKey, kind: &CacheKind) -> ThumbKey {
    ThumbKey { w: kind.w, h: kind.h, ..key }
}

impl Photos {
    /// Read the cache's files and the wallpaper from the card.
    pub fn load<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        *self = Photos::default();
        let mut names = vec![wall::PATH.to_string()];
        if let Ok(mut cur) = block_on(vol.open_dir(THUMBS.dir)) {
            let mut e = DirEntry::new();
            while let Ok(true) = block_on(vol.read_dir(&mut cur, &mut e)) {
                if !e.is_dir() {
                    names.push(format!("{}/{}", THUMBS.dir, e.name()));
                }
            }
        }
        for n in names {
            let Ok(mut f) = block_on(vol.open(&n, OpenMode::Read)) else { continue };
            let mut b = vec![0u8; usize::try_from(f.size()).unwrap_or(0)];
            if block_on(vol.read_exact_or_eof(&mut f, &mut b)).is_ok() {
                self.files.insert(n, Mem(b));
            }
        }
    }

    /// Write what changed (only `/.orpheus/`).
    pub fn save<D: BlockDevice>(&mut self, vol: &mut Volume<'_, D>) {
        if self.changed.is_empty() {
            return;
        }
        vol.set_write_prefix(Some("/.orpheus"));
        for d in ["/.orpheus", "/.orpheus/cache", THUMBS.dir] {
            let _ = block_on(vol.create_dir(d));
        }
        for n in std::mem::take(&mut self.changed) {
            let Some(m) = self.files.get(&n) else { continue };
            if let Ok(mut f) = block_on(vol.open(&n, OpenMode::Create)) {
                let _ = block_on(vol.write(&mut f, &m.0));
                let _ = block_on(vol.close(f));
            }
        }
        vol.set_write_prefix(None);
        let _ = block_on(vol.flush());
    }

    /// Clear caches removed the cache's files.
    pub fn clear(&mut self) {
        self.files.retain(|n, _| n == wall::PATH);
        self.changed.retain(|n| n == wall::PATH);
        self.todo.clear();
    }

    fn bucket(kind: &CacheKind, key: &ThumbKey) -> String {
        let name = kind.file_name(kind.bucket(key));
        format!("{}/{}", kind.dir, String::from_utf8_lossy(&name))
    }

    /// The thumbnail of `key`; its size 0 × 0: it has none.
    pub fn thumb(&mut self, key: ThumbKey) -> Option<(Vec<u16>, ThumbMeta)> {
        let k = sized(key, &THUMBS);
        let f = self.files.get_mut(&Self::bucket(&THUMBS, &k))?;
        let mut px = vec![0; usize::from(THUMBS.w) * usize::from(THUMBS.h)];
        let m = THUMBS.lookup(f, &k, &mut px).ok()??;
        Some((px, m))
    }

    pub fn turns(&mut self, key: ThumbKey) -> u8 {
        let k = sized(key, &TURNS);
        let mut px = [0];
        let hit = self.files.get_mut(&Self::bucket(&TURNS, &k)).map(|f| TURNS.lookup(f, &k, &mut px));
        if matches!(hit, Some(Ok(Some(_)))) { (px[0] & 3) as u8 } else { 0 }
    }

    /// Remember a rotation; the thumbnail is made anew with it.
    pub fn set_turns(&mut self, key: ThumbKey, turns: u8) {
        if self.turns(key) == turns {
            return;
        }
        let k = sized(key, &TURNS);
        let n = Self::bucket(&TURNS, &k);
        let _ = TURNS.store(
            self.files.entry(n.clone()).or_default(),
            &k,
            &ThumbMeta::default(),
            &[u16::from(turns)],
        );
        self.changed.insert(n);
        for kind in [&THUMBS, &VIEWS] {
            let k = sized(key, kind);
            let n = Self::bucket(kind, &k);
            if let Some(f) = self.files.get_mut(&n)
                && kind.forget(f, &k) == Ok(true)
            {
                self.changed.insert(n);
            }
        }
    }

    /// Keep what the viewer shows for the time when music plays.
    pub fn keep_view(&mut self, key: ThumbKey, meta: &ThumbMeta, px: &[u16]) {
        if self.view(key).is_none() {
            let k = sized(key, &VIEWS);
            let n = Self::bucket(&VIEWS, &k);
            let _ = VIEWS.store(self.files.entry(n.clone()).or_default(), &k, meta, px);
            self.changed.insert(n);
        }
    }

    pub fn view(&mut self, key: ThumbKey) -> Option<(Vec<u16>, ThumbMeta)> {
        let k = sized(key, &VIEWS);
        let f = self.files.get_mut(&Self::bucket(&VIEWS, &k))?;
        let mut px = vec![0; 128 * 128];
        let m = VIEWS.lookup(f, &k, &mut px).ok()??;
        Some((px, m))
    }

    pub fn set_wallpaper(&mut self, px: &[u16]) -> bool {
        let f = self.files.entry(wall::PATH.to_string()).or_default();
        let Ok(Some(p)) = wall::begin(f, px) else { return false };
        let ok = wall::commit(f, p).is_ok();
        self.changed.insert(wall::PATH.to_string());
        ok
    }

    /// The wallpaper, 128 × 128.
    pub fn wallpaper(&mut self) -> Option<Vec<u16>> {
        let f = self.files.get_mut(wall::PATH)?;
        let s = wall::current(f).ok()??;
        let mut out = vec![0; wall::SIDE * wall::SIDE];
        wall::show(f, s, (0, 0, wall::SIDE, wall::SIDE), &mut out, wall::SIDE, |p| p).ok()?.then_some(out)
    }

    /// Time passes with no music: the next thumbnail, if one is wanted.
    /// True if one was made.
    pub fn advance(&mut self, ms: u64, read: impl Fn(&str) -> Option<Vec<u8>>) -> bool {
        if self.todo.is_empty() {
            self.since = 0;
            return false;
        }
        self.since += ms;
        if self.since < THUMB_MS {
            return false;
        }
        self.since = 0;
        let t = self.todo.remove(0);
        let Some(data) = read(&t.path) else { return false };
        let turns = self.turns(t.key);
        let (px, meta, small) = make(&data, turns);
        let k = sized(t.key, &THUMBS);
        let n = Self::bucket(&THUMBS, &k);
        let _ = THUMBS.store(self.files.entry(n.clone()).or_default(), &k, &meta, &px);
        self.changed.insert(n);
        self.made.0 += 1;
        self.made.1 += u32::from(small);
        true
    }
}

/// The thumbnail of a picture: from the camera's own if it has one that
/// fits, else from the picture. Whether it was the camera's.
#[must_use]
pub fn make(data: &[u8], turns: u8) -> (Vec<u16>, ThumbMeta, bool) {
    let cell = (THUMB_W as u16, THUMB_H as u16);
    let min = if turns % 2 == 1 { (cell.1, cell.0) } else { cell };
    let sat = |v: u32| u16::try_from(v).unwrap_or(u16::MAX).max(1);
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    if let Ok(Some(t)) = exif::find(&mut Mem(data.to_vec()), len, min) {
        // (Its own data has no orientation: the photo's comes first.)
        let part = &data[t.off as usize..(t.off + t.len) as usize];
        let rotate = t.orient.then(orpheus_img::Orient::quarter_turns(turns));
        let p = Placement { fit: Fit::Cover, rotate, ..Placement::fit(cell.0, cell.1) };
        if let Ok((px, _)) = pictures::place(part, p, None) {
            let m = ThumbMeta { orig_w: t.full_width, orig_h: t.full_height, approximate: false };
            return (px, m, true);
        }
    }
    match pictures::decode(data, cell, Show { fit: Fit::Cover, turns }, None) {
        Ok((px, i)) => {
            (px, ThumbMeta { orig_w: sat(i.width), orig_h: sat(i.height), approximate: i.reduced }, false)
        }
        Err(_) => (vec![0; usize::from(cell.0) * usize::from(cell.1)], ThumbMeta::default(), false),
    }
}
