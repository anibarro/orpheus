//! Files (05 §7.2) and Music › Folders: a windowed browser over the
//! `BrowseService`. Each folder is one screen on the navigation stack, so
//! Back goes up and the resume record brings the focus back to the folder
//! you came from. Rows not loaded yet draw as placeholders; the service
//! answers `want` with `Event::Data(BROWSE)`.

use orpheus_ui::event::{Event, Key, KeyPhase, ServiceEvent, UiEvent};
use orpheus_ui::font::FontId;
use orpheus_ui::gfx::{Align, Gfx};
use orpheus_ui::icons::{self as ui_icons, Icon};
use orpheus_ui::menu::MenuBuilder;
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Resume, Screen, StripUse, Wants};
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::Role;
use orpheus_ui::widgets::dialog::DialogSpec;
use orpheus_ui::widgets::list::{Accessory, Item, ListAction, ListSource, ListView, Row};

use super::{
    DRIVE_FILES, DRIVE_OPTIONS, FILES, INFO, LIBRARY, LibraryScreen, MUSIC_FOLDERS, NOTICE, NOW_PLAYING,
    Notice, PICTURE_VIEW, PICTURES, PROPERTIES, PictureScreen, RECORDINGS, TEXT_VIEW,
};
use crate::browse::{DirId, EntryKind, FileRef};
#[cfg(feature = "photos")]
use crate::photos::{CELLS, Grid};
use crate::services::{
    BrowseFilter, BrowseService, LibList, Pick, PlayerCmd, QUEUE_MAX, Services, SortBy, data, other,
    playlist, playlist_event,
};
use crate::settings::id;
use crate::strings::{Lang, Str};
use orpheus_ui::nav::ScreenId;

const ROWS: u32 = 5;

/// Icon for an entry kind.
#[must_use]
pub fn kind_icon(k: EntryKind) -> &'static Icon {
    match k {
        EntryKind::Dir => &ui_icons::FOLDER,
        EntryKind::Audio => &ui_icons::NOTE,
        EntryKind::Playlist => &ui_icons::PLAYLIST,
        EntryKind::Image => &ui_icons::IMAGE,
        EntryKind::Text => &ui_icons::TEXT,
        EntryKind::DiskImage => &ui_icons::DISC,
        EntryKind::Firmware => &ui_icons::CHIP,
        EntryKind::OtpImport => &ui_icons::KEY,
        EntryKind::Other => &ui_icons::FILE,
    }
}

/// Name of an entry kind.
#[must_use]
pub const fn kind_label(k: EntryKind) -> Str {
    match k {
        EntryKind::Dir => Str::KindFolder,
        EntryKind::Audio => Str::KindAudio,
        EntryKind::Playlist => Str::KindPlaylist,
        EntryKind::Image => Str::KindImage,
        EntryKind::Text => Str::KindText,
        EntryKind::DiskImage => Str::KindDiskImage,
        EntryKind::Firmware => Str::KindFirmware,
        EntryKind::OtpImport => Str::KindOtp,
        EntryKind::Other => Str::KindOther,
    }
}

/// "1.2 MB", "340 KB", "12 B".
pub fn push_size<const N: usize>(b: &mut StrBuf<N>, bytes: u64) {
    let (unit, div) = if bytes >= 1 << 30 {
        (" GB", 1u64 << 30)
    } else if bytes >= 1 << 20 {
        (" MB", 1 << 20)
    } else if bytes >= 1 << 10 {
        (" KB", 1 << 10)
    } else {
        (" B", 1)
    };
    let tenths = bytes * 10 / div;
    b.push_u32(u32::try_from(tenths / 10).unwrap_or(u32::MAX));
    if div > 1 && tenths < 100 {
        b.push('.');
        b.push_u32(u32::try_from(tenths % 10).unwrap_or(0));
    }
    b.push_str(unit);
}

/// The listing as a `ListSource` (borrowed for one draw or key).
struct DirSource<'a, S: ?Sized> {
    svc: &'a S,
    count: u32,
    focus: u32,
    size: StrBuf<16>,
    /// USB Drive: files other than disk images are dimmed.
    images: bool,
}

