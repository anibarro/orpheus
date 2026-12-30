//! Playlists in the card task (AU-12, UI-4b): the lists found on the card,
//! their entries as rows of the browse window, Favourites, Add to
//! playlist…, containers for the play queue, Go to folder, Delete file….
//! The work itself is `orpheus_playlist::desk` (host-tested, power cut at
//! every write); this module gives it the card, memory and turns.
//!
//! **Memory.** The [`Desk`] and what the driver keeps ([`State`]) are in
//! the corner of the decoder arena that no playback uses, after the
//! library's build state (`library::STATE`): no static. Each step's
//! buffers ([`Work`]) are lent: 2 KiB of the memory a chore gets while a
//! track plays (`audio::chores`), of the idle arena otherwise.
//!
//! **Turns.** While a track plays each step is a chore of its own kind
//! (`media::JOB_LISTS`: reads, writes, the one folder ever made) that
//! stops at its budget (`audio::piece_left`); idle, a step stops after
//! [`IDLE_US`].
//!
//! **The queue.** Tracks for the queue go through `media::PLAY` as queue
//! edits, one each, so they take the way of Play next on a file; a full
//! channel holds the desk back.
//!
//! Behind the feature `playlists`.

use core::future::poll_fn;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};
use core::task::{Context, Poll};

use orpheus_apps::browse::{EntryKind, FileRef, is_audio_name, natural_cmp};
use orpheus_apps::services::{LibList, Listing, Pick, playlist, playlist_event};
use orpheus_fs::{DirEntry, Locator};
use orpheus_index::card::spin;
use orpheus_library::List;
use orpheus_meta::text::CodePage;
use orpheus_player::queue::{Edit, Item};
use orpheus_playlist::desk::{self, Config, Desk, Did, From, Outcome, Shelf, Show, To, Work};

use crate::library;
use crate::media::{self, PlayReq, QUEUE, Server, Vol, WINDOW};

const _: () = assert!(
    desk::FAVOURITES == playlist::FAVOURITES
        && desk::OPENED == playlist::OPENED
        && desk::NEW == playlist::NEW
);
/// What a chore is lent at least (`audio::chores`).
const _: () =
    assert!(core::mem::size_of::<Work>() + core::mem::align_of::<Work>() <= orpheus_audio::pool::SPARE);

/// A step outside a chore ends its card operations after this.
const IDLE_US: u32 = 15_000;
/// Before the card goes or the power: what is being written is finished,
/// for at most this long (a power cut at any point is safe: the desk).
const FINISH_US: u32 = 2_000_000;

/// `lists test on` (developer channel): lists live in
/// `/.orpheus/test/Playlists`, and nothing outside `/.orpheus` is changed
/// or deleted (CLAUDE.md rule 5).
static TEST: AtomicBool = AtomicBool::new(false);

/// `lists test on|off`, RAM only: a request like the others, so the card
/// task changes the folder between two of them and looks for lists anew.
pub fn set_test(on: bool) {
    let ok = media::try_request(media::Req::Lists(Ask::Test(on)));
    crate::audio::reply(|w| {
        w.s(if ok { b"lists: ok" } else { b"lists: busy" });
    });
}
/// When the step began, outside chores.
static SINCE: AtomicU32 = AtomicU32::new(0);

fn left() -> bool {
    crate::audio::piece_left()
        && (crate::audio::now32().wrapping_sub(SINCE.load(Ordering::Relaxed)) < IDLE_US)
}

fn config() -> Config {
    let test = TEST.load(Ordering::Relaxed);
    Config {
        home: if test { "/.orpheus/test/Playlists" } else { "/Playlists" },
        favourites: "Favourites.m3u8",
        new_name: "Playlist",
        guard: Some("/.orpheus"),
        free: !test,
        code_page: match library::CODE_PAGE.load(Ordering::Relaxed) {
            2 => CodePage::Windows1251,
            _ => CodePage::Windows1252,
        },
        audio: is_audio_name,
        order: natural_cmp,
        left,
    }
}

