//! The IR remote's screens (05 §7.18, JACK-2; feature `ir`): the list of
//! remotes, a remote (list or grid of buttons), the search for a code.
//! What they do is in [`crate::ir`].

use orpheus_ir::Kind;
use orpheus_ir::deck::SendError;
use orpheus_ir::layouts::LAYOUTS;
use orpheus_ir::remote::LoadError;
use orpheus_ir::search::Set;
use orpheus_ui::event::{Event, Key, KeyPhase, ServiceEvent, UiEvent};
use orpheus_ui::font::{FontId, TextSize};
use orpheus_ui::geom::Rect;
use orpheus_ui::gfx::{Align, CONTENT, Gfx};
use orpheus_ui::menu::MenuBuilder;
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Resume, Screen, StripUse, Wants};
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::Role;
use orpheus_ui::widgets::list::{
    Accessory, Item, ListAction, ListSource, ListView, Row, draw_scrollbar, row_metrics,
};
use orpheus_ui::widgets::misc::draw_progress;

use super::{CHOICE, IR_REMOTE, IR_SEARCH};
use crate::ir::{self, IrError, IrRequest, IrState, Lease, Source, columns, file_title, pace, request};
use crate::services::{Services, other};
use crate::settings::{self, SettingId};
use crate::strings::{Lang, Str};

/// Rows visible in the content area.
const VISIBLE: u32 = 5;

const M_ADD: u16 = 1;
const M_REMOVE: u16 = 2;
const M_VIEW: u16 = 3;
const M_VOLUME: u16 = 4;
const M_PACE: u16 = 5;

/// A menu row that opens a setting's choice.
fn setting_row<S: Services + ?Sized>(cx: &Cx<'_, S>, out: &mut MenuBuilder, m: u16, key: SettingId, l: Lang) {
    if let Some(d) = settings::def(key) {
        let mut v = StrBuf::<24>::new();
        settings::format_value(d, cx.svc.setting(key), l, &mut v);
        out.value(m, l.get(d.label), v.as_str());
    }
}

/// The setting a menu row opens.
fn open_setting(m: u16) -> Nav {
    let key = match m {
        M_VIEW => ir::id::VIEW,
        M_VOLUME => ir::id::VOLUME_KEYS,
        _ => ir::id::PACE,
    };
    Nav::Push(CHOICE, Arg(u32::from(key.0)))
}

fn load_text(e: LoadError) -> Str {
    match e {
        LoadError::TooBig => Str::IrTooBig,
        LoadError::NoButtons => Str::IrNoButtons,
        LoadError::Code | LoadError::TooLong => Str::IrBadCode,
        LoadError::Unsupported => Str::IrUnsupported,
    }
}

/// Say why nothing was sent.
fn refused<S: Services + ?Sized>(cx: &mut Cx<'_, S>, e: SendError, l: Lang) {
    match e {
        SendError::Carrier(hz) => {
            // "56 kHz is too high"
            let mut b = StrBuf::<48>::new();
            b.push_u32((hz + 500) / 1000);
            b.push_str(l.get(Str::IrTooHigh));
            cx.ui.toast(b.as_str());
        }
        SendError::Code(c) => cx.ui.toast(l.get(load_text(c))),
        SendError::Output => cx.ui.toast(l.get(Str::IrNoOutput)),
    }
}

/// What is said while the screens do not have the state.
fn waiting_text<S: Services + ?Sized>(svc: &S) -> Str {
    if svc.ir_lease() == Lease::Lost { Str::IrLost } else { Str::IrLoading }
}

/// `s` wrapped in the middle of the upper `h` lines, in the largest size
/// that is whole there.
fn draw_message(g: &mut Gfx<'_>, h: i16, s: &str, role: Role) {
    let ((w, _), c) = (g.size(), g.c(role));
    let (mut font, mut pitch, mut n) = (FontId::Ui, 15, 1);
    for f in [g.ui(false), FontId::Large, FontId::Ui] {
        font = f;
        pitch = g.line_pitch(s, f).max(15);
        n = g.wrap(s, f, w - 12, |_, _| {}) as i16;
        if n * pitch <= h {
            break;
        }
    }
    let mut y = (h - pitch * n) / 2 + pitch - 4;
    g.wrap(s, font, w - 12, |g, line| {
        g.text_in(6, y, w - 12, line, font, c, Align::Center);
        y += pitch;
    });
}