impl<'a, S: BrowseService + ?Sized> DirSource<'a, S> {
    fn new(svc: &'a S, count: u32, focus: u32) -> Self {
        let mut size = StrBuf::new();
        if let Some(e) = svc.entry(focus)
            && e.kind != EntryKind::Dir
        {
            push_size(&mut size, e.size);
        }
        DirSource { svc, count, focus, size, images: false }
    }

    fn images(mut self, on: bool) -> Self {
        self.images = on;
        self
    }
}

impl<S: BrowseService + ?Sized> ListSource for DirSource<'_, S> {
    fn len(&self) -> u32 {
        self.count
    }

    fn row(&self, i: u32) -> Row<'_> {
        let Some(e) = self.svc.entry(i) else { return Row::Pending };
        let mut it = Item::new(e.name).icon(kind_icon(e.kind));
        if e.kind == EntryKind::Dir {
            it = it.accessory(Accessory::Chevron);
        } else if i == self.focus && !self.size.is_empty() {
            it = it.value(self.size.as_str());
        }
        if self.images && !matches!(e.kind, EntryKind::Dir | EntryKind::DiskImage) {
            it = it.dim();
        }
        Row::Item(it)
    }

    fn letter(&self, i: u32) -> Option<char> {
        self.svc.letter(i)
    }

    fn seek_letter(&self, from: u32, forward: bool) -> Option<(u32, char)> {
        self.svc.seek_letter(from, forward)
    }
}

/// Which app the browser belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BrowseMode {
    /// Files: everything.
    #[default]
    Files,
    /// Music › Folders: folders, audio, playlists.
    Music,
    /// Pictures: folders and pictures.
    Pictures,
    /// Recorder › Recordings…: the recordings, newest first; OK plays,
    /// Menu deletes (05 §7.5).
    Recordings,
    /// USB Drive (05 §7.10): a folder of disk images; OK on one opens its
    /// options, other files are dimmed.
    DiskImages,
    /// Jack tools › Peripherals (05 §7.19): `/Peripherals`; OK on a text
    /// file opens it as a device profile.
    #[cfg(feature = "jack")]
    Profiles,
}

/// One folder.
#[derive(Default)]
pub struct FilesScreen {
    mode: BrowseMode,
    dir: DirId,
    list: ListView,
    lang: Lang,
    count: u32,
    sorted: bool,
    complete: bool,
    focus_file: Option<FileRef>,
    /// The row to go back to while the listing does not reach it yet: a
    /// folder is read again after another screen, in pieces while music
    /// plays. Until it is there, or a key moves the focus.
    back_to: Option<u32>,
    /// The file Delete…'s question is about: the listing may change before
    /// the answer.
    asked: FileRef,
    /// Pictures as thumbnails; the list's focus and top row are the grid's.
    #[cfg(feature = "photos")]
    grid: Option<Grid>,
}

// Menu ids.
const M_PLAY: u16 = 1;
const M_SHUFFLE: u16 = 2;
const M_NEXT: u16 = 3;
const M_QUEUE: u16 = 4;
const M_PROPS: u16 = 5;
const M_DELETE: u16 = 6;
const M_SORT: u16 = 7;
const M_SORT_BY: u16 = 70;
const M_HIDDEN: u16 = 8;
const M_CARD: u16 = 9;
const M_SLIDESHOW: u16 = 10;
const M_PLAYLIST: u16 = 11;
const M_MOUNT: u16 = 12;
#[cfg(feature = "photos")]
const M_GRID: u16 = 13;
#[cfg(feature = "names")]
const M_RENAME: u16 = 20;
#[cfg(feature = "names")]
const M_NEWDIR: u16 = 21;
const DLG_DELETE: u16 = 6;

impl FilesScreen {
    #[must_use]
    pub fn new(mode: BrowseMode) -> FilesScreen {
        FilesScreen { mode, ..FilesScreen::default() }
    }

    #[must_use]
    pub fn mode(&self) -> BrowseMode {
        self.mode
    }

    /// The screen a sub-folder opens in.
    fn same_screen(&self) -> ScreenId {
        match self.mode {
            BrowseMode::Files => FILES,
            BrowseMode::Music => MUSIC_FOLDERS,
            BrowseMode::Pictures => PICTURES,
            BrowseMode::Recordings => RECORDINGS,
            BrowseMode::DiskImages => DRIVE_FILES,
            #[cfg(feature = "jack")]
            BrowseMode::Profiles => super::PERIPHERALS,
        }
    }