/// What the card task keeps between steps.
pub struct State {
    desk: Desk,
    /// `Req::Hold`: what the next Add to playlist… takes.
    held: Option<Pick>,
    /// `From::Driver`: where its tracks come from, and the next one's row.
    source: Pick,
    row: u32,
    /// The next tracks for the queue go to this play position (`None`: to
    /// its end); set with the first one of Play next.
    next: bool,
    at: Option<u32>,
    /// A track the player's channel had no room for.
    track: Option<Locator>,
    /// An event for the UI (`playlist_event`; 0: none).
    tell: u8,
    /// A deleted file, for the library's journal.
    gone: Option<(Locator, u32)>,
    /// The folder Go to folder looks for.
    place: Option<(orpheus_apps::browse::DirId, orpheus_apps::services::BrowseFilter)>,
    /// First row in the window.
    first: u32,
}

/// The request kinds ([`media::Req::Lists`]).
#[derive(Clone, Copy, Debug)]
pub enum Ask {
    Enqueue {
        pick: Pick,
        next: bool,
    },
    Hold(Pick),
    AddTo(u32),
    Unlist {
        list: u32,
        row: u32,
    },
    Open(FileRef),
    /// [`placed`].
    Folder(FileRef),
    /// [`set_test`].
    Test(bool),
    /// The present name of what [`NAMING`] is about, if it may change.
    #[cfg(feature = "names")]
    Look,
    /// The name typed there.
    #[cfg(feature = "names")]
    Name,
}

fn loc(f: FileRef) -> Locator {
    Locator { dir: f.dir, index: f.index }
}

fn state() -> Option<&'static mut Option<State>> {
    library::lists_ref()
}

/// The desk forgets what it knows of the card (mounted, or back from the
/// USB host).
#[inline(never)]
pub fn mounted(vol: &Vol) {
    if let Some(s) = state() {
        *s = Some(State {
            desk: Desk::new(vol),
            held: None,
            source: Pick::Queue,
            row: 0,
            next: false,
            at: None,
            track: None,
            tell: 0,
            gone: None,
            place: None,
            first: 0,
        });
        // What was asked of the card before is lost.
        #[cfg(feature = "names")]
        if names::lost()
            && let Some(Some(s)) = state()
        {
            s.tell = playlist_event::NAME_FAILED as u8;
        }
    }
}

/// Another listing is shown.
pub fn hide() {
    if let Some(Some(s)) = state() {
        s.desk.hide();
        s.place = None;
    }
}

/// Make a playlist, or the list of them, the listing.
pub fn open_list(srv: &mut Server, list: LibList) {
    let dir = library::list_dir(list);
    let lgen = srv.start_listing(dir);
    srv.lib.list = Some(list);
    critical_section::with(|cs| {
        let mut w = media::BROWSE.borrow(cs).borrow_mut();
        w.listing = Listing { dir, count: 0, sorted: true, complete: false };
        w.lgen = lgen;
        w.first = 0;
        w.n = 0;
    });
    if let Some(Some(s)) = state() {
        s.first = 0;
        s.desk.show(shown(list), 0, WINDOW);
    }
}

fn shown(list: LibList) -> Show {
    match list {
        LibList::Playlist(id) => Show::List(id),
        _ => Show::Found,
    }
}

/// The window from near row `first` on.
pub fn window(first: u32) {
    if let Some(Some(s)) = state() {
        s.first = first.saturating_sub(WINDOW / 4);
        critical_section::with(|cs| {
            let mut w = media::BROWSE.borrow(cs).borrow_mut();
            w.first = s.first;
            w.n = 0;
        });
        s.desk.want(s.first);
    }
}

/// Go to folder: a folder whose own entry the screen does not know.
pub fn find(dir: orpheus_apps::browse::DirId, filter: orpheus_apps::services::BrowseFilter) {
    if let Some(Some(s)) = state() {
        s.place = Some((dir, filter));
        s.desk.find(dir.0);
    }
}

