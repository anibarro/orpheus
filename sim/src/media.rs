//! The simulator's Files and Music back end: the card image mounted
//! through `orpheus-fs` (copy-on-write), a windowed browse listing that
//! behaves like the firmware's (first visit of a big folder in on-disk
//! order, sorted shortly after; rows outside the window are not
//! available until `want` + `Event::Data`), text windows, and a fake player
//! that reads real ID3 tags and `.lrc` files from the card and advances
//! with simulated time. MIDI files (`.mid`, `.kar`; MIDI-1) get their real
//! duration and title from `orpheus-midi`'s scan, and a karaoke file's
//! lyrics become timed lines for Now Playing.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use orpheus_apps::browse::{DirId, EntryKind, FileRef, is_hidden_name, kind_of, letter_of, natural_cmp};
use orpheus_apps::lyrics;
use orpheus_apps::names::{NameState, NameWhat, Naming};
use orpheus_apps::services::{
    ArtSize, Bookmark, BrowseFilter, DateTime, Entry, KEPT_TURNS, Levels, LibList, LibListing, LibNow,
    LibRow, LibraryState, Listing, PicError, PicInfo, PicReq, PicSource, PicState, Pick, PlayerCmd,
    PlayerState, QueueEntry, SortBy, TrackInfo, data, other, playlist_event,
};
use orpheus_audio::{Format, SliceSource};
use orpheus_fs::host::{Base, OverlayDisk, block_on};
use orpheus_fs::{CacheSlot, DirEntry, MountOptions, OpenMode, Volume};
use orpheus_img::thumb::{ThumbKey, ThumbMeta};
use orpheus_playlist::desk::{From, Outcome, To};
use orpheus_playlist::names::Why;
use orpheus_ui::event::{DataReady, Event, ServiceEvent, Source};
use orpheus_ui::geom::Rect;
use orpheus_ui::gfx::Gfx;

use crate::library::SimLib;
use crate::photos::{Photos, Todo};
use crate::pictures::{Fit, Show};
use crate::playlists::SimPlaylists;
use crate::{card, pictures};

/// A file of the card image as it was built (pictures for the viewer).
fn read_card_file(base: &Base<'static>, path: &str) -> Option<Vec<u8>> {
    let cache: &mut [CacheSlot] = &mut [CacheSlot::EMPTY; 4];
    let disk = OverlayDisk::over(base.clone());
    let opts = MountOptions { read_only: true, ..MountOptions::default() };
    let mut vol = block_on(Volume::mount(disk, cache, opts)).ok()?;
    let mut f = block_on(vol.open(path, OpenMode::Read)).ok()?;
    let mut buf = vec![0u8; usize::try_from(f.size()).ok()?];
    let n = block_on(vol.read_exact_or_eof(&mut f, &mut buf)).ok()?;
    buf.truncate(n);
    Some(buf)
}

/// Rows the browse window holds (the firmware keeps about two pages).
pub const WINDOW: u32 = 32;
/// Folders larger than this are listed in on-disk order on the first
/// visit while their index is "built" (04 §6.2).
pub const SORT_IN_RAM: usize = 128;
/// Simulated latencies.
const LOAD_MS: u64 = 40;
const SORT_MS: u64 = 400;
/// Silence between two tracks with Settings › Playback › Gapless off (the
/// firmware plays out its PCM ring, stops the DAC and opens the next file
/// fresh: about this long on the player).
pub const GAP_MS: u32 = 200;
/// Automatic bookmarks (05 §7.1): files longer than this keep their place,
/// noted this often while playing; the last three are kept.
const LONG_MS: u32 = 20 * 60 * 1000;
const MARK_EVERY_MS: u64 = 30_000;
const MARKS: usize = 3;

#[derive(Clone, Debug)]
pub struct HostEntry {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: DateTime,
    pub file: FileRef,
    pub child: DirId,
    pub hidden: bool,
}

#[derive(Clone, Debug)]
pub struct QItem {
    pub file: FileRef,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: u32,
    pub size: u64,
    /// A karaoke file's lines (other files' are read by [`Media::want_lyrics`]).
    pub lyrics: Vec<(u32, String)>,
    pub art: Option<u32>,
}

fn fnv(s: &str) -> u32 {
    s.bytes().fold(0x811C_9DC5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

fn conv_time(t: orpheus_fs::DateTime) -> DateTime {
    DateTime {
        year: t.year,
        month: t.month,
        day: t.day,
        hour: t.hour,
        minute: t.minute,
        second: t.second,
        weekday: 0,
    }
}

/// Deterministic album art: a two-colour diagonal gradient with rings.
#[must_use]
pub fn make_art(seed: u32, size: usize) -> Vec<u16> {
    let hue = |k: u32| -> (f32, f32, f32) {
        let h = f32::from(u16::try_from(k % 360).unwrap_or(0)) / 60.0;
        let x = 1.0 - ((h % 2.0) - 1.0).abs();
        match h as u32 {
            0 => (1.0, x, 0.0),
            1 => (x, 1.0, 0.0),
            2 => (0.0, 1.0, x),
            3 => (0.0, x, 1.0),
            4 => (x, 0.0, 1.0),
            _ => (1.0, 0.0, x),
        }
    };
    let (a, b) = (hue(seed), hue(seed / 7 + 140));
    let n = size as f32;
    let mut out = Vec::with_capacity(size * size);
    for y in 0..size {
        for x in 0..size {
            let t = (x + y) as f32 / (2.0 * n);
            let (dx, dy) = (x as f32 - n * 0.62, y as f32 - n * 0.38);
            let r = (dx * dx + dy * dy).sqrt() / n;
            let ring = if ((r * 9.0) as u32) % 2 == 0 { 1.0 } else { 0.82 };
            let mix = |p: f32, q: f32| ((p * (1.0 - t) + q * t) * ring * 0.85 + 0.08).clamp(0.0, 1.0);
            let (rr, gg, bb) = (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2));
            out.push(orpheus_ui::color::rgb((rr * 255.0) as u8, (gg * 255.0) as u8, (bb * 255.0) as u8));
        }
    }
    out
}

/// Cache slots of dropped [`Media`] (a volume borrows its cache for
/// `'static`): reused by the next one, so a simulator per test or per fuzz
/// input does not leak a cache each (VER-5 LeakSanitizer finding).
static CACHES: Mutex<Vec<&'static mut [CacheSlot]>> = Mutex::new(Vec::new());

/// Real audio files instead of tagged stand-ins (the browser build, WEB-2):
/// a track's length in milliseconds from its bytes and path, `None` if it
/// does not decode.
pub type DurationProbe = fn(&[u8], &str) -> Option<u32>;

/// What the audio output follows (the browser build decodes it for real).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NowAudio {
    pub path: String,
    /// Place in the queue.
    pub index: usize,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub playing: bool,
    /// Now Playing › Speed, percent.
    pub speed: u16,
}

/// 64 ms (stereo, 44.1 kHz) of a made-up piece at `ms`, for the Levels view
/// of a simulator without sound: a beat, a bass line, a chord and a hiss,
/// the right channel a little quieter.
fn test_sound(ms: u32) -> Vec<i16> {
    let tau = std::f64::consts::TAU;
    let mut seed = ms.wrapping_mul(2_654_435_761) | 1;
    (0..2822u32)
        .flat_map(|k| {
            let t = f64::from(ms) / 1000.0 + f64::from(k) / 44_100.0;
            let since = |every: f64, fall: f64| (-(t % every) / fall).exp();
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let hiss = f64::from((seed >> 16) as i16) / 32768.0;
            let bass = [55.0, 65.4, 73.4, 82.4][(t / 2.0) as usize % 4] * 2.0;
            let v = 0.35 * (tau * 60.0 * t).sin() * since(0.5, 0.12)
                + 0.2 * (tau * bass * t).sin()
                + [440.0, 554.4, 659.3, 1318.5, 2637.0]
                    .iter()
                    .zip([0.08, 0.07, 0.06, 0.03, 0.015])
                    .map(|(f, a)| a * (tau * f * t).sin())
                    .sum::<f64>()
                + 0.12 * hiss * since(0.25, 0.04);
            [(v * 30_000.0) as i16, (v * 24_000.0) as i16]
        })
        .collect()
}

/// A song's format and length, as its decoder gives them.
#[derive(Clone, Copy, Debug)]
pub struct Opened {
    pub codec: &'static str,
    pub sample_rate: u32,
    pub bits: u8,
    pub kbps: u16,
    pub duration_ms: u32,
}

