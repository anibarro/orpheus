//! The Jack tools' screens (05 §7.17, §7.19; JACK-1, JACK-3; feature
//! `jack`): the list of tools, the signal generator with its presets and
//! settings pages, and an open device profile. The list of profiles is the
//! file browser in [`super::BrowseMode::Profiles`].
//!
//! The engine is the service's ([`crate::jack::JackService`]); the screens
//! hold a cursor only and are rebuilt from its state after being covered.
//! Leaving a tool closes the engine: Back from the generator or a profile,
//! the list of tools, and Home (a held Back, "all off": `HomeScreen`
//! closes it too).

use orpheus_jack::control::Doing;
use orpheus_jack::generator::{Channels, Config, Wave, picture};
use orpheus_jack::preset::{BuiltIn, SLOTS};
use orpheus_jack::profile::{Kind as Ctl, Profile, What};
use orpheus_jack::{End, Mode};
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

use super::rows::Rows;
use super::{CHOICE, JACK, JACK_GEN, JACK_PAGE, JACK_PRESETS, PERIPHERALS};
use crate::jack::{
    JackRequest, JackState, Opened, PAGES, a4, apply, ask_above, config, id, limits, page, preset_name,
    push_chz, push_level, push_note, refused_text, set_chz, step_chz, wave_label, wrong_text,
};
use crate::services::{CardState, Services, other};
use crate::settings::{Kind, SettingId, format_value};
use crate::strings::{Lang, Str};

/// Rows visible in the content area.
const VISIBLE: u32 = 5;

const DLG_GROUND: u16 = 0x500;
const DLG_LOUD: u16 = 0x501;

/// The note about USB and the jack, once (07 §7).
fn ground_note<S: Services + ?Sized>(cx: &mut Cx<'_, S>, l: Lang) {
    if cx.svc.setting(id::NOTED) == 0 {
        cx.ui.dialog(DialogSpec::info(
            DLG_GROUND,
            l.get(Str::JackGroundQ),
            l.get(Str::JackGroundText),
            l.get(Str::Ok),
        ));
    }
}

/// "Loud signal": Cancel is focused.
fn ask_loud<S: Services + ?Sized>(cx: &mut Cx<'_, S>, l: Lang) {
    let mut d = DialogSpec::confirm(
        DLG_LOUD,
        l.get(Str::JackLoudQ),
        l.get(Str::JackLoudText),
        l.get(Str::Cancel),
        l.get(Str::JackStart),
    );
    d.focus = 0;
    cx.ui.dialog(d);
}

/// Silence, the mode over (if it was on).
pub(super) fn close<S: Services + ?Sized>(svc: &mut S) {
    let s = svc.jack();
    if s.mode != Mode::Off || s.opened != Opened::No {
        svc.jack_request(JackRequest::Close);
    }
}

/// A toast for an end the user did not ask for.
fn end_toast<S: Services + ?Sized>(cx: &mut Cx<'_, S>, l: Lang, s: &JackState) {
    match s.end {
        End::Guard => cx.ui.toast(l.get(Str::JackGuard)),
        End::Refused(r) => cx.ui.toast(l.get(refused_text(r))),
        End::Stopped | End::Finished => {}
    }
}

// ------------------------------------------------------------ the lists

/// Which list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JackList {
    /// The tools ([`TOOLS`]).
    Tools,
    Presets,
    /// A page of the generator's settings ([`PAGES`]).
    Page(u8),
}

/// The tools: label, screen. A new tool is a row here.
const TOOLS: &[(Str, ScreenId)] = &[
    (Str::JackGenerator, JACK_GEN),
    (Str::JackPeripherals, PERIPHERALS),
    #[cfg(feature = "ir")]
    (Str::IrTitle, super::IR),
];

const M_SAVE: u16 = 1;
const M_DELETE: u16 = 2;
/// Row tag of the first user preset.
const USER: u16 = 100;

pub struct JackListScreen {
    kind: JackList,
    list: ListView,
    rows: Rows,
    lang: Lang,
    /// A preset is being written: a toast says how it went.
    saving: bool,
}

impl JackListScreen {
    #[must_use]
    pub fn new(kind: JackList) -> JackListScreen {
        JackListScreen {
            kind,
            list: ListView::new(),
            rows: Rows::default(),
            lang: Lang::ENGLISH,
            saving: false,
        }
    }

    #[must_use]
    pub fn screen_id(&self) -> ScreenId {
        match self.kind {
            JackList::Tools => JACK,
            JackList::Presets => JACK_PRESETS,
            JackList::Page(_) => JACK_PAGE,
        }
    }

