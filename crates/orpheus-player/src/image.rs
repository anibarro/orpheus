//! The firmware's persistent images (04 §2.2, §6.5): the player store as
//! one fixed-size byte image (`/.orpheus/player.bin`) and the play queue file
//! (`/.orpheus/queue.bin`).
//!
//! `player.bin` (680 bytes) is the four [`PlayerStore`] values at fixed
//! offsets, each carrying its own magic, sequence number (resume slots) and
//! CRC-32:
//!
//! | Offset | Bytes | Value |
//! |---|---|---|
//! | 0 | 64 | resume slot A ([`ResumeRecord`], magic `YPL1`) |
//! | 64 | 64 | resume slot B |
//! | 128 | 460 | bookmarks (magic `YBM2`: count, then per bookmark the
//! track locator, frame and sample rate) |
//! | 588 | 92 | automatic bookmarks of long files (magic `YAM1`: count,
//! then per mark the track locator and frame; VER-13) |
//!
//! The firmware keeps the resume slots in RAM ([`StoreImage`]; the
//! bookmarks live in the player) and writes what changed with
//! `orpheus_fs::Volume::save_range`: a resume slot in place (one sector),
//! the bookmarks, which lie across two sectors, in a new copy of the file. A
//! write cut short by a power loss leaves the old values or the new ones. A
//! 588-byte file of an
//! older firmware loads with no automatic bookmarks.
//!
//! `queue.bin` (little-endian):
//!
//! | Offset | Bytes | Value |
//! |---|---|---|
//! | 0 | 4 | magic `YQU2` |
//! | 4 | 4 | item count `n` |
//! | 8 | 4 | queue identity ([`queue_id`]: CRC-32 of serial and locators) |
//! | 12 | 4 | volume serial |
//! | 16 | 10·n | items: parent directory first cluster, entry index, name ([`Item::name`], 2 bytes; 0: not known) |
//! | 16 + 10·n | 4 | CRC-32 of everything before |
//!
//! An older firmware's file (`YQU1`) has 8-byte items without the name;
//! it is still read.
//!
//! [`ResumeRecord`]: crate::ResumeRecord

use core::ops::Range;

use orpheus_proto::hash::{crc32, crc32_update};

use crate::queue::Item;
use crate::store::{
    AUTO_MARKS_LEN, AutoMarks, BOOKMARKS_LEN, Bookmark, Bookmarks, Key, PlayerStore, RECORD_LEN,
};

/// Size of `player.bin`.
pub const IMAGE_LEN: usize = 2 * RECORD_LEN + BOOKMARKS_LEN + AUTO_MARKS_LEN;
const BM_AT: usize = 2 * RECORD_LEN;
const AM_AT: usize = BM_AT + BOOKMARKS_LEN;

/// Where `key` lives in the image.
#[must_use]
pub fn key_range(key: Key) -> Range<usize> {
    match key {
        Key::ResumeA => 0..RECORD_LEN,
        Key::ResumeB => RECORD_LEN..2 * RECORD_LEN,
        Key::Bookmarks => BM_AT..AM_AT,
        Key::AutoMarks => AM_AT..IMAGE_LEN,
    }
}

fn bit(key: Key) -> u8 {
    match key {
        Key::ResumeA => 1,
        Key::ResumeB => 2,
        Key::Bookmarks => 4,
        Key::AutoMarks => 8,
    }
}

/// The player store in RAM: the two resume slots of `player.bin` and which
/// values changed since the last [`StoreImage::clear_dirty`]. The bookmarks
/// are not kept a second time (the player holds them): [`StoreImage::load`]
/// hands the file's bookmarks to `Player::new`, [`StoreImage::image`]
/// encodes the player's when the file is written.
pub struct StoreImage {
    resume: [u8; 2 * RECORD_LEN],
    dirty: u8,
    /// Bookmarks that could not be written: the user was told.
    told: bool,
}

impl StoreImage {
    #[must_use]
    pub const fn new() -> Self {
        Self { resume: [0; 2 * RECORD_LEN], dirty: 0, told: false }
    }