pub struct Media {
    /// `None` only while dropping.
    vol: Option<Volume<'static, OverlayDisk<'static>>>,
    /// The image the volume overlays (pictures are read from a second mount).
    base: Base<'static>,
    /// Set: durations and sizes are the files' own (see [`DurationProbe`]).
    pub duration_probe: Option<DurationProbe>,
    /// Where `Resume` starts (a resume point restored from storage).
    resume_at: Option<u32>,
    dir_paths: HashMap<u32, String>,
    file_paths: HashMap<FileRef, String>,
    listing: Listing,
    filter: BrowseFilter,
    rows: Vec<HostEntry>,
    sorted_later: Option<(Vec<HostEntry>, u64)>,
    indexed: HashSet<u32>,
    win0: u32,
    pending_win: Option<(u32, u64)>,
    /// Set: what the player says of the song's file, whatever song it is. On
    /// the player it comes once the decoder is open, after the title: until
    /// then the last song's stands beside it.
    pub opened: Option<Opened>,
    /// Set: every folder and library list opened from now on is empty, and
    /// the card needs this many ms to say so. (Elsewhere the simulator
    /// answers at once; the player never does.)
    pub empty_after_ms: Option<u64>,
    /// Set: a folder's listing comes in pieces of this many entries, one in
    /// 100 ms, and stays unsorted: the player's while music plays.
    pub list_piece: Option<u32>,
    /// The card task cannot answer the text viewer (a failed read, or the
    /// profiler has the memory the window goes through): requests are lost.
    pub text_lost: bool,
    /// Time left until that answer; `Some(0)` once it is given.
    empty_left: Option<u64>,
    /// The library list opened last under `empty_after_ms`.
    empty_list: LibList,
    text: Vec<u8>,
    text_file: Option<FileRef>,
    text_win: u32,
    text_pending: Option<(u32, u64)>,
    positions: HashMap<FileRef, u32>,
    // Player.
    queue: Vec<QItem>,
    /// The file of a queue position, as asked for last.
    queue_file: Option<(u32, HostEntry)>,
    lyrics_desk: orpheus_library::lyrics::Desk,
    lyrics_page: Option<(lyrics::Head, Vec<u8>)>,
    pos: usize,
    position: u32,
    playing: bool,
    a: Option<u32>,
    b: Option<u32>,
    bookmarks: Vec<(String, u32)>,
    resume: Option<QItem>,
    pub library: LibraryState,
    /// The library, once built (`set:library=ready`).
    lib: Option<SimLib>,
    /// Playlists (UI-4b).
    lists: SimPlaylists,
    /// What "Add to playlist…" adds (`PlayerCmd::Hold`).
    held: Option<Pick>,
    /// The name being typed (TXT-1).
    pub naming: Naming,
    /// Every folder has been read (paths of the library's tracks).
    learnt_all: bool,
    art_small: Vec<u16>,
    art_full: Vec<u16>,
    art_for: Option<u32>,
    pub log: Vec<String>,
    queue_pending: Option<u64>,
    events: Vec<Event>,
    /// Settings › Playback › Gapless and Auto-bookmark long files
    /// (`set_options`).
    gapless: bool,
    auto_bm: bool,
    /// Silence left before the next track's time runs (Gapless off).
    gap_left: u32,
    /// Settings › Sound › Fade on pause (`set_options`).
    fade: bool,
    /// The firmware's `status` (VER-13): the last pause's fade (ms) and
    /// whether the last track change at a track's end was gapless.
    pub last_fade: Option<u32>,
    pub last_change: Option<bool>,
    /// Automatic bookmarks: (path, ms), the most recently left last.
    marks: Vec<(String, u32)>,
    /// Playing time, for the automatic bookmarks' 30 s.
    played_ms: u64,
    /// The card task's side of Pictures (AU-14b).
    pub photos: RefCell<Photos>,
    /// `set:picio=on`: pictures are written after the frame that asked for
    /// them, as on the player (else at once, but for one that is to become
    /// the wallpaper).
    pub picio: bool,
    /// `PictureService::photos_built` (`set:photosbuilt=0`: no).
    pub photos_built: bool,
    /// `set:picdrop=n`: the next n pictures end in the middle, as when a key
    /// comes (`picio`).
    pub picdrop: u32,
    /// What the frame being drawn asked for: the box on the panel.
    waiting: Cell<Option<(Rect, PicReq)>>,
    /// Asked for under an overlay: again when that is gone.
    pic_held: bool,
    /// A menu, dialog or toast is up: the screen under it stays as it is,
    /// so no thumbnail is made (the player goes on making them).
    overlay: bool,
    /// `picio`: the folder is being listed again (ms left).
    relist: Option<u64>,
    /// Now Playing › Speed, percent (`set_speed`), and the hundredths of a
    /// millisecond the position is past `position`.
    speed: u16,
    pos_frac: u64,
    /// The current track plays at 1× only: what the audio output found (the
    /// browser build), else as far as its kind says (`fixed_speed`).
    pub fixed: Option<bool>,
    /// The most percent the current track plays at (`set:speedcap`; 0: any).
    pub speed_cap: u8,
    /// The sound at the position (stereo, 64 ms), from the audio output.
    pub heard: Option<Vec<i16>>,
    hold: std::cell::Cell<orpheus_dsp::spectrum::Hold>,
}

impl Drop for Media {
    fn drop(&mut self) {
        if let Some(v) = self.vol.take() {
            let (_, cache) = v.into_parts();
            if let Ok(mut p) = CACHES.lock() {
                p.push(cache);
            }
        }
    }
}

impl Default for Media {
    fn default() -> Self {
        Self::new()
    }
}

impl Media {
    #[must_use]
    pub fn new() -> Media {
        Self::with_card(Base::Borrowed(card::image())).expect("mount the card image")
    }

    /// Mount another card image (copy-on-write); `None` if it does not mount.
    #[must_use]
    pub fn with_card(base: Base<'static>) -> Option<Media> {
        let cache: &'static mut [CacheSlot] = CACHES
            .lock()
            .ok()
            .and_then(|mut p| p.pop())
            .unwrap_or_else(|| Box::leak(vec![CacheSlot::EMPTY; 16].into_boxed_slice()));
        let disk = OverlayDisk::over(base.clone());
        // A card that does not mount keeps its cache (16 slots, once).
        let vol = block_on(Volume::mount(disk, cache, MountOptions::default())).ok()?;
        Some(Self::from_volume(vol, base))
    }

    /// A fresh player state over a mounted card.
    fn from_volume(mut vol: Volume<'static, OverlayDisk<'static>>, base: Base<'static>) -> Media {
        let mut photos = Photos::default();
        photos.load(&mut vol);
        let mut dir_paths = HashMap::new();
        dir_paths.insert(0, String::new());
        Media {
            lists: SimPlaylists::new(&vol),
            held: None,
            naming: Naming::NEW,
            vol: Some(vol),
            base,
            duration_probe: None,
            resume_at: None,
            dir_paths,
            file_paths: HashMap::new(),
            listing: Listing::default(),
            filter: BrowseFilter::default(),
            rows: Vec::new(),
            sorted_later: None,
            indexed: HashSet::new(),
            win0: 0,
            pending_win: None,
            opened: None,
            empty_after_ms: None,
            list_piece: None,
            text_lost: false,
            empty_left: None,
            empty_list: LibList::Artists,
            text: Vec::new(),
            text_file: None,
            text_win: 0,
            text_pending: None,
            positions: HashMap::new(),
            queue: Vec::new(),
            queue_file: None,
            lyrics_desk: orpheus_library::lyrics::Desk::new(),
            lyrics_page: None,
            pos: 0,
            position: 0,
            playing: false,
            a: None,
            b: None,
            bookmarks: Vec::new(),
            resume: None,
            library: LibraryState::Building { files: 1287 },
            lib: None,
            learnt_all: false,
            art_small: Vec::new(),
            art_full: Vec::new(),
            art_for: None,
            log: Vec::new(),
            queue_pending: None,
            events: Vec::new(),
            gapless: true,
            auto_bm: true,
            gap_left: 0,
            fade: true,
            last_fade: None,
            last_change: None,
            marks: Vec::new(),
            played_ms: 0,
            photos: RefCell::new(photos),
            picio: false,
            photos_built: true,
            picdrop: 0,
            waiting: Cell::new(None),
            pic_held: false,
            overlay: false,
            relist: None,
            speed: 100,
            pos_frac: 0,
            fixed: None,
            speed_cap: 0,
            heard: None,
            hold: std::cell::Cell::default(),
        }
    }

    /// Settings › Storage › Format card (VER-13): the card task's work as
    /// the firmware does it (`orpheus_fs::format` on the card's region,
    /// then a fresh mount and player state); `false` if the format failed
    /// (the card then reads as unformatted: no volume until a new image).
    pub fn format_card(&mut self) -> bool {
        let Some(v) = self.vol.take() else { return false };
        let (mut disk, cache) = v.into_parts();
        let mut buf = [[0u8; 512]; 32];
        let ok = block_on(orpheus_fs::format::format(&mut disk, None, 0x4F52_5048, &mut buf)).is_ok();
        match block_on(Volume::mount(disk, cache, MountOptions::default())) {
            Ok(vol) if ok => {
                *self = Self::from_volume(vol, self.base.clone());
                true
            }
            _ => false,
        }
    }

    /// Settings › Storage › Clear caches: [`orpheus_apps::services::CACHE_DIRS`]
    /// removed under the firmware's write prefix; `false` on a card error.
    pub fn clear_caches(&mut self) -> bool {
        self.photos.get_mut().clear();
        let Some(v) = self.vol.as_mut() else { return false };
        v.set_write_prefix(Some("/.orpheus"));
        let mut buf = [0u8; 256];
        let mut e = orpheus_fs::DirEntry::new();
        let mut ok = true;
        for d in orpheus_apps::services::CACHE_DIRS {
            ok &= block_on(v.remove_tree(d, &mut buf, &mut e)).is_ok();
        }
        v.set_write_prefix(None);
        ok &= block_on(v.flush()).is_ok();
        ok
    }

    /// `set:cardbad=1`: write `/Damaged.bin` (three clusters) and free its
    /// first cluster's link in every FAT (the simulated card is FAT16), so
    /// Check card finds one problem.
    pub fn damage_a_file(&mut self) {
        let Some(v) = self.vol.as_mut() else { return };
        let Ok(mut f) = block_on(v.open("/Damaged.bin", orpheus_fs::OpenMode::CreateNew)) else { return };
        let _ = block_on(v.write(&mut f, &[0x5A; 6000]));
        let first = f.first_cluster();
        let _ = block_on(v.close(f));
        let _ = block_on(v.flush());
        let d = v.device();
        let mut bs = [[0u8; 512]];
        let _ = block_on(orpheus_fs::BlockDevice::read(d, 0, &mut bs));
        let reserved = usize::from(u16::from_le_bytes([bs[0][14], bs[0][15]]));
        let fat_len = usize::from(u16::from_le_bytes([bs[0][22], bs[0][23]]));
        for k in 0..usize::from(bs[0][16]) {
            let at = (reserved + k * fat_len) * 512 + first as usize * 2;
            d.patch(at, 0);
            d.patch(at + 1, 0);
        }
        let n = u32::try_from(fat_len * usize::from(bs[0][16])).unwrap_or(0);
        v.invalidate_cached(u32::try_from(reserved).unwrap_or(0), n);
    }

    /// The developer command `ls PATH` as the firmware reads it: the names,
    /// a `/` after a folder's (`None`: no such directory).
    pub fn ls(&mut self, path: &str) -> Option<Vec<String>> {
        let v = self.vol.as_mut()?;
        let mut cur = block_on(v.open_dir(path)).ok()?;
        let mut e = orpheus_fs::DirEntry::new();
        let mut out = Vec::new();
        while let Ok(true) = block_on(v.read_dir(&mut cur, &mut e)) {
            out.push(format!("{}{}", e.name(), if e.is_dir() { "/" } else { "" }));
        }
        Some(out)
    }

    /// Settings › Storage › Check card: the read-only check.
    pub fn check_card(&mut self) -> Option<orpheus_fs::CheckReport> {
        let v = self.vol.as_mut()?;
        let mut stack = [v.root(); orpheus_apps::services::CHECK_DEPTH];
        let mut e = orpheus_fs::DirEntry::new();
        block_on(v.check(&mut stack, &mut e, &mut |_| false)).ok()
    }

    /// Settings › Playback › Gapless and Auto-bookmark long files, as the
    /// firmware's player follows them, and Settings › Sound › Fade on
    /// pause (VER-13).
    pub fn set_options(&mut self, gapless: bool, auto_bookmark: bool, fade: bool) {
        self.gapless = gapless;
        self.auto_bm = auto_bookmark;
        self.fade = fade;
    }

    /// Now Playing › Speed, percent.
    pub fn set_speed(&mut self, percent: u16) {
        self.speed = percent;
    }

