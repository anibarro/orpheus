//! The IR remote (05 §7.18, JACK-2; feature `ir`): its service, card files
//! and settings. Codes, file formats and what is being sent are
//! `orpheus-ir`; the screens are `screens::ir`.
//!
//! It is not an app on Home but part of the jack tools: whoever hosts it
//! pushes `screens::IR`.
//!
//! # The service
//!
//! [`IrState`] is what the screens read and press buttons on. On the
//! player it lies in memory the music uses otherwise, so it exists only
//! while the jack's output is kept for codes ([`JackRequest::Keep`]): the
//! first request of a screen takes the output (the music stops, with its
//! place kept) and
//! leaving the app gives it back ([`on_enter`]). [`IrService::ir`] is
//! `None` before that, while the card task works on it, and after
//! something else took the output ([`Lease`]).
//!
//! Codes go out through [`JackService::jack_code`], as every signal at the
//! jack does, at its limits. [`pump`] does it: the owner calls it with the
//! screens' clock (`Cx::now`) after each key and every 20 ms or so while
//! [`busy`], and posts `other::IR` when it says that something changed.
//!
//! # Settings
//!
//! Three, packed into the word `0x1380` (Menu of the remote and of the
//! search): what the volume keys do, list or grid, the search's pace.

pub use orpheus_ir as core;
use orpheus_ir::Deck;
use orpheus_ir::deck::{Order, SendError};
use orpheus_ir::remote::LoadError;
use orpheus_ui::nav::ScreenId;
use orpheus_ui::text::StrBuf;

use orpheus_jack::{End, Mode};

use crate::jack::{CODE_SEGMENTS, JackRequest, JackService, limits};
use crate::services::SettingsService;
use crate::settings::{Choice, Setting, Unit, c, r};
use crate::strings::Str;

// Every signal a file can hold can be sent.
const _: () = assert!(CODE_SEGMENTS == orpheus_ir::signal::MAX_DURS);

/// Files listed from [`DIR`]; more are left out.
pub const MAX_FILES: usize = 24;
/// Longest file name listed.
pub const FILE_NAME: usize = 40;

/// The owner's remotes on the card.
pub const DIR: &str = "/IR";
/// The favourites, a remote file like the others.
pub const FAVOURITES: &str = "/.orpheus/ir/Favourites.txt";

/// Whether a file of [`DIR`] is listed.
#[must_use]
pub fn is_remote_file(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    !name.starts_with('.')
        && name.len() <= FILE_NAME
        && ["txt", "ir", "conf", "csv", "hex"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// Where a remote comes from. The number is the screen's argument.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Favourites,
    /// Index in [`IrState::files`].
    File(u8),
    /// Index in `orpheus_ir::layouts::LAYOUTS`.
    BuiltIn(u8),
}

impl Source {
    #[must_use]
    pub fn arg(self) -> u32 {
        match self {
            Source::Favourites => 0,
            Source::File(i) => 0x100 | u32::from(i),
            Source::BuiltIn(i) => 0x200 | u32::from(i),
        }
    }

    #[must_use]
    pub fn from_arg(a: u32) -> Source {
        let i = (a & 0xFF) as u8;
        match a >> 8 {
            1 => Source::File(i),
            2 => Source::BuiltIn(i),
            _ => Source::Favourites,
        }
    }
}

/// What went wrong with a request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IrError {
    /// The card or the file could not be read or written.
    Card,
    /// What is in the file.
    Load(LoadError),
    /// The favourites file is full.
    Full,
    /// Already a favourite.
    There,
}

/// Card work the screens ask for; answered by [`IrState::result`] and an
/// `other::IR` event. [`IrService::ir`] is `None` until then.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IrRequest {
    /// Read the names of the files in [`DIR`].
    List,
    /// Open a remote.
    Open(Source),
    /// Append button `i` of the open remote to the favourites.
    Add(u8),
    /// Append the search's code to the favourites.
    AddFound,
    /// Take button `i` out of the favourites (which are open).
    Remove(u8),
}

