//! Music › Artists / Albums / Songs / Genres / Recently added (05 §7.1): a
//! windowed list over the `LibraryService`, one screen per level (Artists →
//! an artist's albums → an album's tracks), so Back goes up and the resume
//! record brings the focus back. OK on an artist, album or genre opens it;
//! OK on a track plays the list from there. Menu: Play / Shuffle the
//! focused item (or the list), Play all of the level; Play next, Add to
//! queue, Add to playlist… on tracks and containers alike.
//!
//! Playlists (UI-4b) are lists like these, answered from files instead of
//! the library: the playlists found on the card, and the entries of one
//! (those whose file is missing dimmed). The screen puts its own rows
//! around the service's: Favourites and Queue above the playlists found
//! (New playlist and Favourites when it is the chooser of Add to
//! playlist…), All songs below an artist's albums.

use orpheus_ui::event::{Event, Key, KeyPhase, ServiceEvent, UiEvent};
use orpheus_ui::font::FontId;
use orpheus_ui::gfx::{Align, Gfx};
use orpheus_ui::icons as ui_icons;
use orpheus_ui::menu::MenuBuilder;
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Resume, Screen, StripUse, Wants};
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::Role;
use orpheus_ui::widgets::list::{Accessory, Item, ListAction, ListSource, ListView, Row};

use super::{LIBRARY, NOW_PLAYING, NowPlayingScreen};
use crate::services::{
    LibKind, LibList, LibNow, LibraryService, Pick, PlayerCmd, QUEUE_MAX, Services, data, other, playlist,
    playlist_event,
};
use crate::strings::{Lang, Str};

const ROWS: u32 = 5;

// Menu ids.
const M_PLAY: u16 = 1;
const M_SHUFFLE: u16 = 2;
const M_PLAY_ALL: u16 = 3;
const M_SHUFFLE_ALL: u16 = 4;
const M_NEXT: u16 = 5;
const M_QUEUE: u16 = 6;
const M_FAV: u16 = 7;
const M_PLAYLIST: u16 = 8;
const M_REMOVE: u16 = 9;
#[cfg(feature = "names")]
const M_RENAME: u16 = 10;

/// Rows of the screen's own, above the service's.
const PLAYLISTS_HEAD: [Str; 2] = [Str::Favourites, Str::PlayQueue];
const CHOOSE_HEAD: [Str; 2] = [Str::NewPlaylist, Str::Favourites];

/// The name shown for a row (`""`: unknown artist, album or genre).
fn shown(lang: Lang, kind: LibKind, name: &str) -> &str {
    if !name.is_empty() {
        return name;
    }
    lang.get(match kind {
        LibKind::Artist | LibKind::GenreArtist => Str::UnknownArtist,
        LibKind::Album | LibKind::GenreAlbum => Str::UnknownAlbum,
        LibKind::Genre => Str::UnknownGenre,
        LibKind::Track | LibKind::Playlist => Str::Name,
    })
}

/// The list as a `ListSource` (borrowed for one draw or key): `head` rows
/// of the screen, the service's, `tail` rows of the screen.
struct LibSource<'a, S: ?Sized> {
    svc: &'a S,
    lang: Lang,
    around: Around,
    count: u32,
    focus: u32,
    time: StrBuf<16>,
}

/// The screen's rows around the service's.
#[derive(Clone, Copy)]
struct Around {
    head: &'static [Str],
    /// All songs, below an artist's albums (when they are several).
    tail: bool,
    /// The chooser: its rows open nothing.
    choose: bool,
}

impl Around {
    fn head(self) -> u32 {
        self.head.len() as u32
    }
}

impl<'a, S: LibraryService + ?Sized> LibSource<'a, S> {
    fn new(svc: &'a S, lang: Lang, around: Around, count: u32, focus: u32) -> Self {
        let mut time = StrBuf::new();
        if let Some(r) = focus.checked_sub(around.head()).and_then(|i| svc.lib_row(i))
            && r.kind == LibKind::Track
        {
            if r.missing {
                time.push_str(lang.get(Str::TrackMissing));
            } else if r.duration_ms > 0 {
                time.push_duration(r.duration_ms.div_ceil(1000));
            }
        }
        LibSource { svc, lang, around, count, focus, time }
    }
}