    #[must_use]
    pub fn name(&self) -> &'static str {
        match self.kind {
            JackList::Tools => "JackTools",
            JackList::Presets => "JackPresets",
            JackList::Page(_) => "JackSettings",
        }
    }

    fn refresh<S: Services + ?Sized>(&mut self, svc: &S) {
        let l = self.lang;
        self.rows.clear();
        match self.kind {
            JackList::Tools => {
                for (i, (s, _)) in TOOLS.iter().enumerate() {
                    if let Some(r) = self.rows.push(l.get(*s), i as u16) {
                        r.acc = Accessory::Chevron;
                    }
                }
            }
            JackList::Presets => {
                for (i, b) in BuiltIn::ALL.iter().enumerate() {
                    self.rows.push(preset_name(*b), i as u16);
                }
                for i in 0..SLOTS {
                    let Some(r) = self.rows.push("", USER + i as u16) else { break };
                    r.value.push_u32(i as u32 + 1);
                    r.value.push_str(": ");
                    match svc.jack_preset(i) {
                        Some(c) => {
                            r.value.push_str(l.get(wave_label(c.left.wave)));
                            if c.left.wave.has_freq() {
                                r.value.push(' ');
                                push_chz(&mut r.value, c.left.chz);
                                r.value.push_str(" Hz");
                            }
                        }
                        None => {
                            r.value.push_str(l.get(Str::JackEmpty));
                            r.dim = true;
                        }
                    }
                }
            }
            JackList::Page(p) => {
                for s in page(usize::from(p)) {
                    let v = svc.setting(s.id);
                    let Some(r) = self.rows.push(l.get(s.label), s.id.0) else { break };
                    if s.kind == Kind::Toggle {
                        r.acc = Accessory::Toggle(v != 0);
                    } else {
                        format_value(s, v, l, &mut r.value);
                        r.wide_value = true;
                    }
                }
            }
        }
    }

    fn focused(&self) -> Option<u16> {
        self.rows.get(self.list.focus).map(|r| r.tag)
    }

    /// Change the focused setting by `dir`; a running generator follows.
    fn adjust<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, dir: i16) {
        let Some(d) = self.focused().and_then(|t| crate::settings::def(SettingId(t))) else { return };
        // Next is louder: the level counts down from full scale.
        let dir = if matches!(d.id, id::LEVEL | id::RIGHT_LEVEL) { -dir } else { dir };
        change(cx, self.lang, false, d.id, |v| d.step(v, dir));
        self.refresh(cx.svc);
        self.list.invalidate();
    }

    fn activate<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, tag: u16) -> Nav {
        match self.kind {
            JackList::Tools => match TOOLS.get(usize::from(tag)) {
                Some((_, PERIPHERALS)) => {
                    if cx.svc.card() != CardState::Ready {
                        cx.ui.toast(self.lang.get(Str::NoCard));
                        return Nav::Stay;
                    }
                    match cx.svc.jack_dir() {
                        Some(d) => Nav::Push(PERIPHERALS, Arg(d.0)),
                        None => {
                            cx.ui.toast(self.lang.get(Str::JackNoProfiles));
                            Nav::Stay
                        }
                    }
                }
                Some((_, s)) => Nav::Push(*s, Arg(0)),
                None => Nav::Stay,
            },
            JackList::Presets => {
                let cfg = match tag.checked_sub(USER) {
                    None => BuiltIn::ALL.get(usize::from(tag)).map(|b| b.config()),
                    Some(i) => cx.svc.jack_preset(usize::from(i)),
                };
                match cfg {
                    Some(c) => {
                        cx.svc.jack_request(JackRequest::Stop);
                        apply(cx.svc, &c);
                        Nav::Pop
                    }
                    None => self.save(cx, tag),
                }
            }
            JackList::Page(_) => {
                match crate::settings::def(SettingId(tag)).map(|d| d.kind) {
                    Some(Kind::Choice(c)) if c.len() > 2 => return Nav::Push(CHOICE, Arg(u32::from(tag))),
                    Some(Kind::Toggle | Kind::Choice(_)) => self.adjust(cx, 1),
                    _ => {}
                }
                Nav::Stay
            }
        }
    }

    /// Keep the settings' signal in the focused user slot.
    fn save<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, tag: u16) -> Nav {
        if let Some(i) = tag.checked_sub(USER) {
            let c = config(cx.svc);
            cx.svc.jack_request(JackRequest::SavePreset(i as u8, Some(c)));
            self.saving = true;
            self.saved(cx);
        }
        Nav::Stay
    }

    /// The rows as the card has them; a toast when a preset is written.
    fn saved<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        if self.saving
            && let Some(ok) = cx.svc.jack_saved()
        {
            self.saving = false;
            cx.ui.toast(self.lang.get(if ok { Str::JackSaved } else { Str::JackSaveFailed }));
        }
        self.refresh(cx.svc);
        self.list.invalidate();
    }
}

/// Change setting `s` with `f`; a running generator takes it at once, or
/// the setting goes back and a toast says why. A change that makes it
/// louder than the limit for asking stops it instead (unless `allowed`):
/// the next start asks.
fn change<S: Services + ?Sized>(
    cx: &mut Cx<'_, S>,
    l: Lang,
    allowed: bool,
    s: SettingId,
    f: impl FnOnce(i16) -> i16,
) {
    let (before, loud) = (cx.svc.setting(s), config(cx.svc).loudest());
    cx.svc.set_setting(s, f(before));
    let now = config(cx.svc).loudest();
    if now > loud && now > ask_above(cx.svc) && !allowed {
        cx.svc.jack_request(JackRequest::Stop);
    } else if !follow(cx, l) {
        cx.svc.set_setting(s, before);
    }
}

/// Give the running generator the settings' signal. False: the output may
/// not (a toast says why).
fn follow<S: Services + ?Sized>(cx: &mut Cx<'_, S>, l: Lang) -> bool {
    if cx.svc.jack().mode != Mode::Generator {
        return true;
    }
    let c = config(cx.svc);
    match c.check(&limits(cx.svc)) {
        Ok(()) => {
            cx.svc.jack_request(JackRequest::Generate(c));
            true
        }
        Err(r) => {
            cx.ui.toast(l.get(refused_text(r)));
            false
        }
    }
}