/// Go to folder, found: `f` is the folder's entry. `None` if another
/// listing was asked for meanwhile ([`hide`]).
pub fn placed(f: FileRef) -> Option<media::Req> {
    let Some(Some(s)) = state() else { return None };
    let (dir, filter) = s.place.take()?;
    Some(media::Req::Browse { dir, entry: Some(f), filter })
}

/// Delete a file (its question was answered).
pub fn delete(f: FileRef) {
    act(From::File(loc(f)), To::Bin);
}

fn act(from: From, to: To) {
    if let Some(Some(s)) = state()
        && !s.desk.act(from, to)
    {
        s.tell = playlist_event::FAILED as u8;
    }
}

impl State {
    /// What the desk takes for `p`; the library's lists and the queue are
    /// handed over row by row ([`fed`]).
    fn from(&mut self, p: Pick) -> From {
        match p {
            Pick::File(f) => From::File(loc(f)),
            Pick::Folder(f) => From::Folder(loc(f)),
            Pick::List(LibList::Playlist(id)) => From::List(id),
            Pick::Row(LibList::Playlist(id), r) => From::Row(id, r),
            _ => {
                self.source = p;
                self.row = 0;
                From::Driver(0)
            }
        }
    }
}

/// Serve [`media::Req::Lists`]. One action at a time (they share the
/// driver's place): another one meanwhile is refused, and the UI says so.
pub fn ask(vol: &Vol, a: Ask) {
    if let Ask::Test(on) = a {
        TEST.store(on, Ordering::Relaxed);
        mounted(vol);
        return;
    }
    let Some(Some(s)) = state() else { return };
    let (from, to) = match a {
        Ask::Hold(p) => {
            s.held = Some(p);
            return;
        }
        Ask::Open(f) => {
            s.desk.opened(loc(f));
            return;
        }
        Ask::Test(_) | Ask::Folder(_) => return,
        #[cfg(feature = "names")]
        Ask::Look | Ask::Name if s.desk.acting() => {
            names::done();
            s.tell = playlist_event::NAME_FAILED as u8;
            return;
        }
        #[cfg(feature = "names")]
        Ask::Look | Ask::Name => match names::action(s, matches!(a, Ask::Name)) {
            Some(x) => x,
            None => {
                names::done();
                s.tell = playlist_event::NAME_FAILED as u8;
                return;
            }
        },
        _ if s.desk.acting() => {
            s.tell = playlist_event::FAILED as u8;
            return;
        }
        Ask::Enqueue { pick, next } => {
            s.next = next;
            s.at = None;
            (s.from(pick), To::Queue)
        }
        Ask::AddTo(list) => {
            let Some(p) = s.held.take() else { return };
            (s.from(p), To::List(list))
        }
        Ask::Unlist { list, row } => (From::Row(list, row), To::Out),
    };
    act(from, to);
}

/// Something to do now.
#[must_use]
pub fn busy() -> bool {
    match state() {
        Some(Some(s)) => {
            s.tell != 0
                || s.gone.is_some()
                || if s.track.is_some() { !media::PLAY.is_full() } else { s.desk.busy() }
        }
        _ => false,
    }
}

/// The next step's chore kind after `media::JOB_LISTS`: a read, a write,
/// a folder made or a name changed.
#[must_use]
pub fn kind() -> usize {
    match state() {
        Some(Some(s)) if s.gone.is_some() => 1,
        Some(Some(s)) if s.desk.alone() => 2,
        Some(Some(s)) => usize::from(s.desk.writes()),
        _ => 0,
    }
}

/// The browse window as the desk's shelf.
struct Rows {
    first: u32,
    tracks: bool,
}

impl Rows {
    fn at(&self, i: u32) -> Option<usize> {
        i.checked_sub(self.first).filter(|n| *n < WINDOW).map(|n| n as usize)
    }
}