/// [`waiting_text`] in the middle of an empty screen.
fn draw_waiting(g: &mut Gfx<'_>, s: &str) {
    g.clear(Role::Bg);
    let h = g.size().1;
    draw_message(g, h, s, Role::Text);
}

/// Something else took the output, and OK asks for it back.
fn wants_back<S: Services + ?Sized>(svc: &S, ev: &Event) -> bool {
    matches!(ev, Event::Key(Key::Ok, KeyPhase::Down)) && svc.ir_lease() == Lease::Lost
}

/// Stop what is being sent.
fn stop<S: Services + ?Sized>(svc: &mut S) {
    if let Some(st) = svc.ir_mut() {
        st.deck.stop();
    }
}

/// What the answer to an add or a remove says.
fn outcome(r: Result<(), IrError>, ok: Str) -> Str {
    match r {
        Ok(()) => ok,
        Err(IrError::There) => Str::IrThere,
        Err(IrError::Full) => Str::IrFull,
        Err(IrError::Card) => Str::IrCardError,
        Err(IrError::Load(e)) => load_text(e),
    }
}

/// The strip under the buttons: the last code sent and a lamp while
/// something is sent; before the first, what the jack is for.
fn draw_strip(g: &mut Gfx<'_>, st: &IrState, l: Lang) {
    let (w, h) = g.size();
    let y = CONTENT.h;
    g.fill_role(Rect::new(0, y, w, h - y), Role::Bg);
    g.hline(0, y, w, g.pal.mix(Role::Bg, Role::TextDim, 60));
    let dim = g.c(Role::TextDim);
    if st.deck.last().is_empty() {
        g.text_in(4, y + 13, w - 8, l.get(Str::IrHint), FontId::Ui, dim, Align::Center);
        return;
    }
    let lamp = if st.deck.sending() { g.c(Role::Warning) } else { g.pal.mix(Role::Bg, Role::TextDim, 90) };
    g.fill_disc(Rect::new(5, y + 6, 7, 7), lamp);
    let c = g.c(Role::Text);
    g.text_in(18, y + 13, w - 36, st.deck.last(), FontId::Ui, c, Align::Center);
}

// ------------------------------------------------------- the remotes

/// Favourites, the search, the card's files, the built-in remotes.
struct RemotesSrc<'a> {
    st: &'a IrState,
    l: Lang,
}

/// A row of [`RemotesSrc`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Remote(Source),
    Search,
    Header(Str),
}

impl RemotesSrc<'_> {
    fn entry(&self, i: u32) -> Option<Entry> {
        let files = self.st.files.len() as u32;
        // The card's header only over files.
        let card = if files > 0 { files + 1 } else { 0 };
        Some(match i {
            0 => Entry::Remote(Source::Favourites),
            1 => Entry::Search,
            2 if card > 0 => Entry::Header(Str::IrOnCard),
            i if i < 2 + card => Entry::Remote(Source::File((i - 3) as u8)),
            i if i == 2 + card => Entry::Header(Str::IrBuiltIn),
            i if i < 3 + card + LAYOUTS.len() as u32 => Entry::Remote(Source::BuiltIn((i - 3 - card) as u8)),
            _ => return None,
        })
    }
}

impl ListSource for RemotesSrc<'_> {
    fn len(&self) -> u32 {
        let files = self.st.files.len() as u32;
        3 + LAYOUTS.len() as u32 + if files > 0 { files + 1 } else { 0 }
    }

    fn row(&self, i: u32) -> Row<'_> {
        let label = match self.entry(i) {
            None => return Row::Pending,
            Some(Entry::Header(s)) => return Row::Header(self.l.get(s)),
            Some(Entry::Search) => self.l.get(Str::IrFind),
            Some(Entry::Remote(Source::Favourites)) => self.l.get(Str::Favourites),
            Some(Entry::Remote(Source::File(k))) => {
                file_title(self.st.files.get(usize::from(k)).unwrap_or(""))
            }
            Some(Entry::Remote(Source::BuiltIn(k))) => LAYOUTS.get(usize::from(k)).map_or("", |l| l.name),
        };
        Row::Item(Item::new(label).accessory(Accessory::Chevron))
    }
}