impl<S: Services + ?Sized> Screen<S> for JackListScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        self.lang = cx.svc.lang();
        match self.kind {
            JackList::Tools => close(cx.svc),
            JackList::Page(_) => self.kind = JackList::Page(arg.0.min(PAGES.len() as u32 - 1) as u8),
            JackList::Presets => {}
        }
        self.refresh(cx.svc);
        self.list.focus = 0;
        self.list.top = 0;
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => return Nav::Pop,
            Event::Key(k @ (Key::Prev | Key::Next), ph) if matches!(self.kind, JackList::Page(_)) => {
                let d = match ph {
                    KeyPhase::Down => 1,
                    KeyPhase::Repeat => 5,
                    _ => return Nav::Stay,
                };
                self.adjust(cx, if k == Key::Next { d } else { -d });
                return Nav::Stay;
            }
            Event::Ui(UiEvent::Menu { id: M_SAVE, .. }) => {
                let tag = self.focused().unwrap_or(0);
                return self.save(cx, tag);
            }
            Event::Ui(UiEvent::Menu { id: M_DELETE, .. }) => {
                if let Some(i) = self.focused().and_then(|t| t.checked_sub(USER)) {
                    cx.svc.jack_request(JackRequest::SavePreset(i as u8, None));
                    self.saved(cx);
                }
                return Nav::Stay;
            }
            Event::Service(ServiceEvent::Other { kind: other::JACK, .. }) => {
                self.saved(cx);
                return Nav::Stay;
            }
            _ => {}
        }
        let mut l = self.list;
        let act = l.handle(&self.rows, ev, VISIBLE, cx.list());
        self.list = l;
        match (act, self.focused()) {
            (ListAction::Activated(_), Some(tag)) => self.activate(cx, tag),
            _ => Nav::Stay,
        }
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let mut l = self.list;
        l.draw(&self.rows, g, dirty, cx.now, Role::Bg);
        self.list = l;
    }

    fn menu(&self, cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if out.parent().is_some() || self.kind != JackList::Presets {
            return;
        }
        if let Some(i) = self.focused().and_then(|t| t.checked_sub(USER)) {
            out.action(M_SAVE, self.lang.get(Str::JackSave));
            if cx.svc.jack_preset(usize::from(i)).is_some() {
                out.action(M_DELETE, self.lang.get(Str::DeleteMenu));
            }
        }
    }

    fn wants(&self) -> Wants {
        let title = match self.kind {
            JackList::Tools => Str::AppJackTools,
            JackList::Presets => Str::JackPresets,
            JackList::Page(p) => PAGES.get(usize::from(p)).map_or(Str::AppSettings, |p| p.0),
        };
        let strip = if matches!(self.kind, JackList::Page(_)) {
            StripUse::Hint(self.lang.get(Str::JackHintValues))
        } else {
            StripUse::Auto
        };
        Wants { ticks: self.list.wants_ticks(), title: Some(self.lang.get(title)), strip, ..Wants::default() }
    }

    fn save(&self) -> Resume {
        Resume { focus: self.list.focus, top: self.list.top, ..Resume::default() }
    }

    fn restore(&mut self, _cx: &mut Cx<'_, S>, r: &Resume) {
        self.list.focus = r.focus;
        self.list.top = r.top;
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, _cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        d.title(Screen::<S>::wants(self).title.unwrap_or(""));
        d.list(&self.rows, &self.list, "empty");
        if matches!(self.kind, JackList::Page(_))
            && let Some(f) = d.focus.as_mut()
            && f.role == orpheus_ui::a11y::Role::Item
        {
            f.role = orpheus_ui::a11y::Role::Slider;
        }
    }
}

// -------------------------------------------------------- the generator

/// What Up and Down change.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Wave(bool),
    Channels,
    Freq(bool),
    From,
    To,
    Secs,
    Level(bool),
}

impl Field {
    #[cfg(feature = "screen-reader")]
    fn label(self) -> Str {
        match self {
            Field::Wave(_) => Str::JackWave,
            Field::Channels => Str::JackChannels,
            Field::Freq(_) => Str::JackFreq,
            Field::From => Str::JackFrom,
            Field::To => Str::JackTo,
            Field::Secs => Str::JackSecs,
            Field::Level(_) => Str::Level,
        }
    }

    /// It is about the right contact's own signal.
    fn right(self) -> bool {
        matches!(self, Field::Wave(true) | Field::Freq(true) | Field::Level(true))
    }
}

/// The fields for a configuration, in the order Next goes through them.
fn fields(c: &Config) -> ([Field; 12], usize) {
    let mut f = [Field::Channels; 12];
    let mut n = 0;
    let mut add = |x| {
        if let Some(s) = f.get_mut(n) {
            *s = x;
            n += 1;
        }
    };
    let ranges = c.left.wave.has_range() || (c.channels == Channels::Separate && c.right.wave.has_range());
    for right in [false, true] {
        if right && c.channels != Channels::Separate {
            continue;
        }
        let t = if right { c.right } else { c.left };
        if t.wave.has_freq() {
            add(Field::Freq(right));
        }
        if !right && ranges {
            add(Field::From);
            add(Field::To);
            if c.left.wave != Wave::Multi {
                add(Field::Secs);
            }
        }
        if t.wave.sounds() {
            add(Field::Level(right));
        }
        add(Field::Wave(right));
    }
    add(Field::Channels);
    (f, n)
}

