//! Lyrics in the card task (05 §7.1): the steps of
//! `orpheus_library::lyrics::Desk`, a job like a listing's pieces
//! (`media::JOB_LYRICS`), and the page's way to the UI.
//!
//! **Memory.** The page is made in the memory a chore is lent, goes through
//! the profiler's block like the text viewer's window, and lies in that
//! viewer's window in the UI task (`Fw::text`): the viewer reads its text
//! again when it comes back. Nothing here is static but the desk (about 100
//! bytes in `Server`).

use core::future::poll_fn;
use core::task::{Context, Poll};

use orpheus_fs::DirEntry;
use orpheus_library::lyrics::{Ask, Desk, Did, MEM};

use crate::media::{self, Vol};

const _: () = assert!(MEM <= orpheus_audio::pool::SPARE);
const _: () = assert!(orpheus_apps::lyrics::PAGE <= media::TEXT_WIN);

/// One step, in a frame of its own (as the playlists').
#[inline(never)]
fn step_now(vol: &mut Vol, cx: &mut Context<'_>, desk: &mut Desk, mem: &mut [u8]) -> Did {
    let mut e = DirEntry::new();
    let did = desk.step(vol, cx, &mut e, mem, crate::library::code_page(), crate::audio::piece_left);
    if let Did::Page(h) = did {
        // (Lost while a capture has the block: the screen asks again.)
        let rows = mem.get(..usize::from(h.len)).unwrap_or(&[]);
        critical_section::with(|cs| atj2157_hal::prof::parcel_put(cs, h.words(), rows));
    }
    did
}

/// One step of what the screen asked for (`Server::step`).
pub async fn step(vol: &mut Vol, desk: &mut Desk, mem: &mut [u8]) {
    if let Did::Page(_) = poll_fn(|cx| Poll::Ready(step_now(vol, cx, desk, mem))).await {
        media::ready(media::tag::LYRICS);
    }
}

/// `Fw`'s side: what is in its text window, and what it asked for.
#[derive(Clone, Copy)]
pub struct Shown {
    /// The page in the window; `None`: the window is the text viewer's.
    pub head: Option<orpheus_apps::lyrics::Head>,
    /// The file last asked for, when (ms since boot), and whether the
    /// answer came.
    file: orpheus_apps::browse::FileRef,
    at: u32,
    answered: bool,
}

/// An answer that did not come is asked for again after this.
const LOST_MS: u32 = 2_000;
/// Two pages are at least this far apart.
const APART_MS: u32 = 200;

impl Shown {
    pub const NONE: Shown = Shown {
        head: None,
        file: orpheus_apps::browse::FileRef { dir: u32::MAX, index: 0 },
        at: 0,
        answered: true,
    };

    pub fn arrived(&mut self, h: orpheus_apps::lyrics::Head) {
        self.head = Some(h);
        self.answered = true;
    }

    /// Ask for `a` now, unless that was done a moment ago.
    pub fn ask(&mut self, a: Ask) {
        let file = orpheus_apps::browse::FileRef { dir: a.track.dir, index: a.track.index };
        let now = (embassy_time::Instant::now().as_millis()) as u32;
        let wait = if self.answered { APART_MS } else { LOST_MS };
        if self.file == file && now.wrapping_sub(self.at) < wait {
            return;
        }
        if media::try_request(media::Req::Lyrics(a)) {
            *self = Shown { file, at: now, answered: false, ..*self };
        }
    }
}