/// The app's first screen: the remotes.
pub struct IrListScreen {
    list: ListView,
    /// The files' names are being read.
    waiting: bool,
    /// The list is on the display (else [`waiting_text`]).
    drawn: bool,
    lang: Lang,
}

impl Default for IrListScreen {
    fn default() -> Self {
        IrListScreen { list: ListView::new(), waiting: false, drawn: false, lang: Lang::ENGLISH }
    }
}

impl<S: Services + ?Sized> Screen<S> for IrListScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, _arg: Arg) {
        self.lang = cx.svc.lang();
        self.list = ListView::new();
        self.drawn = false;
        stop(cx.svc);
        if cx.svc.ir_lease() != Lease::Lost && !cx.svc.ir().is_some_and(|st| st.listed) {
            self.waiting = true;
            request(cx.svc, IrRequest::List);
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => return Nav::Pop,
            Event::Service(ServiceEvent::Other { kind: other::IR, .. }) => {
                if let Some(r) = cx.svc.ir().and_then(|st| st.result)
                    && core::mem::take(&mut self.waiting)
                    && r == Err(IrError::Card)
                {
                    cx.ui.toast(self.lang.get(Str::IrCardError));
                }
                self.list.invalidate();
                return Nav::Stay;
            }
            _ if wants_back(cx.svc, ev) => {
                self.waiting = true;
                request(cx.svc, IrRequest::List);
                return Nav::Stay;
            }
            _ => {}
        }
        let mut list = self.list;
        let Some(st) = cx.svc.ir() else { return Nav::Stay };
        let src = RemotesSrc { st, l: self.lang };
        let act = list.handle(&src, ev, VISIBLE, cx.list());
        let entry = if let ListAction::Activated(i) = act { src.entry(i) } else { None };
        self.list = list;
        match entry {
            Some(Entry::Remote(s)) => Nav::Push(IR_REMOTE, Arg(s.arg())),
            Some(Entry::Search) => Nav::Push(IR_SEARCH, Arg(0)),
            _ => Nav::Stay,
        }
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let Some(st) = cx.svc.ir() else {
            draw_waiting(g, self.lang.get(waiting_text(cx.svc)));
            self.drawn = false;
            return;
        };
        let dirty = if core::mem::replace(&mut self.drawn, true) { dirty } else { Dirty::All };
        self.list.draw(&RemotesSrc { st, l: self.lang }, g, dirty, cx.now, Role::Bg);
    }

    fn wants(&self) -> Wants {
        Wants {
            ticks: self.list.wants_ticks(),
            title: Some(self.lang.get(Str::IrTitle)),
            strip: StripUse::Hint(self.lang.get(Str::IrHint)),
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        Resume { focus: self.list.focus, top: self.list.top, ..Resume::default() }
    }

    fn restore(&mut self, _cx: &mut Cx<'_, S>, r: &Resume) {
        self.list.focus = r.focus;
        self.list.top = r.top;
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        d.title(self.lang.get(Str::IrTitle));
        match cx.svc.ir() {
            Some(st) => {
                d.list(&RemotesSrc { st, l: self.lang }, &self.list, "empty");
            }
            None => {
                d.say(self.lang.get(waiting_text(cx.svc)));
            }
        }
    }
}

// ----------------------------------------------------------- a remote

/// The buttons as a list.
struct ButtonsSrc<'a>(&'a IrState, &'static str);

impl ListSource for ButtonsSrc<'_> {
    fn len(&self) -> u32 {
        self.0.deck.remote().buttons().len() as u32
    }

    fn row(&self, i: u32) -> Row<'_> {
        let Some(b) = u8::try_from(i).ok().and_then(|i| self.0.deck.button(i)) else { return Row::Pending };
        let it = Item::new(label(self.0, i as u8));
        Row::Item(if matches!(b.kind, Kind::Macro(_)) { it.value(self.1) } else { it })
    }
}