impl Shelf for Rows {
    fn list(&mut self, count: u32, whole: bool) {
        critical_section::with(|cs| {
            let mut w = media::BROWSE.borrow(cs).borrow_mut();
            w.listing.count = count;
            w.listing.complete = whole;
        });
    }
    fn row(&mut self, i: u32, id: u32, name: &str, seconds: u32) {
        let Some(n) = self.at(i) else { return };
        let row = media::Row {
            name: media::Name::new(name),
            kind: if self.tracks { EntryKind::Audio } else { EntryKind::Playlist },
            size: u64::from(seconds) * 1000,
            file: FileRef { dir: if self.tracks { library::TRACK } else { library::PLAYLIST }, index: id },
            ..media::Row::EMPTY
        };
        critical_section::with(|cs| {
            let mut w = media::BROWSE.borrow(cs).borrow_mut();
            if let Some(r) = w.rows.get_mut(n) {
                *r = row;
            }
            w.first = self.first;
            w.n = n as u32 + 1;
        });
    }
    fn missing(&mut self, i: u32) {
        let Some(n) = self.at(i) else { return };
        critical_section::with(|cs| {
            if let Some(r) = media::BROWSE.borrow(cs).borrow_mut().rows.get_mut(n) {
                r.file.dir = library::MISSING;
            }
        });
    }
    #[cfg(feature = "names")]
    fn name(&mut self, path: &mut orpheus_playlist::Path) -> bool {
        names::typed(path)
    }
}

/// One step of the desk in a frame of its own (as the library's sessions:
/// neither its future nor its buffers are in the card task's).
#[inline(never)]
fn step_now(vol: &mut Vol, cx: &mut Context<'_>, s: &mut State, w: &mut Work, tracks: bool) -> Did {
    let mut e = DirEntry::new();
    let mut rows = Rows { first: s.first, tracks };
    let cfg = config();
    SINCE.store(crate::audio::now32(), Ordering::Relaxed);
    let did = s.desk.step(vol, cx.waker(), &mut e, w, &cfg, &mut rows);
    if let Did::Track(l) = did {
        NAME.store(name_at(vol, cx, l, &mut e), Ordering::Relaxed);
    }
    #[cfg(feature = "names")]
    if let Did::Done(Outcome::Renamed { folder: false, .. }) = did {
        // (The desk has just been at the new entry.)
        crate::audio::file_moved(vol.moved(&e));
    }
    did
}

/// What the file at `l` is called ([`Item::name`]). The desk has just been at
/// its entry: it is in the cache. A frame of its own: [`step_now`]'s is under
/// the desk's deepest chain.
#[inline(never)]
fn name_at(vol: &mut Vol, cx: &mut Context<'_>, l: Locator, e: &mut DirEntry) -> u16 {
    if spin(cx, vol.open_locator(l, e)).is_ok() {
        Item::name(orpheus_player::name_hash(e.name()))
    } else {
        Item::UNNAMED
    }
}

/// What the track the desk gave last is called ([`Item::name`]); it
/// gives the next one when that one is in the queue.
static NAME: AtomicU16 = AtomicU16::new(Item::UNNAMED);

/// The track the desk gave last, for the queue.
fn item(l: Locator) -> Item {
    Item { name: NAME.load(Ordering::Relaxed), ..Item::unnamed(l) }
}

/// Where the track `q` is; nowhere if its entry is another file's by now
/// (the desk passes over it).
#[inline(never)]
fn still(vol: &mut Vol, cx: &mut Context<'_>, q: Item) -> Locator {
    let mut e = DirEntry::new();
    let there = spin(cx, orpheus_player::card::open_item(vol, q, &mut e)).is_ok();
    Locator { index: if there { q.index } else { u32::MAX }, ..q.locator() }
}

/// [`Work`] in lent memory.
fn work(mem: &mut [u8]) -> Option<&mut Work> {
    let off = mem.as_ptr().align_offset(core::mem::align_of::<Work>());
    let m = mem.get_mut(off..)?.get_mut(..core::mem::size_of::<Work>())?;
    m.fill(0);
    // SAFETY: aligned and long enough; `Work` is bytes and lengths, for
    // which zeros are what `Work::new` writes.
    Some(unsafe { &mut *m.as_mut_ptr().cast::<Work>() })
}

