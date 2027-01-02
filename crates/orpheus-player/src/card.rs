//! The player's files on the card, written so that a power cut or an error
//! leaves the old file or the new one (`orpheus_fs::Volume::save_range`).

use orpheus_fs::{BlockDevice, DirEntry, Error, Volume};

use crate::image::{IMAGE_LEN, StoreImage, encode_queue};
use crate::queue::Item;
use crate::store::{AutoMarks, Bookmark, name_hash};

pub const QUEUE_FILE: &str = "/.orpheus/queue.bin";
pub const PLAYER_FILE: &str = "/.orpheus/player.bin";

/// How [`save_store`] went.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Saved {
    Yes,
    /// It stays dirty: the next save tries again.
    No,
    /// And the user is to hear that the bookmarks are not saved.
    Tell,
}

/// What changed in the player store into [`PLAYER_FILE`]; `img` is scratch.
pub async fn save_store<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    store: &mut StoreImage,
    bookmarks: &[Bookmark],
    marks: &AutoMarks,
    img: &mut [u8; IMAGE_LEN],
) -> Saved {
    if !store.is_dirty() {
        return Saved::Yes;
    }
    store.image(bookmarks, marks, img);
    for range in store.dirty_parts().into_iter().flatten() {
        if vol.save_range(PLAYER_FILE, img, range).await.is_err() {
            return if store.not_written() { Saved::Tell } else { Saved::No };
        }
    }
    store.clear_dirty();
    Saved::Yes
}

/// The play queue `items` as [`QUEUE_FILE`], encoded in `buf`
/// (`image::queue_file_len` bytes). True: written.
pub async fn save_queue<D: BlockDevice>(vol: &mut Volume<'_, D>, items: &[Item], buf: &mut [u8]) -> bool {
    let Some(n) = encode_queue(vol.serial(), items, buf) else { return false };
    let Some(data) = buf.get(..n) else { return false };
    vol.save(QUEUE_FILE, data).await.is_ok()
}

/// The directory entry of a queue item, if it is still that file's
/// (`NotFound` when it is free or another file's by now).
pub async fn open_item<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    item: Item,
    e: &mut DirEntry,
) -> Result<(), Error<D::Error>> {
    vol.open_locator(item.locator(), e).await?;
    if e.is_dir() || !item.matches(e.name()) {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// The names of the items that have none yet, read from the card.
pub async fn name_items<D: BlockDevice>(vol: &mut Volume<'_, D>, items: &mut [Item]) {
    let mut e = DirEntry::new();
    for i in items.iter_mut().filter(|i| i.name == Item::UNNAMED) {
        if vol.open_locator(i.locator(), &mut e).await.is_ok() {
            i.name = Item::name(name_hash(e.name()));
        }
    }
}
