//! The card work of the playlist screens, one bounded piece per call: the
//! lists found, a list opened and its rows resolved, tracks taken to the
//! play queue or into a list, a new list, a removal, the way to a folder,
//! a file deleted. The simulator and the firmware drive the same [`Desk`];
//! while music plays the firmware calls it as one of its chores
//! (`orpheus_audio::chore`), and [`Config::left`] ends a piece at the
//! chore's budget. Nothing here needs a library.
//!
//! The state is small (`size_of::<Desk>()` below [`STATE_MAX`]: the
//! firmware keeps it in a corner of the decoder's arena no decoder uses);
//! text and paths live in [`Work`], lent for one call, and are read again
//! from the card's sector cache in the next.
//!
//! **Lists** have numbers: [`FAVOURITES`], [`OPENED`] (the file Files
//! opened), and [`FOUND_FROM`] on for the lists found on the card, which
//! keep their number while the card stays in the player.

use core::cmp::Ordering;
use core::task::Waker;

use orpheus_fs::{BlockDevice, DirEntry, Error, File, Locator, OpenMode, PathWalk, Removal, Volume};
use orpheus_meta::text::{CodePage, Text};

use crate::card::Card;
use crate::edit::{self, Piece, Record};
use crate::names::{self, Why};
use crate::path::{Path, relative, resolve};
use crate::scan::{Entry, Format, Marks, Scan, WINDOW, label, text};
use crate::tree::{DEPTH, Tree, Visit, spell};

/// The player's own list; made with its first entry.
pub const FAVOURITES: u32 = 0;
/// The list opened from Files.
pub const OPENED: u32 = 1;
/// The lists found on the card.
pub const FOUND_FROM: u32 = 2;
/// Lists found at most; Files opens the rest.
pub const FOUND: usize = 64;
/// As a target: a list to be made.
pub const NEW: u32 = 0xFF_FFFF;
/// Actions waiting at most.
pub const ACTS: usize = 3;
/// The state stays below this.
pub const STATE_MAX: usize = 2240;

/// How long (µs) whoever runs the steps sleeps while a notice waits for the
/// UI: no step does anything until the UI has run. On the player the steps'
/// executor preempts it, and short wake-ups can starve it
/// (docs/plan/02-architecture.md §3.2 item 7).
pub const NOTICE_US: u64 = 10_000;
const _: () = assert!(core::mem::size_of::<Desk>() <= STATE_MAX);
/// [`Work`] fits the 2 KiB the firmware keeps free beside a decoder.
const _: () = assert!(core::mem::size_of::<Work>() < 2048 && core::mem::align_of::<Work>() <= 2);

/// Entry sets of a folder per card operation (at most three sector reads
/// on exFAT, six on FAT32).
const SETS: u32 = 16;
/// Entries written between two flushes.
const BATCH: u32 = 16;
/// `From::Around`: rows before the one asked for that come along, the
/// queue's length, and how many rows are tried to fill it (missing entries
/// are passed over, each a look into its folder).
const BEFORE: u32 = 128;
const QUEUE: u32 = 256;
const TRIED: u32 = 1024;

/// What the player is told once; constant while it runs.
#[derive(Clone, Copy)]
pub struct Config {
    /// Folder of the player's lists (absolute, no slash at the end).
    pub home: &'static str,
    /// File name of the Favourites in it.
    pub favourites: &'static str,
    /// New lists are called this and a number.
    pub new_name: &'static str,
    /// The volume's write prefix outside this module.
    pub guard: Option<&'static str>,
    /// Lists outside `home` may be changed and files deleted (not in an
    /// automated test: CLAUDE.md rule 5).
    pub free: bool,
    /// For text that is not UTF-8.
    pub code_page: CodePage,
    /// A name the player can play.
    pub audio: fn(&str) -> bool,
    /// The order of names.
    pub order: fn(&str, &str) -> Ordering,
    /// The piece may start another card operation.
    pub left: fn() -> bool,
}

/// Memory for one call.
#[derive(Debug, Clone)]
pub struct Work {
    win: [u8; WINDOW],
    /// A folder's path; after [`Outcome::Renamed`] and [`Outcome::Made`] the
    /// new one.
    pub a: Path,
    /// A track's path; after [`Outcome::Deleted`] what was deleted, after
    /// [`Outcome::Renamed`] the old path, after [`Outcome::Look`] the path.
    pub b: Path,
}

impl Default for Work {
    fn default() -> Self {
        Self::new()
    }
}

impl Work {
    #[must_use]
    pub const fn new() -> Self {
        Self { win: [0; WINDOW], a: Path::new(), b: Path::new() }
    }
}

/// What the screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    /// The lists found.
    Found,
    /// The entries of a list.
    List(u32),
}

/// Where tracks come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    /// (Any entry for [`To::Look`] and [`To::Rename`], a folder too.)
    File(Locator),
    /// The folder with this first cluster, 0 the root ([`To::Make`]).
    In(u32),
    /// A folder's files, in the order they are stored; its own entry.
    Folder(Locator),
    /// A list, from the top; for [`To::Look`] and [`To::Rename`] its file.
    List(u32),
    /// One entry of a list.
    Row(u32, u32),
    /// Up to 256 entries around this one ([`Outcome::Taken`] says which
    /// track it became).
    Around(u32, u32),
    /// The driver hands them over ([`Did::Feed`]): the library's lists,
    /// the play queue.
    Driver(u32),
}

/// Where they go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum To {
    /// To the driver, one [`Did::Track`] each, for the queue.
    Queue,
    /// Into a list ([`NEW`]: one that is made).
    /// The name [`Shelf::name`] gives a new one may be taken:
    /// [`Outcome::Exists`].
    List(u32),
    /// Off the list `From::Row` is of.
    Out,
    /// Off the card (`From::File`).
    Bin,
    /// Nowhere: whether its name may change ([`Outcome::Look`]), or for a
    /// `From::In` whether a folder may be made there.
    Look,
    /// The name [`Shelf::name`] gives, in the same folder.
    Rename,
    /// A new folder of the name [`Shelf::name`] gives (`From::In`).
    Make,
}

/// How an action ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// To the queue: how many, which was asked for (`From::Around`), and
    /// where in it to start (a track of a CUE; `None`: its file is taken
    /// as any other).
    Taken {
        n: u32,
        at: u32,
        start_ms: Option<u32>,
    },
    /// Into the list `list`: how many.
    Added {
        list: u32,
        n: u32,
    },
    /// It was in the Favourites already.
    Already,
    Removed,
    Deleted(Locator),
    /// Its path is in `Work::b`; why its name stays.
    Look(Option<Why>),
    /// Where it was and where it is (its entry is a new one), and whether it
    /// is a folder.
    Renamed {
        from: Locator,
        to: Locator,
        folder: bool,
    },
    Made(Locator),
    /// The name is taken: nothing was done.
    Exists,
    /// [`To::Look`], [`To::Rename`], [`To::Make`]: as [`Outcome::Failed`].
    NotNamed,
    /// Nothing the player can play.
    Nothing,
    /// The card would not (full, read-only, not allowed).
    Failed,
}