/// The next track of `From::Driver`: row `row` of a library list, or of the
/// play queue in play order.
async fn fed(vol: &mut Vol, srv: &Server, p: Pick, row: u32) -> Option<Locator> {
    let (list, row) = match p {
        Pick::Row(l, r) if row == 0 => (l, r),
        Pick::List(l) => (l, row),
        Pick::Queue => {
            let q = srv.queued(row)?;
            return Some(poll_fn(|cx| Poll::Ready(still(vol, cx, q))).await);
        }
        _ => return None,
    };
    let lib = srv.lib.lib.as_ref()?;
    let mut got = None;
    library::with_lib(vol, lib, |io| {
        let _ = lib.queue(&mut io.store(), List::from(list), row, 1, |t| {
            got = Some(Item::from(t));
            false
        });
    })
    .await;
    let q = got?;
    Some(poll_fn(|cx| Poll::Ready(still(vol, cx, q))).await)
}

/// One step; what it came to if the caller asked for it (`mine`: a list
/// that is about to play, [`queue`]), else dealt with here.
async fn step_as(vol: &mut Vol, srv: &mut Server, mem: &mut [u8], mine: bool) -> Did {
    let Some(Some(s)) = state() else { return Did::Idle };
    let Some(w) = work(mem) else { return Did::Idle };
    if s.tell != 0 {
        if media::ready(media::tag::LISTS | u16::from(s.tell)) {
            s.tell = 0;
        }
        return Did::More;
    }
    if let Some((l, hash)) = s.gone.take() {
        poll_fn(|cx| {
            journal(vol, cx, l, hash);
            Poll::Ready(())
        })
        .await;
        return Did::More;
    }
    if let Some(l) = s.track.take() {
        enqueue(srv, s, l);
        return Did::More;
    }
    let tracks = matches!(srv.lib.list, Some(LibList::Playlist(_)));
    let did = poll_fn(|cx| Poll::Ready(step_now(vol, cx, s, w, tracks))).await;
    match did {
        Did::Track(_) | Did::Done(Outcome::Taken { .. }) if mine => {}
        Did::Rows => {
            media::ready(media::tag::LIBRARY);
        }
        Did::Track(l) => enqueue(srv, s, l),
        Did::Feed(_) => {
            let t = fed(vol, srv, s.source, s.row).await;
            s.row += 1;
            s.desk.feed(t);
        }
        Did::Place(r) => {
            // A request of its own, not a listing made from here (the
            // card task's deepest chain): `placed`.
            let l = r.ok().flatten().map(|l| FileRef { dir: l.dir, index: l.index });
            match (s.place, l) {
                (Some((dir, _)), Some(f)) if !media::try_request(media::Req::Lists(Ask::Folder(f))) => {
                    s.desk.find(dir.0);
                }
                (Some(_), None) => {
                    s.place = None;
                    srv.no_folder();
                }
                _ => {}
            }
        }
        Did::Done(o) => {
            s.tell = match o {
                #[cfg(feature = "names")]
                o if names::list_named() => names::listed(o),
                Outcome::Taken { .. } => 0,
                Outcome::Added { list: desk::FAVOURITES, .. } => playlist_event::FAVOURITE,
                Outcome::Added { .. } => playlist_event::ADDED,
                Outcome::Already => playlist_event::ALREADY,
                Outcome::Removed => playlist_event::REMOVED,
                Outcome::Deleted(l) => {
                    let hash = orpheus_player::name_hash(w.b.name());
                    s.gone = Some((l, hash));
                    srv.file_gone(l, hash);
                    playlist_event::DELETED
                }
                Outcome::Nothing => playlist_event::NOTHING,
                Outcome::Failed => playlist_event::FAILED,
                #[cfg(feature = "names")]
                o => names::answered(srv, s, w, vol.serial(), o),
                #[cfg(not(feature = "names"))]
                _ => playlist_event::FAILED,
            } as u8;
        }
        Did::Idle | Did::More => {}
    }
    did
}