    /// Take the resume slots from `file` (the bytes of `player.bin`; a
    /// shorter file leaves the rest empty, so the values there do not
    /// decode). Returns the store to create the player with: it also reads
    /// the file's bookmarks.
    pub fn load<'a>(&'a mut self, file: &'a [u8]) -> Loading<'a> {
        let n = file.len().min(2 * RECORD_LEN);
        self.resume = [0; 2 * RECORD_LEN];
        self.resume[..n].copy_from_slice(&file[..n]);
        self.dirty = 0;
        Loading { image: self, file }
    }

    /// The whole file: the resume slots, `bookmarks` and the automatic
    /// bookmarks `marks` (the player's).
    pub fn image(&self, bookmarks: &[Bookmark], marks: &AutoMarks, out: &mut [u8; IMAGE_LEN]) {
        if let Some((head, am)) = out.split_last_chunk_mut::<AUTO_MARKS_LEN>() {
            am.copy_from_slice(&marks.encode());
            if let Some((head, bm)) = head.split_last_chunk_mut::<BOOKMARKS_LEN>() {
                head.copy_from_slice(&self.resume);
                Bookmarks::encode_into(bookmarks, bm);
            }
        }
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty != 0
    }

    /// The smallest span of the file covering every changed value.
    #[must_use]
    pub fn dirty_range(&self) -> Option<Range<usize>> {
        let mut r: Option<Range<usize>> = None;
        for key in [Key::ResumeA, Key::ResumeB, Key::Bookmarks, Key::AutoMarks] {
            if self.dirty & bit(key) != 0 {
                let k = key_range(key);
                r = Some(match r {
                    Some(p) => p.start.min(k.start)..p.end.max(k.end),
                    None => k,
                });
            }
        }
        r
    }

    /// [`StoreImage::dirty_range`], or in two pieces, in the order to write
    /// them: the automatic marks, then the resume slots. Each lies in a
    /// sector of its own and is one write there; together they took a new
    /// copy of the file. The marks first: a cut in between leaves the resume
    /// point of the save before with them, never a resume point that has gone
    /// on to the next song and the long file's place lost.
    #[must_use]
    pub fn dirty_parts(&self) -> [Option<Range<usize>>; 2] {
        let resume = bit(Key::ResumeA) | bit(Key::ResumeB);
        let marks = bit(Key::AutoMarks);
        if self.dirty & marks != 0 && self.dirty & resume != 0 && self.dirty & bit(Key::Bookmarks) == 0 {
            [Some(key_range(Key::AutoMarks)), Some(0..2 * RECORD_LEN)]
        } else {
            [self.dirty_range(), None]
        }
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = 0;
        self.told = false;
    }

    /// What changed could not be written (it stays dirty: the next save
    /// tries again). True: the user is to hear that the bookmarks are not
    /// saved, once until they are, or others are made.
    pub fn not_written(&mut self) -> bool {
        let tell = self.dirty & bit(Key::Bookmarks) != 0 && !self.told;
        self.told |= tell;
        tell
    }

    /// Invalidate both resume slots ("stop and clear the resume point").
    pub fn forget_resume(&mut self) {
        self.resume = [0; 2 * RECORD_LEN];
        self.dirty |= bit(Key::ResumeA) | bit(Key::ResumeB);
    }
}

impl Default for StoreImage {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerStore for StoreImage {
    fn write(&mut self, key: Key, data: &[u8]) {
        if matches!(key, Key::ResumeA | Key::ResumeB) {
            let r = key_range(key);
            let n = data.len().min(r.len());
            self.resume[r.start..r.start + n].copy_from_slice(&data[..n]);
        }
        if key == Key::Bookmarks {
            self.told = false;
        }
        self.dirty |= bit(key);
    }

    fn read(&mut self, key: Key, buf: &mut [u8]) -> usize {
        let r = key_range(key);
        if !matches!(key, Key::ResumeA | Key::ResumeB) || buf.len() != r.len() {
            return 0;
        }
        buf.copy_from_slice(&self.resume[r]);
        buf.len()
    }
}

/// The store while the player is created (see [`StoreImage::load`]).
pub struct Loading<'a> {
    image: &'a mut StoreImage,
    file: &'a [u8],
}