/// What a call came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Did {
    /// Nothing to do.
    Idle,
    More,
    /// The rows shown changed ([`Shelf`] has them).
    Rows,
    /// A track for the queue; `false` to [`Desk::full`] ends the action.
    Track(Locator),
    /// The next track of `From::Driver`: answer with [`Desk::feed`].
    Feed(u32),
    /// The folder looked for: its own entry (`None`: the root), or it is
    /// not on the card.
    Place(Result<Option<Locator>, ()>),
    Done(Outcome),
}

/// The rows of the screen.
pub trait Shelf {
    /// The list on show has `count` rows; `whole`: that is final.
    fn list(&mut self, count: u32, whole: bool);
    /// Row `i`: its number for [`Show::List`] (a found list) or `i` (an
    /// entry), its name, its length.
    fn row(&mut self, i: u32, id: u32, name: &str, seconds: u32);
    /// Entry `i` names no track of the card.
    fn missing(&mut self, i: u32);
    /// [`To::Rename`], [`To::Make`] and a list that is made: the new name
    /// goes behind the folder in `path`; `false`: it does not fit, or there
    /// is none (the list gets a number).
    fn name(&mut self, path: &mut Path) -> bool {
        let _ = path;
        false
    }
}

/// How a folder is reached.
#[derive(Debug, Clone, Copy)]
struct Way {
    /// First cluster; `u32::MAX`: not known yet.
    dir: u32,
    /// `Config::home`, which the tree walk may not enter.
    home: bool,
    depth: u8,
    chain: [Locator; DEPTH],
}

const NOWHERE: Locator = Locator { dir: 0, index: 0 };
const UNKNOWN: u32 = u32::MAX;
/// [`Way::depth`] of a folder that no way leads to (too deep).
const NO_WAY: u8 = u8::MAX;

impl Way {
    const NONE: Way = Way { dir: UNKNOWN, home: false, depth: 0, chain: [NOWHERE; DEPTH] };

    fn chain(&self) -> &[Locator] {
        self.chain.get(..usize::from(self.depth)).unwrap_or(&[])
    }

    fn path<D: BlockDevice>(&self, cx: &mut Cx<'_, '_, D>, b: bool) -> Result<bool, Error<D::Error>> {
        let out = if b { &mut cx.w.b } else { &mut cx.w.a };
        if self.home {
            out.clear();
            return Ok(out.push_str(cx.cfg.home));
        }
        spell(&mut cx.vol, self.chain(), cx.e, out)
    }
}

/// An open list.
#[derive(Debug, Clone)]
struct List {
    /// Its number; `UNKNOWN`: none is open.
    id: u32,
    fmt: Format,
    file: Option<File>,
    /// The folder its paths start from.
    way: Way,
    /// Counting the entries; `None`: done.
    count: Option<Scan>,
    marks: Marks,
}

/// Entries of the open list, resolved one after the other.
#[derive(Debug, Clone, Copy)]
struct Rows {
    scan: Scan,
    skip: u32,
    row: u32,
    end: u32,
    entry: Entry,
    /// `entry` is being looked for.
    have: bool,
    walk: PathWalk,
}

enum RowStep {
    More,
    /// An entry and its file; the path is in `Work::b`.
    Row(u32, Option<Locator>),
    End,
}

#[derive(Debug, Clone, Copy)]
struct Act {
    from: From,
    to: To,
}

/// Where the action in progress is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Start,
    /// The target list is opened, its folder found.
    Target,
    /// The Favourites are looked through for the one track.
    Twice,
    Tracks,
    /// The same, the first track's path known: for a new list the next
    /// piece makes the home folder if there is none.
    Known,
    End,
}

/// The state (see the module text).
#[derive(Debug, Clone)]
pub struct Desk {
    found: [Locator; FOUND],
    /// Slots of `found` by name.
    order: [u8; FOUND],
    n: u8,
    slots: u8,
    /// The card was searched for lists.
    looked: bool,
    /// The search in `tree` is under way.
    looking: bool,
    /// First cluster of the home folder, once known (`UNKNOWN`: not looked;
    /// 0: there is none).
    home: u32,
    /// The file `OPENED` is.
    opened: Locator,
    tree: Tree,
    /// `tree` is on the way to this folder.
    goal: u32,
    list: List,
    /// What is shown, from where, and up to where rows were given.
    show: Option<Show>,
    first: u32,
    size: u32,
    named: u32,
    rows: Rows,
    /// `rows` belongs to what is shown (else to the action).
    checking: bool,
    /// A folder to find for the file browser.
    place: Option<u32>,
    acts: [Option<Act>; ACTS],
    phase: Phase,
    done: u32,
    at: u32,
    start_ms: Option<u32>,
    /// The last track taken.
    last: Locator,
    fed: Fed,
    full: bool,
    target: Option<File>,
    into: Way,
    source: Way,
    twice: Scan,
    /// The list this action made.
    made: Locator,
    dir: Option<orpheus_fs::DirCursor>,
    failed: bool,
    /// A deleted file's clusters are still being freed (`START`: none are).
    freeing: Removal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fed {
    Nothing,
    Track(Locator),
    End,
}

/// Everything a call works with.
struct Cx<'a, 'c, D: BlockDevice> {
    vol: Card<'a, 'c, 'a, D>,
    e: &'a mut DirEntry,
    w: &'a mut Work,
    cfg: &'a Config,
}

const IDLE_ROWS: Rows = Rows {
    scan: Scan::START,
    skip: 0,
    row: 0,
    end: 0,
    entry: Entry::NONE,
    have: false,
    walk: PathWalk::START,
};

impl Rows {
    /// The entries `row..end` of an open, counted list.
    fn of(l: &List, row: u32, end: u32) -> Self {
        let (scan, skip) = l.marks.seek(l.fmt, row);
        Self { scan, skip, row, end: end.min(l.marks.count()), ..IDLE_ROWS }
    }

    /// The next entry, unresolved.
    fn entry<D: BlockDevice>(
        &mut self,
        l: &mut List,
        cx: &mut Cx<'_, '_, D>,
    ) -> Result<Option<Entry>, Error<D::Error>> {
        let Some(f) = l.file.as_mut().filter(|_| self.row < self.end) else { return Ok(None) };
        loop {
            let skip = &mut self.skip;
            let r = edit::piece(&mut cx.vol, f, &mut self.scan, &mut cx.w.win, |_| {
                *skip == 0 || {
                    *skip -= 1;
                    false
                }
            })?;
            match r {
                Piece::Entry(e) => return Ok(Some(e)),
                // At most `Marks`' stride of entries: a few windows.
                Piece::More => {}
                Piece::End => {
                    self.end = self.row;
                    return Ok(None);
                }
            }
        }
    }

    /// The next entry and the file it names, in stretches.
    fn next<D: BlockDevice>(
        &mut self,
        l: &mut List,
        cx: &mut Cx<'_, '_, D>,
    ) -> Result<RowStep, Error<D::Error>> {
        if !self.have {
            let Some(e) = self.entry(l, cx)? else { return Ok(RowStep::End) };
            (self.entry, self.have, self.walk) = (e, true, PathWalk::START);
        }
        let row = self.row;
        let r = self.find(l, cx)?;
        if let RowStep::Row(..) = r {
            self.have = false;
            self.row = row + 1;
        }
        Ok(r)
    }

