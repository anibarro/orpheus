//! Playlists in the simulator (UI-4b): the firmware's card work
//! (`orpheus_playlist::desk`) on the simulated card, run to its end at each
//! request. The host keeps every row; the screens see them through the
//! windowed `LibraryService`.

use std::collections::BTreeMap;
use std::task::Waker;

use orpheus_apps::browse::{is_audio_name, natural_cmp};
use orpheus_apps::services::{FileRef, LibKind, LibList, LibListing, LibRow, playlist, playlist_event};
use orpheus_fs::{DirEntry, Locator};
use orpheus_meta::text::CodePage;
use orpheus_playlist::Path;
use orpheus_playlist::desk::{self, Config, Desk, Did, From, Outcome, Shelf, Show, To, Work};

use crate::library::Vol;

const _: () = assert!(
    desk::FAVOURITES == playlist::FAVOURITES
        && desk::OPENED == playlist::OPENED
        && desk::NEW == playlist::NEW
);

/// As the firmware's (05 §7.1), but that the simulator's card has no write
/// prefix.
const CONFIG: Config = Config {
    home: "/Playlists",
    favourites: "Favourites.m3u8",
    new_name: "Playlist",
    guard: None,
    free: true,
    code_page: CodePage::Windows1252,
    audio: is_audio_name,
    order: natural_cmp,
    left: || true,
};

#[derive(Default)]
struct Rows {
    count: u32,
    rows: BTreeMap<u32, (u32, String, u32, bool)>,
    /// The name typed (TXT-1).
    typed: String,
}

impl Shelf for Rows {
    fn list(&mut self, count: u32, _whole: bool) {
        self.count = count;
    }
    fn row(&mut self, i: u32, id: u32, name: &str, seconds: u32) {
        self.rows.insert(i, (id, name.to_string(), seconds, false));
    }
    fn missing(&mut self, i: u32) {
        if let Some(r) = self.rows.get_mut(&i) {
            r.3 = true;
        }
    }
    fn name(&mut self, path: &mut Path) -> bool {
        !self.typed.is_empty() && path.push(&self.typed)
    }
}

pub struct SimPlaylists {
    desk: Desk,
    code_page: CodePage,
    list: Option<LibList>,
    rows: Rows,
}

/// What an action left for the caller.
#[derive(Default)]
pub struct Got {
    pub tracks: Vec<Locator>,
    /// Which of them was asked for, and where in it to start.
    pub at: usize,
    pub start_ms: u32,
    /// `playlist_event`.
    pub event: Option<u32>,
    /// `To::Look`, `To::Rename`, `To::Make`: how it ended, the old path and
    /// the new one.
    pub named: Option<(Outcome, String, String)>,
}

impl SimPlaylists {
    #[must_use]
    pub fn new(vol: &Vol) -> Self {
        SimPlaylists { desk: Desk::new(vol), code_page: CONFIG.code_page, list: None, rows: Rows::default() }
    }

    fn run(&mut self, vol: &mut Vol, mut feed: std::vec::IntoIter<Locator>, cap: usize) -> Got {
        let cfg = Config { code_page: self.code_page, ..CONFIG };
        let (mut e, mut w) = (DirEntry::new(), Work::new());
        let mut got = Got::default();
        loop {
            match self.desk.step(vol, Waker::noop(), &mut e, &mut w, &cfg, &mut self.rows) {
                Did::Idle => return got,
                Did::Track(l) if got.tracks.len() < cap => got.tracks.push(l),
                Did::Track(_) => self.desk.full(),
                Did::Feed(_) => self.desk.feed(feed.next()),
                Did::Done(o) => match o {
                    Outcome::Taken { at, start_ms, .. } => {
                        (got.at, got.start_ms) = (at as usize, start_ms.unwrap_or(0));
                    }
                    Outcome::Added { list, .. } => {
                        let fav = list == desk::FAVOURITES;
                        got.event = Some(if fav { playlist_event::FAVOURITE } else { playlist_event::ADDED });
                    }
                    Outcome::Already => got.event = Some(playlist_event::ALREADY),
                    Outcome::Removed => got.event = Some(playlist_event::REMOVED),
                    Outcome::Deleted(_) => got.event = Some(playlist_event::DELETED),
                    Outcome::Nothing => got.event = Some(playlist_event::NOTHING),
                    Outcome::Failed => got.event = Some(playlist_event::FAILED),
                    Outcome::NotNamed => got.event = Some(playlist_event::NAME_FAILED),
                    Outcome::Look(_) | Outcome::Renamed { .. } | Outcome::Made(_) | Outcome::Exists => {
                        got.named = Some((o, w.b.as_str().into(), w.a.as_str().into()));
                    }
                },
                Did::More | Did::Rows | Did::Place(_) => {}
            }
        }
    }

    /// Do `from` → `to`; at most `cap` tracks come back.
    pub fn act(&mut self, vol: &mut Vol, from: From, to: To, feed: Vec<Locator>, cap: usize) -> Got {
        self.desk.act(from, to);
        self.run(vol, feed.into_iter(), cap)
    }

    /// [`Self::act`] with a name typed.
    pub fn name(&mut self, vol: &mut Vol, from: From, to: To, feed: Vec<Locator>, typed: String) -> Got {
        self.rows.typed = typed;
        let got = self.act(vol, from, to, feed, 0);
        self.rows.typed.clear();
        got
    }

    #[must_use]
    pub fn may_be_listed(&self) -> bool {
        self.desk.may_be_listed()
    }

    pub fn opened(&mut self, f: FileRef) {
        self.desk.opened(Locator { dir: f.dir, index: f.index });
        if self.list == Some(LibList::Playlist(desk::OPENED)) {
            self.list = None;
        }
    }

    /// Make a playlist (or the list of them) the listing.
    pub fn open(&mut self, vol: &mut Vol, list: LibList) -> LibListing {
        self.rows = Rows::default();
        self.list = Some(list);
        let what = match list {
            LibList::Playlist(id) => Show::List(id),
            _ => Show::Found,
        };
        self.desk.show(what, 0, u32::MAX);
        self.run(vol, Vec::new().into_iter(), 0);
        self.listing().unwrap_or(LibListing { list, count: 0, complete: true })
    }

    /// The listing, if a playlist (or their list) is it.
    #[must_use]
    pub fn listing(&self) -> Option<LibListing> {
        self.list.map(|list| LibListing { list, count: self.rows.count, complete: true })
    }

    /// The library's lists are shown again.
    pub fn hide(&mut self) {
        self.desk.hide();
        self.list = None;
    }

    #[must_use]
    pub fn row(&self, i: u32) -> Option<LibRow<'_>> {
        let (id, name, seconds, missing) = self.rows.rows.get(&i)?;
        let kind = if self.list == Some(LibList::Playlists) { LibKind::Playlist } else { LibKind::Track };
        Some(LibRow { kind, id: *id, name, duration_ms: seconds * 1000, missing: *missing })
    }

    #[must_use]
    pub fn position(&self, id: u32) -> Option<u32> {
        self.rows.rows.iter().find(|(_, r)| r.0 == id).map(|(i, _)| *i)
    }
}