impl<S: LibraryService + ?Sized> ListSource for LibSource<'_, S> {
    fn len(&self) -> u32 {
        self.around.head() + self.count + u32::from(self.around.tail)
    }

    fn row(&self, i: u32) -> Row<'_> {
        if let Some(s) = self.around.head.get(i as usize) {
            let it = Item::new(self.lang.get(*s)).icon(&ui_icons::PLAYLIST);
            return Row::Item(if self.around.choose { it } else { it.accessory(Accessory::Chevron) });
        }
        let n = i - self.around.head();
        if self.around.tail && n == self.count {
            let it = Item::new(self.lang.get(Str::AllSongs)).icon(&ui_icons::NOTE);
            return Row::Item(it.accessory(Accessory::Chevron));
        }
        let Some(r) = self.svc.lib_row(n) else { return Row::Pending };
        let mut it = Item::new(shown(self.lang, r.kind, r.name));
        match r.kind {
            LibKind::Track => {
                it = it.icon(&ui_icons::NOTE);
                if i == self.focus && !self.time.is_empty() {
                    it = it.value(self.time.as_str());
                }
                if r.missing {
                    it = it.dim();
                }
            }
            LibKind::Album | LibKind::GenreAlbum => {
                it = it.icon(&ui_icons::DISC).accessory(Accessory::Chevron);
            }
            LibKind::Playlist if self.around.choose => it = it.icon(&ui_icons::PLAYLIST),
            LibKind::Playlist => it = it.icon(&ui_icons::PLAYLIST).accessory(Accessory::Chevron),
            _ => it = it.accessory(Accessory::Chevron),
        }
        Row::Item(it)
    }

    fn letter(&self, i: u32) -> Option<char> {
        self.svc.lib_letter(i.checked_sub(self.around.head())?)
    }

    fn seek_letter(&self, from: u32, forward: bool) -> Option<(u32, char)> {
        let h = self.around.head();
        self.svc.lib_seek_letter(from.checked_sub(h)?, forward).map(|(i, c)| (i + h, c))
    }
}

/// One library list.
pub struct LibraryScreen {
    list: LibList,
    /// The chooser of Add to playlist…: OK adds what the service holds.
    choose: bool,
    view: ListView,
    lang: Lang,
    count: u32,
    complete: bool,
    /// The table row focused (kept across windows and resume), or the
    /// row to focus once it is loaded ("Go to album").
    focus_id: Option<u32>,
    /// `focus_id` still has to be found in the rows.
    seeking: bool,
}

impl Default for LibraryScreen {
    fn default() -> Self {
        LibraryScreen {
            list: LibList::Artists,
            choose: false,
            view: ListView::new(),
            lang: Lang::ENGLISH,
            count: 0,
            complete: false,
            focus_id: None,
            seeking: false,
        }
    }
}

impl LibraryScreen {
    /// The chooser of Add to playlist… (after [`PlayerCmd::Hold`]).
    pub const CHOOSE: Arg = Arg(u32::MAX);