impl PlayerStore for Loading<'_> {
    fn write(&mut self, key: Key, data: &[u8]) {
        self.image.write(key, data);
    }

    fn read(&mut self, key: Key, buf: &mut [u8]) -> usize {
        if matches!(key, Key::ResumeA | Key::ResumeB) {
            return self.image.read(key, buf);
        }
        match self.file.get(key_range(key)) {
            Some(b) if b.len() == buf.len() => {
                buf.copy_from_slice(b);
                buf.len()
            }
            _ => 0,
        }
    }
}

// ------------------------------------------------------------ queue file

pub const QUEUE_MAGIC: [u8; 4] = *b"YQU2";
/// Without names (firmware before 2026-12-26).
const QUEUE_MAGIC_1: [u8; 4] = *b"YQU1";
/// Header bytes before the items.
pub const QUEUE_HEAD: usize = 16;
/// Bytes per item.
const ITEM: usize = 10;

/// Bytes of a queue file with `n` items.
#[must_use]
pub const fn queue_file_len(n: usize) -> usize {
    QUEUE_HEAD + ITEM * n + 4
}

/// What a queue file says about its queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueHeader {
    pub len: u32,
    pub id: u32,
    pub serial: u32,
}

fn item_bytes(i: Item) -> [u8; ITEM] {
    let mut b = [0u8; ITEM];
    b[..4].copy_from_slice(&i.dir.to_le_bytes());
    b[4..8].copy_from_slice(&i.index.to_le_bytes());
    b[8..].copy_from_slice(&i.name.to_le_bytes());
    b
}

/// The queue's identity (what the resume record compares): CRC-32 of the
/// volume serial and the locators (not the names: it stays the same when a
/// name becomes known), never 0.
#[must_use]
pub fn queue_id(serial: u32, items: &[Item]) -> u32 {
    let mut c = crc32_update(0xFFFF_FFFF, &serial.to_le_bytes());
    for &i in items {
        c = crc32_update(c, &item_bytes(i)[..8]);
    }
    (c ^ 0xFFFF_FFFF).max(1)
}

/// Write the queue file for `items` into `out`; returns its length, or
/// `None` if `out` is too small.
#[must_use]
pub fn encode_queue(serial: u32, items: &[Item], out: &mut [u8]) -> Option<usize> {
    let len = queue_file_len(items.len());
    let out = out.get_mut(..len)?;
    let n = u32::try_from(items.len()).ok()?;
    out[..4].copy_from_slice(&QUEUE_MAGIC);
    out[4..8].copy_from_slice(&n.to_le_bytes());
    out[8..12].copy_from_slice(&queue_id(serial, items).to_le_bytes());
    out[12..16].copy_from_slice(&serial.to_le_bytes());
    for (i, &l) in items.iter().enumerate() {
        let o = QUEUE_HEAD + ITEM * i;
        out[o..o + ITEM].copy_from_slice(&item_bytes(l));
    }
    let crc = crc32(&out[..len - 4]);
    out[len - 4..].copy_from_slice(&crc.to_le_bytes());
    Some(len)
}