    /// Whether the current track plays at 1× whatever the setting, as on the
    /// player: a MIDI file, or one whose decoder leaves the time stretch no
    /// memory (which only the browser build, that decodes, finds out).
    #[must_use]
    pub fn fixed_speed(&self) -> bool {
        self.current()
            .is_some_and(|q| orpheus_midi::extension(&q.path).is_some() || self.fixed.unwrap_or(false))
    }

    /// The speed the current track plays at, percent.
    #[must_use]
    pub fn speed(&self) -> u16 {
        match (self.fixed_speed(), self.speed_cap) {
            (true, _) => 100,
            (_, 0) => self.speed,
            (_, cap) => self.speed.min(u16::from(cap)),
        }
    }

    /// The automatic bookmarks (path, ms), the most recently left last.
    #[must_use]
    pub fn auto_marks(&self) -> &[(String, u32)] {
        &self.marks
    }

    /// The current track is left: a long file notes its place (or forgets
    /// it at its start or end), as `orpheus_player` does.
    fn leave(&mut self) {
        let Some(q) = self.current().filter(|q| self.auto_bm && q.duration > LONG_MS) else { return };
        let path = q.path.clone();
        let end = q.duration.saturating_sub(10_000);
        self.marks.retain(|m| m.0 != path);
        if self.position > 0 && self.position < end {
            if self.marks.len() == MARKS {
                self.marks.remove(0);
            }
            self.marks.push((path, self.position));
        }
    }

    /// A track was reached at its start: a long file continues at its
    /// automatic bookmark.
    fn arrive(&mut self) {
        if self.position != 0 || !self.auto_bm {
            return;
        }
        if let Some(q) = self.current().filter(|q| q.duration > LONG_MS)
            && let Some(at) = self.marks.iter().find(|m| m.0 == q.path).map(|m| m.1)
        {
            self.position = at;
        }
    }

    /// Start-up with a resume point and Resume at start-up on (05 §6.1):
    /// its track loaded, paused at its place.
    pub fn resume_paused(&mut self) {
        if let Some(q) = self.resume.take() {
            self.queue = vec![q];
            self.pos = 0;
            self.playing = false;
            self.position = self.resume_at.take().unwrap_or(0);
            self.refresh_art();
        }
    }

    /// The mounted volume (the browser build reads its size and free
    /// space; the recorder writes its files through it).
    pub fn volume(&mut self) -> &mut Volume<'static, OverlayDisk<'static>> {
        self.vol.as_mut().expect("mounted")
    }

    /// What is loaded for the audio output: the current queue entry.
    #[must_use]
    pub fn now_audio(&self) -> Option<NowAudio> {
        let q = self.current()?;
        Some(NowAudio {
            path: q.path.clone(),
            index: self.pos,
            position_ms: self.position,
            duration_ms: q.duration,
            playing: self.playing,
            speed: self.speed,
        })
    }

    /// The resume point to keep: the current track and position, else a
    /// restored one not yet used.
    #[must_use]
    pub fn resume_point(&self) -> Option<(String, u32)> {
        if let Some(q) = self.current() {
            return Some((q.path.clone(), self.position));
        }
        self.resume.as_ref().map(|q| (q.path.clone(), self.resume_at.unwrap_or(0)))
    }

    /// A resume point restored from storage: `Resume` starts at `ms`.
    pub fn set_resume_at(&mut self, path: &str, ms: u32) {
        self.set_resume(path);
        self.resume_at = Some(ms);
    }

    /// Forget the current listing (files were added): the next browse
    /// reads the folder again.
    pub fn refresh(&mut self) {
        self.rows.clear();
        self.lyrics_desk.forget();
        self.lyrics_page = None;
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    fn data(&mut self, tag: u16) {
        self.events.push(Event::Data(DataReady { tag, first: 0, count: 0 }));
    }

    fn path_of_dir(&self, dir: DirId) -> String {
        self.dir_paths.get(&dir.0).cloned().unwrap_or_default()
    }

    /// Read a directory through orpheus-fs (host memory: the simulator may
    /// hold it; the service interface only ever shows a window).
    fn read_dir(&mut self, dir: DirId) -> Vec<HostEntry> {
        let base = self.path_of_dir(dir);
        let path = if base.is_empty() { "/".to_string() } else { base.clone() };
        let Ok(mut cur) = block_on(self.vol.as_mut().expect("mounted").open_dir(&path)) else {
            return Vec::new();
        };
        let mut e = DirEntry::new();
        let mut out = Vec::new();
        while let Ok(true) = block_on(self.vol.as_mut().expect("mounted").read_dir(&mut cur, &mut e)) {
            let name = e.name().to_string();
            let is_dir = e.is_dir();
            let loc = e.locator();
            let file = FileRef { dir: loc.dir, index: loc.index };
            let full = format!("{base}/{name}");
            let child = if is_dir { DirId(e.first_cluster()) } else { DirId::ROOT };
            if is_dir {
                self.dir_paths.insert(child.0, full.clone());
            }
            self.file_paths.insert(file, full);
            out.push(HostEntry {
                kind: kind_of(&name, is_dir),
                hidden: is_hidden_name(&name) || e.attributes() & 0x06 != 0,
                name,
                size: e.size(),
                modified: conv_time(e.modified()),
                file,
                child,
            });
        }
        out
    }

    fn sort(rows: &mut [HostEntry], by: SortBy) {
        rows.sort_by(|x, y| {
            let dirs = (y.kind == EntryKind::Dir).cmp(&(x.kind == EntryKind::Dir));
            dirs.then_with(|| match by {
                SortBy::Name => std::cmp::Ordering::Equal,
                SortBy::Date => {
                    let k = |e: &HostEntry| {
                        (
                            e.modified.year,
                            e.modified.month,
                            e.modified.day,
                            e.modified.hour,
                            e.modified.minute,
                        )
                    };
                    k(y).cmp(&k(x))
                }
                SortBy::Size => y.size.cmp(&x.size),
            })
            .then_with(|| natural_cmp(&x.name, &y.name))
        });
    }

    pub fn browse(&mut self, dir: DirId, filter: BrowseFilter) -> Listing {
        if let Some(ms) = self.empty_after_ms {
            self.empty_left = Some(ms);
            self.rows.clear();
            self.listing = Listing { dir, count: 0, sorted: false, complete: false };
            return self.listing;
        }
        if self.listing.dir == dir && self.filter == filter && !self.rows.is_empty() {
            return self.listing;
        }
        let mut rows: Vec<HostEntry> = self
            .read_dir(dir)
            .into_iter()
            .filter(|e| filter.hidden || !e.hidden)
            .filter(|e| filter.keeps(e.kind))
            .collect();
        let big = rows.len() > SORT_IN_RAM && !self.indexed.contains(&dir.0);
        let mut sorted = rows.clone();
        Self::sort(&mut sorted, filter.sort);
        if big {
            self.sorted_later = Some((sorted, SORT_MS));
            self.indexed.insert(dir.0);
        } else {
            rows = sorted;
            self.sorted_later = None;
        }
        let count = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        self.rows = rows;
        self.filter = filter;
        self.listing = Listing { dir, count, sorted: !big, complete: true };
        if self.list_piece.is_some() {
            self.listing = Listing { dir, count: 0, sorted: false, complete: false };
        }
        self.win0 = 0;
        self.pending_win = None;
        self.listing
    }

    pub fn listing(&self) -> Listing {
        self.listing
    }

    pub fn entry(&self, i: u32) -> Option<Entry<'_>> {
        if i < self.win0 || i >= self.win0 + WINDOW {
            return None;
        }
        let e = self.rows.get(usize::try_from(i).ok()?)?;
        Some(Entry {
            name: &e.name,
            kind: e.kind,
            size: e.size,
            modified: e.modified,
            file: e.file,
            child: e.child,
        })
    }

    pub fn want(&mut self, first: u32, count: u32) {
        if first >= self.win0 && first + count <= self.win0 + WINDOW {
            return;
        }
        let start = first.saturating_sub(WINDOW / 4);
        self.pending_win = Some((start, LOAD_MS));
    }

    pub fn position(&self, f: FileRef) -> Option<u32> {
        self.rows.iter().position(|e| e.file == f).and_then(|p| u32::try_from(p).ok())
    }

    pub fn letter(&self, i: u32) -> Option<char> {
        self.entry(i).and_then(|e| letter_of(e.name))
    }

    pub fn seek_letter(&self, from: u32, forward: bool) -> Option<(u32, char)> {
        // The firmware answers this from the directory index; here the
        // whole sorted listing is at hand.
        let at = |i: usize| self.rows.get(i).and_then(|e| letter_of(&e.name));
        let from = usize::try_from(from).ok()?;
        let cur = at(from)?;
        if forward {
            let i = (from + 1..self.rows.len()).find(|&i| at(i).is_some_and(|l| l != cur))?;
            Some((u32::try_from(i).ok()?, at(i)?))
        } else {
            let mut i = (0..from).rev().find(|&i| at(i).is_some_and(|l| l != cur))?;
            let l = at(i)?;
            while i > 0 && at(i - 1) == Some(l) {
                i -= 1;
            }
            Some((u32::try_from(i).ok()?, l))
        }
    }

    pub fn dir_name(&self, dir: DirId) -> &str {
        self.dir_paths.get(&dir.0).map_or("", |p| p.rsplit('/').next().unwrap_or(""))
    }

    fn list_event(&mut self, value: Option<u32>) {
        if let Some(value) = value {
            self.log.push(format!("playlist event {value}"));
            self.events.push(Event::Service(ServiceEvent::Other { kind: other::PLAYLIST, value }));
        }
    }

    /// Where the tracks of a [`Pick`] come from.
    fn pick(&mut self, p: Pick) -> Option<(From, Vec<orpheus_fs::Locator>)> {
        let loc = |f: FileRef| orpheus_fs::Locator { dir: f.dir, index: f.index };
        let vol = self.vol.as_mut().expect("mounted");
        Some(match p {
            Pick::File(f) => (From::File(loc(f)), Vec::new()),
            Pick::Folder(f) => (From::Folder(loc(f)), Vec::new()),
            Pick::List(LibList::Playlist(id)) => (From::List(id), Vec::new()),
            Pick::Row(LibList::Playlist(id), r) => (From::Row(id, r), Vec::new()),
            Pick::List(l) => (From::Driver(0), self.lib.as_ref()?.tracks(vol, l, None, 256)),
            Pick::Row(l, r) => (From::Driver(0), self.lib.as_ref()?.tracks(vol, l, Some(r), 256)),
            Pick::Queue => (From::Driver(0), self.queue.iter().map(|q| loc(q.file)).collect()),
        })
    }

