//! The rest of Pictures on the player (AU-14b, 05 §7.6; feature `photos`):
//! the grid's thumbnails, full size, the remembered rotation, the wallpaper,
//! Delete. Everything runs in the card task.
//!
//! **Thumbnails.** A page asks for its cells' thumbnails as a [`PicJob`]
//! ([`thumbs`]): those in the cache (`/.orpheus/cache/thumbs`, `YTC1`
//! buckets) go into the frame buffer, the page's others are noted in
//! [`WANTED`]. The idle loop makes those one at a time ([`build`]), only
//! while nothing waits, and gives up as soon as something does; after each
//! one the screen hears `tag::THUMBS` and asks again. While a track is
//! loaded the decoder arena is the audio decoder's: nothing is made then,
//! and a page takes as many jobs as its chore budget asks for
//! (`audio::piece_left`).
//!
//! **Turns.** Card work spins on the RT executor, so outside a chore every
//! piece of 8 ms is followed by a [`rest`] as long as itself, as a
//! playlist's job is (`audio::job_piece`); decoding rests in
//! `pictures::run`. A thumbnail also gives way to an alert, to speech and
//! to a book ([`waiting`]): it may take seconds.
//!
//! **Memory.** The stream ring and the arena, borrowed from the idle loop
//! for one call (02 §1.3, the card task's way to the pool); while a track
//! is loaded nothing here has either. The static RAM of this file is
//! [`WANTED`].

use core::cell::Cell;
use core::future::poll_fn;
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::Poll;

use critical_section::Mutex;
use embassy_time::Timer;
use orpheus_apps::browse::EntryKind;
use orpheus_apps::photos::{CELLS, THUMB_H, THUMB_W, cell, tint};
use orpheus_apps::services::{FileRef, KEPT_TURNS, PicError, PicInfo, PicSource, PicState};
use orpheus_audio::{SeekSource, chore};
use orpheus_fs::{DirEntry, Locator, OpenMode};
use orpheus_img::marks::RowMarks;
use orpheus_img::scale::Layout;
use orpheus_img::thumb::{THUMBS, TURNS, ThumbKey, ThumbMeta, VIEWS, from_view};
use orpheus_img::{Fit, Info, Orient, Placement, Scaler, Target, exif, wall};

use crate::audio::{Ring, boost, now32};
use crate::media::{self, PicJob, Vol};
use crate::pictures::{
    CardFile, STRIDE, Stop, cached_meta, carve_u16, carve_u32, decoder_in, file_key, frame_buffer, job_box,
    open_bucket, pic_error, pic_info, run, show_cached, sized, store, ui_cancelled,
};

/// Rows of the listing (generation, first row, cells) that wait for a
/// thumbnail.
static WANTED: Mutex<Cell<(u32, u32, u16)>> = Mutex::new(Cell::new((0, 0, 0)));

/// The page's cells with a picture in them (low half) and with the broken
/// sign (high half): `pics status`, the suite's look at the grid it masks.
static GRID: AtomicU32 = AtomicU32::new(0);

/// `pics status` (RAM only).
pub fn status_command() -> bool {
    let (g, (_, _, w)) = (GRID.load(Ordering::Relaxed), critical_section::with(|cs| WANTED.borrow(cs).get()));
    crate::audio::reply(|r| {
        r.s(b"pics: shown=").u(u64::from((g & 0xFFFF).count_ones()));
        r.s(b" none=").u(u64::from((g >> 16).count_ones())).s(b" waiting=").u(u64::from(w.count_ones()));
    });
    true
}

/// The longest one thumbnail may take; then the cell keeps the plain picture
/// sign ([`ThumbMeta::SLOW`]) until the picture was seen whole.
const THUMB_US: u64 = 60_000_000;
/// A picture that took this long to show leaves its thumbnail too.
const SLOW_US: u32 = 3_000_000;

/// Card work of this length (µs) is followed by a rest.
const PIECE_US: u32 = 8_000;

/// Between two pieces of card work: thread mode's turn, as long as the work
/// since `t0`, once that is [`PIECE_US`]. Not in a chore of the playback
/// loop, which has its own budget and must not sleep.
async fn rest(t0: &mut u32) {
    let took = now32().wrapping_sub(*t0);
    if took >= PIECE_US && !crate::audio::in_piece() {
        // WAITS: rest
        Timer::after_micros(u64::from(chore::rest_us(took))).await;
        *t0 = now32();
    }
}

