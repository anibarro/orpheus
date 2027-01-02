//! Pictures › viewer (05 §7.6): one picture of the current listing, full
//! screen, decoded by the service straight into the frame buffer
//! (`PictureService`). Prev/Next go to the neighbouring pictures of the
//! listing, OK switches between fit (letterboxed) and fill (cropped),
//! Up/Down rotate by a quarter turn; the menu has the slideshow, its
//! interval, rotation, fill and the picture's details.
//!
//! The browser is the Files screen in its Pictures mode (folders and
//! pictures only).
//!
//! With the feature `photos` (AU-14b) OK goes on from fill to full size,
//! where the direction keys move the shown part ([`Pan`]) and Prev/Next at
//! an edge go to the neighbour; a rotation is remembered for the file; the
//! menu has Set as wallpaper, Delete and the slideshow's Shuffle and Repeat.

use orpheus_ui::color::Color;
use orpheus_ui::event::{Event, Instant, Key, KeyPhase, ServiceEvent, Source, UiEvent};
use orpheus_ui::font::FontId;
use orpheus_ui::gfx::{Align, Gfx};
use orpheus_ui::menu::MenuBuilder;
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Resume, Screen, Wants};
use orpheus_ui::text::StrBuf;
#[cfg(feature = "photos")]
use orpheus_ui::widgets::dialog::DialogSpec;

use crate::browse::{EntryKind, FileRef};
use crate::icons;
#[cfg(feature = "photos")]
use crate::photos::{Pan, shuffled};
#[cfg(feature = "photos")]
use crate::services::{FileOp, KEPT_TURNS, other, playlist_event};
use crate::services::{PicError, PicInfo, PicReq, PicSource, PicState, Services, data};
#[cfg(feature = "photos")]
use crate::settings::id;
use crate::strings::{Lang, Str};

/// Slideshow intervals offered (seconds); the default is the second.
const INTERVALS: [u8; 4] = [2, 5, 10, 30];

// Menu ids.
/// The viewer is black in every theme; its text is light grey and white.
const WHITE: Color = 0xFFFF;
const DIM: Color = 0xAD55;

const M_SLIDESHOW: u16 = 1;
const M_INTERVAL: u16 = 2;
const M_INTERVAL_0: u16 = 20;
const M_ROT_LEFT: u16 = 3;
const M_ROT_RIGHT: u16 = 4;
const M_FILL: u16 = 5;
const M_DETAILS: u16 = 6;
#[cfg(feature = "photos")]
const M_WALLPAPER: u16 = 7;
#[cfg(feature = "photos")]
const M_DELETE: u16 = 8;
#[cfg(feature = "photos")]
const M_SHUFFLE: u16 = 9;
#[cfg(feature = "photos")]
const M_REPEAT: u16 = 10;
#[cfg(feature = "photos")]
const DLG_DELETE: u16 = 1;

/// Pixels a key press moves the full-size view, and each repeat of a held
/// one.
#[cfg(feature = "photos")]
const PAN: (u32, u32) = (64, 32);

/// Where a search for a picture ended.
enum Found {
    At(u32, FileRef),
    /// Row `.0` is not loaded yet (asked for; `Event::Data(BROWSE)` follows).
    Wait(u32),
    None,
}

/// A search for the next picture to show.
#[derive(Clone, Copy, Debug)]
struct Seek {
    from: u32,
    forward: bool,
    /// At the end of the listing, go on from the other end (slideshow).
    wrap: bool,
}

#[derive(Default)]
pub struct PictureScreen {
    lang: Lang,
    row: u32,
    file: Option<FileRef>,
    fill: bool,
    turns: u8,
    /// A final outcome for the current picture, fill and rotation (not
    /// `Shown`: the frame buffer does not keep a picture).
    result: Option<PicState>,
    info: Option<PicInfo>,
    /// Waiting for `Event::Data(PICTURE)`.
    pending: bool,
    /// The picture arrived in the frame buffer: mark it at the next draw.
    arrived: bool,
    seek: Option<Seek>,
    slideshow: bool,
    /// Index into [`INTERVALS`] + 1 (0: the default).
    interval: u8,
    shown_at: Instant,
    #[cfg(feature = "photos")]
    more: More,
}