/// Button `i`'s name as shown.
fn label(st: &IrState, i: u8) -> &str {
    orpheus_ir::text::shown(st.deck.name(i))
}

/// What the grid drew.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shown {
    focus: u32,
    top: u32,
    n: u32,
    columns: u8,
}

/// The strip: number of the code sent last, sending.
type StripKey = (u16, bool);

/// What an answer is waited for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Waiting {
    Open,
    Add,
    Remove,
}

/// A remote: its buttons, sent while OK is held.
pub struct IrRemoteScreen {
    source: Source,
    /// Focus and scroll position of both views.
    list: ListView,
    /// First row of the grid shown.
    top: u32,
    /// 1: the list.
    columns: u8,
    /// The volume keys are the remote's.
    volume: bool,
    waiting: Option<Waiting>,
    /// The button pressed last (the strip is drawn again after each).
    presses: u16,
    drawn: Option<Shown>,
    strip: Option<StripKey>,
    lang: Lang,
}

impl Default for IrRemoteScreen {
    fn default() -> Self {
        IrRemoteScreen {
            source: Source::Favourites,
            list: ListView::new(),
            top: 0,
            columns: 1,
            volume: false,
            waiting: None,
            presses: 0,
            drawn: None,
            strip: None,
            lang: Lang::ENGLISH,
        }
    }
}