    /// The focused row (tests, diagnostics).
    #[must_use]
    pub fn focus(&self) -> u32 {
        self.list.focus
    }

    fn filter<S: Services + ?Sized>(&self, svc: &S) -> BrowseFilter {
        let sort = match svc.setting(id::FILES_SORT) {
            _ if self.mode == BrowseMode::Recordings => SortBy::Date,
            1 => SortBy::Date,
            2 => SortBy::Size,
            _ => SortBy::Name,
        };
        BrowseFilter {
            sort,
            hidden: svc.setting(id::SHOW_HIDDEN) != 0 && self.mode != BrowseMode::Recordings,
            audio_only: matches!(self.mode, BrowseMode::Music | BrowseMode::Recordings),
            images_only: self.mode == BrowseMode::Pictures,
        }
    }

    fn browse<S: Services + ?Sized>(&mut self, svc: &mut S) {
        let f = self.filter(svc);
        let l = svc.browse(self.dir, f);
        self.count = l.count;
        self.sorted = l.sorted;
        self.complete = l.complete;
        self.list.invalidate();
        #[cfg(feature = "photos")]
        {
            let on =
                self.mode == BrowseMode::Pictures && svc.setting(id::PICTURE_GRID) != 0 && svc.photos_built();
            self.grid = on.then(Grid::default);
        }
    }

    fn want<S: Services + ?Sized>(&self, svc: &mut S) {
        #[cfg(feature = "photos")]
        if self.grid.is_some() {
            svc.want(self.list.top, CELLS);
            return;
        }
        svc.want(self.list.top, ROWS + 1);
    }

    fn remember_focus<S: Services + ?Sized>(&mut self, svc: &mut S) {
        if let Some(e) = svc.entry(self.list.focus) {
            let f = e.file;
            self.focus_file = Some(f);
            svc.focus_hint(f);
        }
    }

    fn focus_on<S: Services + ?Sized>(&mut self, svc: &S, row: u32, now: orpheus_ui::Instant) {
        let src = DirSource::new(svc, self.count, row).images(self.mode == BrowseMode::DiskImages);
        let mut l = self.list;
        #[cfg(feature = "photos")]
        if self.grid.is_some() {
            l.focus = row.min(self.count.saturating_sub(1));
            l.top = Grid::top_for(l.focus, l.top);
            self.list = l;
            return;
        }
        l.set_focus(&src, row, ROWS, now);
        self.list = l;
    }

    /// Back to the remembered file, or to `row` while its row is not known;
    /// as far as the listing goes for now ([`Self::back_to`]).
    fn return_to<S: Services + ?Sized>(&mut self, svc: &S, row: u32, now: orpheus_ui::Instant) {
        let row = self.focus_file.and_then(|f| svc.position(f)).unwrap_or(row);
        self.focus_on(svc, row, now);
        self.back_to = (row >= self.count && !self.complete).then_some(row);
    }