/// A track into the play queue, after those before it.
fn enqueue(srv: &Server, s: &mut State, l: Locator) {
    if srv.qlen as usize + media::PLAY.len() >= QUEUE {
        s.desk.full();
        return;
    }
    let e = if s.next {
        // After the track that plays when the first one arrives; the player
        // may move on meanwhile (`queue::edit` keeps it after the current).
        let at = s.at.map_or_else(|| srv.current_pos() + 1, |p| p + 1);
        s.at = Some(at);
        Edit::Insert(at, item(l))
    } else {
        Edit::Add(item(l))
    };
    if !media::play(PlayReq::Edit(e)) {
        s.track = Some(l);
        s.at = s.at.and_then(|p| p.checked_sub(1)).filter(|p| *p > srv.current_pos());
    }
}

/// One step of what waits (`Server::step`).
pub async fn step(vol: &mut Vol, srv: &mut Server, mem: &mut [u8]) {
    step_as(vol, srv, mem, false).await;
}

/// A playlist as the play queue (`PlayReq::PlayLib`, nothing playing): up
/// to [`QUEUE`] entries around row `start`. The item to start with, and
/// where in it (a track of a CUE sheet).
pub async fn queue(
    vol: &mut Vol,
    srv: &mut Server,
    mem: &mut [u8],
    id: u32,
    start: Option<u32>,
) -> Option<(u32, Option<u32>)> {
    // What was asked for before is finished first.
    finish(vol, srv, mem, false).await;
    act(From::Around(id, start.unwrap_or(0)), To::Queue);
    let mut n = 0usize;
    loop {
        let t0 = crate::audio::now32();
        match step_as(vol, srv, mem, true).await {
            Did::Track(l) => match srv.queue.get_mut(n) {
                Some(q) => {
                    *q = item(l);
                    n += 1;
                }
                None => {
                    if let Some(Some(s)) = state() {
                        s.desk.full();
                    }
                }
            },
            Did::Done(Outcome::Taken { at, start_ms, .. }) if n > 0 => {
                srv.set_queue_len(vol.serial(), n as u32);
                return Some((at, start_ms));
            }
            Did::Done(_) | Did::Idle => return None,
            _ => {}
        }
        rest(crate::audio::now32().wrapping_sub(t0)).await;
    }
}

/// Thread mode (the screen, USB) gets its turns after a step of `took_us`.
async fn rest(took_us: u32) {
    let notice = matches!(state(), Some(Some(s)) if s.tell != 0);
    // WAITS: rest (10 ms while the UI has a notice to take)
    embassy_time::Timer::after_micros(desk::pause_us(notice, took_us).into()).await;
}

/// Finish what is being changed on the card (before the card or the power
/// goes, before a list plays). `free`: a deleted file's space too, in the
/// same time; not at power-off, which waits for nobody's space.
pub async fn finish(vol: &mut Vol, srv: &mut Server, mem: &mut [u8], free: bool) {
    let t0 = crate::audio::now32();
    while matches!(state(), Some(Some(s)) if s.desk.acting() || s.gone.is_some() || free && s.desk.freeing())
        && crate::audio::now32().wrapping_sub(t0) < FINISH_US
    {
        if media::PLAY.is_full() {
            // The queue is about to be replaced or stopped.
            let _ = media::PLAY.try_receive();
        }
        step(vol, srv, mem).await;
        rest(0).await;
    }
}

/// The library's journal (04 §6.4): the file is gone before any rescan.
#[inline(never)]
fn journal(vol: &mut Vol, cx: &mut Context<'_>, l: Locator, hash: u32) {
    use orpheus_library::journal;
    let mut b = [0u8; journal::FIXED];
    let n = journal::Row::remove(l, hash).encode(&mut b);
    if let Ok(mut j) = spin(cx, vol.open_append(journal::PATH)) {
        let _ = spin(cx, vol.write(&mut j, &b[..n]));
        let _ = spin(cx, vol.close(j));
    }
}