    fn around(&self) -> Around {
        let head: &'static [Str] = match self.list {
            LibList::Playlists if self.choose => &CHOOSE_HEAD,
            LibList::Playlists => &PLAYLISTS_HEAD,
            _ => &[],
        };
        let albums = matches!(self.list, LibList::ArtistAlbums(_) | LibList::GenreArtistAlbums(_));
        Around { head, tail: albums && self.count > 1, choose: self.choose }
    }

    /// The service's row of a row of the screen.
    fn inner(&self, i: u32) -> Option<u32> {
        i.checked_sub(self.around().head()).filter(|n| *n < self.count)
    }

    fn total(&self) -> u32 {
        let a = self.around();
        a.head() + self.count + u32::from(a.tail)
    }

    /// The navigation argument of a list.
    #[must_use]
    pub const fn arg(list: LibList) -> Arg {
        Arg(list.code())
    }

    /// The focused row (tests, diagnostics).
    #[must_use]
    pub fn focus(&self) -> u32 {
        self.view.focus
    }

    fn title(&self) -> &'static str {
        self.lang.get(match self.list {
            LibList::Playlists if self.choose => Str::AddToPlaylist,
            LibList::Playlists => Str::Playlists,
            LibList::Playlist(playlist::FAVOURITES) => Str::Favourites,
            LibList::Playlist(_) => Str::KindPlaylist,
            LibList::Artists | LibList::GenreArtists(_) => Str::Artists,
            LibList::Albums | LibList::ArtistAlbums(_) | LibList::GenreArtistAlbums(_) => Str::Albums,
            LibList::Genres => Str::Genres,
            LibList::Recent => Str::RecentlyAdded,
            _ => Str::Songs,
        })
    }

    fn open_list<S: Services + ?Sized>(&mut self, svc: &mut S) {
        let l = svc.lib_open(self.list);
        self.count = l.count;
        self.complete = l.complete;
        self.view.invalidate();
    }

    fn want<S: Services + ?Sized>(&self, svc: &mut S) {
        svc.lib_want(self.view.top.saturating_sub(self.around().head()), ROWS + 1);
    }

    fn focus_on<S: Services + ?Sized>(&mut self, svc: &S, row: u32, now: orpheus_ui::Instant) {
        let src = LibSource::new(svc, self.lang, self.around(), self.count, row);
        let mut v = self.view;
        v.set_focus(&src, row, ROWS, now);
        self.view = v;
    }

    fn remember_focus<S: Services + ?Sized>(&mut self, svc: &S) {
        self.focus_id = self.inner(self.view.focus).and_then(|i| svc.lib_row(i)).map(|r| r.id);
    }

    /// The row "Go to album / artist" should land on: the current track in
    /// its album, its album among the artist's.
    fn now_target(list: LibList, now: Option<LibNow>) -> Option<u32> {
        let n = now?;
        match list {
            LibList::AlbumTracks(a) if a == n.album => Some(n.track),
            LibList::ArtistAlbums(a) if a == n.artist => Some(n.album),
            _ => None,
        }
    }

    /// Focus `focus_id` if its row is loaded now.
    fn seek_focus<S: Services + ?Sized>(&mut self, svc: &S, now: orpheus_ui::Instant) {
        if !self.seeking {
            return;
        }
        if let Some(row) = self.focus_id.and_then(|id| svc.lib_position(id)) {
            self.seeking = false;
            self.focus_on(svc, row + self.around().head(), now);
        }
    }

    fn empty(&self) -> Str {
        if matches!(self.list, LibList::Playlist(_)) { Str::EmptyPlaylist } else { Str::NoMusic }
    }

    fn play<S: Services + ?Sized>(
        cx: &mut Cx<'_, S>,
        list: LibList,
        start: Option<u32>,
        shuffle: bool,
    ) -> Nav {
        if !super::end_capture(cx) {
            return Nav::Stay;
        }
        cx.svc.command(PlayerCmd::PlayLib { list, start, shuffle });
        Nav::Push(NOW_PLAYING, Arg(0))
    }

    fn activate<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, i: u32) -> Nav {
        let a = self.around();
        if let Some(s) = a.head.get(i as usize) {
            return match (*s, self.choose) {
                #[cfg(feature = "names")]
                (Str::NewPlaylist, _) => super::names::new_list(cx),
                #[cfg(not(feature = "names"))]
                (Str::NewPlaylist, _) => Self::add_to(cx, playlist::NEW),
                (Str::Favourites, true) => Self::add_to(cx, playlist::FAVOURITES),
                (Str::Favourites, false) => {
                    Nav::Push(LIBRARY, Self::arg(LibList::Playlist(playlist::FAVOURITES)))
                }
                _ if cx.svc.player().queue_len == 0 => {
                    cx.ui.toast(self.lang.get(Str::NothingPlaying));
                    Nav::Stay
                }
                _ => Nav::Push(NOW_PLAYING, NowPlayingScreen::UP_NEXT),
            };
        }
        let i = i - a.head();
        if a.tail && i == self.count {
            return self.list.all_tracks().map_or(Nav::Stay, |l| Nav::Push(LIBRARY, Self::arg(l)));
        }
        let Some(r) = cx.svc.lib_row(i) else { return Nav::Stay };
        if self.choose {
            return Self::add_to(cx, r.id);
        }
        if r.missing {
            cx.ui.toast(self.lang.get(Str::TrackMissing));
            return Nav::Stay;
        }
        match LibList::open(r.kind, r.id) {
            Some(next) => Nav::Push(LIBRARY, Self::arg(next)),
            None => Self::play(cx, self.list, Some(i), false),
        }
    }

    fn add_to<S: Services + ?Sized>(cx: &mut Cx<'_, S>, list: u32) -> Nav {
        cx.svc.command(PlayerCmd::AddTo(list));
        Nav::Pop
    }

    /// The tracks of the focused container.
    fn container<S: Services + ?Sized>(&self, svc: &S) -> Option<Pick> {
        let a = self.around();
        match a.head.get(self.view.focus as usize) {
            Some(Str::Favourites) => return Some(Pick::List(LibList::Playlist(playlist::FAVOURITES))),
            Some(Str::PlayQueue) => return Some(Pick::Queue),
            Some(_) => return None,
            None => {}
        }
        match self.inner(self.view.focus) {
            Some(i) => svc.lib_row(i).and_then(|r| LibList::tracks_of(r.kind, r.id)).map(Pick::List),
            None if a.tail => self.list.all_tracks().map(Pick::List),
            None => None,
        }
    }

    /// The focused track (one whose file is there).
    fn track<S: Services + ?Sized>(&self, svc: &S) -> Option<Pick> {
        let i = self.inner(self.view.focus).filter(|_| self.list.is_tracks())?;
        svc.lib_row(i).filter(|r| !r.missing).map(|_| Pick::Row(self.list, i))
    }

    fn menu_pick<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, mid: u16) -> Nav {
        let lang = self.lang;
        let pick = self.track(cx.svc).or_else(|| self.container(cx.svc));
        match mid {
            M_NEXT | M_QUEUE => {
                if cx.svc.player().queue_len >= QUEUE_MAX {
                    cx.ui.toast(lang.get(Str::QueueFull));
                } else if let Some(pick) = pick {
                    let next = mid == M_NEXT;
                    cx.svc.command(PlayerCmd::Enqueue { pick, next });
                    cx.ui.toast(lang.get(if next { Str::PlayingNext } else { Str::AddedToQueue }));
                }
                Nav::Stay
            }
            M_FAV | M_PLAYLIST => {
                let Some(pick) = pick else { return Nav::Stay };
                cx.svc.command(PlayerCmd::Hold(pick));
                if mid == M_FAV {
                    cx.svc.command(PlayerCmd::AddTo(playlist::FAVOURITES));
                    return Nav::Stay;
                }
                Nav::Push(LIBRARY, Self::CHOOSE)
            }
            M_REMOVE => {
                if let (LibList::Playlist(list), Some(row)) = (self.list, self.inner(self.view.focus)) {
                    cx.svc.command(PlayerCmd::Unlist { list, row });
                }
                Nav::Stay
            }
            #[cfg(feature = "names")]
            M_RENAME => {
                if let Some(r) = self.inner(self.view.focus).and_then(|i| cx.svc.lib_row(i)) {
                    let at = crate::browse::FileRef { dir: 0, index: r.id };
                    self.focus_id = Some(r.id);
                    super::names::begin(cx, crate::names::NameWhat::List, at);
                }
                Nav::Stay
            }
            M_PLAY | M_SHUFFLE => {
                let shuffle = mid == M_SHUFFLE;
                match self.container(cx.svc) {
                    Some(Pick::List(l)) => Self::play(cx, l, None, shuffle),
                    _ if self.list.is_tracks() => Self::play(cx, self.list, None, shuffle),
                    _ => Nav::Stay,
                }
            }
            M_PLAY_ALL | M_SHUFFLE_ALL => match self.list.all_tracks() {
                Some(l) => Self::play(cx, l, None, mid == M_SHUFFLE_ALL),
                None => Nav::Stay,
            },
            _ => Nav::Stay,
        }
    }
}