    fn open<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, i: u32) -> Nav {
        let Some(e) = cx.svc.entry(i) else { return Nav::Stay };
        let notice = |n: Notice| Nav::Push(NOTICE, Arg(n.arg()));
        match e.kind {
            EntryKind::Dir => Nav::Push(self.same_screen(), Arg(e.child.0)),
            EntryKind::DiskImage => Nav::Push(DRIVE_OPTIONS, Arg(i)),
            _ if self.mode == BrowseMode::DiskImages => notice(Notice::Unsupported),
            #[cfg(feature = "jack")]
            EntryKind::Text if self.mode == BrowseMode::Profiles => Nav::Push(super::PERIPHERAL, Arg(i)),
            #[cfg(feature = "jack")]
            _ if self.mode == BrowseMode::Profiles => notice(Notice::Unsupported),
            EntryKind::Audio => {
                let file = e.file;
                if !super::end_capture(cx) {
                    return Nav::Stay;
                }
                cx.svc.command(PlayerCmd::PlayDir { dir: self.dir, start: Some(file), shuffle: false });
                Nav::Push(NOW_PLAYING, Arg(0))
            }
            EntryKind::Text => Nav::Push(TEXT_VIEW, Arg(i)),
            EntryKind::Playlist if !playlist::ON => notice(Notice::NotYet(crate::App::Music)),
            EntryKind::Playlist => {
                let file = e.file;
                cx.svc.command(PlayerCmd::OpenList(file));
                Nav::Push(LIBRARY, LibraryScreen::arg(LibList::Playlist(playlist::OPENED)))
            }
            EntryKind::Image => Nav::Push(PICTURE_VIEW, Arg(PictureScreen::arg(i, false))),
            EntryKind::OtpImport => Nav::Push(super::AUTHENTICATOR, Arg(0)),
            // An update file opens Update firmware (UPD-1); a bare slot image
            // (`.yfw`) is for the computer's tools.
            EntryKind::Firmware
                if e.name.len() > 4
                    && e.name.as_bytes()[e.name.len() - 4..].eq_ignore_ascii_case(b".ofw") =>
            {
                Nav::Push(super::UPDATE, Arg(0))
            }
            // The Update screen lists the card's files.
            EntryKind::Firmware => Nav::Push(super::UPDATE, Arg(0)),
            EntryKind::Other => notice(Notice::Unsupported),
        }
    }

    fn menu_pick<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, mid: u16) -> Nav {
        let lang = self.lang;
        let focused = cx.svc.entry(self.list.focus).map(|e| (e.file, e.kind));
        match mid {
            M_PLAY | M_SHUFFLE => {
                if !super::end_capture(cx) {
                    return Nav::Stay;
                }
                cx.svc.command(PlayerCmd::PlayDir { dir: self.dir, start: None, shuffle: mid == M_SHUFFLE });
                Nav::Push(NOW_PLAYING, Arg(0))
            }
            M_NEXT | M_QUEUE => {
                if focused.is_some() && cx.svc.player().queue_len >= QUEUE_MAX {
                    cx.ui.toast(lang.get(Str::QueueFull));
                } else if let Some((f, k)) = focused {
                    let next = mid == M_NEXT;
                    let c = match Self::pick(cx, f, k) {
                        Pick::File(f) if next => PlayerCmd::PlayNext(f),
                        Pick::File(f) => PlayerCmd::AddToQueue(f),
                        pick => PlayerCmd::Enqueue { pick, next },
                    };
                    cx.svc.command(c);
                    cx.ui.toast(lang.get(if next { Str::PlayingNext } else { Str::AddedToQueue }));
                }
                Nav::Stay
            }
            M_PLAYLIST => {
                let Some((f, k)) = focused else { return Nav::Stay };
                let pick = Self::pick(cx, f, k);
                cx.svc.command(PlayerCmd::Hold(pick));
                Nav::Push(LIBRARY, LibraryScreen::CHOOSE)
            }
            M_MOUNT => Nav::Push(DRIVE_OPTIONS, Arg(self.list.focus)),
            M_SLIDESHOW => Nav::Push(PICTURE_VIEW, Arg(PictureScreen::arg(self.list.focus, true))),
            M_PROPS => Nav::Push(PROPERTIES, Arg(self.list.focus)),
            M_DELETE => {
                let Some(e) = cx.svc.entry(self.list.focus) else { return Nav::Stay };
                self.asked = e.file;
                cx.ui.dialog(DialogSpec::destructive(
                    DLG_DELETE,
                    lang.get(Str::DeleteQ),
                    e.name,
                    lang.get(Str::Cancel),
                    lang.get(Str::DeleteBtn),
                ));
                Nav::Stay
            }
            70..=72 => {
                cx.svc.set_setting(id::FILES_SORT, i16::try_from(mid - M_SORT_BY).unwrap_or(0));
                self.rebrowse(cx);
                Nav::Stay
            }
            M_HIDDEN => {
                let v = cx.svc.setting(id::SHOW_HIDDEN);
                cx.svc.set_setting(id::SHOW_HIDDEN, 1 - v);
                self.rebrowse(cx);
                Nav::Stay
            }
            M_CARD => Nav::Push(INFO, Arg(1)),
            #[cfg(feature = "names")]
            M_RENAME => {
                use crate::names::NameWhat;
                let Some((f, k)) = focused else { return Nav::Stay };
                let what = if k == EntryKind::Dir { NameWhat::Folder } else { NameWhat::File };
                // Its row may have the focus from the start, not from a key.
                self.focus_file = Some(f);
                super::names::begin(cx, what, f);
                Nav::Stay
            }
            #[cfg(feature = "names")]
            M_NEWDIR => {
                let at = FileRef { dir: self.dir.0, index: u32::MAX };
                super::names::begin(cx, crate::names::NameWhat::NewFolder, at);
                Nav::Stay
            }
            #[cfg(feature = "photos")]
            M_GRID => {
                let v = cx.svc.setting(id::PICTURE_GRID);
                cx.svc.set_setting(id::PICTURE_GRID, 1 - v);
                self.rebrowse(cx);
                Nav::Stay
            }
            _ => Nav::Stay,
        }
    }

    /// What the queue and playlist entries of the menu take.
    fn pick<S: Services + ?Sized>(cx: &mut Cx<'_, S>, f: FileRef, kind: EntryKind) -> Pick {
        match kind {
            EntryKind::Dir => Pick::Folder(f),
            EntryKind::Playlist => {
                cx.svc.command(PlayerCmd::OpenList(f));
                Pick::List(LibList::Playlist(playlist::OPENED))
            }
            _ => Pick::File(f),
        }
    }

    /// Browse again (filter changed, file deleted) keeping the focused file.
    fn rebrowse<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        self.remember_focus(cx.svc);
        self.browse(cx.svc);
        self.return_to(cx.svc, self.list.focus, cx.now);
        self.want(cx.svc);
    }
}