/// Names typed on the player (TXT-1): the one that is being typed, in turn
/// the UI's and the card task's.
#[cfg(feature = "names")]
pub mod names {
    use core::cell::UnsafeCell;
    use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};

    use orpheus_apps::browse::{FileRef, is_audio_name};
    use orpheus_apps::names::{NameState, NameWhat, Naming};
    use orpheus_apps::services::playlist_event as ev;
    use orpheus_fs::Locator;
    use orpheus_player::TrackRef;
    use orpheus_playlist::Path;
    use orpheus_playlist::desk::{From, NEW as NEW_LIST, Outcome, To, Work};
    use orpheus_playlist::names::Why;

    use super::{Ask, State, loc};
    use crate::media::{self, Server};

    struct Shared(UnsafeCell<Naming>);
    // SAFETY: `TURN` says whose it is; see there.
    unsafe impl Sync for Shared {}
    static NAMING: Shared = Shared(UnsafeCell::new(Naming::NEW));

    /// Whose [`NAMING`] is. The UI gives it away with a request (`READ`: both
    /// read; `WRITE`: the card task's alone) and takes it back with the
    /// answer's event; the card task is through with it from `BACK` on.
    static TURN: AtomicU8 = AtomicU8::new(UI);
    const UI: u8 = 0;
    const READ: u8 = 1;
    const WRITE: u8 = 2;
    const BACK: u8 = 3;

    /// The new entry of what was named.
    static NEW: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

    /// (In flash.)
    static NOTHING: Naming = Naming::NEW;

    // ------------------------------------------------------------- the UI

    pub fn naming() -> &'static Naming {
        if TURN.load(Ordering::Acquire) == WRITE {
            return &NOTHING;
        }
        // SAFETY: the UI task calls this and keeps the reference for one
        // event or frame, in which it calls nothing that gives the turn
        // away. Only it writes at `UI`, the card task only at `WRITE`.
        unsafe { &*NAMING.0.get() }
    }

    pub fn naming_mut() -> Option<&'static mut Naming> {
        // SAFETY: the UI's turn: the card task does not look at it, and the
        // UI task holds one reference at a time (`Fw` lends it).
        (TURN.load(Ordering::Acquire) == UI).then(|| unsafe { &mut *NAMING.0.get() })
    }

    fn ask(turn: u8, a: Ask, state: NameState) -> bool {
        TURN.store(turn, Ordering::Release);
        if media::try_request(media::Req::Lists(a)) {
            return true;
        }
        TURN.store(UI, Ordering::Release);
        if let Some(n) = naming_mut() {
            n.state = state;
        }
        false
    }

    #[inline(never)]
    pub fn begin(what: NameWhat, at: FileRef) -> bool {
        let Some(n) = naming_mut() else { return false };
        n.begin(what, at);
        if what == NameWhat::NewList {
            return true;
        }
        ask(WRITE, Ask::Look, NameState::Idle)
    }

    pub fn go() -> bool {
        let Some(n) = naming_mut() else { return false };
        n.state = NameState::Busy;
        ask(READ, Ask::Name, NameState::Typing)
    }

    /// The UI hears of `playlist_event` `value`; `false`: not a name's, or
    /// one that was answered before.
    #[inline(never)]
    pub fn heard(value: u32) -> bool {
        if TURN.load(Ordering::Acquire) != BACK {
            return false;
        }
        TURN.store(UI, Ordering::Release);
        let Some(n) = naming_mut() else { return false };
        n.state = match value {
            ev::RENAMED | ev::FOLDER_MADE | ev::ADDED => NameState::Done,
            ev::NAME_READY | ev::NAME_EXISTS => NameState::Typing,
            ev::NAME_FAILED if n.state == NameState::Busy => NameState::Typing,
            _ => NameState::Idle,
        };
        n.new = FileRef { dir: NEW[0].load(Ordering::Relaxed), index: NEW[1].load(Ordering::Relaxed) };
        true
    }

    // ------------------------------------------------------ the card task

    /// The card task is through with it; the event follows.
    pub(super) fn done() {
        TURN.store(BACK, Ordering::Release);
    }

    /// The card was mounted again: `true` if the UI waits for an answer.
    pub(super) fn lost() -> bool {
        let waits = TURN.load(Ordering::Acquire) != UI;
        if waits {
            done();
        }
        waits
    }

    /// What the desk does for [`Ask::Look`] or [`Ask::Name`].
    /// `None`: nothing was given for the new list.
    pub(super) fn action(s: &mut State, go: bool) -> Option<(From, To)> {
        let n = naming_read();
        let (what, at) = n.map_or((NameWhat::File, FileRef { dir: 0, index: 0 }), |n| (n.what, n.at));
        Some(match (what, go) {
            (NameWhat::NewList, _) => {
                let p = s.held?;
                (s.from(p), To::List(NEW_LIST))
            }
            (NameWhat::List, false) => (From::List(at.index), To::Look),
            (NameWhat::List, true) => (From::List(at.index), To::Rename),
            (NameWhat::NewFolder, false) => (From::In(at.dir), To::Look),
            (NameWhat::NewFolder, true) => (From::In(at.dir), To::Make),
            (_, false) => (From::File(loc(at)), To::Look),
            (_, true) => (From::File(loc(at)), To::Rename),
        })
    }

    /// A new list is being made under the name typed.
    pub(super) fn list_named() -> bool {
        naming_read().is_some_and(|n| n.what == NameWhat::NewList)
    }

    /// The desk is finished with it: the event for the UI.
    pub(super) fn listed(o: Outcome) -> u32 {
        done();
        match o {
            Outcome::Added { .. } => ev::ADDED,
            Outcome::Nothing => ev::NOTHING,
            Outcome::Exists => ev::NAME_EXISTS,
            _ => ev::NAME_FAILED,
        }
    }

    fn naming_read() -> Option<&'static Naming> {
        // SAFETY: the UI does not write it in these turns, and nor does the
        // card task while it has this reference.
        matches!(TURN.load(Ordering::Acquire), READ | WRITE).then(|| unsafe { &*NAMING.0.get() })
    }

    /// The name typed, behind the folder in `path`.
    pub(super) fn typed(path: &mut Path) -> bool {
        naming_read().is_some_and(|n| !n.text().is_empty() && path.push(n.text()) && path.push_str(n.ext()))
    }

    /// The desk is finished with a name: the event for the UI.
    #[inline(never)]
    pub(super) fn answered(srv: &mut Server, s: &mut State, w: &Work, serial: u32, o: Outcome) -> u32 {
        let event = match o {
            Outcome::Look(None) => {
                if TURN.load(Ordering::Acquire) != WRITE {
                    return 0;
                }
                // SAFETY: the card task's turn, and its only reference.
                let n = unsafe { &mut *NAMING.0.get() };
                let name = w.b.name();
                if n.what == NameWhat::NewFolder || n.old(name) {
                    let songs = n.what == NameWhat::Folder || n.what == NameWhat::File && is_audio_name(name);
                    n.listed = songs && s.desk.may_be_listed();
                    ev::NAME_READY
                } else {
                    ev::NAME_LONG
                }
            }
            Outcome::Look(Some(Why::Book)) => ev::NAME_BOOK,
            Outcome::Look(Some(Why::ByName)) => ev::NAME_FOLDER,
            Outcome::Renamed { from, to, folder } => {
                if !folder {
                    let old = TrackRef::new(serial, from, w.b.name());
                    srv.file_renamed(old, TrackRef::new(serial, to, w.a.name()));
                    s.gone = Some((from, old.name_hash));
                }
                // The library finds it under its new name when idle.
                crate::library::rebuild(srv);
                new(to);
                ev::RENAMED
            }
            Outcome::Made(l) => {
                new(l);
                ev::FOLDER_MADE
            }
            Outcome::Exists => ev::NAME_EXISTS,
            _ => ev::NAME_FAILED,
        };
        done();
        event
    }

    fn new(l: Locator) {
        NEW[0].store(l.dir, Ordering::Relaxed);
        NEW[1].store(l.index, Ordering::Relaxed);
    }
}
