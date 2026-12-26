//! The presenter remote's screens (UI-6b, 05 §7.12).
//!
//! ```text
//!  Connect                     Present
//!  USB           connected >   ● USB       PowerPoint
//!  Bluetooth       not yet         12:34
//!  App        PowerPoint >     ▬▬▬▬▬▬▬▬▬▬▬▬──────
//!  Timer       Countdown >           Black screen
//!  …                           Slide 7        14:05
//! ```
//!
//! Connect offers the ways to the computer and the settings; nothing is
//! offered to a computer before OK on the cable's row. Present is the only
//! screen that sends keys (`crate::remote::press`). Its first line always
//! says over what, and what is wrong when they do not arrive.
//!
//! The Custom profile's keys: a list of the player's keys, and for each a
//! list of what it can press.

use orpheus_ui::color::rgb;
use orpheus_ui::event::{Event, Key, KeyPhase, ServiceEvent, UiEvent};
use orpheus_ui::font::FontId;
use orpheus_ui::geom::Rect;
use orpheus_ui::gfx::{Align, Gfx};
use orpheus_ui::menu::MenuBuilder;
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Resume, Screen, ScreenId, StripUse, Wants};
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::Role;
use orpheus_ui::widgets::dialog::DialogSpec;
use orpheus_ui::widgets::list::{Accessory, Item, ListAction, ListSource, ListView, Row};
use orpheus_ui::widgets::misc::draw_progress;

use super::clocks::push_hms;
use super::rows::Rows;
use super::{CHOICE, REMOTE, REMOTE_KEY, REMOTE_KEYS, REMOTE_PRESENT};
use crate::remote::{
    self, Action, Blank, Button, CUSTOM_KEYS, Clock, Level, Link, Profile, Request, clock, id, key_id, press,
    profile,
};
use crate::services::{Services, other, saver_clock};
use crate::settings::{self, SettingId};
use crate::strings::{Lang, Str};

const VISIBLE: u32 = 5;

const T_CABLE: u16 = 1;
const T_BLUETOOTH: u16 = 2;
const T_KEYS: u16 = 3;
const T_DISCONNECT: u16 = 4;

const M_RUNNING: u16 = 1;
const M_RESET: u16 = 2;
const M_BLACK: u16 = 3;
const M_WHITE: u16 = 4;
const M_DISCONNECT: u16 = 5;

const DLG_LEAVE: u16 = 0x1500;
const DLG_NOT_YET: u16 = 0x1501;

/// The link as the cable's row shows it.
fn link_label(l: Link) -> Str {
    match l {
        Link::Off | Link::Taken => Str::RemConnect,
        Link::Waiting => Str::RemWaiting,
        Link::Live => Str::RemConnected,
        Link::Asleep => Str::RemAsleep,
    }
}

/// A setting's row.
fn setting_row<S: Services + ?Sized>(rows: &mut Rows, svc: &S, key: SettingId, l: Lang) {
    if let Some(d) = settings::def(key)
        && let Some(r) = rows.push(l.get(d.label), key.0)
    {
        settings::format_value(d, svc.setting(key), l, &mut r.value);
        r.acc = Accessory::Chevron;
    }
}

fn open_setting(key: u16) -> Nav {
    Nav::Push(CHOICE, Arg(u32::from(key)))
}

// --------------------------------------------------- Connect and Keys

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RemoteView {
    Connect,
    /// The Custom profile's keys.
    Keys,
    /// What one of them presses.
    Key(u8),
}

/// Every action, the chosen one marked.
struct Actions(Action);

impl ListSource for Actions {
    fn len(&self) -> u32 {
        Action::ALL.len() as u32
    }

    fn row(&self, i: u32) -> Row<'_> {
        match Action::ALL.get(i as usize) {
            Some(a) => Row::Item(Item::new(a.label()).accessory(Accessory::Radio(*a == self.0))),
            None => Row::Pending,
        }
    }
}

pub struct RemoteListScreen {
    view: RemoteView,
    list: ListView,
    rows: Rows,
    chosen: Action,
    /// Connect was chosen here: Present opens when a computer answers.
    asked: bool,
    lang: Lang,
}

impl RemoteListScreen {
    #[must_use]
    pub fn new(view: RemoteView) -> Self {
        RemoteListScreen {
            view,
            list: ListView::new(),
            rows: Rows::default(),
            chosen: Action::Nothing,
            asked: false,
            lang: Lang::ENGLISH,
        }
    }