impl<S: Services + ?Sized> Screen<S> for FilesScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        self.dir = DirId(arg.0);
        self.lang = cx.svc.lang();
        self.browse(cx.svc);
        self.focus_on(cx.svc, 0, cx.now);
        self.want(cx.svc);
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => return Nav::Pop,
            Event::Data(d) if d.tag == data::BROWSE => {
                let l = cx.svc.listing();
                let resorted = l.sorted != self.sorted;
                #[cfg(feature = "photos")]
                if let Some(g) = &mut self.grid
                    && (resorted || l.count != self.count)
                {
                    g.invalidate();
                }
                let empty = self.count == 0 && self.complete;
                self.count = l.count;
                self.sorted = l.sorted;
                self.complete = l.complete;
                if empty != (self.count == 0 && self.complete) {
                    // "Empty folder" or rows: drawn with a full repaint.
                    cx.ui.invalidate_all();
                }
                if resorted && let Some(row) = self.focus_file.and_then(|f| cx.svc.position(f)) {
                    // The index is ready: keep the focused item in place.
                    self.back_to = None;
                    self.focus_on(cx.svc, row, cx.now);
                    self.want(cx.svc);
                } else if let Some(row) = self.back_to {
                    self.return_to(cx.svc, row, cx.now);
                    self.want(cx.svc);
                }
                self.list.invalidate();
                return Nav::Stay;
            }
            Event::Ui(UiEvent::Menu { id, .. }) => return self.menu_pick(cx, id),
            Event::Ui(UiEvent::Dialog { id: DLG_DELETE, button: 1 }) => {
                // `other::PLAYLIST` says when it is gone.
                if !cx.svc.file_op(crate::services::FileOp::Delete(self.asked)) {
                    cx.ui.toast(self.lang.get(Str::CouldNotChange));
                }
                self.rebrowse(cx);
                return Nav::Stay;
            }
            // The card task has deleted a file: it may have been listed here.
            Event::Service(ServiceEvent::Other { kind: other::PLAYLIST, value: playlist_event::DELETED }) => {
                self.rebrowse(cx);
                return Nav::Stay;
            }
            #[cfg(feature = "names")]
            Event::Service(ServiceEvent::Other { kind: other::PLAYLIST, value }) => {
                return super::names::answer(cx, value);
            }
            Event::Service(ServiceEvent::CardRemoved) => return Nav::Home,
            #[cfg(feature = "photos")]
            Event::Data(d) if d.tag == data::THUMBS => {
                if let Some(g) = &mut self.grid {
                    g.more();
                }
                return Nav::Stay;
            }
            #[cfg(feature = "photos")]
            Event::Data(d) if d.tag == data::PICTURE => {
                let st = cx.svc.picture_state();
                if self.grid.as_mut().is_some_and(|g| g.answer(st)) {
                    cx.ui.redraw();
                }
                return Nav::Stay;
            }
            _ => {}
        }
        #[cfg(feature = "photos")]
        if let Some(g) = &mut self.grid {
            let lc = cx.list();
            return match g.handle(ev, &mut self.list.focus, &mut self.list.top, self.count, lc) {
                ListAction::Activated(i) => self.open(cx, i),
                ListAction::Moved => {
                    self.back_to = None;
                    self.remember_focus(cx.svc);
                    self.want(cx.svc);
                    Nav::Stay
                }
                ListAction::None => Nav::Stay,
            };
        }
        let act = {
            let src = DirSource::new(&*cx.svc, self.count, self.list.focus)
                .images(self.mode == BrowseMode::DiskImages);
            let mut l = self.list;
            let a = l.handle(&src, ev, ROWS, cx.list());
            self.list = l;
            a
        };
        match act {
            ListAction::Activated(i) => self.open(cx, i),
            ListAction::Moved => {
                self.back_to = None;
                self.remember_focus(cx.svc);
                self.want(cx.svc);
                Nav::Stay
            }
            ListAction::None => Nav::Stay,
        }
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        if self.count == 0 && self.complete {
            if dirty == Dirty::All {
                g.clear(Role::Bg);
                let dim = g.c(Role::TextDim);
                let (w, h) = g.size();
                let empty = match self.mode {
                    BrowseMode::Recordings => Str::NoRecordings,
                    BrowseMode::DiskImages => Str::DriveNoImages,
                    _ => Str::EmptyFolder,
                };
                g.text_in(4, h / 2, w - 8, self.lang.get(empty), FontId::Ui, dim, Align::Center);
            }
            return;
        }
        #[cfg(feature = "photos")]
        if let Some(grid) = &mut self.grid {
            grid.draw(&*cx.svc, g, dirty == Dirty::All, self.list.focus, self.list.top, self.count);
            return;
        }
        let src =
            DirSource::new(&*cx.svc, self.count, self.list.focus).images(self.mode == BrowseMode::DiskImages);
        let mut l = self.list;
        l.draw(&src, g, dirty, cx.now, Role::Bg);
        self.list = l;
    }

    fn menu(&self, cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        let l = self.lang;
        let focused = cx.svc.entry(self.list.focus).map(|e| e.kind);
        match out.parent() {
            None if self.mode == BrowseMode::Recordings => {
                if focused.is_some() {
                    out.action(M_PLAY, l.get(Str::PlayFolder));
                    out.action(M_PROPS, l.get(Str::Properties));
                    #[cfg(feature = "names")]
                    out.action(M_RENAME, l.get(Str::Rename));
                    out.action(M_DELETE, l.get(Str::DeleteMenu));
                }
            }
            #[cfg(feature = "jack")]
            None if self.mode == BrowseMode::Profiles => {
                if focused.is_some() {
                    out.action(M_PROPS, l.get(Str::Properties));
                }
                out.sub(M_SORT, l.get(Str::SortBy));
            }
            None if self.mode == BrowseMode::DiskImages => {
                if focused.is_some() {
                    out.action(M_PROPS, l.get(Str::Properties));
                }
                out.sub(M_SORT, l.get(Str::SortBy));
                out.toggle(M_HIDDEN, l.get(Str::ShowHidden), cx.svc.setting(id::SHOW_HIDDEN) != 0);
                out.action(M_CARD, l.get(Str::CardInfo));
            }
            None => {
                if self.mode == BrowseMode::Pictures {
                    out.action(M_SLIDESHOW, l.get(Str::Slideshow));
                    #[cfg(feature = "photos")]
                    if cx.svc.photos_built() {
                        out.toggle(M_GRID, l.get(Str::PicGrid), self.grid.is_some());
                    }
                } else {
                    out.action(M_PLAY, l.get(Str::PlayFolder));
                    out.action(M_SHUFFLE, l.get(Str::ShuffleFolder));
                }
                let music = self.mode != BrowseMode::Pictures;
                let more = playlist::ON && matches!(focused, Some(EntryKind::Dir | EntryKind::Playlist));
                if music && (more || focused == Some(EntryKind::Audio)) {
                    out.action(M_NEXT, l.get(Str::PlayNext));
                    out.action(M_QUEUE, l.get(Str::AddToQueue));
                    if playlist::ON {
                        out.action(M_PLAYLIST, l.get(Str::AddToPlaylist));
                    }
                }
                if focused == Some(EntryKind::DiskImage) {
                    out.action(M_MOUNT, l.get(Str::MountOnUsb));
                }
                if focused.is_some() {
                    out.action(M_PROPS, l.get(Str::Properties));
                }
                #[cfg(feature = "names")]
                if focused.is_some() {
                    out.action(M_RENAME, l.get(Str::Rename));
                }
                if focused.is_some_and(|k| k != EntryKind::Dir) {
                    out.action(M_DELETE, l.get(Str::DeleteMenu));
                }
                #[cfg(feature = "names")]
                if self.mode == BrowseMode::Files {
                    out.action(M_NEWDIR, l.get(Str::NewFolder));
                }
                out.sub(M_SORT, l.get(Str::SortBy));
                out.toggle(M_HIDDEN, l.get(Str::ShowHidden), cx.svc.setting(id::SHOW_HIDDEN) != 0);
                out.action(M_CARD, l.get(Str::CardInfo));
            }
            Some(M_SORT) => {
                out.title(l.get(Str::SortBy));
                let cur = cx.svc.setting(id::FILES_SORT);
                for (i, s) in [Str::SortName, Str::SortDate, Str::SortSize].iter().enumerate() {
                    let v = i16::try_from(i).unwrap_or(0);
                    out.radio(M_SORT_BY + u16::try_from(i).unwrap_or(0), l.get(*s), cur == v);
                }
            }
            Some(_) => {}
        }
    }

    fn wants(&self) -> Wants {
        Wants {
            ticks: self.list.wants_ticks(),
            title: Some(self.lang.get(match self.mode {
                BrowseMode::Files => Str::AppFiles,
                BrowseMode::Music => Str::Folders,
                BrowseMode::Pictures => Str::AppPictures,
                BrowseMode::Recordings => Str::Recordings,
                BrowseMode::DiskImages => Str::AppUsbDrive,
                #[cfg(feature = "jack")]
                BrowseMode::Profiles => Str::JackPeripherals,
            })),
            #[cfg(feature = "photos")]
            strip: if self.grid.is_some() { StripUse::Content } else { StripUse::Auto },
            #[cfg(not(feature = "photos"))]
            strip: StripUse::Auto,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        let mut r = Resume {
            focus: self.back_to.unwrap_or(self.list.focus),
            top: self.list.top,
            handle: self.dir.0,
            ..Resume::default()
        };
        if let Some(f) = self.focus_file {
            r.data[..8].copy_from_slice(&f.to_bytes());
            r.data[8] = 1;
        }
        r
    }

    fn restore(&mut self, cx: &mut Cx<'_, S>, r: &Resume) {
        let f = (r.data[8] == 1).then(|| FileRef::from_bytes(&r.data[..8]));
        // Renamed, or a folder made here.
        #[cfg(feature = "names")]
        let f = cx.svc.naming_mut().and_then(|n| n.named(self.dir, f)).or(f);
        self.focus_file = f;
        if let Some(f) = f {
            cx.svc.focus_hint(f);
        }
        self.list.top = r.top;
        self.return_to(cx.svc, r.focus, cx.now);
        self.want(cx.svc);
    }

    /// The folder's name (the app's at the root), the focused entry.
    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let app = Screen::<S>::wants(self).title.unwrap_or("");
        let name = cx.svc.dir_name(self.dir);
        d.title(if name.is_empty() || name == "/" { app } else { name });
        if self.count == 0 {
            let empty = match self.mode {
                BrowseMode::Recordings => Str::NoRecordings,
                BrowseMode::DiskImages => Str::DriveNoImages,
                _ => Str::EmptyFolder,
            };
            d.say(if self.complete { self.lang.get(empty) } else { "loading" });
            return;
        }
        let src =
            DirSource::new(&*cx.svc, self.count, self.list.focus).images(self.mode == BrowseMode::DiskImages);
        d.list(&src, &self.list, "empty");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        let mut b = StrBuf::<16>::new();
        push_size(&mut b, 1536);
        assert_eq!(b.as_str(), "1.5 KB");
        b.clear();
        push_size(&mut b, 12);
        assert_eq!(b.as_str(), "12 B");
        b.clear();
        push_size(&mut b, 250 << 20);
        assert_eq!(b.as_str(), "250 MB");
    }
}