/// Read a queue file back into `out`. `None` if it is damaged, or holds
/// more items than `out` (the firmware's queue length).
#[must_use]
pub fn decode_queue(b: &[u8], out: &mut [Item]) -> Option<QueueHeader> {
    let w = |o: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    let magic = b.get(..4)?;
    let named = magic == QUEUE_MAGIC;
    if !named && magic != QUEUE_MAGIC_1 {
        return None;
    }
    let each = if named { ITEM } else { 8 };
    let n = usize::try_from(w(4)?).ok()?;
    if n > out.len() {
        return None;
    }
    let len = QUEUE_HEAD + each * n + 4;
    if b.len() < len || crc32(&b[..len - 4]) != w(len - 4)? {
        return None;
    }
    for (i, slot) in out[..n].iter_mut().enumerate() {
        let o = QUEUE_HEAD + each * i;
        let name =
            if named { u16::from_le_bytes(b.get(o + 8..o + 10)?.try_into().ok()?) } else { Item::UNNAMED };
        *slot = Item { dir: w(o)?, index: w(o + 4)?, name };
    }
    let h = QueueHeader { len: w(4)?, id: w(8)?, serial: w(12)? };
    // The stored identity must be the one these locators give.
    (h.id == queue_id(h.serial, &out[..n])).then_some(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ResumeRecord, TrackRef, load_resume};
    use crate::{Actions, Command, Config, Event, Player};

    #[test]
    fn store_image_round_trips_through_bytes() {
        let mut img = StoreImage::new();
        assert!(load_resume(&mut img).is_none());
        let mut p = Player::new(Config::default(), &mut img.load(&[]));
        let mut out = Actions::default();
        p.handle(Event::Command(Command::PlayQueue { id: 5, len: 3, start: 1 }), &mut img, &mut out);
        let t = TrackRef { serial: 1, dir: 2, index: 3, name_hash: 4 };
        p.handle(Event::Opened { track: t, rate: 44_100, frames: Some(1_000_000) }, &mut img, &mut out);
        p.handle(Event::Position { frame: 441_000 }, &mut img, &mut out);
        p.handle(Event::Command(Command::AddBookmark), &mut img, &mut out);
        p.handle(Event::Command(Command::Pause), &mut img, &mut out);
        assert!(img.is_dirty());
        assert_eq!(img.dirty_range(), Some(0..key_range(Key::Bookmarks).end));
        // The file as written, read back after a reboot.
        let mut file = [0u8; IMAGE_LEN];
        img.image(p.bookmarks(), p.auto_marks(), &mut file);
        let mut back = StoreImage::new();
        let p2 = Player::new(Config::default(), &mut back.load(&file));
        assert!(!back.is_dirty());
        let r = p2.saved().unwrap();
        assert_eq!(
            (r.track, r.frame, r.queue_id, r.queue_len, r.pos, r.playing),
            (Some(t), 441_000, 5, 3, 1, false)
        );
        assert_eq!(p2.bookmarks(), &[Bookmark { track: t, frame: 441_000, rate: 44_100 }]);
        // The image again, from the restarted player: the same bytes.
        let mut again = [0u8; IMAGE_LEN];
        back.image(p2.bookmarks(), p2.auto_marks(), &mut again);
        assert_eq!(again, file);
        // A file of the firmware before VER-13 (588 bytes, no automatic
        // bookmarks): everything else loads.
        let mut old = StoreImage::new();
        let p3 = Player::new(Config::default(), &mut old.load(&file[..key_range(Key::Bookmarks).end]));
        assert_eq!(p3.saved(), p2.saved());
        assert_eq!(p3.bookmarks(), p2.bookmarks());
        assert!(p3.auto_marks().as_slice().is_empty());
    }

    /// Automatic bookmarks (VER-13) are written with the file and come
    /// back after a reboot.
    #[test]
    fn auto_marks_round_trip_through_the_file() {
        let mut img = StoreImage::new();
        let mut p = Player::new(Config::default(), &mut img.load(&[]));
        let mut out = Actions::default();
        let t = TrackRef { serial: 1, dir: 2, index: 3, name_hash: 4 };
        let long = 44_100 * 60 * 30;
        p.handle(Event::Command(Command::PlayQueue { id: 5, len: 3, start: 1 }), &mut img, &mut out);
        p.handle(Event::Opened { track: t, rate: 44_100, frames: Some(long) }, &mut img, &mut out);
        img.clear_dirty();
        p.handle(Event::Position { frame: 441_000 }, &mut img, &mut out);
        p.handle(Event::Command(Command::Pause), &mut img, &mut out);
        assert_eq!(p.auto_marks().get(t), Some(441_000));
        let d = img.dirty_range().unwrap();
        assert!(d.end == IMAGE_LEN && d.contains(&key_range(Key::AutoMarks).start));
        let mut file = [0u8; IMAGE_LEN];
        img.image(p.bookmarks(), p.auto_marks(), &mut file);
        let mut back = StoreImage::new();
        let p2 = Player::new(Config::default(), &mut back.load(&file));
        assert_eq!(p2.auto_marks(), p.auto_marks());
    }

    #[test]
    fn only_the_written_slot_is_dirty_and_a_torn_slot_keeps_the_other() {
        let mut img = StoreImage::new();
        let r = ResumeRecord { frame: 10, queue_len: 2, ..ResumeRecord::default() };
        img.write(Key::ResumeB, &r.encode(2));
        assert_eq!(img.dirty_range(), Some(key_range(Key::ResumeB)));
        img.clear_dirty();
        img.write(Key::Bookmarks, &Bookmarks::default().encode());
        assert_eq!(img.dirty_range(), Some(key_range(Key::Bookmarks)));
        // Slot A torn mid-write: half a newer record.
        let newer = ResumeRecord { frame: 99, ..r }.encode(3);
        let mut file = [0u8; IMAGE_LEN];
        img.image(&[], &AutoMarks::default(), &mut file);
        file[..RECORD_LEN / 2].copy_from_slice(&newer[..RECORD_LEN / 2]);
        let mut back = StoreImage::new();
        let _ = back.load(&file);
        assert_eq!(load_resume(&mut back), Some((r, 2)));
        // Forgetting clears both slots.
        back.forget_resume();
        assert_eq!(load_resume(&mut back), None);
        assert_eq!(back.dirty_range(), Some(0..2 * RECORD_LEN));
        // A short (new) file loads as empty, bookmarks included.
        let p = Player::new(Config::default(), &mut back.load(&file[..10]));
        assert_eq!(load_resume(&mut back), None);
        assert!(p.bookmarks().is_empty());
    }

    #[test]
    fn queue_file_round_trip_and_damage() {
        let locs: [Item; 5] = core::array::from_fn(|i| {
            let i = i as u32;
            Item { dir: 100 + i, index: 3 * i, name: 7 * i as u16 }
        });
        let mut buf = [0u8; 128];
        let n = encode_queue(0xCAFE, &locs, &mut buf).unwrap();
        assert_eq!(n, queue_file_len(5));
        let mut out = [Item::EMPTY; 8];
        let h = decode_queue(&buf[..n], &mut out).unwrap();
        assert_eq!(h, QueueHeader { len: 5, id: queue_id(0xCAFE, &locs), serial: 0xCAFE });
        assert_eq!(&out[..5], &locs);
        assert_ne!(queue_id(0xCAFE, &locs), queue_id(0xCAFF, &locs));
        assert_ne!(queue_id(0xCAFE, &locs), queue_id(0xCAFE, &locs[..4]));
        for i in 0..n {
            let mut d = buf;
            d[i] ^= 0x40;
            assert_eq!(decode_queue(&d[..n], &mut out), None, "byte {i}");
        }
        // Truncated, too long for the RAM queue, buffer too small.
        assert_eq!(decode_queue(&buf[..n - 1], &mut out), None);
        assert_eq!(decode_queue(&buf[..n], &mut out[..4]), None);
        assert_eq!(encode_queue(1, &locs, &mut buf[..n - 1]), None);
        // An older firmware's file: the same queue, the names not known.
        let mut old = b"YQU1".to_vec();
        old.extend_from_slice(&buf[4..QUEUE_HEAD]);
        for l in &locs {
            old.extend_from_slice(&item_bytes(*l)[..8]);
        }
        old.extend_from_slice(&crc32(&old).to_le_bytes());
        assert_eq!(decode_queue(&old, &mut out), Some(h));
        assert_eq!(out[..5], locs.map(|l| Item { name: Item::UNNAMED, ..l }));
        // An empty queue is valid.
        let n0 = encode_queue(7, &[], &mut buf).unwrap();
        assert_eq!(decode_queue(&buf[..n0], &mut out).map(|h| h.len), Some(0));
    }
}