/// The state of what AU-14b added.
#[cfg(feature = "photos")]
#[derive(Default)]
struct More {
    /// Full size: the part shown.
    pan: Option<Pan>,
    /// The part moved: only the hint is drawn until the key is up; then the
    /// part is asked for, over the old one.
    moved: bool,
    ask: bool,
    /// What is shown becomes the wallpaper.
    wallpaper: bool,
    /// The file Delete's question is about: the slideshow goes on under it.
    asked: FileRef,
    asked_row: u32,
    /// It is being deleted.
    deleting: bool,
    /// The shown file was deleted: without one after it, go back.
    back: bool,
    /// Nothing is left to show.
    leave: bool,
    /// The slideshow: place in the shuffled order and the order's seed; the
    /// place waits for its row; ends at the end.
    shuffle: Option<(u32, u32)>,
    waits: bool,
    once: bool,
    /// Music plays: pictures passed over since the last one that showed.
    passed: u32,
}

impl PictureScreen {
    /// The screen argument: row of the listing to start at (the first
    /// picture at or after it is shown), and whether the slideshow runs.
    #[must_use]
    pub const fn arg(row: u32, slideshow: bool) -> u32 {
        (row & 0x7FFF_FFFF) | if slideshow { 0x8000_0000 } else { 0 }
    }

    fn interval_s(&self) -> u8 {
        let i = if self.interval == 0 { 1 } else { usize::from(self.interval - 1) };
        INTERVALS[i.min(INTERVALS.len() - 1)]
    }

    fn req(&self, f: FileRef) -> PicReq {
        #[cfg(not(feature = "photos"))]
        {
            PicReq::of(PicSource::File(f), self.fill, self.turns)
        }
        #[cfg(feature = "photos")]
        PicReq {
            at: self.more.pan.map(|p| (p.x, p.y)),
            keep: self.more.wallpaper,
            ..PicReq::of(PicSource::File(f), self.fill, self.turns)
        }
    }

    /// OK: whole, filling the screen, full size (from its middle).
    fn zoom(&mut self) {
        #[cfg(feature = "photos")]
        {
            if self.more.pan.take().is_some() {
                self.fill = false;
                return;
            }
            if self.fill
                && let Some((w, h)) = self.shown_size()
            {
                self.more.pan = Some(Pan::middle(w, h));
                return;
            }
        }
        self.fill = !self.fill;
    }

    /// The nearest picture from `s.from` in its direction (within the
    /// loaded window; a row outside it is asked for).
    fn find<S: Services + ?Sized>(svc: &mut S, s: Seek) -> Found {
        let count = svc.listing().count;
        let mut i = s.from;
        loop {
            if i >= count {
                return Found::None;
            }
            match svc.entry(i) {
                None => {
                    let first = if s.forward { i } else { i.saturating_sub(8) };
                    svc.want(first, 9);
                    return Found::Wait(i);
                }
                Some(e) if e.kind == EntryKind::Image => return Found::At(i, e.file),
                Some(_) => {}
            }
            i = if s.forward {
                i + 1
            } else {
                match i.checked_sub(1) {
                    Some(j) => j,
                    None => return Found::None,
                }
            };
        }
    }