/// The remote-file names of [`DIR`], sorted.
#[derive(Clone, Copy, Debug)]
pub struct Files {
    names: [StrBuf<FILE_NAME>; MAX_FILES],
    n: u8,
    /// Files without room in the list.
    pub more: u16,
}

impl Files {
    #[doc(hidden)]
    pub const EMPTY: Files = Files { names: [StrBuf::new(); MAX_FILES], n: 0, more: 0 };

    #[must_use]
    pub fn len(&self) -> usize {
        usize::from(self.n)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    #[must_use]
    pub fn get(&self, i: usize) -> Option<&str> {
        self.names.get(..self.len())?.get(i).map(StrBuf::as_str)
    }

    /// Put `name` in its place (without regard to case).
    fn insert(&mut self, name: &str) {
        let n = self.len();
        if n == MAX_FILES {
            self.more = self.more.saturating_add(1);
            return;
        }
        let key = |s: &str, t: &str| {
            s.bytes().map(|b| b.to_ascii_lowercase()).cmp(t.bytes().map(|b| b.to_ascii_lowercase()))
        };
        let at = (0..n).find(|&i| self.get(i).is_some_and(|x| key(name, x).is_lt())).unwrap_or(n);
        self.names.copy_within(at..n, at + 1);
        if let Some(s) = self.names.get_mut(at) {
            *s = StrBuf::from(name);
            self.n += 1;
        }
    }
}

/// Everything the screens show.
#[derive(Debug)]
pub struct IrState {
    pub deck: Deck,
    pub files: Files,
    /// [`IrState::files`] has been read.
    pub listed: bool,
    /// The remote in the deck.
    pub source: Option<Source>,
    /// The last request's outcome; `None` while it runs.
    pub result: Option<Result<(), IrError>>,
    /// Why a macro or the search stopped (taken by the screen).
    pub error: Option<SendError>,
    /// What [`pump`] last saw.
    #[doc(hidden)]
    pub seen: (bool, u16, bool),
}

impl Default for IrState {
    fn default() -> Self {
        Self::new()
    }
}

impl IrState {
    #[must_use]
    pub const fn new() -> IrState {
        IrState {
            deck: Deck::new(),
            files: Files::EMPTY,
            listed: false,
            source: None,
            result: None,
            error: None,
            seen: (false, 0, false),
        }
    }

    /// Go on with what runs; `true` when the screen has something new to
    /// show.
    fn poll(&mut self, now_ms: u32) -> bool {
        if let Err(e) = self.deck.poll(now_ms) {
            self.error = Some(e);
        }
        let s = (self.deck.active(), self.deck.search.index, self.deck.sending());
        let new = s != self.seen || self.error.is_some();
        self.seen = s;
        new
    }

    /// The open remote's name as shown.
    #[must_use]
    pub fn title(&self) -> &str {
        let given = self.deck.remote().name.of(self.deck.text());
        match self.source {
            Some(Source::BuiltIn(i)) => {
                orpheus_ir::layouts::LAYOUTS.get(usize::from(i)).map_or("", |l| l.name)
            }
            Some(Source::File(i)) => match ::core::str::from_utf8(given) {
                Ok(s) if !s.is_empty() => s,
                _ => file_title(self.files.get(usize::from(i)).unwrap_or("")),
            },
            _ => "",
        }
    }
}

/// A file's name without its ending.
#[must_use]
pub fn file_title(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(n, _)| n)
}

/// The IR remote's service (part of `Services` with the feature).
pub trait IrService {
    /// The state, while the screens have it ([`Lease::Here`]).
    fn ir(&self) -> Option<&IrState>;
    fn ir_mut(&mut self) -> Option<&mut IrState>;
    fn ir_lease(&self) -> Lease;
    /// Card work ([`request`] is for the screens); takes the output first
    /// if need be. A later request takes the place of one not begun.
    fn ir_request(&mut self, r: IrRequest);
    /// [`JackService::jack_code`] with the deck's code.
    fn ir_send(&mut self, held: bool) -> bool;
    /// The state may go: the app was left.
    fn ir_end(&mut self);
}