fn wanted_set(v: (u32, u32, u16)) {
    critical_section::with(|cs| WANTED.borrow(cs).set(v));
}

/// Row `i` of the listing, if it is a picture: its file; and the listing's
/// generation.
fn row(i: u32) -> (u32, Option<FileRef>) {
    critical_section::with(|cs| {
        let w = media::BROWSE.borrow(cs).borrow();
        (w.lgen, w.row(i).filter(|r| r.kind == EntryKind::Image).map(|r| r.file))
    })
}

/// The next picture that waits for a thumbnail.
fn next() -> Option<FileRef> {
    let (lgen, first, mut need) = critical_section::with(|cs| WANTED.borrow(cs).get());
    while need != 0 {
        let i = need.trailing_zeros();
        need &= need - 1;
        let (now, f) = row(first + i);
        if now != lgen {
            break;
        }
        if f.is_some() {
            wanted_set((lgen, first, need));
            return f;
        }
    }
    wanted_set((0, 0, 0));
    None
}

/// The idle loop has thumbnails to make.
pub fn due() -> bool {
    critical_section::with(|cs| WANTED.borrow(cs).get().2 != 0)
}

/// What identifies a file here (its entry is out of the future again).
async fn key_of(vol: &mut Vol, f: FileRef) -> Option<ThumbKey> {
    let serial = vol.serial();
    let mut e = DirEntry::new();
    vol.open_locator(Locator { dir: f.dir, index: f.index }, &mut e).await.ok()?;
    Some(file_key(serial, &e))
}

/// The grid's cells: thumbnails from the cache; the rest is noted.
pub async fn thumbs(vol: &mut Vol, j: &PicJob, first: u32, need: u16) -> PicState {
    let Some((x, y, w, h)) = job_box(j) else { return PicState::Nothing };
    let fb = frame_buffer(j);
    let (mut shown, mut none, mut missing, mut later) = (0u16, 0u16, 0u16, false);
    let mut lgen = 0;
    let mut t0 = now32();
    for i in (0..CELLS).filter(|&i| need & 1 << i != 0) {
        let (now, f) = row(first + i);
        lgen = now;
        let Some(f) = f else { continue };
        let r = cell(i);
        if r.x + r.w > w as i16 || r.y + r.h > h as i16 {
            continue;
        }
        rest(&mut t0).await;
        // While playing: the chore's budget; a key: back to the screen.
        if !crate::audio::piece_left() || ui_cancelled() {
            later = true;
            break;
        }
        let at = (y + r.y as usize) * STRIDE + x + r.x as usize;
        let Some(key) = key_of(vol, f).await else {
            none |= 1 << i;
            continue;
        };
        match show_cached(vol, &THUMBS, &sized(key, &THUMBS), fb, at).await {
            Some(m) if m.orig_w > 0 => shown |= 1 << i,
            // Neither: the cell keeps the plain picture sign.
            Some(ThumbMeta::SLOW) => {}
            Some(_) => none |= 1 << i,
            None => missing |= 1 << i,
        }
    }
    let page = critical_section::with(|cs| WANTED.borrow(cs).get());
    let was = if (page.0, page.1) == (lgen, first) { GRID.load(Ordering::Relaxed) } else { 0 };
    GRID.store(was | u32::from(none) << 16 | u32::from(shown), Ordering::Relaxed);
    wanted_set((lgen, first, missing));
    if later {
        // The screen asks for the others with its next job.
        media::ready(media::tag::THUMBS);
    }
    PicState::Thumbs { shown, none }
}

/// While a track is loaded: `j`, if it asks for thumbnails or for a picture
/// (as the viewer showed it before).
pub async fn cached_job(vol: &mut Vol, j: &PicJob) -> bool {
    if !matches!(j.req.src, PicSource::Thumbs { .. } | PicSource::File(_)) {
        return false;
    }
    if media::picture_start(j) {
        let st = match j.req.src {
            PicSource::Thumbs { first, need } => thumbs(vol, j, first, need).await,
            PicSource::File(f) => view(vol, j, f).await,
            _ => PicState::Nothing,
        };
        media::picture_done(j, st);
    }
    true
}