    #[must_use]
    pub fn screen_id(&self) -> ScreenId {
        match self.view {
            RemoteView::Connect => REMOTE,
            RemoteView::Keys => REMOTE_KEYS,
            RemoteView::Key(_) => REMOTE_KEY,
        }
    }

    #[must_use]
    pub fn name(&self) -> &'static str {
        match self.view {
            RemoteView::Connect => "Remote",
            RemoteView::Keys => "RemoteKeys",
            RemoteView::Key(_) => "RemoteKey",
        }
    }

    fn title(&self) -> &'static str {
        self.lang.get(match self.view {
            RemoteView::Connect => Str::Remote,
            RemoteView::Keys => Str::RemKeys,
            RemoteView::Key(n) => settings::def(key_id(n.into())).map_or(Str::RemKeys, |d| d.label),
        })
    }

    /// The focused row, for the view's source.
    fn with_source<R>(&mut self, f: impl FnOnce(&mut ListView, &dyn ListSource) -> R) -> R {
        match self.view {
            RemoteView::Key(_) => f(&mut self.list, &Actions(self.chosen)),
            _ => f(&mut self.list, &self.rows),
        }
    }

    fn refresh<S: Services + ?Sized>(&mut self, svc: &S) {
        let l = svc.lang();
        self.lang = l;
        self.rows.clear();
        let rows = &mut self.rows;
        match self.view {
            RemoteView::Connect => {
                let link = svc.remote_link();
                if let Some(r) = rows.push(l.get(Str::GUsb), T_CABLE) {
                    r.value.push_str(l.get(link_label(link)));
                    r.acc = Accessory::Chevron;
                }
                if let Some(r) = rows.push(l.get(Str::AppBluetooth), T_BLUETOOTH) {
                    r.value.push_str(l.get(Str::RemNotYet));
                    r.dim = true;
                }
                setting_row(rows, svc, id::PROFILE, l);
                if profile(svc) == Profile::Custom
                    && let Some(r) = rows.push(l.get(Str::RemKeys), T_KEYS)
                {
                    r.acc = Accessory::Chevron;
                }
                setting_row(rows, svc, id::TIMER, l);
                if svc.setting(id::TIMER) != 0 {
                    setting_row(rows, svc, id::LENGTH, l);
                    setting_row(rows, svc, id::WARNING, l);
                }
                setting_row(rows, svc, id::SCREEN, l);
                if link.is_on() {
                    rows.push(l.get(Str::BtDisconnect), T_DISCONNECT);
                }
            }
            RemoteView::Keys => {
                for n in 0..CUSTOM_KEYS {
                    setting_row(rows, svc, key_id(n), l);
                }
            }
            RemoteView::Key(n) => {
                self.chosen = Action::from_index(u8::try_from(svc.setting(key_id(n.into()))).unwrap_or(0));
            }
        }
        self.list.invalidate();
    }

    fn reload<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, focus: u32) {
        self.refresh(cx.svc);
        let now = cx.now;
        self.with_source(|l, src| l.set_focus(src, focus, VISIBLE, now));
    }

    fn activate<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, i: u32) -> Nav {
        if let RemoteView::Key(n) = self.view {
            cx.svc.set_setting(key_id(n.into()), i16::try_from(i).unwrap_or(0));
            return Nav::Pop;
        }
        let l = self.lang;
        let Some(tag) = self.rows.get(i).map(|r| r.tag) else { return Nav::Stay };
        match tag {
            T_CABLE => {
                if matches!(cx.svc.remote_link(), Link::Live | Link::Asleep) {
                    return Nav::Push(REMOTE_PRESENT, Arg(0));
                }
                self.asked = cx.svc.remote_request(Request::Connect);
                if !self.asked {
                    cx.ui.toast(l.get(Str::RemBusy));
                } else if cx.svc.remote_link() == Link::Live {
                    return Nav::Push(REMOTE_PRESENT, Arg(0));
                }
                self.reload(cx, i);
            }
            T_BLUETOOTH => cx.ui.dialog(DialogSpec::info(
                DLG_NOT_YET,
                l.get(Str::RemNoBtTitle),
                l.get(Str::RemNoBtText),
                l.get(Str::Ok),
            )),
            T_KEYS => return Nav::Push(REMOTE_KEYS, Arg(0)),
            T_DISCONNECT => {
                disconnect(cx);
                self.asked = false;
                self.reload(cx, 0);
            }
            k if self.view == RemoteView::Keys => {
                return Nav::Push(REMOTE_KEY, Arg(u32::from(k - id::KEY_0.0)));
            }
            k => return open_setting(k),
        }
        Nav::Stay
    }
}