impl<S: Services + ?Sized> Screen<S> for LibraryScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        self.choose = arg == Self::CHOOSE;
        self.list = if self.choose {
            LibList::Playlists
        } else {
            LibList::from_code(arg.0).unwrap_or(LibList::Artists)
        };
        self.lang = cx.svc.lang();
        self.open_list(cx.svc);
        self.focus_id = Self::now_target(self.list, cx.svc.lib_now());
        self.seeking = self.focus_id.is_some();
        self.focus_on(cx.svc, 0, cx.now);
        self.seek_focus(cx.svc, cx.now);
        self.want(cx.svc);
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => return Nav::Pop,
            Event::Data(d) if d.tag == data::LIBRARY => {
                let l = cx.svc.lib_listing();
                if l.list == self.list {
                    let empty = self.count == 0 && self.complete;
                    self.count = l.count;
                    self.complete = l.complete;
                    if empty != (self.count == 0 && self.complete) {
                        // "No music" or rows: drawn with a full repaint.
                        cx.ui.invalidate_all();
                    }
                    self.seek_focus(cx.svc, cx.now);
                    self.view.invalidate();
                }
                return Nav::Stay;
            }
            Event::Service(
                ServiceEvent::Other { kind: other::LIBRARY, .. }
                | ServiceEvent::Other {
                    kind: other::PLAYLIST,
                    value:
                        playlist_event::ADDED
                        | playlist_event::REMOVED
                        | playlist_event::DELETED
                        | playlist_event::RENAMED,
                },
            ) => {
                // A new library, a changed playlist: rows may have moved.
                self.open_list(cx.svc);
                // (A playlist's entries have no number but their place.)
                self.seeking = self.focus_id.is_some() && !matches!(self.list, LibList::Playlist(_));
                let row = self.view.focus.min(self.total().saturating_sub(1));
                self.focus_on(cx.svc, row, cx.now);
                self.want(cx.svc);
                return Nav::Stay;
            }
            #[cfg(feature = "names")]
            Event::Service(ServiceEvent::Other { kind: other::PLAYLIST, value }) => {
                return super::names::answer(cx, value);
            }
            Event::Ui(UiEvent::Menu { id, .. }) => return self.menu_pick(cx, id),
            Event::Service(ServiceEvent::CardRemoved) => return Nav::Home,
            _ => {}
        }
        let act = {
            let src = LibSource::new(&*cx.svc, self.lang, self.around(), self.count, self.view.focus);
            let mut v = self.view;
            let a = v.handle(&src, ev, ROWS, cx.list());
            self.view = v;
            a
        };
        match act {
            ListAction::Activated(i) => self.activate(cx, i),
            ListAction::Moved => {
                self.seeking = false;
                self.remember_focus(cx.svc);
                self.want(cx.svc);
                Nav::Stay
            }
            ListAction::None => Nav::Stay,
        }
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        if self.total() == 0 && self.complete {
            if dirty == Dirty::All {
                g.clear(Role::Bg);
                let dim = g.c(Role::TextDim);
                let (w, h) = g.size();
                g.text_in(4, h / 2, w - 8, self.lang.get(self.empty()), FontId::Ui, dim, Align::Center);
            }
            return;
        }
        let src = LibSource::new(&*cx.svc, self.lang, self.around(), self.count, self.view.focus);
        let mut v = self.view;
        v.draw(&src, g, dirty, cx.now, Role::Bg);
        self.view = v;
    }

    fn menu(&self, cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if out.parent().is_some() {
            return;
        }
        if self.choose {
            return;
        }
        let l = self.lang;
        let track = self.track(&*cx.svc);
        let container = self.container(&*cx.svc);
        if matches!(container, Some(Pick::List(_))) || (self.list.is_tracks() && self.count > 0) {
            out.action(M_PLAY, l.get(Str::PlayItem));
            out.action(M_SHUFFLE, l.get(Str::Shuffle));
        }
        let (track, container) = if playlist::ON { (track, container) } else { (None, None) };
        if track.is_some() || container.is_some_and(|c| c != Pick::Queue) {
            out.action(M_NEXT, l.get(Str::PlayNext));
            out.action(M_QUEUE, l.get(Str::AddToQueue));
        }
        if track.is_some() {
            out.action(M_FAV, l.get(Str::AddFavourites));
        }
        let queue = cx.svc.player().queue_len > 0;
        if track.is_some() || container.is_some_and(|c| c != Pick::Queue || queue) {
            out.action(M_PLAYLIST, l.get(Str::AddToPlaylist));
        }
        if matches!(self.list, LibList::Playlist(_)) && self.inner(self.view.focus).is_some() {
            out.action(M_REMOVE, l.get(Str::RemoveFromPlaylist));
        }
        #[cfg(feature = "names")]
        if self.list == LibList::Playlists && self.inner(self.view.focus).is_some() {
            out.action(M_RENAME, l.get(Str::Rename));
        }
        if !self.list.is_tracks() && self.list.all_tracks().is_some() {
            out.action(M_PLAY_ALL, l.get(Str::PlayAll));
            out.action(M_SHUFFLE_ALL, l.get(Str::ShuffleAll));
        }
    }

    fn wants(&self) -> Wants {
        Wants {
            ticks: self.view.wants_ticks(),
            title: Some(self.title()),
            strip: StripUse::Auto,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        let mut r = Resume {
            focus: self.view.focus,
            top: self.view.top,
            handle: if self.choose { Self::CHOOSE.0 } else { self.list.code() },
            ..Resume::default()
        };
        if let Some(id) = self.focus_id {
            r.data[..4].copy_from_slice(&id.to_le_bytes());
            r.data[4] = 1;
        }
        r
    }

    fn restore(&mut self, cx: &mut Cx<'_, S>, r: &Resume) {
        let id = (r.data[4] == 1).then(|| u32::from_le_bytes([r.data[0], r.data[1], r.data[2], r.data[3]]));
        self.focus_id = id;
        self.view.top = r.top;
        let row = id.and_then(|id| cx.svc.lib_position(id)).map(|r| r + self.around().head());
        self.seeking = id.is_some() && row.is_none();
        self.focus_on(cx.svc, row.unwrap_or(r.focus).min(self.total().saturating_sub(1)), cx.now);
        self.want(cx.svc);
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        d.title(self.title());
        if self.total() == 0 {
            d.say(if self.complete { self.lang.get(self.empty()) } else { "loading" });
            return;
        }
        let src = LibSource::new(&*cx.svc, self.lang, self.around(), self.count, self.view.focus);
        d.list(&src, &self.view, "empty");
    }
}
