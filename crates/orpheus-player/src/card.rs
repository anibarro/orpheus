//! The player's files on the card, written so that a power cut or an error
//! leaves the old file or the new one (`orpheus_fs::Volume::save_range`).

use orpheus_fs::{BlockDevice, Locator, Volume};

use crate::image::{IMAGE_LEN, StoreImage, encode_queue};
use crate::store::{AutoMarks, Bookmark};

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
    let Some(range) = store.dirty_range() else { return Saved::Yes };
    store.image(bookmarks, marks, img);
    if vol.save_range(PLAYER_FILE, img, range).await.is_ok() {
        store.clear_dirty();
        Saved::Yes
    } else if store.not_written() {
        Saved::Tell
    } else {
        Saved::No
    }
}

/// The play queue `locs` as [`QUEUE_FILE`], encoded in `buf`
/// (`image::queue_file_len` bytes). True: written.
pub async fn save_queue<D: BlockDevice>(vol: &mut Volume<'_, D>, locs: &[Locator], buf: &mut [u8]) -> bool {
    let Some(n) = encode_queue(vol.serial(), locs, buf) else { return false };
    let Some(data) = buf.get(..n) else { return false };
    vol.save(QUEUE_FILE, data).await.is_ok()
}