/// What the frame shows.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    cfg: Config,
    field: Field,
    playing: bool,
    a4: u16,
    lang: &'static str,
}

const M_PRESETS: u16 = 10;
const M_PAGE: u16 = 20;

/// The signal generator.
pub struct GeneratorScreen {
    field: Field,
    lang: Lang,
    /// The user said yes to a loud signal; until it is left.
    allowed: bool,
    playing: bool,
    /// The level before a change that asks.
    back: i16,
    shown: Option<Shown>,
    secs: u32,
}

impl Default for GeneratorScreen {
    fn default() -> Self {
        GeneratorScreen {
            field: Field::Freq(false),
            lang: Lang::ENGLISH,
            allowed: false,
            playing: false,
            back: 0,
            shown: None,
            secs: 0,
        }
    }
}

impl GeneratorScreen {
    /// The field, or the first one if the signal has it no more.
    fn settle<S: Services + ?Sized>(&mut self, svc: &S) -> (Config, usize) {
        let c = config(svc);
        let (f, n) = fields(&c);
        let i = f[..n].iter().position(|x| *x == self.field).unwrap_or(0);
        self.field = f[i];
        (c, i)
    }

    fn level_id(right: bool) -> SettingId {
        if right { id::RIGHT_LEVEL } else { id::LEVEL }
    }