impl IrRemoteScreen {
    /// Ask for card work.
    fn request<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, r: IrRequest, w: Waiting) {
        self.waiting = Some(w);
        request(cx.svc, r);
    }

    /// Take the answer to the last request, if it came.
    fn answered<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        let (Some(w), Some(st)) = (self.waiting, cx.svc.ir()) else { return };
        let Some(r) = st.result else { return };
        let skipped = st.deck.remote().skipped;
        self.waiting = None;
        let l = self.lang;
        match w {
            Waiting::Open => {
                match r {
                    // Empty favourites are drawn, not an error.
                    Err(IrError::Load(LoadError::NoButtons)) if self.source == Source::Favourites => {}
                    Err(_) => cx.ui.toast(l.get(outcome(r, Str::Done))),
                    Ok(()) if skipped > 0 => {
                        // "3 left out"
                        let mut b = StrBuf::<48>::new();
                        b.push_u32(u32::from(skipped));
                        b.push(' ');
                        b.push_str(l.get(Str::IrLeftOut));
                        cx.ui.toast(b.as_str());
                    }
                    Ok(()) => {}
                }
            }
            Waiting::Add => cx.ui.toast(l.get(outcome(r, Str::IrAdded))),
            Waiting::Remove => {
                // The last one gone is no failure.
                let r = if r == Err(IrError::Load(LoadError::NoButtons)) { Ok(()) } else { r };
                cx.ui.toast(l.get(outcome(r, Str::IrRemoved)));
            }
        }
        self.refresh(cx.svc);
    }

    /// Said in place of buttons.
    fn empty_text(&self) -> Str {
        if self.source == Source::Favourites { Str::IrNoFavourites } else { Str::IrNoButtons }
    }

    fn refresh<S: Services + ?Sized>(&mut self, svc: &S) {
        self.lang = svc.lang();
        self.columns = columns(svc);
        let remote = svc.ir().map(|st| st.deck.remote());
        self.volume = svc.setting(ir::id::VOLUME_KEYS) == 1 && remote.is_some_and(|r| r.volume.is_some());
        if let Some(r) = remote {
            let n = r.buttons().len() as u32;
            self.list.focus = self.list.focus.min(n.saturating_sub(1));
            self.list.top = self.list.top.min(self.list.focus);
        }
        self.list.invalidate();
        self.drawn = None;
        self.strip = None;
    }

    /// The key on button `i` went down.
    fn press<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, i: u8) {
        let now = cx.now.0 as u32;
        let Some(IrState { deck, .. }) = cx.svc.ir_mut() else { return };
        if deck.running() == Some(i) {
            // OK on a running macro stops it.
            deck.stop();
            return;
        }
        self.presses = self.presses.wrapping_add(1);
        if let Err(e) = deck.press(i, now) {
            refused(cx, e, self.lang);
        }
    }

    /// Move in the grid; `true` if `ev` was such a key.
    fn grid_key(&mut self, n: u32, ev: &Event, roll: bool) -> bool {
        let Event::Key(k, p @ (KeyPhase::Down | KeyPhase::Repeat)) = *ev else { return false };
        let c = u32::from(self.columns);
        let f = self.list.focus;
        let roll = roll && p == KeyPhase::Down;
        self.list.focus = match k {
            Key::Next if f + 1 < n => f + 1,
            Key::Next if roll => 0,
            Key::Prev if f > 0 => f - 1,
            Key::Prev if roll => n.saturating_sub(1),
            Key::Down if f + c < n => f + c,
            // From above a short last row to its end.
            Key::Down if f / c < n.saturating_sub(1) / c => n - 1,
            Key::Down if roll => f % c,
            Key::Up if f >= c => f - c,
            Key::Up if roll => {
                let last = (n.saturating_sub(1) / c) * c + f;
                if last < n { last } else { last.saturating_sub(c) }
            }
            Key::Up | Key::Down | Key::Prev | Key::Next => f,
            _ => return false,
        };
        true
    }

    fn draw_grid(&mut self, st: &IrState, g: &mut Gfx<'_>) {
        let n = st.deck.remote().buttons().len() as u32;
        let c = u32::from(self.columns.max(1));
        let (row_h, base) = row_metrics(g.text);
        let rows = u32::try_from(CONTENT.h / row_h).unwrap_or(1).max(1);
        let all = n.div_ceil(c);
        let row = self.list.focus / c;
        self.top = self.top.clamp((row + 1).saturating_sub(rows), row).min(all.saturating_sub(rows));
        let s = Shown { focus: self.list.focus, top: self.top, n, columns: self.columns };
        if self.drawn == Some(s) {
            return;
        }
        let bar = if all > rows { 4 } else { 0 };
        let (w, _) = g.size();
        g.fill_role(Rect::new(0, 0, w, CONTENT.h), Role::Bg);
        let cell = (w - bar) / c as i16;
        for r in 0..rows {
            for k in 0..c {
                let i = (self.top + r) * c + k;
                let Some(b) = u8::try_from(i).ok().and_then(|i| st.deck.button(i)) else { continue };
                let rect = Rect::new(k as i16 * cell + 1, r as i16 * row_h + 1, cell - 2, row_h - 2);
                let focus = i == self.list.focus;
                let (back, front) =
                    if focus { (Role::Accent, Role::OnAccent) } else { (Role::Surface, Role::Text) };
                let c = g.c(back);
                g.fill_round(rect, 3, c);
                if matches!(b.kind, Kind::Macro(_)) && !focus {
                    let edge = g.pal.mix(Role::Bg, Role::Accent, 160);
                    g.stroke_round(rect, 3, edge);
                }
                let (text, room) = (label(st, i as u8), cell - 6);
                // Bold only where it fits: a cut name says less.
                let bold = g.ui(true);
                let bold = focus && g.measure(text, bold) <= room;
                let (mut font, c) = (g.ui(bold), g.c(front));
                let mut y = r as i16 * row_h + base;
                // Nor does the size cut it.
                for (f, size) in [(FontId::Large, TextSize::Large), (FontId::Ui, TextSize::Normal)] {
                    if g.text == TextSize::Normal || g.measure(text, font) <= room {
                        break;
                    }
                    let (h, b) = row_metrics(size);
                    font = f;
                    y = r as i16 * row_h + (row_h - h) / 2 + b;
                }
                g.text_in(rect.x + 2, y, room, text, font, c, Align::Center);
            }
        }
        if bar > 0 {
            draw_scrollbar(g, Rect::new(w - 3, 1, 2, rows as i16 * row_h - 2), self.top, rows, all);
        }
        self.drawn = Some(s);
    }
}