/// Leave the computer: the show is no longer the remote's.
fn disconnect<S: Services + ?Sized>(cx: &mut Cx<'_, S>) {
    let now = cx.now;
    cx.svc.remote_mut().show(false, now);
    cx.svc.remote_request(Request::Disconnect);
}

impl<S: Services + ?Sized> Screen<S> for RemoteListScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        if let RemoteView::Key(n) = &mut self.view {
            *n = u8::try_from(arg.0).unwrap_or(0).min(CUSTOM_KEYS as u8 - 1);
        }
        self.reload(cx, 0);
        if matches!(self.view, RemoteView::Key(_)) {
            let at = self.chosen as u32;
            self.reload(cx, at);
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => return Nav::Pop,
            Event::Service(ServiceEvent::Other { kind: other::REMOTE, .. })
                if self.asked && cx.svc.remote_link() == Link::Live =>
            {
                return Nav::Push(REMOTE_PRESENT, Arg(0));
            }
            Event::Service(_) => {
                self.reload(cx, self.list.focus);
                return Nav::Stay;
            }
            _ => {}
        }
        let lc = cx.list();
        match self.with_source(|l, src| l.handle(src, ev, VISIBLE, lc)) {
            ListAction::Activated(i) => self.activate(cx, i),
            _ => Nav::Stay,
        }
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let now = cx.now;
        self.with_source(|l, src| l.draw(src, g, dirty, now, Role::Bg));
    }

    fn wants(&self) -> Wants {
        Wants { ticks: self.list.wants_ticks(), title: Some(self.title()), ..Wants::default() }
    }

    fn save(&self) -> Resume {
        Resume { focus: self.list.focus, top: self.list.top, ..Resume::default() }
    }

    fn restore(&mut self, cx: &mut Cx<'_, S>, r: &Resume) {
        self.list.top = r.top;
        self.reload(cx, r.focus);
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, _cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        d.title(self.title());
        match self.view {
            RemoteView::Key(_) => d.list(&Actions(self.chosen), &self.list, "empty"),
            _ => d.list(&self.rows, &self.list, "empty"),
        }
    }
}

// ------------------------------------------------------------- Present

/// What the screen shows; it is drawn again when this changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shown {
    link: Link,
    profile: Profile,
    clock: Clock,
    /// The time of day.
    time: Option<(u8, u8)>,
    slide: Option<u16>,
    blank: Option<Blank>,
    running: bool,
}

/// The countdown near its end. No role of the themes is amber; their
/// warning colour is the red at zero.
fn amber(g: &Gfx<'_>) -> orpheus_ui::Color {
    if g.pal.is_dark() { rgb(255, 184, 0) } else { rgb(150, 90, 0) }
}

#[derive(Default)]
pub struct PresentScreen {
    lang: Lang,
    /// As of the last event or tick (the strip's hint has no services).
    now: Option<Shown>,
    drawn: Option<Shown>,
}

impl PresentScreen {
    fn shown<S: Services + ?Sized>(cx: &Cx<'_, S>) -> Shown {
        let svc = &*cx.svc;
        let p = profile(svc);
        let r = svc.remote();
        Shown {
            link: svc.remote_link(),
            profile: p,
            clock: clock(svc, cx.now),
            time: saver_clock(svc),
            slide: p.has_show().then_some(r.slide()),
            blank: r.blank(),
            running: r.running(),
        }
    }

    /// What is wrong, or `None` while keys arrive.
    fn trouble(s: &Shown) -> Option<Str> {
        (s.link != Link::Live).then(|| match s.link {
            Link::Off => Str::BtNotConnected,
            Link::Taken => Str::RemTaken,
            l => link_label(l),
        })
    }

    fn hint(&self) -> Str {
        let Some(s) = self.now else { return Str::RemHintStart };
        match (s.link, s.profile) {
            (Link::Waiting, _) => Str::RemHintLost,
            (Link::Asleep, _) => Str::RemHintAsleep,
            (Link::Off | Link::Taken, _) => Str::RemHintTaken,
            (_, Profile::Media) => Str::RemHintMedia,
            _ if !s.running => Str::RemHintStart,
            (_, Profile::Browser) => Str::RemHintPages,
            (_, Profile::Custom) => Str::RemHintCustom,
            _ => Str::RemHintShow,
        }
    }