    fn start<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) {
        if !super::end_capture(cx) {
            return;
        }
        let c = config(cx.svc);
        match c.check(&limits(cx.svc)) {
            Err(r) => cx.ui.toast(self.lang.get(refused_text(r))),
            Ok(()) if c.loudest() > ask_above(cx.svc) && !self.allowed => ask_loud(cx, self.lang),
            Ok(()) => cx.svc.jack_request(JackRequest::Generate(c)),
        }
    }

    fn adjust<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, up: bool, fast: bool) {
        let (l, allowed) = (self.lang, self.allowed);
        let dir = if up { 1 } else { -1 };
        let choice = |cx: &mut Cx<'_, S>, s: SettingId| {
            if let Some(d) = crate::settings::def(s) {
                change(cx, l, allowed, s, |v| d.step(v, dir));
            }
        };
        let step = cx.svc.setting(id::STEP).max(0).unsigned_abs();
        match self.field {
            Field::Wave(right) => {
                choice(cx, if right { id::RIGHT_WAVE } else { id::WAVE });
                self.settle(cx.svc);
            }
            Field::Channels => choice(cx, id::CHANNELS),
            Field::Secs => choice(cx, id::SECS),
            Field::Freq(right) => {
                let c = config(cx.svc);
                let now = if right { c.right.chz } else { c.left.chz };
                set_chz(cx.svc, right, step_chz(now, step, a4(cx.svc), up, fast));
                if !follow(cx, l) {
                    set_chz(cx.svc, right, now);
                }
            }
            Field::From | Field::To => {
                let s = if self.field == Field::From { id::FROM } else { id::TO };
                let r = a4(cx.svc);
                change(cx, l, allowed, s, |v| {
                    let chz = step_chz(u32::from(v.unsigned_abs()) * 100, step.max(2), r, up, fast);
                    (chz.min(2_159_900) / 100).max(1) as i16
                });
            }
            Field::Level(right) => {
                let s = Self::level_id(right);
                let by = if fast { 4 } else { 1 };
                let v = cx.svc.setting(s);
                let n = (v - dir * by).clamp(0, crate::jack::LEVEL_MAX);
                cx.svc.set_setting(s, n);
                let c = config(cx.svc);
                // Louder than the limit for asking while it plays: the
                // signal stays as it is until the answer.
                if up && self.playing && !self.allowed && c.loudest() > ask_above(cx.svc) {
                    self.back = v;
                    ask_loud(cx, l);
                } else if !follow(cx, l) {
                    cx.svc.set_setting(s, v);
                }
            }
        }
    }

    fn draw_all(&self, g: &mut Gfx<'_>, s: &Shown) {
        let l = self.lang;
        let (w, _) = g.size();
        g.clear(Role::Bg);
        let (text, dim, acc, on) =
            (g.c(Role::Text), g.c(Role::TextDim), g.c(Role::Accent), g.c(Role::OnAccent));
        let right = s.field.right();
        let t = if right { s.cfg.right } else { s.cfg.left };
        // A field: on the accent colour when Up and Down change it.
        let field = |g: &mut Gfx<'_>, x: i16, y: i16, txt: &str, focus: bool| {
            let tw = g.measure(txt, FontId::Ui);
            if focus {
                g.fill_round(Rect::new(x, y, tw + 6, 15), 3, acc);
            }
            g.text(x + 3, y + 12, txt, FontId::Ui, if focus { on } else { text });
            tw + 6
        };
        field(g, 1, 1, l.get(wave_label(t.wave)), matches!(s.field, Field::Wave(_)));
        let ch = l.get(match s.cfg.channels {
            Channels::Both => Str::JackBoth,
            Channels::Left => Str::JackLeft,
            Channels::Right => Str::JackRight,
            Channels::Separate if right => Str::JackRight,
            Channels::Separate if s.field != Field::Channels => Str::JackLeft,
            Channels::Separate => Str::JackSeparate,
        });
        let cw = g.measure(ch, FontId::Ui) + 6;
        field(g, w - 1 - cw, 1, ch, s.field == Field::Channels);

        let mut b = StrBuf::<24>::new();
        if t.wave.has_freq() {
            push_chz(&mut b, t.chz);
            let focus = matches!(s.field, Field::Freq(_));
            let big = if g.measure(b.as_str(), FontId::Num28) + 18 <= w - 8 {
                FontId::Num28
            } else {
                FontId::Num16
            };
            let vw = g.measure(b.as_str(), big);
            let x = (w - vw - 18) / 2;
            // Between the line above and the level's below.
            let (y, bh, base) = if big == FontId::Num28 { (16, 31, 45) } else { (21, 21, 38) };
            if focus {
                g.fill_round(Rect::new(x - 4, y, vw + 26, bh), 4, acc);
            }
            let end = g.text(x, base, b.as_str(), big, if focus { on } else { text });
            g.text(end + 3, base, "Hz", FontId::Ui, if focus { on } else { dim });
            b.clear();
            push_note(&mut b, t.chz, s.a4);
            g.text_in(66, 60, w - 70, b.as_str(), FontId::Ui, dim, Align::Right);
        } else if t.wave.has_range() {
            // From – To, the unit where there is room for it.
            const DASH: i16 = 11;
            const HZ: i16 = 17;
            let (mut from, mut to) = (StrBuf::<24>::new(), StrBuf::<24>::new());
            push_chz(&mut from, s.cfg.sweep.from);
            push_chz(&mut to, s.cfg.sweep.to);
            let (fw, tw) = (g.measure(from.as_str(), FontId::Num16), g.measure(to.as_str(), FontId::Num16));
            let numbers = fw + DASH + tw;
            let unit = numbers + HZ <= w - 6;
            let x = (w - numbers - if unit { HZ } else { 0 }) / 2;
            let to_x = x + fw + DASH;
            for (f, t, x, tw) in [(Field::From, &from, x, fw), (Field::To, &to, to_x, tw)] {
                let focus = s.field == f;
                if focus {
                    g.fill_round(Rect::new(x - 2, 21, tw + 4, 21), 4, acc);
                }
                g.text(x, 38, t.as_str(), FontId::Num16, if focus { on } else { text });
            }
            g.text_in(to_x - DASH, 37, DASH, "–", FontId::Ui, dim, Align::Center);
            if unit {
                g.text(to_x + tw + 3, 38, "Hz", FontId::Ui, dim);
            }
            if s.cfg.left.wave != Wave::Multi {
                b.clear();
                b.push_u32(u32::from(s.cfg.sweep.secs));
                b.push_str(" s");
                let tw = g.measure(b.as_str(), FontId::Ui) + 6;
                field(g, w - 1 - tw, 48, b.as_str(), s.field == Field::Secs);
            }
        }
        if t.wave.sounds() {
            b.clear();
            push_level(&mut b, t.db10);
            field(g, 1, 48, b.as_str(), matches!(s.field, Field::Level(_)));
        }

        // The waveform.
        let c = usize::from(right || s.cfg.channels == Channels::Right);
        let (y0, h) = (64, 30);
        g.hline(4, y0 + h / 2, w - 8, dim);
        let color = if s.playing { acc } else { text };
        let mut last: Option<i16> = None;
        for x in 0..w - 8 {
            let v = picture(&s.cfg, c, f32::from(x) / f32::from(w - 8));
            let y = y0 + h / 2 - (v * f32::from(h / 2 - 1)) as i16;
            let from = last.unwrap_or(y);
            let (a, z) = (from.min(y), from.max(y));
            g.vline(4 + x, a, z - a + 1, color);
            last = Some(y);
        }
    }

    fn draw_time(&self, g: &mut Gfx<'_>, secs: u32) {
        let (w, _) = g.size();
        let r = Rect::new(w - 44, 64, 42, 13);
        let mut b = StrBuf::<12>::new();
        b.push_duration(secs);
        g.fill_role(r, Role::Bg);
        let c = g.pal.accent_text();
        g.text_in(r.x, r.y + 11, r.w, b.as_str(), FontId::Ui, c, Align::Right);
    }
}