/// Make the next thumbnail (the idle loop).
pub async fn build(vol: &mut Vol, ring: &mut Ring, arena: &mut [u8]) {
    let Some(f) = next() else { return };
    let mut t0 = now32();
    let mut e = DirEntry::new();
    if vol.open_locator(Locator { dir: f.dir, index: f.index }, &mut e).await.is_err() {
        return;
    }
    let key = sized(file_key(vol.serial(), &e), &THUMBS);
    if cached_meta(vol, &THUMBS, &key).await.is_some() {
        media::ready(media::tag::THUMBS);
        return;
    }
    boost(true);
    let turns = turns(vol, &key).await;
    rest(&mut t0).await;
    let r = make(vol, ring, arena, &e, turns).await;
    t0 = now32();
    boost(false);
    let meta = match r {
        Ok(m) => m,
        // Something waits: this one again when the page asks.
        Err(Stop::Cancelled) => {
            let (lgen, first, need) = critical_section::with(|cs| WANTED.borrow(cs).get());
            for i in 0..CELLS {
                let (now, g) = row(first + i);
                if now == lgen && g == Some(f) {
                    wanted_set((lgen, first, need | 1 << i));
                }
            }
            return;
        }
        // The card, not the picture: nothing is remembered.
        Err(Stop::Io) => return,
        Err(Stop::Late) => ThumbMeta::SLOW,
        Err(Stop::Img(_)) => ThumbMeta::default(),
    };
    let n = usize::from(THUMBS.w) * usize::from(THUMBS.h);
    let Some((px, _)) = carve_u16(arena, n) else { return };
    if meta.orig_w == 0 {
        px.fill(0);
    }
    if store(vol, &THUMBS, &key, &meta, px).await && vol.flush().await.is_ok() {
        media::ready(media::tag::THUMBS);
    }
    rest(&mut t0).await;
}

/// Something waits that must not wait for a thumbnail: a request, an alert,
/// speech, a book.
fn waiting() -> bool {
    crate::audio::work_waiting()
        || crate::audio::ALERT.load(Ordering::Relaxed)
        || crate::speech::speaking()
        || crate::books::wants_idle()
}

/// The thumbnail of `e` into the first pixels of `arena`: from the
/// camera's own if there is one that fits, else from the picture.
async fn make(
    vol: &mut Vol,
    ring: &mut Ring,
    arena: &mut [u8],
    e: &DirEntry,
    turns: u8,
) -> Result<ThumbMeta, Stop> {
    let mut f = vol.open_entry(e).map_err(|_| Stop::Io)?;
    let size = u32::try_from(f.size()).unwrap_or(u32::MAX);
    let (cw, ch) = (THUMB_W as u16, THUMB_H as u16);
    let min = if turns % 2 == 1 { (ch, cw) } else { (cw, ch) };
    let small = poll_fn(|cx| {
        Poll::Ready(exif::find(&mut CardFile { vol: &mut *vol, cx, f: &mut f }, size, min).ok().flatten())
    })
    .await;
    let rotate = Orient::quarter_turns(turns);
    let mut r = Err(Stop::Io);
    for part in [small, None] {
        ring.reset(f.size());
        let mut p = Placement { fit: Fit::Cover, rotate, ..Placement::fit(cw, ch) };
        if let Some(t) = part {
            p.rotate = t.orient.then(rotate);
            if ring.seek(u64::from(t.off)).is_err() {
                continue;
            }
        }
        r = make_from(vol, ring, &mut f, arena, p).await;
        match (&mut r, part) {
            (Ok(m), Some(t)) => (m.orig_w, m.orig_h) = (t.full_width, t.full_height),
            // (A damaged one of the camera: the picture itself.)
            (Err(Stop::Img(_)), Some(_)) => continue,
            _ => {}
        }
        break;
    }
    let _ = vol.close(f).await;
    r
}

async fn make_from(
    vol: &mut Vol,
    ring: &mut Ring,
    f: &mut orpheus_fs::File,
    arena: &mut [u8],
    p: Placement,
) -> Result<ThumbMeta, Stop> {
    let n = usize::from(p.w) * usize::from(p.h);
    let (px, rest) = carve_u16(arena, n).ok_or(Stop::Io)?;
    let (work, rest) = carve_u32(rest, Scaler::need_words(usize::from(p.w))).ok_or(Stop::Io)?;
    let t = Target { buf: px, stride: usize::from(p.w), x: 0, y: 0 };
    let mut sink = Scaler::new(work, p, t).map_err(|_| Stop::Io)?;
    let dec = decoder_in(rest).ok_or(Stop::Io)?;
    run(vol, ring, f, dec, &mut sink, waiting, THUMB_US).await?;
    let i = dec.info().ok_or(Stop::Io)?;
    let sat = |v: u32| u16::try_from(v).unwrap_or(u16::MAX).max(1);
    Ok(ThumbMeta { orig_w: sat(i.width), orig_h: sat(i.height), approximate: i.interlaced })
}