/// Where the [`IrState`] is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lease {
    /// Not asked for, or the app was left.
    No,
    /// On its way, or with the card task.
    Coming,
    /// With the screens.
    Here,
    /// Something else took the output, and the memory with it. The screens
    /// do not take it back by themselves.
    Lost,
}

/// Ask for card work. What is being sent stops: the deck goes with it.
pub fn request<S: IrService + JackService + ?Sized>(svc: &mut S, r: IrRequest) {
    if let Some(st) = svc.ir_mut() {
        st.deck.stop();
        orders(svc);
    }
    svc.ir_request(r);
}

/// Whether [`pump`] has to be called often.
pub fn busy<S: IrService + ?Sized>(svc: &S) -> bool {
    svc.ir().map_or(svc.ir_lease() == Lease::Coming, |st| st.deck.active())
}

/// Bring the deck and the jack's output together; `true` when the screens
/// have something new to show.
pub fn pump<S: IrService + JackService + SettingsService + ?Sized>(svc: &mut S, now_ms: u32) -> bool {
    let (jack, limits) = (svc.jack(), limits(svc));
    let Some(st) = svc.ir_mut() else { return false };
    st.deck.limits = limits;
    if st.deck.out() && jack.mode != Mode::Keyed {
        if jack.end == End::Guard {
            st.deck.stop();
            st.error = Some(SendError::Output);
        } else {
            st.deck.ended(now_ms);
        }
    }
    let new = st.poll(now_ms);
    orders(svc);
    new
}

/// Do what the deck says.
fn orders<S: IrService + JackService + ?Sized>(svc: &mut S) {
    match svc.ir_mut().and_then(|st| st.deck.order()) {
        // Not taken: the deck says so again.
        Some(Order::Send { held }) => {
            if svc.ir_send(held)
                && let Some(st) = svc.ir_mut()
            {
                st.deck.sent();
            }
        }
        Some(Order::Release) => svc.jack_release(),
        Some(Order::Stop) => svc.jack_request(JackRequest::Stop),
        None => {}
    }
}

/// A screen opened. A menu's choice, the lock screen and others that go
/// away again: what is held is let go of, macros and the search go on.
/// Another app: everything stops, the output and the memory go back.
pub fn on_enter<S: IrService + JackService + ?Sized>(svc: &mut S, id: ScreenId) {
    use crate::screens::{CHOICE, IR, IR_REMOTE, IR_SEARCH, LOCK, NOTICE, POWER_MENU, QUICK_PANEL};
    if svc.ir_lease() == Lease::No || matches!(id, IR | IR_REMOTE | IR_SEARCH) {
        return;
    }
    if matches!(id, CHOICE | LOCK | NOTICE | POWER_MENU | QUICK_PANEL) {
        if let Some(st) = svc.ir_mut() {
            st.deck.release();
        }
        orders(svc);
        return;
    }
    // Lost: the output is somebody else's.
    if svc.ir_lease() != Lease::Lost {
        svc.jack_request(JackRequest::Close);
    }
    svc.ir_end();
}

/// The card work: the same for the firmware's card task and the
/// simulator.
pub mod card {
    use orpheus_fs::{BlockDevice, DirEntry, File, OpenMode, SeekFrom, Volume};
    use orpheus_ir::remote::{LoadError, MAX_BUTTONS, MAX_TEXT};

    use super::{DIR, FAVOURITES, IrError, IrRequest, IrState, Source, is_remote_file};
    use orpheus_ui::text::StrBuf;