    fn time(c: &Clock) -> StrBuf<12> {
        let mut b = StrBuf::new();
        if c.level == Level::Red {
            b.push('+');
        }
        push_hms(&mut b, c.seconds);
        b
    }

    /// The line under the timer.
    fn note(s: &Shown) -> Option<Str> {
        match (s.blank, s.clock.level) {
            (Some(Blank::Black), _) => Some(Str::RemBlack),
            (Some(Blank::White), _) => Some(Str::RemWhite),
            // A colour is never the only sign.
            (None, Level::Red) => Some(Str::RemOver),
            (None, Level::Amber) => Some(Str::RemSoon),
            _ => None,
        }
    }

    fn button<S: Services + ?Sized>(&self, cx: &mut Cx<'_, S>, k: Key, p: KeyPhase) {
        // Up and Down of these scroll or are the user's: they repeat.
        let repeats = !profile(cx.svc).blanks();
        let b = match (k, p) {
            (Key::Next, KeyPhase::Down) => Button::Next,
            (Key::Prev, KeyPhase::Down) => Button::Previous,
            (Key::Ok, KeyPhase::Up { held: false }) => Button::Start,
            (Key::Ok, KeyPhase::Hold) => Button::End,
            (Key::Up, KeyPhase::Down) => Button::Up,
            (Key::Down, KeyPhase::Down) => Button::Down,
            (Key::Up, KeyPhase::Repeat) if repeats => Button::Up,
            (Key::Down, KeyPhase::Repeat) if repeats => Button::Down,
            (Key::VolUp, KeyPhase::Down | KeyPhase::Repeat) => Button::VolumeUp,
            (Key::VolDown, KeyPhase::Down | KeyPhase::Repeat) => Button::VolumeDown,
            _ => return,
        };
        if b == Button::Start && matches!(cx.svc.remote_link(), Link::Off | Link::Taken) {
            // The cable is the remote's again; the show's key is the next.
            if !cx.svc.remote_request(Request::Connect) {
                cx.ui.toast(self.lang.get(Str::RemBusy));
            }
            return;
        }
        press(cx.svc, b, cx.now);
    }
}