// ------------------------------------------------------------ rotation

/// The rotation remembered for `key`'s file.
async fn turns(vol: &mut Vol, key: &ThumbKey) -> u8 {
    let k = sized(*key, &TURNS);
    let mut px = [0u16];
    let hit = show_cached(vol, &TURNS, &k, &mut px, 0).await;
    if hit.is_some() { (px[0] & 3) as u8 } else { 0 }
}

/// Remember it; the thumbnail and the view are made anew.
async fn set_turns(vol: &mut Vol, key: &ThumbKey, turns: u8) {
    let k = sized(*key, &TURNS);
    let mut t0 = now32();
    if !store(vol, &TURNS, &k, &ThumbMeta::default(), &[u16::from(turns)]).await {
        return;
    }
    rest(&mut t0).await;
    for kind in [&THUMBS, &VIEWS] {
        let k = sized(*key, kind);
        if cached_meta(vol, kind, &k).await.is_some()
            && let Some(mut f) = open_bucket(vol, kind, &k, true).await
        {
            let _ = poll_fn(|cx| {
                Poll::Ready(kind.forget(&mut CardFile { vol: &mut *vol, cx, f: &mut f }, &k).is_ok())
            })
            .await;
            let _ = vol.close(f).await;
        }
    }
    let _ = vol.flush().await;
}

/// The thumbnail of a picture just shown whole, if it has none: decoding it
/// again for the grid would take as long again.
async fn thumb_of_view(
    vol: &mut Vol,
    arena: &mut [u8],
    key: &ThumbKey,
    i: Info,
    fb: &[u16],
    (x, y): (usize, usize),
    lay: Layout,
) {
    let key = sized(*key, &THUMBS);
    if cached_meta(vol, &THUMBS, &key).await.is_some_and(|m| m.orig_w > 0) {
        return;
    }
    let (w, h) = (u16::from(THUMBS.w), u16::from(THUMBS.h));
    let Some((work, rest)) = carve_u32(arena, Scaler::need_words(usize::from(w))) else { return };
    let Some((px, _)) = carve_u16(rest, usize::from(w) * usize::from(h)) else { return };
    let Some(view) = fb.get(y * STRIDE + x..) else { return };
    let Some(px) = from_view(view, STRIDE, &lay, work, px, (w, h)) else { return };
    let sat = |v: u32| u16::try_from(v).unwrap_or(u16::MAX).max(1);
    let meta = ThumbMeta { orig_w: sat(i.width), orig_h: sat(i.height), approximate: i.interlaced };
    if store(vol, &THUMBS, &key, &meta, px).await {
        let _ = vol.flush().await;
    }
}

// ------------------------------------------------------------ the viewer