    /// Do `r` and put its outcome into `st.result`.
    pub async fn run<D: BlockDevice>(vol: &mut Volume<'_, D>, st: &mut IrState, r: IrRequest) {
        st.result = None;
        let done = match r {
            IrRequest::List => list(vol, st).await,
            IrRequest::Open(s) => open(vol, st, s).await,
            IrRequest::Add(_) | IrRequest::AddFound => add(vol, st, r).await,
            IrRequest::Remove(i) => remove(vol, st, i).await,
        };
        st.result = Some(done);
    }

    async fn list<D: BlockDevice>(vol: &mut Volume<'_, D>, st: &mut IrState) -> Result<(), IrError> {
        let files = &mut st.files;
        files.n = 0;
        files.more = 0;
        st.listed = true;
        // No folder: no files.
        let Ok(mut cur) = vol.open_dir(DIR).await else { return Ok(()) };
        let mut e = DirEntry::new();
        while vol.read_dir(&mut cur, &mut e).await.map_err(|_| IrError::Card)? {
            if !e.is_dir() && is_remote_file(e.name()) {
                files.insert(e.name());
            }
        }
        Ok(())
    }

    async fn open<D: BlockDevice>(
        vol: &mut Volume<'_, D>,
        st: &mut IrState,
        s: Source,
    ) -> Result<(), IrError> {
        st.source = Some(s);
        let mut path = StrBuf::<64>::new();
        let mut csv = false;
        match s {
            Source::BuiltIn(i) => return st.deck.open_layout(usize::from(i)).map_err(IrError::Load),
            Source::Favourites => {
                path.push_str(FAVOURITES);
            }
            Source::File(i) => {
                // The state may be new since the list was read.
                if !st.listed {
                    list(vol, st).await?;
                }
                let name = st.files.get(usize::from(i)).unwrap_or("");
                path.push_str(DIR);
                path.push('/');
                path.push_str(name);
                csv = name.len() > 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".csv");
            }
        }
        let buf = st.deck.buffer();
        let mut f = match vol.open(path.as_str(), OpenMode::Read).await {
            Ok(f) => f,
            // No favourites yet.
            Err(_) if s == Source::Favourites => return Err(IrError::Load(LoadError::NoButtons)),
            Err(_) => return Err(IrError::Card),
        };
        if f.size() > MAX_TEXT as u64 {
            return Err(IrError::Load(LoadError::TooBig));
        }
        let n = vol.read_exact_or_eof(&mut f, buf).await.map_err(|_| IrError::Card)?;
        st.deck.open(n, csv).map_err(IrError::Load)
    }

    /// Append a favourite unless it is there.
    async fn add<D: BlockDevice>(
        vol: &mut Volume<'_, D>,
        st: &mut IrState,
        r: IrRequest,
    ) -> Result<(), IrError> {
        let title = StrBuf::<48>::from(st.title());
        let line = match r {
            IrRequest::Add(i) => st.deck.favourite(i, title.as_str()),
            _ => st.deck.favourite_found("Power"),
        }
        .ok_or(IrError::Full)?;
        let _ = vol.create_dir("/.orpheus").await;
        let _ = vol.create_dir("/.orpheus/ir").await;
        let mut f = vol.open_append(FAVOURITES).await.map_err(|_| IrError::Card)?;
        f.set_position(0);
        let (there, lines) = look(vol, &mut f, line).await?;
        let r = if there {
            Err(IrError::There)
        } else if f.size() + line.len() as u64 > MAX_TEXT as u64 || lines >= MAX_BUTTONS {
            Err(IrError::Full)
        } else {
            f.seek(SeekFrom::End(0));
            vol.write(&mut f, line).await.map(|_| ()).map_err(|_| IrError::Card)
        };
        let closed = vol.close(f).await.is_ok() && vol.flush().await.is_ok();
        r.and(if closed { Ok(()) } else { Err(IrError::Card) })
    }

    /// Whether `f` has the line `line` (which ends with a line feed), and
    /// how many lines it has.
    async fn look<D: BlockDevice>(
        vol: &mut Volume<'_, D>,
        f: &mut File,
        line: &[u8],
    ) -> Result<(bool, usize), IrError> {
        let mut buf = [0u8; 64];
        // How much of `line` this line has matched.
        let mut at = Some(0usize);
        let (mut there, mut lines) = (false, 0);
        loop {
            let n = vol.read_exact_or_eof(f, &mut buf).await.map_err(|_| IrError::Card)?;
            for &b in buf.get(..n).unwrap_or(&[]) {
                at = at.filter(|&i| line.get(i) == Some(&b)).map(|i| i + 1);
                if b == b'\n' {
                    there |= at == Some(line.len());
                    lines += 1;
                    at = Some(0);
                }
            }
            if n < buf.len() {
                return Ok((there, lines));
            }
        }
    }

    /// Write the favourites without button `i`: the old file or the new one
    /// after a power cut or an error ([`Volume::save`]).
    async fn remove<D: BlockDevice>(vol: &mut Volume<'_, D>, st: &mut IrState, i: u8) -> Result<(), IrError> {
        if st.source != Some(Source::Favourites) {
            return Err(IrError::Card);
        }
        let left = st.deck.remove(i);
        vol.save(FAVOURITES, st.deck.text()).await.map_err(|_| IrError::Card)?;
        left.map_err(IrError::Load)
    }
}