impl<S: Services + ?Sized> Screen<S> for GeneratorScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, _arg: Arg) {
        self.lang = cx.svc.lang();
        self.shown = None;
        self.playing = cx.svc.jack().mode == Mode::Generator;
        self.settle(cx.svc);
        ground_note(cx, self.lang);
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        let st = cx.svc.jack();
        let was = self.playing;
        self.playing = st.mode == Mode::Generator;
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => {
                close(cx.svc);
                return Nav::Pop;
            }
            Event::Key(Key::Ok, KeyPhase::Up { held: false }) => {
                if self.playing {
                    cx.svc.jack_request(JackRequest::Stop);
                } else {
                    self.start(cx);
                }
            }
            Event::Key(k @ (Key::Prev | Key::Next), KeyPhase::Down | KeyPhase::Repeat) => {
                let (c, i) = self.settle(cx.svc);
                let (f, n) = fields(&c);
                self.field = f[if k == Key::Next { i + 1 } else { i + n - 1 } % n];
            }
            Event::Key(k @ (Key::Up | Key::Down), ph @ (KeyPhase::Down | KeyPhase::Repeat)) => {
                self.adjust(cx, k == Key::Up, ph == KeyPhase::Repeat);
            }
            Event::Ui(UiEvent::Dialog { id: DLG_GROUND, .. }) => cx.svc.set_setting(id::NOTED, 1),
            Event::Ui(UiEvent::Dialog { id: DLG_LOUD, button }) => {
                self.allowed |= button == 1;
                match (button == 1, self.playing, self.field) {
                    (true, false, _) => self.start(cx),
                    (true, true, f) => {
                        if !follow(cx, self.lang)
                            && let Field::Level(right) = f
                        {
                            cx.svc.set_setting(Self::level_id(right), self.back);
                        }
                    }
                    (false, true, Field::Level(right)) => {
                        cx.svc.set_setting(Self::level_id(right), self.back);
                    }
                    _ => {}
                }
            }
            Event::Ui(UiEvent::Menu { id: M_PRESETS, .. }) => return Nav::Push(JACK_PRESETS, Arg(0)),
            Event::Ui(UiEvent::Menu { id: m, .. }) if m >= M_PAGE => {
                return Nav::Push(JACK_PAGE, Arg(u32::from(m - M_PAGE)));
            }
            Event::Service(ServiceEvent::Other { kind: other::JACK, .. }) if was && !self.playing => {
                end_toast(cx, self.lang, &st);
            }
            _ => {}
        }
        self.playing = cx.svc.jack().mode == Mode::Generator;
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let st = cx.svc.jack();
        self.playing = st.mode == Mode::Generator;
        let s = Shown {
            cfg: config(&*cx.svc),
            field: self.field,
            playing: self.playing,
            a4: a4(&*cx.svc),
            lang: self.lang.code(),
        };
        let all = dirty == Dirty::All || self.shown != Some(s);
        if all {
            self.draw_all(g, &s);
            self.shown = Some(s);
        }
        if self.playing && (all || self.secs != st.elapsed_s) {
            self.draw_time(g, st.elapsed_s);
            self.secs = st.elapsed_s;
        }
    }

    fn menu(&self, _cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if out.parent().is_some() {
            return;
        }
        out.action(M_PRESETS, self.lang.get(Str::JackPresets));
        for (i, (s, _, _)) in PAGES.iter().enumerate() {
            out.action(M_PAGE + i as u16, self.lang.get(*s));
        }
    }

    fn wants(&self) -> Wants {
        let hint = if self.playing { Str::JackHintStop } else { Str::JackHintStart };
        Wants {
            ticks: self.playing,
            title: Some(self.lang.get(Str::JackGenerator)),
            strip: StripUse::Hint(self.lang.get(hint)),
            is_player: true,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        // The field by its place; the answer to "Loud signal".
        let all = ALL_FIELDS.iter().position(|f| *f == self.field).unwrap_or(0);
        Resume { focus: all as u32, handle: u32::from(self.allowed), ..Resume::default() }
    }

    fn restore(&mut self, cx: &mut Cx<'_, S>, r: &Resume) {
        self.field = ALL_FIELDS.get(r.focus as usize).copied().unwrap_or(self.field);
        self.allowed = r.handle != 0;
        self.settle(cx.svc);
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let l = self.lang;
        let c = config(&*cx.svc);
        let t = if self.field.right() { c.right } else { c.left };
        d.title(l.get(Str::JackGenerator));
        let mut b = StrBuf::<24>::new();
        match self.field {
            Field::Wave(_) => {
                b.push_str(l.get(wave_label(t.wave)));
            }
            Field::Channels => {
                if let Some(s) = crate::settings::def(id::CHANNELS) {
                    format_value(s, c.channels as i16, l, &mut b);
                }
            }
            Field::Freq(_) => push_chz(&mut b, t.chz),
            Field::From => push_chz(&mut b, c.sweep.from),
            Field::To => push_chz(&mut b, c.sweep.to),
            Field::Secs => {
                b.push_u32(u32::from(c.sweep.secs));
                b.push_str(" s");
            }
            Field::Level(_) => push_level(&mut b, t.db10),
        }
        if matches!(self.field, Field::Freq(_) | Field::From | Field::To) {
            b.push_str(" Hz");
        }
        let mut name = StrBuf::<32>::new();
        if self.field.right() {
            name.push_str(l.get(Str::JackRight));
            name.push_str(", ");
        }
        name.push_str(l.get(self.field.label()));
        d.focus(orpheus_ui::a11y::Role::Slider, name.as_str()).value(b.as_str());
        d.say(l.get(if self.playing { Str::JackHintStop } else { Str::JackHintStart }));
    }
}

const ALL_FIELDS: [Field; 10] = [
    Field::Freq(false),
    Field::Level(false),
    Field::Wave(false),
    Field::Channels,
    Field::From,
    Field::To,
    Field::Secs,
    Field::Freq(true),
    Field::Level(true),
    Field::Wave(true),
];

// ---------------------------------------------------------- a profile

/// Rows visible under the line of the contacts.
const RIG_ROWS: u32 = 4;
/// Height of that line.
const LINE_H: i16 = 16;
/// Rows whose texts are made for a frame.
const WINDOW: usize = 6;

/// The controls as list rows.
struct Controls<'a> {
    p: &'a Profile,
    st: &'a JackState,
    texts: &'a [StrBuf<24>; WINDOW],
    first: u32,
}