/// A picture file into the job's box: whole, filling it, or a part at full
/// size; with its remembered rotation; kept as the wallpaper if asked.
pub async fn show_file(vol: &mut Vol, ring: &mut Ring, arena: &mut [u8], j: &PicJob, f: FileRef) -> PicState {
    let Some((x, y, w, h)) = job_box(j) else { return PicState::Failed(PicError::Io) };
    let mut e = DirEntry::new();
    if vol.open_locator(Locator { dir: f.dir, index: f.index }, &mut e).await.is_err() {
        return PicState::Failed(PicError::Io);
    }
    let key = file_key(vol.serial(), &e);
    let kept = turns(vol, &key).await;
    let quarter = if j.req.turns >= KEPT_TURNS { kept } else { j.req.turns };
    let Ok(mut file) = vol.open_entry(&e) else { return PicState::Failed(PicError::Io) };
    ring.reset(file.size());
    let large = PicState::Failed(PicError::TooLarge);
    // The row marks of a large JPEG stay at the arena's end from one part
    // to the next, if nothing else used it.
    let Some((rest, marks)) = RowMarks::at_end(arena) else { return large };
    marks.open(orpheus_img::thumb::crc32(0, &key.to_bytes()));
    let Some((work, rest)) = carve_u32(rest, Scaler::need_words(usize::from(w.max(h)))) else { return large };
    let p = Placement {
        fit: match j.req.at {
            Some((x, y)) => Fit::Actual { x, y },
            None if j.req.fill => Fit::Cover,
            None => Fit::Contain,
        },
        rotate: Orient::quarter_turns(quarter),
        ..Placement::fit(w, h)
    };
    let fb = frame_buffer(j);
    let Ok(mut sink) = Scaler::new(work, p, Target { buf: &mut *fb, stride: STRIDE, x, y }) else {
        return large;
    };
    let Some(dec) = decoder_in(rest) else { return large };
    dec.set_marks(marks);
    let mut t0 = now32();
    let r = run(vol, ring, &mut file, dec, &mut sink, ui_cancelled, u64::MAX).await;
    let took = now32().wrapping_sub(t0);
    let lay = sink.layout();
    let info = dec.info();
    if let Some((_, marks)) = RowMarks::at_end(arena) {
        marks.close();
    }
    let _ = vol.close(file).await;
    match r {
        Ok(()) => {}
        Err(Stop::Cancelled) => return PicState::Pending,
        Err(Stop::Io | Stop::Late) => return PicState::Failed(PicError::Io),
        Err(Stop::Img(e)) => return PicState::Failed(pic_error(e)),
    }
    let Some(i) = info else { return PicState::Failed(PicError::Corrupt) };
    if quarter != kept {
        set_turns(vol, &key, quarter).await;
    }
    if whole(j) {
        keep_view(vol, &key, i, fb).await;
    }
    if took >= SLOW_US && p.fit == Fit::Contain {
        t0 = now32();
        thumb_of_view(vol, arena, &key, i, &*fb, (x, y), lay).await;
        self::rest(&mut t0).await;
    }
    let stored = j.req.keep && keep(vol, fb).await;
    PicState::Shown(PicInfo { sideways: i.orient.swap, turns: quarter, stored, ..pic_info(i) })
}

/// The whole picture on the whole panel: what the cache of views holds.
fn whole(j: &PicJob) -> bool {
    j.req.at.is_none() && !j.req.fill && usize::from(j.w) == STRIDE && usize::from(j.h) == STRIDE
}

/// Keep what the panel shows for the time when music plays, once.
async fn keep_view(vol: &mut Vol, key: &ThumbKey, i: orpheus_img::Info, fb: &[u16]) {
    let k = sized(*key, &VIEWS);
    if cached_meta(vol, &VIEWS, &k).await.is_some() {
        return;
    }
    // (The size as it is seen, without the user's rotation.)
    let (w, h) = if i.orient.swap { (i.height, i.width) } else { (i.width, i.height) };
    let sat = |v: u32| u16::try_from(v).unwrap_or(u16::MAX).max(1);
    let meta = ThumbMeta { orig_w: sat(w), orig_h: sat(h), approximate: i.interlaced };
    let mut t0 = now32();
    if store(vol, &VIEWS, &k, &meta, fb).await {
        let _ = vol.flush().await;
    }
    rest(&mut t0).await;
}

/// While a track is loaded: the picture as the viewer showed it before, or
/// `Busy`.
pub async fn view(vol: &mut Vol, j: &PicJob, f: FileRef) -> PicState {
    if !whole(j) || j.req.keep {
        return PicState::Busy;
    }
    let Some(key) = key_of(vol, f).await else { return PicState::Failed(PicError::Io) };
    let turns = turns(vol, &key).await;
    if j.req.turns < KEPT_TURNS && j.req.turns != turns {
        return PicState::Busy;
    }
    match show_cached(vol, &VIEWS, &sized(key, &VIEWS), frame_buffer(j), 0).await {
        Some(m) if m.orig_w > 0 => PicState::Shown(PicInfo {
            width: u32::from(m.orig_w),
            height: u32::from(m.orig_h),
            reduced: m.approximate,
            turns,
            ..PicInfo::default()
        }),
        _ => PicState::Busy,
    }
}

// ------------------------------------------------------------ wallpaper