impl<S: Services + ?Sized> Screen<S> for IrRemoteScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        self.lang = cx.svc.lang();
        self.source = Source::from_arg(arg.0);
        // Back from a menu's choice the remote is still open.
        let open = cx.svc.ir().is_some_and(|st| st.source == Some(self.source));
        if cx.svc.ir_lease() == Lease::Lost || (open && self.source != Source::Favourites) {
            self.refresh(cx.svc);
        } else {
            self.request(cx, IrRequest::Open(self.source), Waiting::Open);
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        let focus = self.list.focus as u8;
        match *ev {
            _ if wants_back(cx.svc, ev) => {
                self.request(cx, IrRequest::Open(self.source), Waiting::Open);
            }
            Event::Key(Key::Ok, KeyPhase::Down) => self.press(cx, focus),
            Event::Key(k @ (Key::VolUp | Key::VolDown), KeyPhase::Down) => {
                if let Some(v) = cx.svc.ir().and_then(|st| st.deck.remote().volume) {
                    self.press(cx, v[usize::from(k == Key::VolDown)]);
                }
            }
            Event::Key(Key::Ok | Key::VolUp | Key::VolDown, KeyPhase::Up { .. }) => {
                if let Some(st) = cx.svc.ir_mut() {
                    st.deck.release();
                }
            }
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => {
                // The first Back stops a macro.
                let running = cx.svc.ir().is_some_and(|st| st.deck.running().is_some());
                stop(cx.svc);
                if !running {
                    return Nav::Pop;
                }
            }
            Event::Service(ServiceEvent::Other { kind: other::IR, .. }) => {
                if let Some(e) = cx.svc.ir_mut().and_then(|st| st.error.take()) {
                    refused(cx, e, self.lang);
                }
                self.answered(cx);
            }
            Event::Service(ServiceEvent::SettingChanged(_)) => self.refresh(cx.svc),
            Event::Ui(UiEvent::Menu { id: M_ADD, .. }) => {
                self.request(cx, IrRequest::Add(focus), Waiting::Add);
            }
            Event::Ui(UiEvent::Menu { id: M_REMOVE, .. }) => {
                self.request(cx, IrRequest::Remove(focus), Waiting::Remove);
            }
            Event::Ui(UiEvent::Menu { id, .. }) => return open_setting(id),
            Event::Key(Key::Ok, _) => {}
            _ if self.columns > 1 => {
                let n = cx.svc.ir().map_or(0, |st| st.deck.remote().buttons().len() as u32);
                self.grid_key(n, ev, cx.roll);
            }
            _ => {
                if let Some(st) = cx.svc.ir() {
                    let mut list = self.list;
                    list.handle(&ButtonsSrc(st, ""), ev, VISIBLE, cx.list());
                    self.list = list;
                }
            }
        }
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let (w, _) = g.size();
        let Some(st) = cx.svc.ir() else {
            // A favourite being written: what is there stays.
            if dirty == Dirty::All || self.strip.is_none() || cx.svc.ir_lease() == Lease::Lost {
                draw_waiting(g, self.lang.get(waiting_text(cx.svc)));
                self.strip = None;
            }
            return;
        };
        if dirty == Dirty::All || self.strip.is_none() {
            self.drawn = None;
            self.strip = None;
            self.list.invalidate();
        }
        if st.deck.remote().buttons().is_empty() {
            if self.strip.is_none() {
                g.fill_role(Rect::new(0, 0, w, CONTENT.h), Role::Bg);
                let s = self.empty_text();
                draw_message(g, CONTENT.h, self.lang.get(s), Role::TextDim);
            }
        } else if self.columns > 1 {
            self.draw_grid(st, g);
        } else {
            let list = &mut self.list;
            let src = ButtonsSrc(st, self.lang.get(Str::IrMacro));
            let dirty = if self.strip.is_none() { Dirty::All } else { dirty };
            g.with_area(Rect::new(0, 0, w, CONTENT.h), |g| list.draw(&src, g, dirty, cx.now, Role::Bg));
        }
        let key = (self.presses, st.deck.sending());
        if self.strip != Some(key) || st.deck.running().is_some() {
            draw_strip(g, st, self.lang);
            self.strip = Some(key);
        }
    }

    fn menu(&self, cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if out.parent().is_some() {
            return;
        }
        let l = self.lang;
        if let Some(b) = cx.svc.ir().and_then(|st| st.deck.button(self.list.focus as u8)) {
            if self.source == Source::Favourites {
                out.action(M_REMOVE, l.get(Str::IrRemove));
            } else if !matches!(b.kind, Kind::Macro(_)) {
                out.action(M_ADD, l.get(Str::IrAdd));
            }
        }
        setting_row(cx, out, M_VIEW, ir::id::VIEW, l);
        setting_row(cx, out, M_VOLUME, ir::id::VOLUME_KEYS, l);
    }

    fn wants(&self) -> Wants {
        Wants {
            ticks: self.columns <= 1 && self.list.wants_ticks(),
            title: Some(self.lang.get(Str::IrTitle)),
            strip: StripUse::Content,
            volume_keys: self.volume,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        Resume { focus: self.list.focus, top: self.list.top, ..Resume::default() }
    }

    fn restore(&mut self, _cx: &mut Cx<'_, S>, r: &Resume) {
        self.list.focus = r.focus;
        self.list.top = r.top;
    }

    /// The remote, the button (its place in it), the last code.
    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let Some(st) = cx.svc.ir() else {
            d.title(self.lang.get(Str::IrTitle));
            d.say(self.lang.get(waiting_text(cx.svc)));
            return;
        };
        let n = st.deck.remote().buttons().len() as u32;
        d.title(if self.source == Source::Favourites { self.lang.get(Str::Favourites) } else { st.title() });
        if n == 0 {
            d.say(self.lang.get(self.empty_text()));
            return;
        }
        d.focus(orpheus_ui::a11y::Role::Button, label(st, self.list.focus as u8)).at(self.list.focus, n);
        d.say(st.deck.last());
    }
}