    /// Carry on with the search in `self.seek`; true if the picture changed.
    fn resolve<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) -> bool {
        let Some(s) = self.seek else { return false };
        match Self::find(cx.svc, s) {
            Found::At(row, f) => {
                self.seek = None;
                self.show(cx, row, f);
                true
            }
            Found::Wait(row) => {
                self.seek = Some(Seek { from: row, ..s });
                false
            }
            Found::None => {
                let count = cx.svc.listing().count;
                #[cfg(feature = "photos")]
                if self.more.back {
                    if count == 0 && !cx.svc.listing().complete {
                        // The folder is being listed again.
                        return false;
                    }
                    if s.forward && count > 0 {
                        self.seek =
                            Some(Seek { from: count.min(self.row.max(1)) - 1, forward: false, wrap: false });
                        return self.resolve(cx);
                    }
                    self.more.leave = true;
                }
                if s.wrap && count > 0 {
                    // Once around: the next search does not wrap again.
                    let from = if s.forward { 0 } else { count - 1 };
                    self.seek = Some(Seek { from, wrap: false, ..s });
                    return self.resolve(cx);
                }
                self.seek = None;
                #[cfg(feature = "photos")]
                if self.more.once {
                    self.slideshow = false;
                }
                if self.file.is_none() {
                    cx.ui.redraw();
                }
                false
            }
        }
    }

    fn show<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, row: u32, f: FileRef) {
        self.row = row;
        self.file = Some(f);
        #[cfg(not(feature = "photos"))]
        {
            self.turns = 0;
        }
        #[cfg(feature = "photos")]
        {
            self.turns = KEPT_TURNS;
            self.more = More {
                shuffle: self.more.shuffle,
                once: self.more.once,
                passed: self.more.passed,
                asked: self.more.asked,
                asked_row: self.more.asked_row,
                deleting: self.more.deleting,
                ..More::default()
            };
        }
        self.result = None;
        self.info = None;
        self.pending = false;
        self.arrived = false;
        self.shown_at = cx.now;
        cx.svc.focus_hint(f);
        cx.ui.redraw();
    }

    fn step<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, forward: bool) {
        #[cfg(feature = "photos")]
        if self.slideshow && self.more.shuffle.is_some() {
            self.shuffle_step(cx, Some(forward));
            return;
        }
        let from = if forward {
            self.row.saturating_add(1)
        } else {
            match self.row.checked_sub(1) {
                Some(r) => r,
                None if self.slideshow => u32::MAX,
                None => return,
            }
        };
        #[cfg(not(feature = "photos"))]
        let wrap = self.slideshow;
        #[cfg(feature = "photos")]
        let wrap = self.slideshow && !self.more.once;
        self.seek = Some(Seek { from, forward, wrap });
        self.resolve(cx);
    }

    /// Same picture, new fill or rotation.
    fn again<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        self.result = None;
        self.pending = false;
        self.arrived = false;
        cx.ui.redraw();
    }

    fn message(&self, g: &mut Gfx<'_>, cause: Str, action: Option<Str>) {
        let (w, h) = g.size();
        let dim = DIM;
        g.icon2((w - 24) / 2, 20, &icons::PICTURES, dim);
        let text = WHITE;
        let cause = self.lang.get(cause);
        let mut y = 62;
        let pitch = g.line_pitch(cause, FontId::UiBold);
        g.wrap(cause, FontId::UiBold, w - 12, |g, line| {
            if y <= h - 2 {
                g.text_in(6, y, w - 12, line, FontId::UiBold, text, Align::Center);
            }
            y += pitch;
        });
        if let Some(a) = action {
            y += 2;
            let a = self.lang.get(a);
            let pitch = g.line_pitch(a, FontId::Ui);
            g.wrap(a, FontId::Ui, w - 12, |g, line| {
                if y <= h - 2 {
                    g.text_in(6, y, w - 12, line, FontId::Ui, dim, Align::Center);
                }
                y += pitch;
            });
        }
    }

    fn draw_state(&self, g: &mut Gfx<'_>, st: PicState) {
        match st {
            PicState::Busy => self.message(g, Str::PicBusy, Some(Str::PicBusyAction)),
            PicState::Failed(e) => {
                let why = match e {
                    PicError::Unsupported => Str::PicUnsupported,
                    PicError::Corrupt => Str::PicCorrupt,
                    PicError::TooLarge => Str::PicTooLarge,
                    PicError::Io => Str::PicIo,
                };
                self.message(g, Str::PicFailed, Some(why));
            }
            PicState::Nothing => self.message(g, Str::PicFailed, None),
            PicState::Pending => {
                let (w, h) = g.size();
                let dim = DIM;
                g.text_in(0, h / 2 + 4, w, self.lang.get(Str::PicLoading), FontId::Ui, dim, Align::Center);
            }
            _ => {}
        }
    }

    fn details(&self) -> StrBuf<48> {
        let mut b = StrBuf::new();
        if let Some(i) = self.info {
            b.push_u32(i.width);
            b.push_str(" × ");
            b.push_u32(i.height);
            if let Some(f) = i.format {
                b.push_str(" · ");
                b.push_str(f.name());
            }
        }
        b
    }
}