    /// `NameService::name_begin`; the card answers at once.
    pub fn name_begin(&mut self, what: NameWhat, at: FileRef) -> bool {
        self.naming.begin(what, at);
        let from = match what {
            NameWhat::NewList => return true,
            NameWhat::List => From::List(at.index),
            NameWhat::NewFolder => From::In(at.dir),
            _ => From::File(orpheus_fs::Locator { dir: at.dir, index: at.index }),
        };
        let got =
            self.lists.name(self.vol.as_mut().expect("mounted"), from, To::Look, Vec::new(), String::new());
        let event = match got.named {
            Some((Outcome::Look(None), path, _)) => {
                if what == NameWhat::NewFolder || self.naming.old(path.rsplit('/').next().unwrap_or("")) {
                    self.naming.state = NameState::Typing;
                    let songs = what == NameWhat::Folder
                        || what == NameWhat::File && orpheus_apps::browse::is_audio_name(&path);
                    self.naming.listed = songs && self.lists.may_be_listed();
                    playlist_event::NAME_READY
                } else {
                    playlist_event::NAME_LONG
                }
            }
            Some((Outcome::Look(Some(Why::Book)), ..)) => playlist_event::NAME_BOOK,
            Some((Outcome::Look(Some(Why::ByName)), ..)) => playlist_event::NAME_FOLDER,
            _ => playlist_event::NAME_FAILED,
        };
        self.list_event(Some(event));
        true
    }

    /// `NameService::name_go`.
    pub fn name_go(&mut self) -> bool {
        let at = self.naming.at;
        let text = self.naming.text();
        let typed = if text.is_empty() { String::new() } else { format!("{text}{}", self.naming.ext()) };
        let mut feed = Vec::new();
        let (from, to) = match self.naming.what {
            NameWhat::NewList => {
                let Some((from, tracks)) = self.held.and_then(|p| self.pick(p)) else { return false };
                feed = tracks;
                (from, To::List(orpheus_playlist::desk::NEW))
            }
            NameWhat::List => (From::List(at.index), To::Rename),
            NameWhat::NewFolder => (From::In(at.dir), To::Make),
            _ => (From::File(orpheus_fs::Locator { dir: at.dir, index: at.index }), To::Rename),
        };
        let got = self.lists.name(self.vol.as_mut().expect("mounted"), from, to, feed, typed);
        let place = |l: orpheus_fs::Locator| FileRef { dir: l.dir, index: l.index };
        self.naming.state = NameState::Typing;
        let event = match got.named {
            Some((Outcome::Renamed { to, folder, .. }, old, new)) => {
                (self.naming.state, self.naming.new) = (NameState::Done, place(to));
                self.log.push(format!("renamed {old} to {new}"));
                self.follow(&old, &new, at, place(to), folder);
                playlist_event::RENAMED
            }
            Some((Outcome::Made(l), _, new)) => {
                (self.naming.state, self.naming.new) = (NameState::Done, place(l));
                self.log.push(format!("made {new}"));
                playlist_event::FOLDER_MADE
            }
            Some((Outcome::Exists, ..)) => playlist_event::NAME_EXISTS,
            None if got.event == Some(playlist_event::ADDED) => {
                self.naming.state = NameState::Done;
                playlist_event::ADDED
            }
            None if got.event == Some(playlist_event::NOTHING) => {
                self.naming.state = NameState::Idle;
                playlist_event::NOTHING
            }
            _ => playlist_event::NAME_FAILED,
        };
        if self.naming.state == NameState::Done {
            // The folder is read again by the screen that shows it.
            self.rows.clear();
        }
        self.list_event(Some(event));
        true
    }

    /// All that goes by the path or the entry of what was renamed.
    fn follow(&mut self, old: &str, new: &str, was: FileRef, is: FileRef, folder: bool) {
        // (A song's words go by its name.)
        self.lyrics_desk.forget();
        self.lyrics_page = None;
        let moved = |p: &mut String| {
            if let Some(rest) = p.strip_prefix(old).filter(|r| r.is_empty() || r.starts_with('/')) {
                *p = format!("{new}{rest}");
            }
        };
        self.file_paths.remove(&was);
        self.file_paths.insert(is, old.to_string());
        self.file_paths.values_mut().for_each(moved);
        if folder {
            self.dir_paths.values_mut().for_each(moved);
        }
        for q in self.queue.iter_mut().chain(&mut self.resume) {
            moved(&mut q.path);
            if q.file == was {
                q.file = is;
            }
        }
        self.bookmarks.iter_mut().chain(&mut self.marks).for_each(|b| moved(&mut b.0));
        if let Some(ms) = self.positions.remove(&was) {
            self.positions.insert(is, ms);
        }
    }

    pub fn delete(&mut self, f: FileRef) -> bool {
        let Some(path) = self.file_paths.get(&f).cloned() else { return false };
        let ok = block_on(self.vol.as_mut().expect("mounted").remove(&path)).is_ok();
        if ok {
            self.file_paths.remove(&f);
        }
        // The firmware's card task finds out later, and says so.
        self.list_event(Some(if ok { playlist_event::DELETED } else { playlist_event::FAILED }));
        if ok {
            // The library's journal (04 §6.4, UI-5e): gone before any
            // rescan, as the firmware's delete records it.
            let name = path.rsplit('/').next().unwrap_or("");
            let mut b = [0u8; orpheus_library::journal::FIXED];
            let row = orpheus_library::journal::Row::remove(
                orpheus_fs::Locator { dir: f.dir, index: f.index },
                orpheus_library::journal::name_hash(name),
            );
            let n = row.encode(&mut b);
            let vol = self.vol.as_mut().expect("mounted");
            if let Ok(mut j) = block_on(vol.open_append(orpheus_library::journal::PATH)) {
                let _ = block_on(vol.write(&mut j, &b[..n]));
                let _ = block_on(vol.close(j));
            }
        }
        if ok {
            self.log.push(format!("deleted {path}"));
            let (dir, filter) = (self.listing.dir, self.filter);
            self.rows.clear();
            self.browse(dir, filter);
        }
        true
    }

    /// `BrowseService::refresh`: the current folder is read again.
    pub fn relist(&mut self) {
        let (dir, filter) = (self.listing.dir, self.filter);
        self.rows.clear();
        if self.picio {
            // As the player: nothing until the card task has listed it.
            self.listing = Listing { count: 0, complete: false, sorted: false, dir };
            self.relist = Some(LOAD_MS);
            return;
        }
        self.browse(dir, filter);
        self.data(data::BROWSE);
    }

    /// A whole file of the card (empty if it cannot be read).
    pub fn read_file(&mut self, path: &str) -> Vec<u8> {
        let Ok(mut f) = block_on(self.vol.as_mut().expect("mounted").open(path, OpenMode::Read)) else {
            return Vec::new();
        };
        let mut buf = vec![0u8; usize::try_from(f.size()).unwrap_or(0)];
        let n =
            block_on(self.vol.as_mut().expect("mounted").read_exact_or_eof(&mut f, &mut buf)).unwrap_or(0);
        buf.truncate(n);
        buf
    }

    // ------------------------------------------------------------ text

    pub fn text_open(&mut self, f: FileRef) -> Option<u32> {
        let path = self.file_paths.get(&f)?.clone();
        self.text = self.read_file(&path);
        self.text_file = Some(f);
        self.text_win = u32::MAX;
        u32::try_from(self.text.len()).ok()
    }

    pub fn text_window(&self) -> (u32, &[u8]) {
        if self.text_win == u32::MAX {
            return (0, &[]);
        }
        let s = usize::try_from(self.text_win).unwrap_or(0);
        let e = (s + 1536).min(self.text.len());
        (self.text_win, self.text.get(s..e).unwrap_or(&[]))
    }

    pub fn want_text(&mut self, offset: u32) {
        let (ws, win) = self.text_window();
        let have = self.text_win != u32::MAX
            && offset >= ws
            && (offset as usize + 600 <= ws as usize + win.len()
                || ws as usize + win.len() == self.text.len());
        if !have && !self.text_lost {
            self.text_pending = Some((offset.saturating_sub(512) / 512 * 512, LOAD_MS));
        }
    }

    pub fn text_position(&self, f: FileRef) -> u32 {
        self.positions.get(&f).copied().unwrap_or(0)
    }

    pub fn set_text_position(&mut self, f: FileRef, offset: u32) {
        self.positions.insert(f, offset);
    }

    /// Write the on-device suite's books (`card::SUITE_BOOKS`, as
    /// `cargo xtask dev suite --setup` puts them on the player) to the card
    /// (once): `set:bookstest=on`.
    pub fn add_suite_books(&mut self) {
        let vol = self.volume();
        if block_on(vol.exists(crate::card::SUITE_BOOKS)).unwrap_or(false) {
            return;
        }
        for d in ["/.orpheus", "/.orpheus/test", "/.orpheus/test/suite", crate::card::SUITE_BOOKS] {
            let _ = block_on(vol.create_dir(d));
        }
        let epub = crate::card::epub();
        for (path, data) in [
            (crate::card::SUITE_TXT, crate::card::SUITE_BOOK.as_bytes()),
            (crate::card::SUITE_EPUB, &epub[..]),
        ] {
            if let Ok(mut f) = block_on(vol.open(path, OpenMode::CreateNew)) {
                let _ = block_on(vol.write(&mut f, data));
                let _ = block_on(vol.close(f));
            }
        }
        let _ = block_on(vol.flush());
    }

    // ------------------------------------------------------------ player