/// The settings' ids. Stored as one word ([`id::WORD`]); each reads and
/// writes under its own key.
pub mod id {
    use crate::settings::SettingId;
    pub const VOLUME_KEYS: SettingId = SettingId(0x1301);
    pub const VIEW: SettingId = SettingId(0x1302);
    pub const PACE: SettingId = SettingId(0x1303);
    /// The stored word.
    pub const WORD: SettingId = SettingId(0x1380);
}

const VOLUME_KEYS: &[Choice] = &[Choice::S(Str::IrKeysPlayer), Choice::S(Str::IrKeysRemote)];
const VIEWS: &[Choice] =
    &[Choice::S(Str::IrViewFile), Choice::S(Str::IrViewList), Choice::S(Str::IrViewGrid)];
const PACES: &[Choice] = &[Choice::Lit("1 s"), Choice::Lit("0.5 s"), Choice::Lit("2 s"), Choice::Lit("4 s")];
/// The search's pause by the setting's value, ms.
pub const PACE_MS: [u32; 4] = [1000, 500, 2000, 4000];

/// The settings in the order of the menus, then the word.
pub const SETTINGS: [Setting; 4] = [
    c(0x1301, Str::IrVolumeKeys, VOLUME_KEYS, 0).packed(0x1380, 0, 1),
    c(0x1302, Str::IrView, VIEWS, 0).packed(0x1380, 1, 2),
    c(0x1303, Str::IrPace, PACES, 0).packed(0x1380, 3, 2),
    // The word: every default above is 0.
    r(0x1380, Str::IrTitle, i16::MIN, i16::MAX, 1, Unit::None, 0),
];

/// Stored items of [`SETTINGS`] (the word).
pub const STORED_SETTINGS: usize = 1;

/// The pause between two codes of the search, ms.
pub fn pace<S: SettingsService + ?Sized>(s: &S) -> u32 {
    let i = usize::try_from(s.setting(id::PACE)).unwrap_or(0);
    PACE_MS.get(i).copied().unwrap_or(PACE_MS[0])
}