    fn find<D: BlockDevice>(
        &mut self,
        l: &mut List,
        cx: &mut Cx<'_, '_, D>,
    ) -> Result<RowStep, Error<D::Error>> {
        let no = RowStep::Row(self.row, None);
        if self.entry.clipped || !l.way.path(cx, false)? {
            return Ok(no);
        }
        let Some(f) = l.file.as_mut() else { return Ok(no) };
        let raw = edit::bytes(&mut cx.vol, f, self.entry.path, &mut cx.w.win)?;
        if resolve(cx.w.a.as_str(), raw, cx.cfg.code_page, &mut cx.w.b).is_err()
            || !(cx.cfg.audio)(cx.w.b.name())
        {
            return Ok(no);
        }
        loop {
            match cx.vol.walk_step(&mut self.walk, cx.w.b.as_str(), SETS) {
                Ok(Some(l)) => return Ok(RowStep::Row(self.row, Some(l))),
                Ok(None) if (cx.cfg.left)() => {}
                Ok(None) => return Ok(RowStep::More),
                Err(e @ Error::Io(_)) => return Err(e),
                Err(_) => return Ok(no),
            }
        }
    }
}

impl Desk {
    /// Nothing known of the card.
    pub fn new<D: BlockDevice>(vol: &Volume<'_, D>) -> Self {
        Self {
            found: [NOWHERE; FOUND],
            order: [0; FOUND],
            n: 0,
            slots: 0,
            looked: false,
            looking: false,
            home: UNKNOWN,
            opened: NOWHERE,
            tree: Tree::files(vol),
            goal: UNKNOWN,
            list: List {
                id: UNKNOWN,
                fmt: Format::M3u,
                file: None,
                way: Way::NONE,
                count: None,
                marks: Marks::new(),
            },
            show: None,
            first: 0,
            size: 0,
            named: 0,
            rows: IDLE_ROWS,
            checking: false,
            place: None,
            acts: [None; ACTS],
            phase: Phase::Start,
            done: 0,
            at: 0,
            start_ms: None,
            last: NOWHERE,
            fed: Fed::Nothing,
            full: false,
            target: None,
            into: Way::NONE,
            source: Way::NONE,
            twice: Scan::START,
            made: NOWHERE,
            dir: None,
            failed: false,
            freeing: Removal::START,
        }
    }

    // ------------------------------------------------------------ asking

    /// Show a list from row `first`, `size` rows at a time.
    pub fn show(&mut self, what: Show, first: u32, size: u32) {
        self.show = Some(what);
        self.first = first;
        self.size = size;
        self.named = 0;
        self.checking = false;
        self.failed = false;
    }

    /// Move the window of what is shown.
    pub fn want(&mut self, first: u32) {
        if let Some(s) = self.show {
            self.show(s, first, self.size);
        }
    }

    /// The screen shows something else.
    pub fn hide(&mut self) {
        self.show = None;
        self.checking = false;
    }

    /// The file [`OPENED`] stands for.
    pub fn opened(&mut self, f: Locator) {
        self.opened = f;
        if self.list.id == OPENED {
            self.close();
        }
    }

    /// Where is the folder with this first cluster?
    pub fn find(&mut self, dir: u32) {
        self.place = Some(dir);
    }

    /// Queue an action; `false`: too many wait.
    pub fn act(&mut self, from: From, to: To) -> bool {
        let Some(slot) = self.acts.iter_mut().find(|a| a.is_none()) else { return false };
        *slot = Some(Act { from, to });
        true
    }

    /// The answer to [`Did::Feed`].
    pub fn feed(&mut self, t: Option<Locator>) {
        self.fed = t.map_or(Fed::End, Fed::Track);
    }

    /// The queue takes no more: the action ends.
    pub fn full(&mut self) {
        self.full = true;
    }

    /// Whether a call has something to do.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.place.is_some() || self.acting() || self.freeing() || self.showing()
    }

    /// Whether an action waits or runs.
    #[must_use]
    pub fn acting(&self) -> bool {
        self.acts[0].is_some()
    }

    /// Whether a deleted file's space is still being given back. Everything
    /// but another deletion goes first. Left undone the clusters stay taken
    /// without a file, never the other way round.
    #[must_use]
    pub fn freeing(&self) -> bool {
        self.freeing != Removal::START
    }

    /// The next step is that work. (Inlined: the card task asks while it
    /// plays, and may not reach a code bank there.)
    #[inline(always)]
    fn frees(&self) -> bool {
        self.freeing != Removal::START
            && self.place.is_none()
            && self.acts[0].map_or_else(|| !self.showing(), |a| a.to == To::Bin && self.phase == Phase::Start)
    }

    /// The next call writes to the card (its time differs from a read's).
    #[must_use]
    pub fn writes(&self) -> bool {
        self.frees()
            || self.acts[0].is_some_and(|a| !matches!(a.to, To::Queue | To::Look))
                && self.phase >= Phase::Twice
    }

    /// The next call makes a folder ([`To::Make`]; else the home folder, once
    /// in a card's life): its cluster is zeroed, 256
    /// sectors on a card with 128 KiB clusters. A call of its own: the way
    /// there is known.
    #[inline(always)]
    #[must_use]
    pub fn makes_folder(&self) -> bool {
        self.phase == Phase::Known
            && match self.acts[0] {
                Some(Act { to: To::List(FAVOURITES | NEW), .. }) => self.home == 0 && self.target.is_none(),
                Some(Act { to: To::Make, .. }) => true,
                _ => false,
            }
    }

    /// A playlist of the card may name a file: not once every folder was
    /// looked through and there was none (one opened from Files aside).
    #[must_use]
    pub fn may_be_listed(&self) -> bool {
        !self.looked || self.n > 0 || self.opened != NOWHERE
    }

    /// The next call is one of its own: it writes several sectors at once
    /// ([`Self::makes_folder`], a rename).
    // Inlined: the playback loop asks, and may not reach a code bank.
    #[inline(always)]
    #[must_use]
    pub fn alone(&self) -> bool {
        self.makes_folder() || self.phase == Phase::Known && self.acts[0].is_some_and(|a| a.to == To::Rename)
    }

    fn showing(&self) -> bool {
        let Some(s) = self.show else { return false };
        !self.failed && (self.checking || self.named < self.size || (s == Show::Found && !self.looked))
    }

    // ----------------------------------------------------------- working