    /// Write the MIDI demo songs to `/Music/MIDI` (once) and return the
    /// folder (`set:queue=midi`). The built card has no MIDI files, so the
    /// other journeys and goldens do not see them.
    pub fn add_midi_demo(&mut self) -> &'static str {
        const DIR: &str = "/Music/MIDI";
        type Song = fn(&mut [u8]) -> Option<usize>;
        let songs: [(&str, Song); 3] = [
            ("Etude.mid", orpheus_midi::demo::etude),
            ("Hill Song.kar", orpheus_midi::demo::karaoke),
            ("Sound tour.mid", orpheus_midi::demo::tour),
        ];
        let vol = self.volume();
        if !block_on(vol.exists(DIR)).unwrap_or(false) {
            let _ = block_on(vol.create_dir(DIR));
            for (name, song) in songs {
                let mut buf = vec![0u8; 64 * 1024];
                let n = song(&mut buf).unwrap_or(0);
                let path = format!("{DIR}/{name}");
                if let Ok(mut f) = block_on(vol.open(&path, OpenMode::CreateNew)) {
                    let _ = block_on(vol.write(&mut f, &buf[..n]));
                    let _ = block_on(vol.close(f));
                }
            }
            self.refresh();
        }
        DIR
    }

    /// Write two songs with other lyrics than the card's to `/Music/Lyrics`
    /// (once; `set:queue=lyrics`): text without times, and more lines than
    /// one page or one reading holds.
    pub fn add_lyrics_demo(&mut self) -> &'static str {
        const DIR: &str = "/Music/Lyrics";
        if !block_on(self.volume().exists(DIR)).unwrap_or(false) {
            let words = "Of the wide world I'm not a part,\nmy home is in the quiet hills\n\n\
                         Where every morning finds the river\nand every evening leaves it there\n";
            let mut long = String::new();
            for i in 0..400u32 {
                long += &format!("[{:02}:{:02}.00]Verse {} of a long story\n", i * 2 / 60, i * 2 % 60, i + 1);
            }
            for (n, title, text) in [(1, "Quiet hills", words.repeat(6)), (2, "Long story", long)] {
                let mp3 = crate::card::mp3_with_tags(title, "Orpheus", "Lyrics", n);
                self.put_file(&format!("{DIR}/{n:02} {title}.mp3"), &mp3);
                self.put_file(&format!("{DIR}/{n:02} {title}.lrc"), text.as_bytes());
            }
        }
        DIR
    }

    /// Lists as other programs write them (`set:playlists=demo`, UI-4b): an
    /// extended M3U with missing entries and an address, an old one in
    /// Windows-1252 with backslashes, a PLS, a CUE sheet.
    pub fn add_playlist_demo(&mut self) {
        let latin: Vec<u8> = "\\Music\\Sigur R\u{f3}s\\Takk\u{85}\\01 Gl\u{f3}s\u{f3}li.mp3\r\n\
            Music\\Sigur R\u{f3}s\\Takk\u{85}\\03 Me\u{f0} bl\u{f3}\u{f0}nasir.mp3\r\n"
            .chars()
            .map(|c| c as u8)
            .collect();
        let lists: [(&str, &[u8]); 4] = [
            (
                "/Music/Road trip.m3u8",
                "\u{feff}#EXTM3U\n#EXTINF:241,First of all\nSigur R\u{f3}s/Takk\u{2026}/01 Gl\u{f3}s\u{f3}li.mp3\n\
                 Old card/Gone.mp3\n/Music/\u{41a}\u{438}\u{43d}\u{43e}/\u{417}\u{432}\u{435}\u{437}\u{434}\u{430} \
                 \u{43f}\u{43e} \u{438}\u{43c}\u{435}\u{43d}\u{438} \u{421}\u{43e}\u{43b}\u{43d}\u{446}\u{435}/02 \
                 \u{41f}\u{430}\u{447}\u{43a}\u{430} \u{441}\u{438}\u{433}\u{430}\u{440}\u{435}\u{442}.mp3\n\
                 http://radio.example/\n./Sigur R\u{f3}s/../Sigur R\u{f3}s/Takk\u{2026}/02 Hopp\u{ed}polla.mp3\n"
                    .as_bytes(),
            ),
            ("/Latin.m3u", &latin),
            (
                "/Music/Streams.pls",
                b"[playlist]\nFile1=http://radio.example/live\nTitle1=A station\nNumberOfEntries=1\nVersion=2\n",
            ),
            (
                "/Music/Talk.cue",
                b"FILE \"Podcasts/A very long conversation about the history of portable music players.mp3\" MP3\n  \
                  TRACK 01 AUDIO\n    TITLE \"Opening\"\n    INDEX 01 00:00:00\n  \
                  TRACK 02 AUDIO\n    TITLE \"Second half\"\n    INDEX 01 01:00:00\n",
            ),
        ];
        // A second album of an artist (All songs below the albums).
        let vaka = crate::card::mp3_with_tags("Vaka", "Sigur R\u{f3}s", "( )", 1);
        let vol = self.volume();
        let _ = block_on(vol.create_dir("/Music/Sigur R\u{f3}s/( )"));
        if let Ok(mut f) = block_on(vol.open("/Music/Sigur R\u{f3}s/( )/01 Vaka.mp3", OpenMode::CreateNew)) {
            let _ = block_on(vol.write(&mut f, &vaka));
            let _ = block_on(vol.close(f));
        }
        for (path, data) in lists {
            if let Ok(mut f) = block_on(vol.open(path, OpenMode::CreateNew)) {
                let _ = block_on(vol.write(&mut f, data));
                let _ = block_on(vol.close(f));
            }
        }
        self.refresh();
    }

    /// Put a file on the card, its folder made (tests).
    pub fn put_file(&mut self, path: &str, data: &[u8]) {
        let vol = self.volume();
        if let Some((dir, _)) = path.rsplit_once('/').filter(|(d, _)| !d.is_empty()) {
            let _ = block_on(vol.create_dir(dir));
        }
        let mut f = block_on(vol.open(path, OpenMode::Truncate)).expect("open");
        block_on(vol.write(&mut f, data)).expect("write");
        block_on(vol.close(f)).expect("close");
        self.refresh();
    }

    /// The titles in the play queue.
    #[must_use]
    pub fn queue_titles(&self) -> Vec<String> {
        self.queue.iter().map(|q| q.title.clone()).collect()
    }

    /// Duration, title and karaoke lines of a MIDI file (MIDI-1).
    fn load_midi(item: &mut QItem, data: &[u8], kar: bool) {
        let text = |b: &[u8]| match std::str::from_utf8(b) {
            Ok(s) => s.to_string(),
            Err(_) => b.iter().map(|&c| char::from(c)).collect(), // Latin-1
        };
        let mut lines: Vec<(u32, String)> = Vec::new();
        let mut cur: Option<(u32, String)> = None;
        let r = orpheus_midi::summary(&mut orpheus_midi::SliceSource::new(data), 8000, kar, |l| {
            let ms = u32::try_from(l.frame * 1000 / 8000).unwrap_or(u32::MAX);
            if l.before != orpheus_midi::kar::Break::None
                && let Some((t, s)) = cur.take()
                && !s.trim().is_empty()
            {
                lines.push((t, s.trim_end().to_string()));
            }
            let (_, s) = cur.get_or_insert_with(|| (ms, String::new()));
            s.push_str(&text(l.text()));
            if l.after != orpheus_midi::kar::Break::None
                && let Some((t, s)) = cur.take()
            {
                lines.push((t, s.trim_end().to_string()));
            }
        });
        let Ok(info) = r else {
            item.duration = 0;
            return;
        };
        if let Some((t, s)) = cur.take()
            && !s.trim().is_empty()
        {
            lines.push((t, s.trim_end().to_string()));
        }
        item.duration = u32::try_from(info.duration_ms()).unwrap_or(u32::MAX);
        if !info.title().is_empty() {
            item.title = text(info.title());
        }
        item.lyrics = lines;
    }

    fn load_item(&mut self, file: FileRef, path: &str) -> QItem {
        let data = self.read_file(path);
        let stem = path.rsplit('/').next().unwrap_or(path);
        let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
        // The podcasts are long (automatic bookmarks, over 20 min).
        let long = if path.contains("/Podcasts/") { 75 * 60_000 } else { 0 };
        let mut item = QItem {
            file,
            path: path.to_string(),
            title: stem.to_string(),
            artist: String::new(),
            album: String::new(),
            duration: long + 150_000 + (fnv(path) % 150) * 1000 + fnv(stem) % 1000,
            size: data.len() as u64 * 9000 + 3_000_000,
            lyrics: Vec::new(),
            art: None,
        };
        if let Some(kar) = orpheus_midi::extension(path) {
            item.size = data.len() as u64;
            Self::load_midi(&mut item, &data, kar);
            return item;
        }
        if let Some(probe) = self.duration_probe {
            item.size = data.len() as u64;
            item.duration = probe(&data, path).unwrap_or(0);
        }
        let tags = orpheus_library::FileFormat::of(path).tag_format().unwrap_or(Format::Mpeg);
        let t = orpheus_meta::read_all(&mut SliceSource::new(&data), tags, orpheus_meta::Opts::default());
        if !t.title.is_empty() {
            item.title = t.title.as_str().to_string();
        }
        item.artist = t.artist.as_str().to_string();
        item.album = t.album.as_str().to_string();
        if !item.album.is_empty() {
            item.art = Some(fnv(&item.album));
        }
        item
    }

    fn audio_in(&mut self, dir: DirId) -> Vec<(FileRef, String)> {
        let mut rows = self.read_dir(dir);
        Self::sort(&mut rows, SortBy::Name);
        let base = self.path_of_dir(dir);
        rows.into_iter()
            .filter(|e| e.kind == EntryKind::Audio)
            .map(|e| (e.file, format!("{base}/{}", e.name)))
            .collect()
    }

    fn walk_audio(&mut self, dir: DirId, out: &mut Vec<(FileRef, String)>, depth: u8) {
        out.extend(self.audio_in(dir));
        if depth == 0 {
            return;
        }
        let mut rows = self.read_dir(dir);
        Self::sort(&mut rows, SortBy::Name);
        for e in rows.into_iter().filter(|e| e.kind == EntryKind::Dir && !e.hidden) {
            self.walk_audio(e.child, out, depth - 1);
        }
    }

    fn shuffle<T>(v: &mut [T], seed: u32) {
        let mut s = seed | 1;
        for i in (1..v.len()).rev() {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            v.swap(i, s as usize % (i + 1));
        }
    }

    fn set_queue(&mut self, files: Vec<(FileRef, String)>, start: usize) {
        self.leave();
        self.queue = files.iter().map(|(f, p)| self.load_item(*f, p)).collect();
        self.pos = start.min(self.queue.len().saturating_sub(1));
        self.position = 0;
        self.gap_left = 0;
        self.playing = !self.queue.is_empty();
        self.a = None;
        self.b = None;
        self.arrive();
        self.refresh_art();
    }

    fn refresh_art(&mut self) {
        let seed = self.queue.get(self.pos).and_then(|q| q.art);
        if seed != self.art_for {
            self.art_for = seed;
            if let Some(s) = seed {
                self.art_small = make_art(s, 52);
                self.art_full = make_art(s, 128);
            }
        }
    }

    fn current(&self) -> Option<&QItem> {
        self.queue.get(self.pos)
    }

    pub fn command(&mut self, c: PlayerCmd, repeat: i16) {
        self.log.push(format!("{c:?}"));
        match c {
            PlayerCmd::PlayPause => {
                if self.queue.is_empty() {
                    if self.resume.is_some() {
                        self.command(PlayerCmd::Resume, repeat);
                    }
                } else {
                    if self.playing {
                        self.leave();
                        // The firmware fades out over 60 ms first.
                        self.last_fade = Some(if self.fade { 60 } else { 0 });
                    }
                    self.playing = !self.playing;
                }
            }
            PlayerCmd::Stop => {
                self.leave();
                self.playing = false;
                self.position = 0;
                self.resume = None;
            }
            PlayerCmd::Next => self.next(repeat, true),
            PlayerCmd::Prev => {
                self.leave();
                self.pos = self.pos.saturating_sub(1);
                self.position = 0;
                self.arrive();
            }
            PlayerCmd::SeekTo(ms) => self.position = ms.min(self.current().map_or(0, |q| q.duration)),
            PlayerCmd::SeekBy(d) => {
                let dur = self.current().map_or(0, |q| q.duration);
                self.position =
                    u32::try_from((i64::from(self.position) + i64::from(d)).clamp(0, i64::from(dur)))
                        .unwrap_or(0);
            }
            PlayerCmd::Jump(n) => {
                if (n as usize) < self.queue.len() {
                    self.leave();
                    self.pos = n as usize;
                    self.position = 0;
                    self.playing = true;
                    self.arrive();
                }
            }
            PlayerCmd::Remove(n) => {
                if (n as usize) < self.queue.len() && n as usize != self.pos {
                    self.queue.remove(n as usize);
                    if (n as usize) < self.pos {
                        self.pos -= 1;
                    }
                }
            }
            PlayerCmd::MoveUp(n) => {
                let n = n as usize;
                if n > self.pos + 1 && n < self.queue.len() {
                    self.queue.swap(n, n - 1);
                }
            }
            PlayerCmd::MoveDown(n) => {
                let n = n as usize;
                if n > self.pos && n + 1 < self.queue.len() {
                    self.queue.swap(n, n + 1);
                }
            }
            PlayerCmd::PlayDir { dir, start, shuffle } => {
                let mut files = self.audio_in(dir);
                let mut at = start.and_then(|s| files.iter().position(|(f, _)| *f == s)).unwrap_or(0);
                if shuffle {
                    Self::shuffle(&mut files, 0x5EED);
                    at = 0;
                }
                self.set_queue(files, at);
            }
            PlayerCmd::ShuffleAll if self.lib.is_some() => {
                let locs = self
                    .lib
                    .as_ref()
                    .map(|l| l.sample(self.vol.as_mut().expect("mounted"), 0xC0FFEE, 256))
                    .unwrap_or_default();
                let mut files = self.paths_of(&locs);
                Self::shuffle(&mut files, 0xC0FFEE);
                self.set_queue(files, 0);
            }
            PlayerCmd::ShuffleAll => {
                let mut files = Vec::new();
                let music =
                    self.dir_paths.iter().find(|(_, p)| p.as_str() == "/Music").map(|(k, _)| DirId(*k));
                let root = music.unwrap_or_else(|| {
                    let _ = self.read_dir(DirId::ROOT);
                    self.dir_paths
                        .iter()
                        .find(|(_, p)| p.as_str() == "/Music")
                        .map_or(DirId::ROOT, |(k, _)| DirId(*k))
                });
                self.walk_audio(root, &mut files, 3);
                // The 5000 empty files of the big folder are not music.
                let sizes: Vec<bool> = files.iter().map(|(_, p)| !p.contains("/Big folder/")).collect();
                let mut k = sizes.into_iter();
                files.retain(|_| k.next().unwrap_or(true));
                Self::shuffle(&mut files, 0xC0FFEE);
                self.set_queue(files, 0);
            }
            PlayerCmd::PlayLib { list: LibList::Playlist(id), start, shuffle } => {
                let from = From::Around(id, start.unwrap_or(0));
                let vol = self.vol.as_mut().expect("mounted");
                let got = self.lists.act(vol, from, To::Queue, Vec::new(), 256);
                self.list_event(got.event);
                if got.tracks.is_empty() {
                    return;
                }
                let mut files = self.paths_of(&got.tracks);
                if shuffle {
                    Self::shuffle(&mut files, 0x5EED);
                }
                self.set_queue(files, if shuffle { 0 } else { got.at });
                if !shuffle {
                    self.position = got.start_ms;
                }
            }
            PlayerCmd::Enqueue { pick, next } => {
                let room = 256usize.saturating_sub(self.queue.len());
                let Some((from, feed)) = self.pick(pick) else { return };
                let vol = self.vol.as_mut().expect("mounted");
                let got = self.lists.act(vol, from, To::Queue, feed, room);
                self.list_event(got.event);
                let files = self.paths_of(&got.tracks);
                if self.queue.is_empty() {
                    // As the firmware (`Server::edit`): with nothing loaded
                    // they start a queue.
                    if !files.is_empty() {
                        self.set_queue(files, 0);
                    }
                } else {
                    let at = if next { self.pos + 1 } else { self.queue.len() };
                    let items: Vec<QItem> = files.iter().map(|(f, p)| self.load_item(*f, p)).collect();
                    self.queue.splice(at..at, items);
                }
            }
            PlayerCmd::Hold(p) => self.held = Some(p),
            PlayerCmd::AddTo(list) => {
                let Some((from, feed)) = self.held.take().and_then(|p| self.pick(p)) else { return };
                let vol = self.vol.as_mut().expect("mounted");
                let got = self.lists.act(vol, from, To::List(list), feed, 0);
                self.list_event(got.event);
            }
            PlayerCmd::Unlist { list, row } => {
                let vol = self.vol.as_mut().expect("mounted");
                let got = self.lists.act(vol, From::Row(list, row), To::Out, Vec::new(), 0);
                self.list_event(got.event);
            }
            PlayerCmd::OpenList(f) => self.lists.opened(f),
            PlayerCmd::PlayLib { list, start, shuffle } => {
                let Some(lib) = self.lib.as_ref() else { return };
                let (locs, at) = lib.queue(self.vol.as_mut().expect("mounted"), list, start, 256);
                let mut files = self.paths_of(&locs);
                let mut at = at.min(files.len().saturating_sub(1));
                if shuffle {
                    Self::shuffle(&mut files, 0x5EED);
                    at = 0;
                }
                self.set_queue(files, at);
            }
            PlayerCmd::PlayNext(f) | PlayerCmd::AddToQueue(f) => {
                if let Some(p) = self.file_paths.get(&f).cloned() {
                    let item = self.load_item(f, &p);
                    let at =
                        if matches!(c, PlayerCmd::PlayNext(_)) { self.pos + 1 } else { self.queue.len() };
                    self.queue.insert(at.min(self.queue.len()), item);
                }
            }
            PlayerCmd::SetA => self.a = Some(self.position),
            PlayerCmd::SetB => self.b = Some(self.position),
            PlayerCmd::ClearAb => {
                self.a = None;
                self.b = None;
            }
            PlayerCmd::Bookmark => {
                if let Some(q) = self.current() {
                    let t = q.title.clone();
                    self.bookmarks.push((t, self.position));
                }
            }
            PlayerCmd::PlayBookmark(i) => {
                if let Some((t, at)) = self.bookmarks.get(i as usize).cloned()
                    && let Some(p) = self.queue.iter().position(|q| q.title == t)
                {
                    self.pos = p;
                    self.position = at;
                    self.playing = true;
                }
            }
            PlayerCmd::Resume => {
                if let Some(q) = self.resume.take() {
                    self.queue = vec![q];
                    self.pos = 0;
                    self.playing = true;
                    if let Some(at) = self.resume_at.take() {
                        self.position = at;
                    }
                }
            }
        }
        self.refresh_art();
        self.queue_pending = Some(LOAD_MS);
    }

    fn next(&mut self, repeat: i16, user: bool) {
        if user {
            self.leave();
        } else if let Some(q) = self.current() {
            // Played to its end: no place to keep.
            let path = q.path.clone();
            if self.auto_bm {
                self.marks.retain(|m| m.0 != path);
            }
        }
        self.gap_left = 0;
        if repeat == 1 && !user {
            self.position = 0;
            // The firmware hands the song over to itself (`gapless=`).
            self.last_change = Some(self.gapless);
            if !self.gapless {
                self.gap_left = GAP_MS;
            }
            return;
        }
        if self.pos + 1 < self.queue.len() || repeat == 2 {
            self.pos = if self.pos + 1 < self.queue.len() { self.pos + 1 } else { 0 };
            if !user {
                self.last_change = Some(self.gapless);
                if !self.gapless {
                    self.gap_left = GAP_MS;
                }
            }
        } else {
            self.playing = false;
        }
        self.position = 0;
        self.arrive();
        self.refresh_art();
    }

    /// Simulated time passes.
    pub fn advance(&mut self, ms: u64, repeat: i16) {
        if self.playing
            && let Some(q) = self.current()
        {
            let dur = self.opened.map_or(q.duration, |o| o.duration_ms);
            // Gapless off: the silence between two tracks first.
            let gap = self.gap_left.min(u32::try_from(ms).unwrap_or(u32::MAX));
            self.gap_left -= gap;
            let ms = ms - u64::from(gap);
            let before = self.played_ms;
            self.played_ms += ms;
            // Source time: faster or slower than the clock.
            let hundredths = ms * u64::from(self.speed()) + self.pos_frac;
            self.pos_frac = hundredths % 100;
            self.position = self.position.saturating_add(u32::try_from(hundredths / 100).unwrap_or(0));
            if before / MARK_EVERY_MS != self.played_ms / MARK_EVERY_MS && self.position < dur {
                self.leave();
            }
            if let (Some(a), Some(b)) = (self.a, self.b)
                && b > a
                && self.position >= b
            {
                self.position = a;
            }
            if self.position >= dur {
                self.next(repeat, false);
            }
        }
        if let Some(left) = self.relist.take() {
            if left <= ms {
                let (dir, filter) = (self.listing.dir, self.filter);
                self.browse(dir, filter);
                self.data(data::BROWSE);
            } else {
                self.relist = Some(left - ms);
            }
        }
        // Thumbnails: while no track has the decoder's memory.
        let base = &self.base;
        let made = !self.overlay
            && self.current().is_none()
            && self.photos.borrow_mut().advance(ms, |p| read_card_file(base, p));
        if made {
            self.data(data::THUMBS);
        }
        if let Some(v) = self.vol.as_mut() {
            self.photos.get_mut().save(v);
        }
        let tick = |p: &mut Option<(u32, u64)>| -> Option<u32> {
            let (v, left) = (*p)?;
            if left <= ms {
                *p = None;
                Some(v)
            } else {
                *p = Some((v, left - ms));
                None
            }
        };
        if let Some(w) = tick(&mut self.pending_win) {
            self.win0 = w;
            self.data(data::BROWSE);
        }
        if let Some(n) = self.list_piece.filter(|_| !self.listing.complete) {
            let all = u32::try_from(self.rows.len()).unwrap_or(u32::MAX);
            let steps = u32::try_from(ms.div_ceil(100)).unwrap_or(1);
            self.listing.count = self.listing.count.saturating_add(n * steps).min(all);
            self.listing.complete = self.listing.count == all;
            self.data(data::BROWSE);
        }
        if let Some(left) = self.empty_left.filter(|l| *l > 0) {
            self.empty_left = Some(left.saturating_sub(ms));
            if left <= ms {
                self.listing.complete = true;
                self.listing.sorted = true;
                self.data(data::BROWSE);
                self.data(data::LIBRARY);
            }
        }
        if let Some(t) = tick(&mut self.text_pending) {
            self.text_win = t;
            self.data(data::TEXT);
        }
        if let Some((rows, left)) = self.sorted_later.take() {
            if left <= ms {
                self.rows = rows;
                self.listing.sorted = true;
                self.data(data::BROWSE);
            } else {
                self.sorted_later = Some((rows, left - ms));
            }
        }
        if let Some(left) = self.queue_pending.take() {
            if left <= ms {
                self.data(data::QUEUE);
            } else {
                self.queue_pending = Some(left - ms);
            }
        }
    }

    pub fn state(&self) -> PlayerState {
        let Some(q) = self.current() else { return PlayerState::default() };
        PlayerState {
            source: if self.playing { Source::Playing } else { Source::Paused },
            position_ms: self.position,
            duration_ms: self.opened.map_or(q.duration, |o| o.duration_ms),
            queue_pos: u32::try_from(self.pos).unwrap_or(0),
            queue_len: u32::try_from(self.queue.len()).unwrap_or(0),
            a_ms: self.a,
            b_ms: self.b,
            buffer_pct: 87,
            cpu_pct: 23,
            fixed_speed: self.fixed_speed(),
            max_speed: self.speed_cap,
            art: self.art_for.map_or(0, |s| s.max(1)),
        }
    }

    pub fn track(&self) -> Option<TrackInfo<'_>> {
        let q = self.current()?;
        if orpheus_midi::extension(&q.path).is_some() {
            // Synthesised at the DAC rate; no bit rate, no ReplayGain.
            return Some(TrackInfo {
                title: &q.title,
                artist: &q.artist,
                album: &q.album,
                file: q.file,
                path: &q.path,
                size: q.size,
                codec: "MIDI",
                sample_rate: 48_000,
                bits: 16,
                channels: 2,
                bitrate_kbps: 0,
                gain_cdb: None,
            });
        }
        let mp3 = Opened { codec: "MP3", sample_rate: 44_100, bits: 16, kbps: 320, duration_ms: 0 };
        let o = self.opened.unwrap_or(mp3);
        Some(TrackInfo {
            title: &q.title,
            artist: &q.artist,
            album: &q.album,
            file: q.file,
            path: &q.path,
            size: q.size,
            codec: o.codec,
            sample_rate: o.sample_rate,
            bits: o.bits,
            channels: 2,
            bitrate_kbps: o.kbps,
            gain_cdb: (self.pos == 0).then_some(-620),
        })
    }

    pub fn want_queue_file(&mut self, i: u32) {
        let mut e = DirEntry::new();
        self.queue_file = self.queue.get(i as usize).and_then(|q| {
            block_on(self.vol.as_mut()?.stat(&q.path, &mut e)).ok()?;
            let name = e.name().to_string();
            let kind = kind_of(&name, false);
            let modified = conv_time(e.modified());
            Some((
                i,
                HostEntry {
                    name,
                    kind,
                    size: e.size(),
                    modified,
                    file: q.file,
                    child: DirId::ROOT,
                    hidden: false,
                },
            ))
        });
    }

    pub fn queue_file(&self, i: u32) -> Option<Entry<'_>> {
        self.queue_file.as_ref().filter(|(at, _)| *at == i).map(|(_, e)| Entry {
            name: &e.name,
            kind: e.kind,
            size: e.size,
            modified: e.modified,
            file: e.file,
            child: e.child,
        })
    }

    pub fn queue_entry(&self, i: u32) -> Option<QueueEntry<'_>> {
        if self.queue_pending.is_some() {
            return None;
        }
        let q = self.queue.get(i as usize)?;
        Some(QueueEntry { title: &q.title, artist: &q.artist, duration_ms: q.duration })
    }

    pub fn art(&self, size: ArtSize) -> Option<&[u16]> {
        self.art_for?;
        Some(match size {
            ArtSize::Small => &self.art_small,
            ArtSize::Full => &self.art_full,
        })
    }

    /// `PictureService::show_picture`: decoded at once into the screen, or
    /// (`picio`) after the frame. Picture files are read from a second,
    /// read-only mount of the card (the service call cannot borrow the
    /// browsing volume mutably).
    pub fn show_picture(&self, g: &mut Gfx<'_>, r: Rect, req: PicReq) -> PicState {
        let s = g.to_screen(r);
        if s.w <= 0 || s.h <= 0 {
            return PicState::Nothing;
        }
        match req.src {
            PicSource::Art(size) if self.art(size).is_none() => return PicState::Nothing,
            _ if self.picio || req.keep => {
                self.waiting.set(Some((s, req)));
                return PicState::Pending;
            }
            _ => {}
        }
        self.paint(s, req, &mut |b, px| {
            g.image(r.x + b.x - s.x, r.y + b.y - s.y, b.w, px);
        })
    }

    /// `set:wallpaper=/Pictures/Lake.bmp`.
    pub fn store_wallpaper(&mut self, path: &str) -> anyhow::Result<()> {
        let data = read_card_file(&self.base, path).ok_or_else(|| anyhow::anyhow!("no file {path}"))?;
        let show = Show { fit: Fit::Cover, turns: 0 };
        let (px, _) =
            pictures::decode(&data, (128, 128), show, None).map_err(|e| anyhow::anyhow!("{path}: {e:?}"))?;
        anyhow::ensure!(self.photos.get_mut().set_wallpaper(&px), "not stored");
        Ok(())
    }

    /// After a frame: the picture it asked for into the frame buffer.
    /// `None`: none was; `held` under an overlay (the firmware's UI task).
    pub fn after_draw(&mut self, fb: &mut [u16], overlay: bool) -> Option<PicState> {
        if overlay {
            self.pic_held |= self.waiting.take().is_some();
            return None;
        }
        let (r, req) = self.waiting.take()?;
        let cut = self.picdrop > 0;
        self.picdrop = self.picdrop.saturating_sub(1);
        let end = if cut { r.y + r.h / 2 } else { 128 };
        let st = self.paint(r, req, &mut |b, px| {
            for (y, row) in (b.y..end).zip(px.chunks(b.w.unsigned_abs().into())) {
                let at = usize::from(y.unsigned_abs()) * 128 + usize::from(b.x.unsigned_abs());
                fb[at..at + row.len()].copy_from_slice(row);
            }
        });
        Some(if cut { PicState::Pending } else { st })
    }

    /// The overlay a picture was held for is gone: the screen is to be
    /// drawn again.
    pub fn unhold(&mut self, overlay: bool) -> bool {
        self.overlay = overlay;
        !overlay && std::mem::take(&mut self.pic_held)
    }

    /// What identifies a file's thumbnail and rotation: its place, name,
    /// size and date.
    fn photo_key(&self, f: FileRef) -> Option<ThumbKey> {
        let e = self.rows.iter().find(|e| e.file == f)?;
        let mut locator = [0u8; 16];
        for (i, v) in
            [0, f.dir, f.index, orpheus_library::journal::name_hash(&e.name)].into_iter().enumerate()
        {
            locator[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        let m = &e.modified;
        let mtime = fnv(&format!("{m:?}"));
        Some(ThumbKey { locator, file_size: e.size, mtime, rotation: 1, ..ThumbKey::default() })
    }

    /// The card task's work for a request: pixels for boxes of the panel.
    fn paint(&self, r: Rect, req: PicReq, out: &mut dyn FnMut(Rect, &[u16])) -> PicState {
        let (w, h) = (u16::try_from(r.w).unwrap_or(0), u16::try_from(r.h).unwrap_or(0));
        let mut photos = self.photos.borrow_mut();
        match req.src {
            PicSource::Art(size) => match self.art(size) {
                Some(px) if px.len() == usize::from(w) * usize::from(h) => {
                    out(r, px);
                    let n = u32::from(size.px().unsigned_abs());
                    PicState::Shown(PicInfo { width: n, height: n, ..PicInfo::default() })
                }
                _ => PicState::Nothing,
            },
            PicSource::Thumbs { first, need } => {
                let (mut shown, mut none) = (0, 0);
                photos.todo.clear();
                for i in (0..orpheus_apps::photos::CELLS).filter(|i| need & 1 << i != 0) {
                    let Some(e) = self.rows.get((first + i) as usize) else { continue };
                    let (Some(key), Some(path)) = (self.photo_key(e.file), self.file_paths.get(&e.file))
                    else {
                        continue;
                    };
                    match photos.thumb(key) {
                        Some((_, m)) if m.orig_w == 0 => none |= 1 << i,
                        Some((px, _)) => {
                            out(orpheus_apps::photos::cell(i).translate(r.x, r.y), &px);
                            shown |= 1 << i;
                        }
                        None => photos.todo.push(Todo { key, path: path.clone() }),
                    }
                }
                PicState::Thumbs { shown, none }
            }
            PicSource::Wallpaper { bg, alpha } => match photos.wallpaper() {
                Some(px) => {
                    let part: Vec<u16> = (r.y..r.y + r.h)
                        .flat_map(|y| {
                            (r.x..r.x + r.w).map(move |x| usize::from((y * 128 + x).unsigned_abs()))
                        })
                        .map(|i| orpheus_apps::photos::tint(px[i], bg, alpha))
                        .collect();
                    out(r, &part);
                    PicState::Shown(PicInfo { width: 128, height: 128, ..PicInfo::default() })
                }
                None => PicState::Nothing,
            },
            PicSource::File(f) => {
                let whole = req.at.is_none() && !req.fill && (w, h) == (128, 128);
                // The decoder memory is the audio decoder's while a track is
                // loaded (as on the player): what was shown before.
                if self.current().is_some() {
                    let Some(key) = self.photo_key(f) else { return PicState::Failed(PicError::Io) };
                    let turns = photos.turns(key);
                    let same = req.turns >= KEPT_TURNS || req.turns == turns;
                    return match photos.view(key).filter(|_| whole && !req.keep && same) {
                        Some((px, m)) => {
                            out(r, &px);
                            PicState::Shown(PicInfo {
                                width: m.orig_w.into(),
                                height: m.orig_h.into(),
                                reduced: m.approximate,
                                turns,
                                ..PicInfo::default()
                            })
                        }
                        None => PicState::Busy,
                    };
                }
                let Some(data) = self.file_paths.get(&f).and_then(|p| read_card_file(&self.base, p)) else {
                    return PicState::Failed(PicError::Io);
                };
                let key = self.photo_key(f);
                let turns = match key {
                    Some(k) if req.turns >= KEPT_TURNS => photos.turns(k),
                    _ => req.turns % KEPT_TURNS,
                };
                let fit = match req.at {
                    Some((x, y)) => Fit::Actual { x, y },
                    None if req.fill => Fit::Cover,
                    None => Fit::Contain,
                };
                let id = f.dir.rotate_left(16) ^ f.index;
                match pictures::decode(&data, (w, h), Show { fit, turns }, Some((&mut photos.marks, id))) {
                    Ok((px, mut info)) => {
                        out(r, &px);
                        if let Some(k) = key {
                            photos.set_turns(k, turns);
                            if whole {
                                let (w, h) = if info.sideways {
                                    (info.height, info.width)
                                } else {
                                    (info.width, info.height)
                                };
                                let sat = |v: u32| u16::try_from(v).unwrap_or(u16::MAX).max(1);
                                let m =
                                    ThumbMeta { orig_w: sat(w), orig_h: sat(h), approximate: info.reduced };
                                photos.keep_view(k, &m, &px);
                            }
                        }
                        info.stored = req.keep && photos.set_wallpaper(&px);
                        PicState::Shown(info)
                    }
                    Err(e) => PicState::Failed(e),
                }
            }
        }
    }

    /// The page of lyrics in memory, if it is the current track's.
    pub fn lyrics(&self) -> Option<lyrics::View<'_>> {
        let file = self.current()?.file;
        self.lyrics_page.as_ref().filter(|p| p.0.file == file).map(|(h, b)| lyrics::View::new(*h, b))
    }

    /// Get the page around the position unless there is one that covers it;
    /// true: there is a new one. By the firmware's own code
    /// (`orpheus_library::lyrics`), all its steps at once.
    pub fn want_lyrics(&mut self) -> bool {
        use orpheus_library::lyrics::{Ask, Did, MEM};
        let Some(q) = self.current() else { return false };
        let (file, ms, duration_ms) = (q.file, self.position, q.duration);
        if self.lyrics().is_some_and(|v| v.covers(ms, duration_ms)) {
            return false;
        }
        let mut mem = vec![0u8; MEM];
        if orpheus_midi::extension(&q.path).is_some() {
            let mut b = lyrics::Builder::new(&mut mem, ms);
            for (t, s) in &q.lyrics {
                b.timed(*t, s);
            }
            let h = b.head(file);
            self.lyrics_page = Some((h, mem));
            return true;
        }
        let mut desk = std::mem::take(&mut self.lyrics_desk);
        desk.ask(Ask { track: orpheus_fs::Locator { dir: file.dir, index: file.index }, ms, duration_ms });
        let mut e = orpheus_fs::DirEntry::new();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let head = loop {
            let cp = orpheus_meta::CodePage::default();
            match desk.step(self.volume(), &mut cx, &mut e, &mut mem, cp, || true) {
                Did::Page(h) => break h,
                Did::More => {}
                Did::Idle => return false,
            }
        };
        self.lyrics_desk = desk;
        self.lyrics_page = Some((head, mem));
        true
    }

    /// The Levels view, by the firmware's own arithmetic
    /// (`orpheus_dsp::spectrum`): from the sound the browser build plays
    /// ([`Media::heard`]), else from [`test_sound`]. Nothing plays: empty.
    pub fn levels(&self) -> Levels {
        use orpheus_dsp::spectrum;
        let (mut peak, mut bands) = ([0; 2], [0; spectrum::BANDS]);
        if self.playing {
            let pcm = self.heard.clone().unwrap_or_else(|| test_sound(self.position));
            for (c, p) in peak.iter_mut().enumerate() {
                let top = pcm.iter().skip(c).step_by(2).map(|v| v.unsigned_abs()).max();
                *p = spectrum::reading(top.unwrap_or(0));
            }
            let mut x = [0i16; spectrum::WORK];
            for (x, f) in x.iter_mut().zip(pcm.chunks_exact(2)) {
                *x = ((i32::from(f[0]) + i32::from(f[1])) / 2) as i16;
            }
            bands = spectrum::bands(&mut x);
        }
        let mut hold = self.hold.get();
        let marks = hold.update(peak);
        self.hold.set(hold);
        Levels { peak, hold: marks, bands }
    }

    pub fn resume_title(&self) -> Option<&str> {
        self.resume.as_ref().map(|q| q.title.as_str())
    }

    /// Set a resume point (as after a power cycle) for scripts.
    pub fn set_resume(&mut self, path: &str) {
        let f = self.file_paths.iter().find(|(_, p)| p.as_str() == path).map(|(f, _)| *f);
        let item = self.load_item(f.unwrap_or_default(), path);
        self.resume = Some(item);
        self.queue.clear();
        self.playing = false;
    }

    /// Paths of library tracks (every folder is read once).
    fn paths_of(&mut self, locs: &[orpheus_fs::Locator]) -> Vec<(FileRef, String)> {
        if !self.learnt_all {
            self.learnt_all = true;
            let mut q = vec![DirId::ROOT];
            while let Some(d) = q.pop() {
                for e in self.read_dir(d) {
                    if e.kind == EntryKind::Dir && !e.hidden {
                        q.push(e.child);
                    }
                }
            }
        }
        locs.iter()
            .filter_map(|l| {
                let f = FileRef { dir: l.dir, index: l.index };
                Some((f, self.file_paths.get(&f)?.clone()))
            })
            .collect()
    }

    /// `set:library=…`: `ready` builds the library from the card.
    pub fn set_library(&mut self, st: LibraryState) {
        self.library = st;
        if st == LibraryState::Ready && self.lib.is_none() {
            self.lib = SimLib::build(self.vol.as_mut().expect("mounted"));
            if self.lib.is_none() {
                self.library = LibraryState::Missing;
            }
        }
    }

    /// The open library (UI-5e: the tape's duplicate check).
    #[must_use]
    pub fn library_now(&self) -> Option<orpheus_library::Library> {
        self.lib.as_ref().map(SimLib::library)
    }

    /// The library updated after the player saved files (a tape): the
    /// next scan, as the firmware's update after a tape.
    pub fn library_update(&mut self) {
        if self.library == LibraryState::Ready
            && let Some(l) = SimLib::rebuild(self.vol.as_mut().expect("mounted"))
        {
            self.lib = Some(l);
        }
    }

    pub fn lib_open(&mut self, list: LibList) -> LibListing {
        if let Some(ms) = self.empty_after_ms {
            self.empty_left = Some(ms);
            self.empty_list = list;
            return LibListing { list, count: 0, complete: false };
        }
        if !list.in_library() {
            return self.lists.open(self.vol.as_mut().expect("mounted"), list);
        }
        self.lists.hide();
        let l = self.lib.as_mut().map(|lib| lib.open(self.vol.as_mut().expect("mounted"), list));
        l.unwrap_or(LibListing { list, count: 0, complete: true })
    }

    pub fn lib_listing(&self) -> LibListing {
        if let Some(left) = self.empty_left {
            return LibListing { list: self.empty_list, count: 0, complete: left == 0 };
        }
        if let Some(l) = self.lists.listing() {
            return l;
        }
        self.lib
            .as_ref()
            .map_or(LibListing { list: LibList::Artists, count: 0, complete: false }, SimLib::listing)
    }

    pub fn lib_row(&self, i: u32) -> Option<LibRow<'_>> {
        if self.lists.listing().is_some() {
            return self.lists.row(i);
        }
        self.lib.as_ref()?.row(i)
    }

    pub fn lib_position(&self, id: u32) -> Option<u32> {
        if self.lists.listing().is_some() {
            return self.lists.position(id);
        }
        self.lib.as_ref()?.position(id)
    }

    pub fn lib_letter(&self, i: u32) -> Option<char> {
        self.lib.as_ref().filter(|_| self.lists.listing().is_none())?.letter(i)
    }

    pub fn lib_seek_letter(&self, from: u32, forward: bool) -> Option<(u32, char)> {
        self.lib.as_ref().filter(|_| self.lists.listing().is_none())?.seek_letter(from, forward)
    }

    pub fn lib_now(&self) -> Option<LibNow> {
        self.lib.as_ref()?.now(self.current()?.file)
    }

    /// Make sure the paths under `dir_path` are known (scripts).
    pub fn learn(&mut self, dir_path: &str) {
        let mut d = DirId::ROOT;
        let mut path = String::new();
        let _ = self.read_dir(d);
        for part in dir_path.split('/').filter(|s| !s.is_empty()) {
            path = format!("{path}/{part}");
            if let Some((k, _)) = self.dir_paths.iter().find(|(_, p)| **p == path) {
                d = DirId(*k);
                let _ = self.read_dir(d);
            }
        }
    }

    pub fn bookmark_count(&self) -> u32 {
        u32::try_from(self.bookmarks.len()).unwrap_or(0)
    }

    pub fn bookmark(&self, i: u32) -> Option<Bookmark<'_>> {
        let (t, p) = self.bookmarks.get(i as usize)?;
        Some(Bookmark { title: t, position_ms: *p })
    }

    #[must_use]
    pub fn active(&self) -> bool {
        !self.queue.is_empty()
    }

    pub fn title_artist(&self) -> Option<(&str, &str, bool, u16)> {
        let q = self.current()?;
        let prog = u16::try_from(u64::from(self.position) * 1000 / u64::from(q.duration.max(1))).unwrap_or(0);
        Some((&q.title, &q.artist, self.playing, prog))
    }

    /// The dir id of a path learnt so far.
    pub fn dir_id(&self, path: &str) -> Option<DirId> {
        self.dir_paths.iter().find(|(_, p)| p.as_str() == path).map(|(k, _)| DirId(*k))
    }

    /// A folder at the card's root looked up as the firmware does
    /// (`Volume::stat`: the name compared without case), known from then
    /// on under its own name; `None` if there is none.
    pub fn find_root_dir(&mut self, path: &str) -> Option<DirId> {
        let mut e = DirEntry::new();
        block_on(self.vol.as_mut()?.stat(path, &mut e)).ok()?;
        if !e.is_dir() || e.first_cluster() == 0 {
            return None;
        }
        let d = DirId(e.first_cluster());
        self.dir_paths.insert(d.0, format!("/{}", e.name()));
        Some(d)
    }

    /// The path of a file listed before (USB Drive).
    #[must_use]
    pub fn file_path(&self, f: FileRef) -> Option<String> {
        self.file_paths.get(&f).cloned()
    }

    pub fn file_ref(&self, path: &str) -> Option<FileRef> {
        self.file_paths.iter().find(|(_, p)| p.as_str() == path).map(|(f, _)| *f)
    }
}