/// Columns the open remote is shown with (1: a list); at most two with
/// large text.
pub fn columns<S: SettingsService + IrService + ?Sized>(s: &S) -> u8 {
    let own = s.ir().map_or(1, |st| st.deck.remote().columns);
    let most = if s.setting(crate::settings::id::TEXT_SIZE) > 0 { 2 } else { u8::MAX };
    match s.setting(id::VIEW) {
        1 => 1,
        2 if own < 2 => 3.min(most),
        _ => own.min(most),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::settings::{SettingsCache, all, def};
    use orpheus_fs::host::{RamDisk, block_on};
    use orpheus_fs::{CacheSlot, MountOptions, OpenMode, SECTOR_SIZE, Volume};
    use std::vec::Vec;

    /// It shares the player's 64 KB arena with the jack's engine and a
    /// file buffer (some 10 KB). No pointers in it: as large here as there.
    #[test]
    fn state_size() {
        let n = size_of::<IrState>();
        std::println!("IrState {n} B");
        assert!(n <= 24 * 1024, "{n} B");
    }

    #[test]
    fn settings_table() {
        let manifest = include_str!("../../../tests/settings/effects.toml");
        let mut used = 0u16;
        for s in &SETTINGS {
            assert!(def(s.id).is_some(), "{:#06x} in the table", s.id.0);
            let key = std::format!("id = \"{:#06x}\"", s.id.0);
            assert!(manifest.contains(&key), "{key} missing from tests/settings/effects.toml");
            if let Some((w, shift, bits)) = s.pack {
                assert_eq!(w, id::WORD);
                let mask = ((1u16 << bits) - 1) << shift;
                assert_eq!(used & mask, 0, "{:#06x} overlaps", s.id.0);
                used |= mask;
                if let crate::settings::Kind::Choice(c) = s.kind {
                    assert!(c.len() <= 1 << bits, "{:#06x}: its values fit its bits", s.id.0);
                }
            }
        }
        assert_eq!(all().filter(|s| (s.id.0 >> 8) == 0x13 && s.stored()).count(), STORED_SETTINGS);
        let mut c = SettingsCache::new();
        c.set(id::VIEW, 2);
        c.set(id::PACE, 3);
        assert_eq!((c.get(id::VOLUME_KEYS), c.get(id::VIEW), c.get(id::PACE)), (0, 2, 3));
    }

    #[test]
    fn sources_and_files() {
        for s in [Source::Favourites, Source::File(23), Source::BuiltIn(7)] {
            assert_eq!(Source::from_arg(s.arg()), s);
        }
        for (n, want) in [
            ("TV.txt", true),
            ("lg.lircd.CONF", true),
            ("a.csv", true),
            ("._TV.txt", false),
            ("readme.md", false),
            ("txt", false),
        ] {
            assert_eq!(is_remote_file(n), want, "{n}");
        }
        let mut f = Files::EMPTY;
        for i in (0..30).rev() {
            f.insert(&std::format!("{}{i:02}.txt", if i % 2 == 0 { 'a' } else { 'A' }));
        }
        assert_eq!((f.len(), f.more), (MAX_FILES, 6));
        let v: Vec<&str> = (0..f.len()).map(|i| f.get(i).unwrap()).collect();
        assert!(v.is_sorted_by_key(|s| s.to_ascii_lowercase()));
    }

    /// The whole life of the favourites on a real file system.
    #[test]
    fn card_files() {
        let mut slots = [CacheSlot::EMPTY; 8];
        let mut disk = RamDisk::new(64 * 1024);
        let mut buf = std::vec![[0u8; SECTOR_SIZE]; 16];
        block_on(orpheus_fs::format::format(&mut disk, None, 1, &mut buf)).unwrap();
        let opts = MountOptions { read_only: false, write_prefix: None, partition: None };
        let mut vol = block_on(Volume::mount(disk, &mut slots, opts)).unwrap();
        let mut st = std::boxed::Box::new(IrState::new());
        let mut run = |st: &mut IrState, r| {
            block_on(card::run(&mut vol, st, r));
            st.result.unwrap()
        };
        assert_eq!(run(&mut st, IrRequest::List), Ok(()), "no folder is no error");
        assert!(st.files.is_empty());
        let none = Err(IrError::Load(LoadError::NoButtons));
        assert_eq!(run(&mut st, IrRequest::Open(Source::Favourites)), none);
        assert_eq!(run(&mut st, IrRequest::Open(Source::BuiltIn(1))), Ok(()));
        assert_eq!(st.title(), "TV · LG");
        assert_eq!(run(&mut st, IrRequest::Add(0)), Ok(()));
        assert_eq!(run(&mut st, IrRequest::Add(0)), Err(IrError::There));
        assert_eq!(run(&mut st, IrRequest::Add(1)), Ok(()));
        assert_eq!(run(&mut st, IrRequest::Remove(0)), Err(IrError::Card), "not the favourites");
        assert_eq!(run(&mut st, IrRequest::AddFound), Ok(()));
        assert_eq!(run(&mut st, IrRequest::Open(Source::Favourites)), Ok(()));
        assert_eq!(
            st.deck.text(),
            "Power · TV · LG = nec 4 8\nMute · TV · LG = nec 4 9\nPower = samsung 7 2\n".as_bytes()
        );
        assert_eq!(run(&mut st, IrRequest::Remove(1)), Ok(()));
        assert_eq!(run(&mut st, IrRequest::Open(Source::Favourites)), Ok(()));
        assert_eq!(st.deck.text(), "Power · TV · LG = nec 4 8\nPower = samsung 7 2\n".as_bytes());
        assert_eq!(run(&mut st, IrRequest::Remove(1)), Ok(()));
        assert_eq!(run(&mut st, IrRequest::Remove(0)), none);
        assert_eq!(run(&mut st, IrRequest::Open(Source::Favourites)), none);
        // Full: buttons.
        run(&mut st, IrRequest::Open(Source::BuiltIn(0))).unwrap();
        for i in 0..96 {
            st.deck.search_step(1, 0).ok();
            st.deck.search_reset(orpheus_ir::search::Set::All(orpheus_ir::Protocol::Nec));
            st.deck.search.index = i;
            assert_eq!(run(&mut st, IrRequest::AddFound), Ok(()));
        }
        assert_eq!(run(&mut st, IrRequest::Add(0)), Err(IrError::Full));
        // A file of the owner's.
        block_on(async {
            vol.create_dir(DIR).await.unwrap();
            for (n, t) in [("b.CSV", "X,NEC,4,,8\n"), ("a.txt", "name: Den\nA = nec 1 2\n")] {
                let mut f = vol.open(&std::format!("{DIR}/{n}"), OpenMode::Create).await.unwrap();
                vol.write(&mut f, t.as_bytes()).await.unwrap();
                vol.close(f).await.unwrap();
            }
            for r in [IrRequest::List, IrRequest::Open(Source::File(0))] {
                card::run(&mut vol, &mut st, r).await;
                assert_eq!(st.result, Some(Ok(())));
            }
            assert_eq!(st.title(), "Den");
            card::run(&mut vol, &mut st, IrRequest::Open(Source::File(1))).await;
            assert_eq!((st.title(), st.deck.remote().buttons().len()), ("b", 1));
        });
    }

    /// VER-5, 2026-12-26, found by reading: with a damaged exFAT entry that
    /// says the favourites are longer than what is valid of them, adding one
    /// filled the gap with zeros (`Volume::open_append`).
    #[test]
    fn regress_a_favourite_was_added_behind_a_gap() {
        let mut slots = [CacheSlot::EMPTY; 8];
        let mut disk = RamDisk::new(64 * 1024);
        let mut buf = std::vec![[0u8; SECTOR_SIZE]; 16];
        block_on(orpheus_fs::format::format(&mut disk, Some(orpheus_fs::FsKind::ExFat), 1, &mut buf))
            .unwrap();
        let opts = MountOptions { read_only: false, write_prefix: None, partition: None };
        let mut vol = block_on(Volume::mount(disk, &mut slots, opts)).unwrap();
        let mut st = std::boxed::Box::new(IrState::new());
        block_on(async {
            for r in [IrRequest::Open(Source::BuiltIn(1)), IrRequest::Add(0)] {
                card::run(&mut vol, &mut st, r).await;
                assert_eq!(st.result, Some(Ok(())));
            }
            let mut f = vol.open(FAVOURITES, OpenMode::ReadWrite).await.unwrap();
            vol.set_len(&mut f, 8 << 20).await.unwrap();
            vol.close(f).await.unwrap();
            card::run(&mut vol, &mut st, IrRequest::Add(0)).await;
            assert_eq!(st.result, Some(Err(IrError::There)), "the lines are still read from the first on");
            card::run(&mut vol, &mut st, IrRequest::Add(1)).await;
            assert_eq!(st.result, Some(Ok(())));
            card::run(&mut vol, &mut st, IrRequest::Open(Source::Favourites)).await;
        });
        assert_eq!(st.deck.text(), "Power · TV · LG = nec 4 8\nMute · TV · LG = nec 4 9\n".as_bytes());
    }

    /// Bug (2026-12-26, JACK-2): removing a favourite deleted the file and
    /// then renamed the new one, which had no name itself for a moment: a
    /// power cut there left no favourites at all. The card stops taking
    /// writes at every point: the list is the old one or the new one.
    #[test]
    fn regress_favourites_lost_by_a_power_cut() {
        use orpheus_fs::host::{CowDisk, FaultyDisk};
        let opts = MountOptions { read_only: false, write_prefix: None, partition: None };
        for kind in [orpheus_fs::FsKind::Fat32, orpheus_fs::FsKind::ExFat] {
            let mut disk = RamDisk::new(300 * 2048);
            let mut buf = std::vec![[0u8; SECTOR_SIZE]; 16];
            block_on(orpheus_fs::format::format(&mut disk, Some(kind), 1, &mut buf)).unwrap();
            let empty = CowDisk::new(disk);
            // Other files before it: its entries at every place in a sector.
            for before in 0..8 {
                let mut slots = [CacheSlot::EMPTY; 8];
                let mut vol = block_on(Volume::mount(empty.clone(), &mut slots, opts)).unwrap();
                let mut st = std::boxed::Box::new(IrState::new());
                block_on(async {
                    vol.create_dir("/.orpheus").await.unwrap();
                    vol.create_dir("/.orpheus/ir").await.unwrap();
                    for i in 0..before {
                        vol.create_dir(&std::format!("/.orpheus/ir/{i}")).await.unwrap();
                    }
                    for r in [IrRequest::Open(Source::BuiltIn(1)), IrRequest::Add(0), IrRequest::Add(1)] {
                        card::run(&mut vol, &mut st, r).await;
                        assert_eq!(st.result, Some(Ok(())));
                    }
                });
                let base = vol.into_device();
                let (old, new) =
                    ("Power · TV · LG = nec 4 8\nMute · TV · LG = nec 4 9\n", "Mute · TV · LG = nec 4 9\n");
                for cut in 0.. {
                    let mut slots = [CacheSlot::EMPTY; 8];
                    let dev = FaultyDisk::new(base.clone(), Some(cut));
                    let mut vol = block_on(Volume::mount(dev, &mut slots, opts)).unwrap();
                    block_on(card::run(&mut vol, &mut st, IrRequest::Open(Source::Favourites)));
                    block_on(card::run(&mut vol, &mut st, IrRequest::Remove(0)));
                    let done = st.result == Some(Ok(()));
                    let disk = vol.into_device().inner;
                    let mut slots = [CacheSlot::EMPTY; 8];
                    let mut vol = block_on(Volume::mount(disk, &mut slots, opts)).unwrap();
                    block_on(card::run(&mut vol, &mut st, IrRequest::Open(Source::Favourites)));
                    assert_eq!(st.result, Some(Ok(())), "{kind:?}, {before} before, cut at {cut}");
                    let is = std::str::from_utf8(st.deck.text()).unwrap();
                    assert!(is == new || is == old && !done, "{kind:?}, {before} before, cut at {cut}: {is}");
                    if done {
                        break;
                    }
                }
            }
        }
    }
}