impl ListSource for Controls<'_> {
    fn len(&self) -> u32 {
        self.p.controls().len() as u32
    }

    fn row(&self, i: u32) -> Row<'_> {
        let k = i as usize;
        let Some(c) = self.p.control(k) else { return Row::Pending };
        let mut it = Item::new(self.p.label(k));
        if matches!(c.kind, Ctl::Toggle(_) | Ctl::Slider { .. }) {
            it = it.accessory(Accessory::Toggle(self.st.is_on(k)));
        }
        match self.texts.get(i.wrapping_sub(self.first) as usize) {
            Some(t) if !t.is_empty() => it = it.value(t.as_str()),
            _ => {}
        }
        Row::Item(it)
    }
}

/// The value of control `i`: a slider's, a running sequence's place.
fn control_text(p: &Profile, st: &JackState, i: usize) -> StrBuf<24> {
    let mut b = StrBuf::new();
    match p.control(i).map(|c| c.kind) {
        Some(Ctl::Slider { what, .. }) => {
            b.push_i32(i32::from(st.values.get(i).copied().unwrap_or(0)));
            b.push_str(if what == What::Servo { " µs" } else { " %" });
        }
        Some(Ctl::Sequence { .. }) => {
            if let Some(r) = st.progress.filter(|r| usize::from(r.control) == i) {
                b.push_u32(u32::from(r.pass) + 1);
                if r.repeat != 0 {
                    b.push('/');
                    b.push_u32(u32::from(r.repeat));
                }
                if r.next_s > 1 {
                    b.push_str(" · ");
                    b.push_u32(r.next_s);
                    b.push_str(" s");
                }
            }
        }
        _ => {}
    }
    b
}

const M_ALL_OFF: u16 = 1;

/// An open device profile.
pub struct PeripheralScreen {
    list: ListView,
    lang: Lang,
    allowed: bool,
    /// Pressed when "Loud signal" was asked.
    pending: u8,
    seen: Option<JackState>,
    /// The profile is open (its controls can be used).
    ready: bool,
}

impl Default for PeripheralScreen {
    fn default() -> Self {
        PeripheralScreen {
            list: ListView::new(),
            lang: Lang::ENGLISH,
            allowed: false,
            pending: 0,
            seen: None,
            ready: false,
        }
    }
}

impl PeripheralScreen {
    /// Run `f` over the open profile's rows.
    fn with_rows<S: Services + ?Sized>(&self, svc: &S, st: &JackState, f: &mut dyn FnMut(&Controls<'_>)) {
        let first = self.list.top.saturating_sub(1);
        svc.jack_profile(&mut |p| {
            let mut texts = [const { StrBuf::<24>::new() }; WINDOW];
            for (k, t) in texts.iter_mut().enumerate() {
                *t = control_text(p, st, first as usize + k);
            }
            f(&Controls { p, st, texts: &texts, first });
        });
    }

    fn press<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, i: u8) {
        if !super::end_capture(cx) {
            return;
        }
        let (mut loud, mut n) = (i16::MIN, 0);
        cx.svc.jack_profile(&mut |p| {
            loud = p.loudest();
            n = p.controls().len();
        });
        if usize::from(i) >= n {
            return;
        }
        let on = cx.svc.jack().is_on(usize::from(i));
        if loud > ask_above(cx.svc) && !self.allowed && !on {
            self.pending = i;
            ask_loud(cx, self.lang);
        } else {
            cx.svc.jack_request(JackRequest::Press(i));
        }
    }

    /// The focused slider one step (five while held) up or down.
    fn slide<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, by: i16) {
        let i = self.list.focus as usize;
        let now = cx.svc.jack().values.get(i).copied().unwrap_or(0);
        let mut to = None;
        cx.svc.jack_profile(&mut |p| {
            if let Some(Ctl::Slider { min, max, step, .. }) = p.control(i).map(|c| c.kind) {
                to = Some(now.saturating_add(step.saturating_mul(by)).clamp(min, max));
            }
        });
        if let Some(v) = to {
            cx.svc.jack_request(JackRequest::Set(i as u8, v));
        }
    }

    /// Why no controls show: a title and a text.
    fn trouble(&self, st: &JackState) -> Option<StrBuf<96>> {
        let l = self.lang;
        let mut b = StrBuf::new();
        match st.opened {
            Opened::Yes => return None,
            Opened::No | Opened::Reading => b.push_str(l.get(Str::JackOpening)),
            Opened::Unreadable => b.push_str(l.get(Str::JackUnreadable)),
            Opened::Interrupted => b.push_str(l.get(Str::JackInterrupted)),
            Opened::Wrong(e) => {
                if e.line > 0 {
                    b.push_str(l.get(Str::JackLine));
                    b.push(' ');
                    b.push_u32(u32::from(e.line));
                    b.push_str(": ");
                }
                b.push_str(l.get(wrong_text(e.what)))
            }
        };
        Some(b)
    }

    fn contacts(&self, st: &JackState) -> StrBuf<48> {
        let l = self.lang;
        let mut b = StrBuf::new();
        for (d, name) in st.doing.iter().zip(["L ", "   R "]) {
            b.push_str(name);
            b.push_str(l.get(match d {
                Doing::Off => Str::Off,
                Doing::Level => Str::JackLevelOn,
                Doing::Tone => Str::JackTone,
                Doing::Pulses => Str::JackPulses,
                Doing::Serial => Str::JackSerial,
            }));
        }
        b
    }
}