    /// One piece: card operations while [`Config::left`] says so, at least
    /// one. An error of the card ends what it hit. `waker`: the task's
    /// (`crate::card`).
    #[allow(clippy::too_many_arguments)]
    pub fn step<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        waker: &Waker,
        e: &mut DirEntry,
        w: &mut Work,
        cfg: &Config,
        shelf: &mut impl Shelf,
    ) -> Did {
        let mut cx = Cx { vol: Card::new(vol, waker), e, w, cfg };
        let mut rows = false;
        loop {
            let r = if self.frees() {
                Ok(self.free(&mut cx))
            } else if let Some(dir) = self.place {
                self.step_place(&mut cx, dir)
            } else if let Some(a) = self.acts[0] {
                self.step_act(&mut cx, a, shelf)
            } else if self.showing() {
                rows = true;
                self.step_show(&mut cx, shelf)
            } else {
                Ok(Did::Idle)
            };
            let did = r.unwrap_or_else(|_| self.fail(shelf));
            match did {
                Did::More if (cfg.left)() && !self.alone() => {}
                Did::More | Did::Idle if rows => return Did::Rows,
                d => return d,
            }
        }
    }

    /// More of a deleted file's space. A card that fails here keeps it
    /// taken, without a file: the file is gone all the same.
    #[inline(never)]
    fn free<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>) -> Did {
        if !matches!(cx.vol.remove_step(&mut self.freeing, ""), Ok(false)) {
            self.freeing = Removal::START;
        }
        Did::More
    }

    /// The card failed.
    fn fail(&mut self, shelf: &mut impl Shelf) -> Did {
        if self.place.take().is_some() {
            self.goal = UNKNOWN;
            return Did::Place(Err(()));
        }
        if self.acts[0].is_some() {
            return self.end(Outcome::Failed);
        }
        self.close();
        self.failed = true;
        shelf.list(0, true);
        Did::Rows
    }

    fn close(&mut self) {
        self.list.id = UNKNOWN;
        self.list.file = None;
        self.named = 0;
        self.checking = false;
    }

    fn end(&mut self, o: Outcome) -> Did {
        let naming = self.acts[0].is_some_and(|a| matches!(a.to, To::Look | To::Rename | To::Make));
        let o = if naming && matches!(o, Outcome::Failed | Outcome::Nothing) { Outcome::NotNamed } else { o };
        self.acts.rotate_left(1);
        self.acts[ACTS - 1] = None;
        self.phase = Phase::Start;
        self.target = None;
        self.dir = None;
        Did::Done(o)
    }

    /// Find the way to `dir` into `way`; true when `way` is it. `Err`
    /// ([`Error::NotFound`]): no such folder.
    fn seek<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        dir: u32,
    ) -> Result<Option<Way>, Error<D::Error>> {
        if self.home == UNKNOWN {
            self.look_home(cx)?;
        }
        if dir == self.home && dir != 0 {
            return Ok(Some(Way { dir, home: true, ..Way::NONE }));
        }
        if self.goal != dir {
            self.tree.restart(&cx.vol, Some(dir));
            self.goal = dir;
            // A search of the card starts again.
            self.looking = false;
        }
        match self.tree.step(&mut cx.vol, cx.e, SETS)? {
            Visit::Found => {
                let mut w = Way { dir, ..Way::NONE };
                for (to, l) in w.chain.iter_mut().zip(self.tree.chain()) {
                    *to = *l;
                    w.depth += 1;
                }
                self.goal = UNKNOWN;
                Ok(Some(w))
            }
            Visit::End => {
                self.goal = UNKNOWN;
                Err(Error::NotFound)
            }
            _ => Ok(None),
        }
    }

    fn look_home<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>) -> Result<(), Error<D::Error>> {
        self.home = match cx.vol.stat(cx.cfg.home, cx.e) {
            Ok(()) if cx.e.is_dir() => cx.e.first_cluster(),
            Err(x @ Error::Io(_)) => return Err(x),
            _ => 0,
        };
        Ok(())
    }

    #[inline(never)]
    fn step_place<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        dir: u32,
    ) -> Result<Did, Error<D::Error>> {
        // Not through `seek`: the browser wants the folder's own entry,
        // also for the home folder.
        if self.goal != dir {
            self.tree.restart(&cx.vol, Some(dir));
            self.goal = dir;
            self.looking = false;
        }
        let r = match self.tree.step(&mut cx.vol, cx.e, SETS)? {
            Visit::Found => Ok(self.tree.chain().last().copied()),
            Visit::End => Err(()),
            _ => return Ok(Did::More),
        };
        self.goal = UNKNOWN;
        self.place = None;
        Ok(Did::Place(r))
    }

    // ------------------------------------------------------ a list opens

    /// The entry of list `id`; `None`: there is no such file.
    fn locate<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        id: u32,
    ) -> Result<Option<Locator>, Error<D::Error>> {
        let l = match id {
            FAVOURITES => {
                cx.w.b.clear();
                if !(cx.w.b.push_str(cx.cfg.home) && cx.w.b.push(cx.cfg.favourites)) {
                    return Ok(None);
                }
                return match cx.vol.stat(cx.w.b.as_str(), cx.e) {
                    Ok(()) => Ok(Some(cx.e.locator())),
                    Err(x @ Error::Io(_)) => Err(x),
                    Err(_) => Ok(None),
                };
            }
            OPENED => self.opened,
            _ => match self.found.get((id - FOUND_FROM) as usize) {
                Some(l) => *l,
                None => return Ok(None),
            },
        };
        if l == NOWHERE {
            return Ok(None);
        }
        match cx.vol.open_locator(l, cx.e) {
            Ok(()) => Ok(Some(l)),
            Err(x @ Error::Io(_)) => Err(x),
            Err(_) => Ok(None),
        }
    }

    /// Bring the list `id` into `self.list`, a step at a time: its file,
    /// its folder, its entries counted. True: it is open.
    fn open<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>, id: u32) -> Result<bool, Error<D::Error>> {
        if self.list.id != id {
            self.close();
            let at = self.locate(cx, id)?;
            let fmt = Format::of(cx.e.name());
            self.list.marks = Marks::new();
            self.list.count = None;
            self.list.way = Way::NONE;
            self.list.id = id;
            let (Some(at), Some(fmt)) = (at, fmt) else { return Ok(true) };
            self.list.fmt = fmt;
            self.list.file = cx.vol.open_entry(cx.e).ok();
            self.list.count = self.list.file.as_ref().map(|_| Scan::new(fmt));
            // Known from now on; the way there may still be missing.
            self.list.way.dir = at.dir;
            return Ok(self.list.file.is_none());
        }
        let l = &mut self.list;
        if let (Some(s), Some(f)) = (l.count.as_mut(), l.file.as_mut()) {
            let marks = &mut l.marks;
            let r = edit::piece(&mut cx.vol, f, s, &mut cx.w.win, |e| {
                marks.push(e);
                false
            })?;
            if r == Piece::End {
                l.count = None;
            }
            return Ok(false);
        }
        if l.file.is_some() && l.way.depth == 0 && !l.way.home && l.way.dir != cx.vol.root().dir_cluster() {
            let dir = l.way.dir;
            match self.seek(cx, dir)? {
                Some(w) => self.list.way = w,
                None => return Ok(false),
            }
        }
        Ok(true)
    }

    // ------------------------------------------------------------ showing

    #[inline(never)]
    fn step_show<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        shelf: &mut impl Shelf,
    ) -> Result<Did, Error<D::Error>> {
        match self.show {
            Some(Show::Found) => {
                if !self.looked {
                    self.look(cx)?;
                    if self.looked {
                        // Rows moved while lists came in.
                        self.named = 0;
                    }
                }
                let count = u32::from(self.n);
                shelf.list(count, self.looked);
                if self.named >= self.size {
                    return Ok(Did::More);
                }
                let i = self.first + self.named;
                let Some(&slot) = self.order.get(i as usize).filter(|_| i < count) else {
                    if self.looked {
                        self.named = self.size;
                    }
                    return Ok(Did::More);
                };
                self.named += 1;
                let at = self.found.get(usize::from(slot)).copied().unwrap_or(NOWHERE);
                let name = match cx.vol.open_locator(at, cx.e) {
                    Ok(()) => label(&[], cx.e.name().as_bytes(), cx.cfg.code_page),
                    Err(x @ Error::Io(_)) => return Err(x),
                    Err(_) => Text::default(),
                };
                shelf.row(i, FOUND_FROM + u32::from(slot), name.as_str(), 0);
            }
            Some(Show::List(id)) => {
                if self.list.id != id || self.list.count.is_some() {
                    self.open(cx, id)?;
                    return Ok(Did::More);
                }
                shelf.list(self.list.marks.count(), true);
                if self.named < self.size {
                    if self.named == 0 {
                        self.rows = Rows::of(&self.list, self.first, self.first.saturating_add(self.size));
                    }
                    let Some(e) = self.rows.entry(&mut self.list, cx)? else {
                        // All named: now see which are there.
                        self.named = self.size;
                        self.checking = true;
                        self.rows = Rows::of(&self.list, self.first, self.first.saturating_add(self.size));
                        return Ok(Did::More);
                    };
                    let t = self.name_of(cx, &e)?;
                    shelf.row(self.rows.row, self.rows.row, t.as_str(), e.seconds);
                    self.rows.row += 1;
                    self.named = self.rows.row - self.first;
                    if self.named >= self.size {
                        self.checking = true;
                        self.rows = Rows::of(&self.list, self.first, self.first.saturating_add(self.size));
                    }
                    return Ok(Did::More);
                }
                if !self.open(cx, id)? {
                    return Ok(Did::More);
                }
                match self.rows.next(&mut self.list, cx)? {
                    RowStep::Row(i, None) => shelf.missing(i),
                    RowStep::End => self.checking = false,
                    _ => {}
                }
            }
            None => {}
        }
        Ok(Did::More)
    }

    #[inline(never)]
    fn name_of<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        e: &Entry,
    ) -> Result<Text, Error<D::Error>> {
        let Some(f) = self.list.file.as_mut() else { return Ok(Text::default()) };
        let span = if e.title.is_empty() { e.path } else { e.title };
        let b = edit::bytes(&mut cx.vol, f, span, &mut cx.w.win)?;
        Ok(if e.title.is_empty() { label(&[], b, cx.cfg.code_page) } else { text(b, cx.cfg.code_page) })
    }

    /// One step of the search for lists.
    #[inline(never)]
    fn look<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>) -> Result<(), Error<D::Error>> {
        if self.home == UNKNOWN {
            return self.look_home(cx);
        }
        if !self.looking {
            self.looking = true;
            self.goal = UNKNOWN;
            self.n = 0;
            self.slots = 0;
            // The home folder first, by itself: it may be a hidden one.
            self.dir = if self.home == 0 { None } else { cx.vol.open_dir(cx.cfg.home).ok() };
            self.tree.restart(&cx.vol, None);
        }
        if self.dir.is_some() {
            return self.look_in_home(cx);
        }
        let home = self.home;
        match self.tree.step(&mut cx.vol, cx.e, SETS)? {
            Visit::File if home == 0 || cx.e.locator().dir != home => {
                self.keep(cx)?;
            }
            Visit::End => {
                self.looking = false;
                self.looked = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn look_in_home<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>) -> Result<(), Error<D::Error>> {
        for _ in 0..SETS {
            let Some(c) = self.dir.as_mut() else { break };
            if !cx.vol.read_dir(c, cx.e)? {
                self.dir = None;
                break;
            }
            let mine = cx.e.name().eq_ignore_ascii_case(cx.cfg.favourites);
            if !cx.e.is_dir() && !mine && self.keep(cx)? {
                break;
            }
        }
        Ok(())
    }

    /// The file in `cx.e`, if it is a list, among those found, by name.
    fn keep<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>) -> Result<bool, Error<D::Error>> {
        if !matches!(Format::of(cx.e.name()), Some(Format::M3u | Format::Pls))
            || cx.e.name().starts_with('.')
            || usize::from(self.slots) >= FOUND
        {
            return Ok(false);
        }
        cx.w.b.clear();
        cx.w.b.push_str(cx.e.name());
        self.place_list(cx, self.slots, false)?;
        self.slots += 1;
        Ok(true)
    }

    /// The list in `cx.e` gets the place `slot` (its number) and its row
    /// among the names; its path (`new`) or name is in `Work::a` or `b`.
    fn place_list<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        slot: u8,
        new: bool,
    ) -> Result<(), Error<D::Error>> {
        let at = cx.e.locator();
        let (mut lo, mut hi) = (0usize, usize::from(self.n));
        while lo < hi {
            let mid = (lo + hi) / 2;
            let slot = self.order.get(mid).copied().unwrap_or(0);
            let other = self.found.get(usize::from(slot)).copied().unwrap_or(NOWHERE);
            match cx.vol.open_locator(other, cx.e) {
                Err(x @ Error::Io(_)) => return Err(x),
                Err(_) => lo = mid + 1,
                Ok(()) => {
                    let name = if new { cx.w.a.name() } else { cx.w.b.name() };
                    match (cx.cfg.order)(name, cx.e.name()) {
                        Ordering::Less => hi = mid,
                        _ => lo = mid + 1,
                    }
                }
            }
        }
        let n = usize::from(self.n);
        if let (Some(f), Some(o)) = (self.found.get_mut(usize::from(slot)), self.order.get_mut(lo..=n)) {
            *f = at;
            o.rotate_right(1);
            o[0] = slot;
            self.n += 1;
        }
        Ok(())
    }

    /// A list left the card; the number it had.
    fn forget(&mut self, at: Locator) -> Option<u8> {
        let slot = self.found.iter().position(|l| *l == at)?;
        self.found[slot] = NOWHERE;
        let n = usize::from(self.n);
        if let Some(i) = self.order[..n].iter().position(|s| usize::from(*s) == slot) {
            self.order[i..n].rotate_left(1);
            self.n -= 1;
        }
        u8::try_from(slot).ok()
    }

    // ------------------------------------------------------------- acting

    fn step_act<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        a: Act,
        shelf: &mut impl Shelf,
    ) -> Result<Did, Error<D::Error>> {
        match self.phase {
            Phase::Start => {
                self.done = 0;
                self.at = 0;
                self.start_ms = None;
                self.last = NOWHERE;
                self.full = false;
                self.fed = Fed::Nothing;
                self.target = None;
                self.dir = None;
                self.source = Way::NONE;
                self.into = Way::NONE;
                self.made = NOWHERE;
                self.rows = IDLE_ROWS;
                // `rows` is the action's now: the ones on show are gone
                // through again afterwards, and so is the home folder.
                if self.showing() {
                    self.checking = false;
                    self.named = 0;
                    self.looking = false;
                }
                self.phase = if matches!(a.to, To::List(_)) { Phase::Target } else { Phase::Tracks };
                Ok(Did::More)
            }
            Phase::Target => self.step_target(cx, a),
            Phase::Twice => self.step_twice(cx, a),
            Phase::Tracks | Phase::Known => self.step_tracks(cx, a, shelf),
            Phase::End => self.finish(cx, a),
        }
    }

    /// Open the list tracks go into.
    #[inline(never)]
    fn step_target<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        a: Act,
    ) -> Result<Did, Error<D::Error>> {
        let To::List(id) = a.to else { return Ok(Did::More) };
        if self.into.dir == UNKNOWN {
            if id == FAVOURITES || id == NEW {
                // Made when the first track is there to go into it.
                self.into = Way { dir: 0, home: true, ..Way::NONE };
            } else {
                let Some(at) = self.locate(cx, id)? else { return Ok(self.end(Outcome::Failed)) };
                if Format::of(cx.e.name()) != Some(Format::M3u) {
                    return Ok(self.end(Outcome::Failed));
                }
                self.into.dir = at.dir;
                if at.dir != cx.vol.root().dir_cluster() {
                    return Ok(Did::More);
                }
            }
        } else if let Some(w) = self.seek(cx, self.into.dir)? {
            self.into = w;
        } else {
            return Ok(Did::More);
        }
        let single = matches!(a.from, From::File(_) | From::Row(..));
        self.twice = Scan::new(Format::M3u);
        self.phase = if id == FAVOURITES && single { Phase::Twice } else { Phase::Tracks };
        Ok(Did::More)
    }

    /// Whether the one track is among the Favourites already: `Work::b`
    /// against each entry, as it would be written.
    #[inline(never)]
    fn step_twice<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>, a: Act) -> Result<Did, Error<D::Error>> {
        if self.target.is_none() {
            let there = self.locate(cx, FAVOURITES)?;
            self.target = if there.is_some() { cx.vol.open_entry(cx.e).ok() } else { None };
            if self.target.is_none() {
                self.phase = Phase::Tracks;
                return Ok(Did::More);
            }
        }
        match self.track(cx, a)? {
            Next::More => return Ok(Did::More),
            Next::End => return Ok(self.end(Outcome::Nothing)),
            Next::Track(_) => {}
        }
        let Some(f) = self.target.as_mut() else { return Ok(Did::More) };
        self.into.path(cx, false)?;
        let Work { win, a: folder, b: target } = &mut *cx.w;
        if !relative(cx.cfg.home, target.as_str(), folder) {
            return Ok(self.end(Outcome::Failed));
        }
        loop {
            let base = self.twice.at();
            let mut same = false;
            // An entry's bytes are looked at in the window it was read in.
            let r = {
                let mut last = Entry::NONE;
                let r = edit::piece(&mut cx.vol, f, &mut self.twice, win, |e| {
                    last = *e;
                    usize::from(e.path.len) == folder.as_str().len()
                })?;
                if let Piece::Entry(_) = r {
                    same = last.path.of(win, base) == folder.as_str().as_bytes();
                }
                r
            };
            if same {
                return Ok(self.end(Outcome::Already));
            }
            match r {
                Piece::End => {
                    self.target = None;
                    self.rewind(a);
                    self.phase = Phase::Tracks;
                    return Ok(Did::More);
                }
                _ if (cx.cfg.left)() => {}
                _ => {
                    self.rewind(a);
                    return Ok(Did::More);
                }
            }
        }
    }

    /// The one track again.
    fn rewind(&mut self, a: Act) {
        self.done = 0;
        if let From::Row(..) = a.from {
            self.rows = IDLE_ROWS;
        }
    }

    /// [`Desk::track`] gives the track it just gave, `l`, once more.
    fn again(&mut self, a: Act, l: Locator) {
        match a.from {
            From::File(_) | From::In(_) => {}
            From::Folder(_) | From::Driver(_) => self.fed = Fed::Track(l),
            From::List(_) | From::Row(..) | From::Around(..) => {
                self.rows = Rows::of(&self.list, self.rows.row.saturating_sub(1), self.rows.end);
                self.last = NOWHERE;
            }
        }
    }

    /// The next track of the action's source. For a list its path is in
    /// `Work::b`.
    fn track<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>, a: Act) -> Result<Next, Error<D::Error>> {
        match a.from {
            From::File(l) => {
                if self.done > 0 {
                    return Ok(Next::End);
                }
                if a.to == To::Queue {
                    return Ok(Next::Track(l));
                }
                self.path_of(cx, l)
            }
            From::List(id) if matches!(a.to, To::Look | To::Rename) => match self.locate(cx, id)? {
                Some(l) => self.path_of(cx, l),
                None => Ok(Next::End),
            },
            From::In(dir) => {
                let dir = if dir == 0 { cx.vol.root().dir_cluster() } else { dir };
                self.path_of(cx, Locator { dir, index: u32::MAX })
            }
            From::Folder(entry) => {
                if self.dir.is_none() {
                    match cx.vol.open_locator(entry, cx.e) {
                        Ok(()) => {}
                        Err(x @ Error::Io(_)) => return Err(x),
                        Err(_) => return Ok(Next::End),
                    }
                    let Ok(c) = cx.vol.dir_cursor(cx.e) else { return Ok(Next::End) };
                    self.dir = Some(c);
                }
                let l = match self.fed {
                    Fed::Track(l) => l,
                    _ => {
                        let Some(c) = self.dir.as_mut() else { return Ok(Next::End) };
                        let mut got = None;
                        for _ in 0..SETS {
                            if !cx.vol.read_dir(c, cx.e)? {
                                return Ok(Next::End);
                            }
                            let n = cx.e.name();
                            if !cx.e.is_dir() && !n.starts_with('.') && (cx.cfg.audio)(n) {
                                got = Some(cx.e.locator());
                                break;
                            }
                        }
                        let Some(l) = got else { return Ok(Next::More) };
                        self.fed = Fed::Track(l);
                        l
                    }
                };
                self.fed_path(cx, a, l)
            }
            From::Driver(_) => match self.fed {
                Fed::Nothing => Ok(Next::More),
                Fed::End => Ok(Next::End),
                Fed::Track(l) => self.fed_path(cx, a, l),
            },
            From::List(id) | From::Row(id, _) | From::Around(id, _) => {
                if !self.open(cx, id)? {
                    return Ok(Next::More);
                }
                if self.rows.end == 0 {
                    let n = self.list.marks.count();
                    let (first, end) = match a.from {
                        From::Row(_, r) => (r, r.saturating_add(1)),
                        From::Around(_, r) => {
                            let first = r.min(n).saturating_sub(BEFORE).min(n.saturating_sub(QUEUE));
                            (first, first.saturating_add(TRIED))
                        }
                        _ => (0, n),
                    };
                    self.rows = Rows::of(&self.list, first, end);
                    if self.rows.end == 0 {
                        return Ok(Next::End);
                    }
                }
                match self.rows.next(&mut self.list, cx)? {
                    RowStep::More => Ok(Next::More),
                    RowStep::End => Ok(Next::End),
                    RowStep::Row(i, l) => {
                        // The tracks of a CUE are places in one file: it
                        // is taken once.
                        let again = self.list.fmt == Format::Cue && l == Some(self.last);
                        if let (From::Around(_, r) | From::Row(_, r), Some(_)) = (a.from, l) {
                            if i < r && !again {
                                self.at += 1;
                            } else if i == r {
                                self.start_ms =
                                    (self.list.fmt == Format::Cue).then_some(self.rows.entry.start_ms);
                                self.at -= u32::from(again && self.at > 0);
                            }
                        }
                        if again {
                            return Ok(Next::More);
                        }
                        self.last = l.unwrap_or(self.last);
                        Ok(l.map_or(Next::More, Next::Track))
                    }
                }
            }
        }
    }

    fn fed_path<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        a: Act,
        l: Locator,
    ) -> Result<Next, Error<D::Error>> {
        let r = if a.to == To::Queue { Next::Track(l) } else { self.path_of(cx, l)? };
        if !matches!(r, Next::More) {
            self.fed = Fed::Nothing;
        }
        // A track without a path is passed over.
        Ok(if matches!(r, Next::End) { Next::More } else { r })
    }

    /// The path of the file `l` into `Work::b`.
    fn path_of<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        l: Locator,
    ) -> Result<Next, Error<D::Error>> {
        if self.source.dir != l.dir {
            match self.seek(cx, l.dir) {
                Ok(Some(w)) => self.source = w,
                Ok(None) => return Ok(Next::More),
                Err(Error::NotFound) => {
                    // Its other tracks have no path either.
                    self.source = Way { dir: l.dir, depth: NO_WAY, ..Way::NONE };
                }
                Err(x) => return Err(x),
            }
        }
        if self.source.depth == NO_WAY {
            return Ok(Next::End);
        }
        if !self.source.path(cx, true)? {
            return Ok(Next::End);
        }
        if l.index == u32::MAX {
            // The folder itself.
            return Ok(Next::Track(l));
        }
        match cx.vol.open_locator(l, cx.e) {
            Ok(()) if cx.w.b.push(cx.e.name()) => Ok(Next::Track(l)),
            Err(x @ Error::Io(_)) => Err(x),
            _ => Ok(Next::End),
        }
    }

    #[inline(never)]
    fn step_tracks<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        a: Act,
        shelf: &mut impl Shelf,
    ) -> Result<Did, Error<D::Error>> {
        if self.full {
            self.phase = Phase::End;
            return Ok(Did::More);
        }
        if a.to == To::Out {
            return self.step_out(cx, a);
        }
        if let (From::Driver(t), Fed::Nothing) = (a.from, self.fed) {
            return Ok(Did::Feed(t));
        }
        let l = match self.track(cx, a)? {
            Next::More => return Ok(Did::More),
            Next::End => {
                self.phase = Phase::End;
                return Ok(Did::More);
            }
            Next::Track(l) => l,
        };
        if self.done == 0 && self.phase == Phase::Tracks {
            self.phase = Phase::Known;
            if self.alone() {
                // The same track once more, in a piece that is known to
                // make the folder or to rename.
                self.again(a, l);
                return Ok(Did::More);
            }
        }
        if a.to == To::Bin && cx.vol.write_back_one()? {
            // What waits in the cache first, a sector a piece: the entry's
            // removal writes all of it (REST-1).
            self.again(a, l);
            return Ok(Did::More);
        }
        let mut r = Removal::START;
        if a.to == To::Bin {
            Self::guard(cx, false);
            let gone = cx.vol.remove_step(&mut r, cx.w.b.as_str());
            Self::guard(cx, true);
            if gone.is_err() {
                return Ok(self.end(Outcome::Failed));
            }
            if r == Removal::START {
                // The volume is marked: the file in the next piece.
                self.again(a, l);
                return Ok(Did::More);
            }
        }
        self.done += 1;
        match a.to {
            To::Queue => return Ok(Did::Track(l)),
            To::Bin => {
                let list = Format::of(cx.w.b.name()).is_some();
                self.freeing = r;
                if list {
                    self.forget(l);
                    self.close();
                }
                return Ok(self.end(Outcome::Deleted(l)));
            }
            To::Look if l.index == u32::MAX => {
                // What is made there is the player's business only in its own.
                let why = names::own(cx.w.b.as_str()).then_some(Why::ByName);
                return Ok(self.end(Outcome::Look(why)));
            }
            To::Look => return Ok(self.end(Outcome::Look(Self::stays(cx)))),
            To::Rename | To::Make => return self.step_name(cx, l, a.to == To::Make, shelf),
            _ => {}
        }
        // Into a list.
        match self.write(cx, a, shelf) {
            Ok(()) => Ok(Did::More),
            // (The name typed for a new one.)
            Err(Error::AlreadyExists) => Ok(self.end(Outcome::Exists)),
            Err(_) => Ok(self.end(Outcome::Failed)),
        }
    }

    /// Why the entry at `Work::b` keeps its name.
    fn stays<D: BlockDevice>(cx: &Cx<'_, '_, D>) -> Option<Why> {
        let (p, home, own) = (cx.w.b.as_str(), cx.cfg.home, cx.cfg.favourites);
        let favourites = p.len() == home.len() + 1 + own.len()
            && p.get(..home.len()).is_some_and(|h| h.eq_ignore_ascii_case(home))
            && cx.w.b.name().eq_ignore_ascii_case(own);
        if favourites { Some(Why::ByName) } else { names::stays(p) }
    }

    /// Rename the entry `l`, or make a folder (`make`); the path of it, or of
    /// the folder it goes into, is in `Work::b`.
    #[inline(never)]
    fn step_name<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        l: Locator,
        make: bool,
        shelf: &mut impl Shelf,
    ) -> Result<Did, Error<D::Error>> {
        let folder = make || cx.e.is_dir();
        let list = !folder && Format::of(cx.w.b.name()).is_some();
        cx.w.a.clear();
        let fits = cx.w.a.push_str(cx.w.b.as_str()) && (make || cx.w.a.pop()) && shelf.name(&mut cx.w.a);
        let stays = if make { names::own(cx.w.b.as_str()) } else { Self::stays(cx).is_some() };
        if !fits || stays {
            return Ok(self.end(Outcome::Failed));
        }
        match cx.vol.stat(cx.w.a.as_str(), cx.e) {
            // Its own name: only the letters' case may differ.
            Ok(()) if make || cx.e.locator() != l => return Ok(self.end(Outcome::Exists)),
            Ok(()) | Err(Error::NotFound) => {}
            Err(x) => return Err(x),
        }
        Self::guard(cx, false);
        let r = if make {
            cx.vol.create_dir(cx.w.a.as_str())
        } else {
            cx.vol.rename(cx.w.b.as_str(), cx.w.a.as_str())
        };
        let r = r.and_then(|()| cx.vol.flush());
        Self::guard(cx, true);
        r?;
        let slot = if list && self.looked { self.forget(l) } else { None };
        if list && self.looked {
            self.close();
        } else if folder || list {
            // Ways that lead through it, and the lists found.
            self.forget_all();
        }
        cx.vol.stat(cx.w.a.as_str(), cx.e)?;
        let to = cx.e.locator();
        if list && self.opened == l {
            self.opened = to;
        }
        if let Some(slot) = slot
            && !cx.e.name().starts_with('.')
        {
            // It keeps its number.
            self.place_list(cx, slot, true)?;
        }
        Ok(self.end(if make { Outcome::Made(to) } else { Outcome::Renamed { from: l, to, folder } }))
    }

    /// Nothing is known of the card's folders and lists any more.
    fn forget_all(&mut self) {
        self.close();
        self.found = [NOWHERE; FOUND];
        (self.n, self.slots) = (0, 0);
        (self.looked, self.looking) = (false, false);
        (self.home, self.goal) = (UNKNOWN, UNKNOWN);
    }

    /// Writes outside `Config::guard` from here (`false`) or no longer
    /// (`true`).
    fn guard<D: BlockDevice>(cx: &mut Cx<'_, '_, D>, on: bool) {
        if on || cx.cfg.free {
            cx.vol.set_write_prefix(if on { cx.cfg.guard } else { None });
        }
    }

    /// The path of the list `id` (the target, or the open one) to `Work::a`;
    /// `false` if it is gone or too long.
    #[inline(never)]
    fn list_path<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        target: bool,
        id: u32,
    ) -> Result<bool, Error<D::Error>> {
        let way = if target { &self.into } else { &self.list.way };
        // Its name last (the way is read into `cx.e` too).
        Ok(way.path(cx, false)? && self.locate(cx, id)?.is_some() && cx.w.a.push(cx.e.name()))
    }

    /// Open the list `id` for new entries; made if it is [`NEW`] or the
    /// Favourites.
    #[inline(never)]
    fn open_target<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        id: u32,
        shelf: &mut impl Shelf,
    ) -> Result<File, Error<D::Error>> {
        match id {
            NEW => {
                cx.w.a.clear();
                if cx.w.a.push_str(cx.cfg.home) && shelf.name(&mut cx.w.a) {
                    edit::create_as(&mut cx.vol, cx.cfg.home, cx.w.a.as_str())?;
                } else {
                    match edit::create(&mut cx.vol, cx.cfg.home, cx.cfg.new_name, cx.e, &mut cx.w.a) {
                        // (Every number is taken.)
                        Err(Error::AlreadyExists) => return Err(Error::NoSpace),
                        r => r?,
                    }
                }
                cx.vol.stat(cx.w.a.as_str(), cx.e)?;
                self.made = cx.e.locator();
            }
            FAVOURITES => {
                cx.w.a.clear();
                let _ = cx.w.a.push_str(cx.cfg.home) && cx.w.a.push(cx.cfg.favourites);
            }
            _ => {
                if !self.list_path(cx, true, id)? {
                    return Err(Error::NotFound);
                }
            }
        }
        edit::open_append(&mut cx.vol, cx.w.a.as_str())
    }

    /// Append the track in `Work::b` to the target.
    #[inline(never)]
    fn write<D: BlockDevice>(
        &mut self,
        cx: &mut Cx<'_, '_, D>,
        a: Act,
        shelf: &mut impl Shelf,
    ) -> Result<(), Error<D::Error>> {
        let To::List(id) = a.to else { return Ok(()) };
        // The title of a list's entry goes with it.
        let (mut title, mut seconds) = (Text::default(), 0);
        if let (From::List(_) | From::Row(..), Some(f)) = (a.from, self.list.file.as_mut()) {
            let e = self.rows.entry;
            seconds = e.seconds;
            title = text(edit::bytes(&mut cx.vol, f, e.title, &mut cx.w.win)?, cx.cfg.code_page);
        }
        if self.target.is_none() {
            Self::guard(cx, false);
            let f = self.open_target(cx, id, shelf);
            Self::guard(cx, true);
            let f = f?;
            if self.home == 0 {
                // Its folder was made for it.
                self.look_home(cx)?;
            }
            self.target = Some(f);
        }
        if !self.into.path(cx, false)? {
            return Err(Error::NameTooLong);
        }
        let Some(f) = self.target.as_mut() else { return Ok(()) };
        let Work { win, a: folder, b: target } = &mut *cx.w;
        let mut r = Record::new(win);
        if !r.push_from(title.as_str(), seconds, folder.as_str(), target.as_str()) {
            return Err(Error::NameTooLong);
        }
        edit::append(&mut cx.vol, f, &r)?;
        if self.done % BATCH == 0 {
            cx.vol.flush_file(f)?;
        }
        Ok(())
    }

    /// Take an entry off its list.
    #[inline(never)]
    fn step_out<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>, a: Act) -> Result<Did, Error<D::Error>> {
        let From::Row(id, row) = a.from else { return Ok(self.end(Outcome::Failed)) };
        if !self.open(cx, id)? {
            return Ok(Did::More);
        }
        let mut rows = Rows::of(&self.list, row, row.saturating_add(1));
        let e = rows.entry(&mut self.list, cx)?;
        let Some(e) = e else { return Ok(self.end(Outcome::Failed)) };
        if self.list.fmt != Format::M3u || !self.list_path(cx, false, id)? {
            return Ok(self.end(Outcome::Failed));
        }
        Self::guard(cx, false);
        let f = cx.vol.open(cx.w.a.as_str(), OpenMode::ReadWrite);
        let ok = f.and_then(|mut f| edit::remove(&mut cx.vol, &mut f, &e)).is_ok();
        Self::guard(cx, true);
        // Its rows are counted again.
        self.close();
        Ok(self.end(if ok { Outcome::Removed } else { Outcome::Failed }))
    }

    #[inline(never)]
    fn finish<D: BlockDevice>(&mut self, cx: &mut Cx<'_, '_, D>, a: Act) -> Result<Did, Error<D::Error>> {
        self.rows = IDLE_ROWS;
        let n = self.done;
        let To::List(id) = a.to else {
            let o = if n == 0 {
                Outcome::Nothing
            } else {
                Outcome::Taken { n, at: self.at.min(n - 1), start_ms: self.start_ms }
            };
            return Ok(self.end(o));
        };
        if let Some(mut f) = self.target.take() {
            cx.vol.flush_file(&mut f)?;
        }
        if self.list.id == id || self.list.id == OPENED {
            self.close();
        }
        if self.made != NOWHERE && self.looked {
            cx.vol.open_locator(self.made, cx.e)?;
            self.keep(cx)?;
            self.named = 0;
        }
        Ok(self.end(if n == 0 { Outcome::Nothing } else { Outcome::Added { list: id, n } }))
    }
}

enum Next {
    More,
    Track(Locator),
    End,
}

impl PartialOrd for Phase {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        (*self as u8).partial_cmp(&(*o as u8))
    }
}