impl<S: Services + ?Sized> Screen<S> for PresentScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, _arg: Arg) {
        self.lang = cx.svc.lang();
        self.now = Some(Self::shown(cx));
        self.drawn = None;
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        let l = self.lang;
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => {
                if !cx.svc.remote().running() {
                    return Nav::Pop;
                }
                cx.ui.dialog(DialogSpec::confirm(
                    DLG_LEAVE,
                    l.get(Str::RemLeaveQ),
                    l.get(Str::RemLeaveText),
                    l.get(Str::Cancel),
                    l.get(Str::RemLeave),
                ));
            }
            Event::Ui(UiEvent::Dialog { id: DLG_LEAVE, button: 1 }) => return Nav::Pop,
            Event::Ui(UiEvent::Menu { id: m, value }) => match m {
                M_RUNNING => {
                    let now = cx.now;
                    cx.svc.remote_mut().show(value != 0, now);
                }
                M_RESET => {
                    let now = cx.now;
                    cx.svc.remote_mut().reset(now);
                }
                M_BLACK | M_WHITE => {
                    press(cx.svc, if m == M_BLACK { Button::Down } else { Button::Up }, cx.now);
                }
                M_DISCONNECT => {
                    disconnect(cx);
                    return Nav::Pop;
                }
                key => return open_setting(key),
            },
            Event::Key(k, p) => self.button(cx, k, p),
            _ => {}
        }
        self.now = Some(Self::shown(cx));
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let s = Self::shown(cx);
        self.now = Some(s);
        let was = if dirty == Dirty::All { None } else { self.drawn };
        if was == Some(s) {
            return;
        }
        self.drawn = Some(s);
        let (w, h) = g.size();
        let l = self.lang;
        let (text, dim, warn) = (g.c(Role::Text), g.c(Role::TextDim), g.c(Role::Warning));
        // Over what, and for which program or what is wrong.
        if was.is_none_or(|o| (o.link, o.profile) != (s.link, s.profile)) {
            g.fill_role(Rect::new(0, 0, w, 17), Role::Bg);
            let trouble = Self::trouble(&s);
            let lamp = g.c(if trouble.is_some() { Role::Warning } else { Role::Good });
            g.fill_disc(Rect::new(4, 5, 7, 7), lamp);
            g.text_in(15, 12, 28, l.get(Str::GUsb), FontId::UiBold, text, Align::Left);
            let mut b = StrBuf::<24>::new();
            let c = if let Some(t) = trouble {
                b.push_str_or_ellipsis(l.get(t));
                warn
            } else {
                if let Some(d) = settings::def(id::PROFILE) {
                    settings::format_value(d, cx.svc.setting(id::PROFILE), l, &mut b);
                }
                dim
            };
            g.text_in(44, 12, w - 48, b.as_str(), FontId::Ui, c, Align::Right);
        }
        if was.is_none_or(|o| o.clock != s.clock) {
            g.fill_role(Rect::new(0, 17, w, 41), Role::Bg);
            let c = match s.clock.level {
                Level::Normal => text,
                Level::Amber => amber(g),
                Level::Red => warn,
            };
            g.text_in(2, 47, w - 4, Self::time(&s.clock).as_str(), FontId::Num28, c, Align::Center);
            if let Some(left) = s.clock.left {
                draw_progress(g, Rect::new(10, 53, w - 20, 4), left, None, Role::Bg);
            }
        }
        if was.is_none_or(|o| (o.time, o.slide, Self::note(&o)) != (s.time, s.slide, Self::note(&s))) {
            g.fill_role(Rect::new(0, 58, w, h - 58), Role::Bg);
            if let Some(n) = Self::note(&s) {
                let c = if n == Str::RemSoon { amber(g) } else { warn };
                g.text_in(4, 70, w - 8, l.get(n), FontId::UiBold, c, Align::Center);
            }
            if let Some(n) = s.slide {
                let mut b = StrBuf::<8>::new();
                b.push_u32(u32::from(n));
                // The word gives way to the number, that to nothing.
                let room = w - 56 - 12 - g.measure(b.as_str(), FontId::Num16);
                let word = l.get(Str::RemSlide);
                let used = g.measure(word, FontId::Ui).min(room);
                g.text_in(4, 90, room, word, FontId::Ui, dim, Align::Left);
                g.text(used + 8, 90, b.as_str(), FontId::Num16, text);
            }
            if let Some((hour, m)) = s.time {
                let mut b = StrBuf::<8>::new();
                b.push_u32(u32::from(hour));
                b.push(':');
                b.push_u32_padded(u32::from(m), 2);
                g.text_in(w - 60, 90, 56, b.as_str(), FontId::Num16, dim, Align::Right);
            }
        }
    }

    fn menu(&self, cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if out.parent().is_some() {
            return;
        }
        let l = self.lang;
        let svc = &*cx.svc;
        let p = profile(svc);
        if p.has_show() {
            out.toggle(M_RUNNING, l.get(Str::RemShow), svc.remote().running());
        }
        if p.blanks() && remote::may_send(svc) {
            out.action(M_BLACK, l.get(Str::RemBlack));
            out.action(M_WHITE, l.get(Str::RemWhite));
        }
        out.action(M_RESET, l.get(Str::RemReset));
        let timer: &[SettingId] =
            if svc.setting(id::TIMER) != 0 { &[id::LENGTH, id::WARNING, id::SCREEN] } else { &[id::SCREEN] };
        for k in [id::PROFILE, id::TIMER].iter().chain(timer) {
            if let Some(d) = settings::def(*k) {
                let mut v = StrBuf::<24>::new();
                settings::format_value(d, svc.setting(*k), l, &mut v);
                out.value(k.0, l.get(d.label), v.as_str());
            }
        }
        out.action(M_DISCONNECT, l.get(Str::BtDisconnect));
    }

    fn wants(&self) -> Wants {
        Wants {
            ticks: true,
            title: Some(self.lang.get(Str::Remote)),
            strip: StripUse::Hint(self.lang.get(self.hint())),
            // The hint stays: music may play meanwhile.
            is_player: true,
            volume_keys: true,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        Resume::default()
    }

    fn restore(&mut self, _cx: &mut Cx<'_, S>, _r: &Resume) {}

    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let l = self.lang;
        let s = Self::shown(cx);
        d.title(l.get(Str::Remote));
        d.focus(orpheus_ui::a11y::Role::Text, l.get(Str::GUsb))
            .value(l.get(Self::trouble(&s).unwrap_or(Str::RemConnected)));
        if let Some(n) = Self::note(&s) {
            d.say(l.get(n));
        }
        if let Some(n) = s.slide {
            d.say_u32(l.get(Str::RemSlide), u32::from(n));
        }
        d.say(Self::time(&s.clock).as_str());
        d.say(l.get(self.hint()));
    }
}