#[cfg(feature = "photos")]
impl PictureScreen {
    /// The slideshow passes over the picture: music plays and there is no
    /// view of it, and not every picture was tried.
    fn passes<S: Services + ?Sized>(&self, svc: &S) -> bool {
        self.slideshow && self.result == Some(PicState::Busy) && self.more.passed < svc.listing().count
    }

    /// The picture's size as it is shown (EXIF orientation and rotation).
    fn shown_size(&self) -> Option<(u32, u32)> {
        let i = self.info?;
        let turned = i.sideways != (i.turns % 2 == 1);
        Some(if turned { (i.height, i.width) } else { (i.width, i.height) })
    }

    /// Rotate from what is shown now (the remembered rotation, once known).
    fn rotate(&mut self, by: u8) {
        let now = if self.turns == KEPT_TURNS { self.info.map_or(0, |i| i.turns) } else { self.turns };
        self.turns = (now + by) % 4;
        self.more.pan = None;
    }

    /// The slideshow's next picture in the shuffled order; `None`: go on
    /// with the place that waited for its row.
    fn shuffle_step<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, mut go: Option<bool>) {
        let count = cx.svc.listing().count;
        self.more.waits = false;
        for _ in 0..=count {
            let Some((mut pos, mut seed)) = self.more.shuffle else { return };
            match go {
                Some(true) => pos = pos.wrapping_add(1),
                Some(false) => pos = pos.min(count).checked_sub(1).unwrap_or(count.saturating_sub(1)),
                None => {}
            }
            if pos >= count {
                if self.more.once {
                    self.slideshow = false;
                    return;
                }
                (pos, seed) = (0, seed.wrapping_add(1));
            }
            self.more.shuffle = Some((pos, seed));
            let row = shuffled(pos, count, seed);
            match cx.svc.entry(row).map(|e| (e.kind, e.file)) {
                None => {
                    if count > 0 {
                        cx.svc.want(row, 1);
                        self.more.waits = true;
                    }
                    return;
                }
                Some((EntryKind::Image, f)) if Some(f) != self.file => {
                    self.show(cx, row, f);
                    return;
                }
                Some(_) => go = go.or(Some(true)),
            }
        }
    }

    /// The answer to Delete's question was yes.
    fn delete<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        // `other::PLAYLIST` says how it went; the picture stays until then.
        self.more.deleting = cx.svc.file_op(FileOp::Delete(self.more.asked));
        if !self.more.deleting {
            cx.ui.toast(self.lang.get(Str::CouldNotChange));
        }
    }

    /// A file was deleted.
    fn deleted<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        cx.svc.refresh();
        if !core::mem::take(&mut self.more.deleting) {
            return;
        }
        // The one shown, or (a slideshow went on under the question)
        // another: the shown picture stays then, at its new place.
        let forward = Seek { from: self.row, forward: true, wrap: false };
        match self.file {
            Some(f) if f != self.more.asked => {
                // (Where the listing is still being made: a row up if the
                // deleted one was above; `BROWSE` says for sure.)
                let up = u32::from(self.more.asked_row < self.row);
                self.row = cx.svc.position(f).unwrap_or(self.row - up);
                cx.svc.focus_hint(f);
            }
            _ => {
                self.file = None;
                self.pending = false;
                self.more.pan = None;
                self.more.back = true;
                self.seek = Some(forward);
                self.resolve(cx);
                cx.ui.redraw();
            }
        }
    }

    /// The full-size view moved: the hint while the key is held, then the
    /// new part over the old one.
    fn draw_pan<S: Services + ?Sized>(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>) {
        let (Some(p), Some(f)) = (self.more.pan, self.file) else { return };
        if self.result.is_some() || !(self.more.moved || self.more.ask) {
            return;
        }
        if core::mem::take(&mut self.more.ask) {
            let r = g.bounds();
            match cx.svc.show_picture(g, r, self.req(f)) {
                PicState::Pending => self.pending = true,
                PicState::Shown(i) => self.info = Some(i),
                st => {
                    self.result = Some(st);
                    g.fill(r, 0);
                    self.draw_state(g, st);
                    return;
                }
            }
        }
        p.draw_hint(g);
    }

    /// Events of what AU-14b added; `None`: not one of them.
    fn more_event<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Option<Nav> {
        match *ev {
            Event::Key(k @ (Key::Up | Key::Down | Key::Prev | Key::Next), p) if self.more.pan.is_some() => {
                let pan = self.more.pan.as_mut()?;
                match p {
                    KeyPhase::Down | KeyPhase::Repeat => {
                        let down = p == KeyPhase::Down;
                        if pan.step(k, if down { PAN.0 } else { PAN.1 }) {
                            self.more.moved = true;
                        } else if down && !self.more.moved && matches!(k, Key::Prev | Key::Next) {
                            // At the edge: the neighbour.
                            self.step(cx, k == Key::Next);
                        }
                    }
                    KeyPhase::Up { .. } if self.more.moved => {
                        self.more.moved = false;
                        self.more.ask = true;
                    }
                    _ => {}
                }
            }
            Event::Key(k @ (Key::Up | Key::Down), KeyPhase::Down) => {
                self.rotate(if k == Key::Down { 1 } else { 3 });
                self.again(cx);
            }
            Event::Data(d) if d.tag == data::BROWSE => {
                if let Some(row) = self.file.and_then(|f| cx.svc.position(f)) {
                    self.row = row;
                }
                if !self.more.waits {
                    return None;
                }
                self.shuffle_step(cx, None);
            }
            Event::Data(d)
                if d.tag == data::PICTURE
                    && self.pending
                    && self.more.pan.is_some()
                    && !self.more.wallpaper
                    && cx.svc.picture_state() == PicState::Pending =>
            {
                // Dropped by a key: again when that key is up, over what is
                // there.
                self.pending = false;
                self.more.ask = !self.more.moved;
            }
            Event::Data(d) if d.tag == data::PICTURE && self.pending && self.more.wallpaper => {
                // The outcome of Set as wallpaper; dropped: once more.
                let ok = match cx.svc.picture_state() {
                    PicState::Pending => return None,
                    PicState::Shown(i) => i.stored,
                    _ => false,
                };
                self.more.wallpaper = false;
                if ok {
                    cx.svc.set_setting(id::WALLPAPER, 1);
                }
                let s = if ok { Str::PicWallpaperSet } else { Str::PicWallpaperFailed };
                cx.ui.toast(self.lang.get(s));
                return None;
            }
            Event::Service(ServiceEvent::Other { kind: other::PLAYLIST, value }) => match value {
                playlist_event::DELETED => self.deleted(cx),
                playlist_event::FAILED => {
                    // Still there, or gone already: read again.
                    if core::mem::take(&mut self.more.deleting) {
                        cx.svc.refresh();
                        self.again(cx);
                    }
                }
                _ => return None,
            },
            Event::Ui(UiEvent::Dialog { id: DLG_DELETE, button: 1 }) => self.delete(cx),
            Event::Ui(UiEvent::Menu { id: mid, value }) => match mid {
                M_ROT_LEFT | M_ROT_RIGHT => {
                    self.rotate(if mid == M_ROT_RIGHT { 1 } else { 3 });
                    self.again(cx);
                }
                M_FILL => {
                    self.more.pan = None;
                    return None;
                }
                M_WALLPAPER => {
                    // What the wallpaper will be is what is shown: a whole
                    // picture does not cover the screen.
                    self.fill = true;
                    self.more.wallpaper = true;
                    self.again(cx);
                }
                M_SHUFFLE => {
                    self.more.shuffle = (value != 0).then_some((u32::MAX, cx.now.0 as u32));
                }
                M_REPEAT => self.more.once = value == 0,
                M_DELETE => {
                    let e = cx.svc.entry(self.row).filter(|e| Some(e.file) == self.file)?;
                    (self.more.asked, self.more.asked_row) = (e.file, self.row);
                    cx.ui.dialog(DialogSpec::destructive(
                        DLG_DELETE,
                        self.lang.get(Str::DeleteQ),
                        e.name,
                        self.lang.get(Str::Cancel),
                        self.lang.get(Str::DeleteBtn),
                    ));
                }
                _ => return None,
            },
            _ => return None,
        }
        Some(if self.more.leave { Nav::Pop } else { Nav::Stay })
    }
}