/// The frame as the wallpaper: into the file's other half, then its head;
/// the old one stays until then.
async fn keep(vol: &mut Vol, fb: &[u16]) -> bool {
    let mut t0 = now32();
    let _ = vol.create_dir("/.orpheus").await;
    let Ok(mut f) = vol.open(wall::PATH, OpenMode::Create).await else { return false };
    let p = poll_fn(|cx| {
        Poll::Ready(wall::begin(&mut CardFile { vol: &mut *vol, cx, f: &mut f }, fb).ok().flatten())
    })
    .await;
    let mut ok = false;
    if let Some(p) = p
        && vol.flush_file(&mut f).await.is_ok()
        && vol.flush().await.is_ok()
    {
        rest(&mut t0).await;
        ok = poll_fn(|cx| {
            Poll::Ready(wall::commit(&mut CardFile { vol: &mut *vol, cx, f: &mut f }, p).is_ok())
        })
        .await;
    }
    vol.close(f).await.is_ok() && vol.flush().await.is_ok() && ok
}

/// Rows of the wallpaper read as one piece (8 KiB).
const BAND: usize = 32;

/// `j`, if it asks for the wallpaper. Before `pictures::serve_*` and in no
/// bank (stack.toml `bank_free`): Home asks after every step of its focus,
/// and Home changes no bank (02 §3.7).
pub async fn wallpaper_job(vol: &mut Vol, j: &PicJob) -> bool {
    let PicSource::Wallpaper { bg, alpha } = j.req.src else { return false };
    if media::picture_start(j) {
        let st = wallpaper(vol, j, bg, alpha).await;
        media::picture_done(j, st);
    }
    true
}

/// The box's part of the wallpaper, mixed into `bg`.
async fn wallpaper(vol: &mut Vol, j: &PicJob, bg: u16, alpha: u8) -> PicState {
    let Some((x, y, w, h)) = job_box(j) else { return PicState::Nothing };
    let Ok(mut f) = vol.open(wall::PATH, OpenMode::Read).await else { return PicState::Nothing };
    let Some(out) = frame_buffer(j).get_mut(y * STRIDE + x..) else { return PicState::Nothing };
    let (w, h) = (usize::from(w), usize::from(h));
    let mut t0 = now32();
    let mut r = Ok(None);
    for row in (0..h).step_by(BAND) {
        let part = (x, y + row, w, BAND.min(h - row));
        r = poll_fn(|cx| {
            let c = &mut CardFile { vol: &mut *vol, cx, f: &mut f };
            Poll::Ready(match wall::current(c) {
                Ok(Some(s)) => {
                    wall::show(c, s, part, &mut out[row * STRIDE..], STRIDE, |p| tint(p, bg, alpha)).map(Some)
                }
                Ok(None) => Ok(None),
                Err(()) => Err(()),
            })
        })
        .await;
        if r != Ok(Some(true)) || row + BAND >= h {
            break;
        }
        rest(&mut t0).await;
    }
    let _ = vol.close(f).await;
    match r {
        Ok(Some(true)) => {
            PicState::Shown(PicInfo { width: STRIDE as u32, height: STRIDE as u32, ..PicInfo::default() })
        }
        Ok(None) => PicState::Nothing,
        _ => PicState::Failed(PicError::Io),
    }
}

// ------------------------------------------------------------ delete

/// Delete the picture `f` (the screen asked, with its name). Only a
/// picture: whatever else is at that place by now stays. (With `playlists`
/// the desk deletes files.)
#[cfg(not(feature = "playlists"))]
pub async fn delete(vol: &mut Vol, f: FileRef) -> bool {
    let at = Locator { dir: f.dir, index: f.index };
    let t0 = atj2157_hal::time::now_us();
    let mut e = DirEntry::new();
    let mut ok = false;
    if vol.open_locator(at, &mut e).await.is_ok()
        && orpheus_apps::browse::kind_of(e.name(), e.is_dir()) == EntryKind::Image
    {
        vol.set_write_prefix(None);
        ok = vol.remove_file_at(at, e.name()).await.is_ok() && vol.flush().await.is_ok();
        vol.set_write_prefix(Some("/.orpheus"));
    }
    let mut l = atj2157_hal::log::LineBuf::new();
    l.push_str(if ok { "photos: deleted, " } else { "photos: not deleted, " });
    l.push_u32(((atj2157_hal::time::now_us() - t0) / 1000) as u32).push_str(" ms");
    l.emit();
    ok
}