// --------------------------------------------------------- the search

/// The search for a device's power code.
#[derive(Default)]
pub struct IrSearchScreen {
    lang: Lang,
    waiting: bool,
    drawn: Option<(Set, u16, bool, bool)>,
}

/// The set's name: a protocol's or "Known codes".
fn set_name(s: Set, l: Lang) -> &'static str {
    match s {
        Set::Known => l.get(Str::IrKnown),
        Set::All(p) => p.label(),
    }
}

impl IrSearchScreen {
    /// "Samsung 7 2"
    fn code(st: &IrState) -> StrBuf<32> {
        let mut buf = [0u8; 32];
        let mut o = orpheus_ir::text::Out::new(&mut buf);
        if let Some(c) = st.deck.search_code() {
            c.show(&mut o);
        }
        let n = o.done().unwrap_or(0);
        StrBuf::from(::core::str::from_utf8(buf.get(..n).unwrap_or(&[])).unwrap_or(""))
    }

    fn answered<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        if let Some(r) = cx.svc.ir().and_then(|st| st.result).filter(|_| self.waiting) {
            self.waiting = false;
            cx.ui.toast(self.lang.get(outcome(r, Str::IrAdded)));
        }
    }
}

impl<S: Services + ?Sized> Screen<S> for IrSearchScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, _arg: Arg) {
        self.lang = cx.svc.lang();
        self.drawn = None;
        stop(cx.svc);
        // Back at a player that was locked meanwhile, say.
        if cx.svc.ir_lease() == Lease::No {
            request(cx.svc, IrRequest::List);
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        let now = cx.now.0 as u32;
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => {
                stop(cx.svc);
                return Nav::Pop;
            }
            _ if wants_back(cx.svc, ev) => request(cx.svc, IrRequest::List),
            Event::Key(Key::Ok, KeyPhase::Down) => {
                let pause = pace(cx.svc);
                let Some(IrState { deck, .. }) = cx.svc.ir_mut() else { return Nav::Stay };
                if deck.search.running {
                    deck.stop();
                } else {
                    let set = deck.search.set;
                    deck.search_start(set, pause, now);
                }
            }
            Event::Key(k @ (Key::Up | Key::Down), KeyPhase::Down | KeyPhase::Repeat) => {
                let by = if k == Key::Down { 1 } else { -1 };
                if let Some(Err(e)) = cx.svc.ir_mut().map(|st| st.deck.search_step(by, now)) {
                    refused(cx, e, self.lang);
                }
            }
            Event::Key(k @ (Key::Prev | Key::Next), KeyPhase::Down) => {
                let Some(IrState { deck, .. }) = cx.svc.ir_mut() else { return Nav::Stay };
                let n = Set::ALL.len();
                let i = Set::ALL.iter().position(|&s| s == deck.search.set).unwrap_or(0);
                let to = if k == Key::Next { i + 1 } else { i + n - 1 } % n;
                deck.search_reset(Set::ALL.get(to).copied().unwrap_or(Set::Known));
            }
            Event::Service(ServiceEvent::Other { kind: other::IR, .. }) => {
                if let Some(e) = cx.svc.ir_mut().and_then(|st| st.error.take()) {
                    refused(cx, e, self.lang);
                }
                self.answered(cx);
            }
            Event::Ui(UiEvent::Menu { id: M_ADD, .. }) => {
                self.waiting = true;
                request(cx.svc, IrRequest::AddFound);
            }
            Event::Ui(UiEvent::Menu { id, .. }) => return open_setting(id),
            _ => {}
        }
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let Some(st) = cx.svc.ir() else {
            if dirty == Dirty::All || self.drawn.is_none() || cx.svc.ir_lease() == Lease::Lost {
                draw_waiting(g, self.lang.get(waiting_text(cx.svc)));
                self.drawn = None;
            }
            return;
        };
        let s = st.deck.search;
        let key = (s.set, s.index, s.running, st.deck.sending());
        if dirty == Dirty::Changed && self.drawn == Some(key) {
            return;
        }
        self.drawn = Some(key);
        let l = self.lang;
        let (w, _) = g.size();
        g.fill_role(Rect::new(0, 0, w, CONTENT.h), Role::Bg);
        g.fill_role(Rect::new(0, 0, w, 17), Role::Surface);
        let (text, dim, accent) = (g.c(Role::Text), g.c(Role::TextDim), g.pal.accent_text());
        g.text_in(4, 13, 12, "◀", FontId::Ui, dim, Align::Left);
        g.text_in(w - 16, 13, 12, "▶", FontId::Ui, dim, Align::Right);
        g.text_in(18, 13, w - 36, set_name(s.set, l), FontId::UiBold, text, Align::Center);
        g.text_in(4, 40, w - 8, Self::code(st).as_str(), FontId::UiBold, accent, Align::Center);
        // "12 / 2048"
        let n = s.set.count();
        let mut b = StrBuf::<24>::new();
        b.push_u32(u32::from(s.index) + 1);
        b.push_str(" / ");
        b.push_u32(u32::from(n));
        g.text_in(4, 56, w - 8, b.as_str(), FontId::Ui, dim, Align::Center);
        let done = (u32::from(s.index) + 1) * 1000 / u32::from(n.max(1));
        draw_progress(g, Rect::new(10, 62, w - 20, 5), done as u16, None, Role::Bg);
        let tip = l.get(if s.running { Str::IrTipRunning } else { Str::IrTipStopped });
        g.text_in(4, 86, w - 8, tip, FontId::Ui, text, Align::Center);
        draw_strip(g, st, l);
    }

    fn menu(&self, cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if out.parent().is_some() {
            return;
        }
        out.action(M_ADD, self.lang.get(Str::IrAdd));
        setting_row(cx, out, M_PACE, ir::id::PACE, self.lang);
    }

    fn wants(&self) -> Wants {
        Wants { title: Some(self.lang.get(Str::IrFind)), strip: StripUse::Content, ..Wants::default() }
    }

    /// The set, the code and its place, whether it runs.
    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        d.title(self.lang.get(Str::IrFind));
        let Some(st) = cx.svc.ir() else {
            d.say(self.lang.get(waiting_text(cx.svc)));
            return;
        };
        let s = st.deck.search;
        d.focus(orpheus_ui::a11y::Role::Slider, set_name(s.set, self.lang))
            .value(Self::code(st).as_str())
            .at(u32::from(s.index), u32::from(s.set.count()));
        d.say(self.lang.get(if s.running { Str::IrTipRunning } else { Str::IrTipStopped }));
    }
}