impl<S: Services + ?Sized> Screen<S> for PictureScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        self.lang = cx.svc.lang();
        self.slideshow = arg.0 & 0x8000_0000 != 0;
        self.row = arg.0 & 0x7FFF_FFFF;
        self.seek = Some(Seek { from: self.row, forward: true, wrap: self.slideshow });
        self.resolve(cx);
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        #[cfg(feature = "photos")]
        if let Some(nav) = self.more_event(cx, ev) {
            return nav;
        }
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => return Nav::Pop,
            Event::Key(Key::Next, KeyPhase::Up { held: false }) => self.step(cx, true),
            Event::Key(Key::Prev, KeyPhase::Up { held: false }) => self.step(cx, false),
            Event::Key(Key::Ok, KeyPhase::Up { held: false }) => {
                self.zoom();
                self.again(cx);
            }
            Event::Key(k @ (Key::Up | Key::Down), KeyPhase::Down) => {
                self.turns = if k == Key::Down { (self.turns + 1) % 4 } else { (self.turns + 3) % 4 };
                self.again(cx);
            }
            Event::Data(d) if d.tag == data::BROWSE => {
                self.resolve(cx);
                #[cfg(feature = "photos")]
                if self.more.leave {
                    return Nav::Pop;
                }
            }
            Event::Data(d) if d.tag == data::PICTURE && self.pending => {
                self.pending = false;
                self.shown_at = cx.now;
                match cx.svc.picture_state() {
                    // Dropped (a key, or something covered the screen): ask
                    // again with the next full draw.
                    PicState::Pending => cx.ui.redraw(),
                    PicState::Shown(i) => {
                        self.info = Some(i);
                        self.arrived = true;
                    }
                    st => {
                        self.result = Some(st);
                        cx.ui.redraw();
                    }
                }
            }
            Event::Tick(now) => {
                if self.result == Some(PicState::Busy) && cx.svc.player().source == Source::Idle {
                    // The music stopped: the decoder memory is free again.
                    #[cfg(feature = "photos")]
                    {
                        self.more.passed = 0;
                    }
                    self.again(cx);
                    return Nav::Stay;
                }
                // Music plays and this one was never shown: the slideshow
                // goes on with the next, once around.
                #[cfg(feature = "photos")]
                if self.passes(cx.svc) && self.seek.is_none() && !self.more.waits {
                    self.more.passed += 1;
                    self.step(cx, true);
                    return Nav::Stay;
                }
                let due = now.since(self.shown_at) >= u64::from(self.interval_s()) * 1000;
                #[cfg(feature = "photos")]
                let due = due
                    && !self.more.waits
                    && !self.more.moved
                    && !self.more.wallpaper
                    // Nothing can be shown until the music stops.
                    && self.result != Some(PicState::Busy);
                if self.slideshow && self.file.is_some() && !self.pending && self.seek.is_none() && due {
                    #[cfg(feature = "photos")]
                    {
                        self.more.passed = 0;
                    }
                    self.step(cx, true);
                    // Nothing else to show: try again after another interval.
                    self.shown_at = now;
                }
            }
            Event::Ui(UiEvent::Menu { id, value }) => match id {
                M_SLIDESHOW => {
                    self.slideshow = value != 0;
                    self.shown_at = cx.now;
                }
                M_ROT_LEFT | M_ROT_RIGHT => {
                    self.turns = if id == M_ROT_RIGHT { (self.turns + 1) % 4 } else { (self.turns + 3) % 4 };
                    self.again(cx);
                }
                M_FILL => {
                    self.fill = value != 0;
                    self.again(cx);
                }
                M_DETAILS => {
                    let d = self.details();
                    cx.ui.toast(d.as_str());
                }
                i if (M_INTERVAL_0..M_INTERVAL_0 + INTERVALS.len() as u16).contains(&i) => {
                    self.interval = u8::try_from(i - M_INTERVAL_0 + 1).unwrap_or(0);
                }
                _ => {}
            },
            Event::Service(ServiceEvent::CardRemoved) => return Nav::Home,
            _ => {}
        }
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let r = g.bounds();
        if dirty == Dirty::Changed {
            if self.arrived {
                self.arrived = false;
                g.mark(r);
                #[cfg(feature = "photos")]
                if let Some(p) = self.more.pan {
                    p.draw_hint(g);
                }
            }
            #[cfg(feature = "photos")]
            self.draw_pan(cx, g);
            return;
        }
        #[cfg(feature = "photos")]
        {
            self.more.ask = false;
        }
        self.arrived = false;
        g.fill(r, 0);
        let Some(f) = self.file else {
            if self.seek.is_some() {
                self.draw_state(g, PicState::Pending);
            } else {
                self.message(g, Str::NoPictures, None);
            }
            return;
        };
        if let Some(st) = self.result {
            #[cfg(feature = "photos")]
            let st = if self.passes(cx.svc) { PicState::Pending } else { st };
            self.draw_state(g, st);
            return;
        }
        match cx.svc.show_picture(g, r, self.req(f)) {
            PicState::Pending => {
                self.pending = true;
                self.draw_state(g, PicState::Pending);
            }
            PicState::Shown(i) => {
                self.pending = false;
                self.info = Some(i);
                #[cfg(feature = "photos")]
                if let Some(p) = self.more.pan {
                    p.draw_hint(g);
                }
            }
            st => {
                self.pending = false;
                self.result = Some(st);
                self.draw_state(g, st);
            }
        }
    }

    fn menu(&self, _cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        let l = self.lang;
        match out.parent() {
            None => {
                out.toggle(M_SLIDESHOW, l.get(Str::Slideshow), self.slideshow);
                out.sub(M_INTERVAL, l.get(Str::SlideInterval));
                #[cfg(feature = "photos")]
                {
                    out.toggle(M_SHUFFLE, l.get(Str::Shuffle), self.more.shuffle.is_some());
                    out.toggle(M_REPEAT, l.get(Str::Repeat), !self.more.once);
                }
                out.action(M_ROT_LEFT, l.get(Str::RotateLeft));
                out.action(M_ROT_RIGHT, l.get(Str::RotateRight));
                out.toggle(M_FILL, l.get(Str::FillScreen), self.fill);
                #[cfg(feature = "photos")]
                if self.info.is_some() {
                    out.action(M_WALLPAPER, l.get(Str::PicSetWallpaper));
                }
                out.action(M_DETAILS, l.get(Str::ViewDetails));
                #[cfg(feature = "photos")]
                if self.file.is_some() {
                    out.action(M_DELETE, l.get(Str::DeleteMenu));
                }
            }
            Some(M_INTERVAL) => {
                out.title(l.get(Str::SlideInterval));
                let cur = self.interval_s();
                for (i, s) in INTERVALS.iter().enumerate() {
                    let label = match s {
                        2 => "2 s",
                        5 => "5 s",
                        10 => "10 s",
                        _ => "30 s",
                    };
                    out.radio(M_INTERVAL_0 + u16::try_from(i).unwrap_or(0), label, *s == cur);
                }
            }
            Some(_) => {}
        }
    }

    fn wants(&self) -> Wants {
        Wants {
            ticks: self.slideshow || self.result == Some(PicState::Busy),
            full_screen: true,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        let mut r = Resume { focus: self.row, ..Resume::default() };
        if let Some(f) = self.file {
            r.data[..8].copy_from_slice(&f.to_bytes());
            r.data[8] = 1;
        }
        r.data[9] = u8::from(self.fill) | (self.turns << 1) | (u8::from(self.slideshow) << 3);
        r.data[10] = self.interval;
        #[cfg(feature = "photos")]
        {
            r.data[11] = u8::from(self.more.once) | u8::from(self.more.shuffle.is_some()) << 1;
            // At full size: the part shown.
            if let Some(p) = self.more.pan {
                r.data[11] |= 4;
                for (d, v) in r.data[12..28].chunks_exact_mut(4).zip([p.x, p.y, p.w, p.h]) {
                    d.copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        r
    }

    fn restore(&mut self, cx: &mut Cx<'_, S>, r: &Resume) {
        let f = (r.data[8] == 1).then(|| FileRef::from_bytes(&r.data[..8]));
        self.fill = r.data[9] & 1 != 0;
        self.turns = (r.data[9] >> 1) & 3;
        self.slideshow = r.data[9] & 8 != 0;
        self.interval = r.data[10];
        #[cfg(feature = "photos")]
        {
            self.more.once = r.data[11] & 1 != 0;
            self.more.shuffle = (r.data[11] & 2 != 0).then_some((u32::MAX, cx.now.0 as u32));
        }
        let row = f.and_then(|f| cx.svc.position(f)).unwrap_or(r.focus);
        self.file = None;
        self.seek = Some(Seek { from: row, forward: true, wrap: false });
        self.resolve(cx);
        // `show` made it fitted; another picture (this one is gone) stays so.
        #[cfg(feature = "photos")]
        if r.data[11] & 4 != 0 && f.is_some() && self.file == f {
            let v = |i: usize| u32::from_le_bytes([r.data[i], r.data[i + 1], r.data[i + 2], r.data[i + 3]]);
            self.more.pan = Some(Pan { x: v(12), y: v(16), w: v(20), h: v(24) });
        }
        // `show` reset the rotation chosen before.
        #[cfg(not(feature = "photos"))]
        {
            self.turns = (r.data[9] >> 1) & 3;
        }
    }

    /// The picture's name, size and format, or why it does not show.
    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let l = self.lang;
        d.title(l.get(Str::AppPictures));
        match self.result {
            Some(PicState::Busy) => {
                d.say(l.get(Str::PicBusy));
                d.say(l.get(Str::PicBusyAction));
                return;
            }
            Some(PicState::Failed(_) | PicState::Nothing) => {
                d.say(l.get(Str::PicFailed));
            }
            _ => {}
        }
        let name = cx.svc.entry(self.row).filter(|_| self.file.is_some()).map_or("", |e| e.name);
        if name.is_empty() {
            d.say(l.get(Str::PicLoading));
            return;
        }
        let count = cx.svc.listing().count;
        let details = self.details();
        let value = details.as_str();
        // At full size the keys move the picture: said when it changes.
        #[cfg(feature = "photos")]
        let value = if self.more.pan.is_some() { l.get(Str::PicFullSize) } else { value };
        d.focus(orpheus_ui::a11y::Role::Text, name).value(value).at(self.row, count);
        #[cfg(feature = "photos")]
        if self.more.pan.is_some() && self.info.is_some_and(|i| i.reduced) {
            d.say(l.get(Str::PicReduced));
        }
        if self.slideshow {
            d.say(l.get(Str::Slideshow));
        }
    }
}