impl<S: Services + ?Sized> Screen<S> for PeripheralScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        self.lang = cx.svc.lang();
        // Covered and back: what is open stays as it is.
        if cx.svc.jack().opened == Opened::No
            && let Some(f) = cx.svc.entry(arg.0).map(|e| e.file)
        {
            cx.svc.jack_request(JackRequest::Open(f));
        }
        self.ready = cx.svc.jack().opened == Opened::Yes;
        ground_note(cx, self.lang);
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        self.ready = cx.svc.jack().opened == Opened::Yes;
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => {
                close(cx.svc);
                return Nav::Pop;
            }
            Event::Key(k @ (Key::Prev | Key::Next), ph) => {
                let by = match ph {
                    KeyPhase::Down => 1,
                    KeyPhase::Repeat => 5,
                    _ => return Nav::Stay,
                };
                self.slide(cx, if k == Key::Next { by } else { -by });
                self.list.invalidate();
                return Nav::Stay;
            }
            Event::Ui(UiEvent::Menu { id: M_ALL_OFF, .. }) => {
                cx.svc.jack_request(JackRequest::AllOff);
                return Nav::Stay;
            }
            Event::Ui(UiEvent::Dialog { id: DLG_GROUND, .. }) => {
                cx.svc.set_setting(id::NOTED, 1);
                return Nav::Stay;
            }
            Event::Ui(UiEvent::Dialog { id: DLG_LOUD, button }) => {
                if button == 1 {
                    self.allowed = true;
                    cx.svc.jack_request(JackRequest::Press(self.pending));
                }
                return Nav::Stay;
            }
            Event::Service(ServiceEvent::Other { kind: other::JACK, .. }) => {
                let st = cx.svc.jack();
                end_toast(cx, self.lang, &st);
                cx.ui.redraw();
                return Nav::Stay;
            }
            _ => {}
        }
        let st = cx.svc.jack();
        let mut l = self.list;
        let mut act = ListAction::None;
        let lc = cx.list();
        self.with_rows(&*cx.svc, &st, &mut |r| act = l.handle(r, ev, RIG_ROWS, lc));
        self.list = l;
        if let ListAction::Activated(i) = act {
            self.press(cx, u8::try_from(i).unwrap_or(u8::MAX));
        }
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        let svc = &*cx.svc;
        let st = svc.jack();
        let (w, h) = g.size();
        // The time does not show here.
        let key = JackState { elapsed_s: 0, ..st };
        let changed = self.seen != Some(key);
        self.seen = Some(key);
        if let Some(t) = self.trouble(&st) {
            if dirty == Dirty::All || changed {
                g.clear(Role::Bg);
                let c = g.c(Role::Text);
                let n = g.wrap(t.as_str(), FontId::Ui, w - 12, |_, _| {}) as i16;
                let mut y = (h - 15 * n) / 2 + 11;
                g.wrap(t.as_str(), FontId::Ui, w - 12, |g, line| {
                    g.text_in(6, y, w - 12, line, FontId::Ui, c, Align::Center);
                    y += 15;
                });
            }
            return;
        }
        if dirty == Dirty::All || changed {
            g.fill_role(Rect::new(0, 0, w, LINE_H), Role::Surface);
            let busy = st.doing != [Doing::Off; 2];
            let c = if busy { g.pal.accent_text() } else { g.c(Role::TextDim) };
            if busy {
                g.text_in(5, 12, w - 10, self.contacts(&st).as_str(), FontId::Ui, c, Align::Left);
            } else {
                svc.jack_profile(&mut |p| {
                    g.text_in(5, 12, w - 10, p.name(), FontId::Ui, c, Align::Left);
                });
            }
            self.list.invalidate();
        }
        let mut l = self.list;
        self.with_rows(svc, &st, &mut |r| {
            g.with_area(Rect::new(0, LINE_H, w, h - LINE_H), |g| l.draw(r, g, dirty, cx.now, Role::Bg));
        });
        self.list = l;
    }

    fn menu(&self, _cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if out.parent().is_none() {
            out.action(M_ALL_OFF, self.lang.get(Str::JackAllOff));
        }
    }

    fn wants(&self) -> Wants {
        Wants {
            ticks: true,
            title: Some(self.lang.get(Str::JackPeripherals)),
            // Nothing to use on a profile that did not open.
            strip: StripUse::Hint(if self.ready { self.lang.get(Str::JackHintRig) } else { "" }),
            is_player: true,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        Resume {
            focus: self.list.focus,
            top: self.list.top,
            handle: u32::from(self.allowed),
            ..Resume::default()
        }
    }

    fn restore(&mut self, _cx: &mut Cx<'_, S>, r: &Resume) {
        self.list.focus = r.focus;
        self.list.top = r.top;
        self.allowed = r.handle != 0;
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let svc = &*cx.svc;
        let st = svc.jack();
        d.title(self.lang.get(Str::JackPeripherals));
        if let Some(t) = self.trouble(&st) {
            d.say(t.as_str());
            return;
        }
        let list = self.list;
        self.with_rows(svc, &st, &mut |r| d.list(r, &list, "empty"));
        svc.jack_profile(&mut |p| {
            d.say(p.name());
        });
        d.say(self.contacts(&st).as_str());
    }
}
