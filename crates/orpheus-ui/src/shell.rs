//! The shell: owns the navigation stack, the top screen and the overlays;
//! applies the global key grammar (05 §3); decides what to redraw.
//!
//! Firmware loop (UI task), roughly:
//!
//! ```text
//! loop {
//!     select(key_channel, service_channel, timer(if shell.wants_ticks() 33 ms)) {
//!         key(k, p)   => req = shell.key(&mut svc, k, p, now),
//!         ev          => req = shell.event(&mut svc, ev, now),
//!         timer       => req = shell.tick(&mut svc, now),
//!     }
//!     act on req (screen off, power menu, wake …)
//!     shell.draw(&mut svc, &mut Gfx::new(fb, &mut dirty, palette, fallback), now);
//!     blit dirty.take() to the panel (DMA)
//! }
//! ```

use core::marker::PhantomData;

use crate::event::{Event, Instant, Key, KeyPhase, UiEvent};
use crate::font::TextSize;
use crate::geom::Rect;
use crate::gfx::{CONTENT, Gfx, SCREEN, STATUS_BAR, STRIP};
use crate::input::{Gate, KeyGate};
use crate::menu::{MenuBuilder, MenuSheet, SheetResult};
use crate::nav::{Arg, Cx, Dirty, Nav, NavEntry, NavStack, ScreenId, ScreenSet, StripUse, UiRequests};
use crate::theme::Role;
use crate::widgets::bars::{
    MiniPlayer, Status, draw_blank_strip, draw_hint, draw_mic_badge, draw_mini_player, draw_status_bar,
    mini_player_overflow,
};
use crate::widgets::dialog::{Dialog, DialogResult};
use crate::widgets::list::ListCx;
use crate::widgets::marquee::{Marquee, text_id};
use crate::widgets::overlay::{Toast, VOLUME_MS, VolumeOverlay};

/// What the shell needs from the system, beyond what screens use.
pub trait System {
    fn status(&self) -> Status;
    /// Step the volume by `delta`; returns (level, max).
    fn volume_step(&mut self, delta: i8) -> (u8, u8);
    /// A key arrives with the screen on or dark and the keys locked or
    /// not: what an app wants done with it. Asked before the key gate.
    #[cfg(feature = "key-rules")]
    fn key_rules(&mut self, _screen_on: bool, _locked: bool) -> crate::input::KeyRules {
        crate::input::KeyRules { dark_keys: false, volume_to_screen: true }
    }
    /// What plays, if anything (drives the mini-player).
    fn mini_player(&self) -> Option<MiniPlayer<'_>>;
    /// The **List roll-around** setting (Settings › Display, 05 §3): every
    /// list rolls round at its ends while this is true. Read once per key.
    fn list_roll_around(&self) -> bool {
        true
    }
    /// A key went down and was not dropped by the key gate: the system
    /// may click (05 §3: "every press may produce a key click … mixed into
    /// the audio output"; Settings › Sound › Key click).
    fn key_click(&mut self) {}
    /// A key was held past its hold threshold (and the key gate passed
    /// it): the system may sound the hold confirmation (Settings › Sound
    /// › Key click = Presses and holds, A11Y-2: with longer hold
    /// thresholds the hand needs to know when a hold registered).
    fn key_hold_click(&mut self) {}
    /// **Text size** (Settings › Accessibility, A11Y-2; 05 §7.14 "large
    /// text"): what lists, menus, dialogs, the strip and the screens that
    /// read [`Gfx::text`] draw in. Read at each draw.
    fn text_size(&self) -> TextSize {
        TextSize::Normal
    }
    /// **Animations** (Settings › Display, off in Battery saver; 05 §4
    /// "Motion"): false keeps marquees at rest. Read at each draw.
    fn animations(&self) -> bool {
        true
    }
    /// A transport key while the keys are locked or the screen is off, with
    /// Keys when locked = Volume and transport ([`Gate::Transport`]): it
    /// goes to playback, never to the screen.
    fn transport(&mut self, _k: Key, _p: KeyPhase) {}
    /// A computer records the microphone (M16). While this is true the
    /// status bar shows it, over a full screen a badge does, and the
    /// system sends nothing of it before [`Shell::mic_shown`] says so.
    fn mic_wanted(&self) -> bool {
        false
    }
    /// The time the screen saver shows (hours as the clock setting wants
    /// them, minutes); `None`: the saver stays dark.
    fn saver_clock(&self) -> Option<(u8, u8)> {
        None
    }
}

/// Where the screen saver's clock stands in minute `m` of the day (05
/// §6.3: a dim clock that moves every minute): the left edge and the
/// baseline of 28 px numerals `w` pixels wide, inside the panel.
#[must_use]
pub fn saver_spot(m: u16, w: i16) -> (i16, i16) {
    let m = i32::from(m);
    let room_x = (i32::from(SCREEN.w) - i32::from(w)).max(1);
    let x = (m * 37) % room_x;
    // Baselines 30 ..= 124: the digits stay on the panel.
    let y = 30 + (m * 53) % 95;
    (i16::try_from(x).unwrap_or(0), i16::try_from(y).unwrap_or(30))
}

/// Things only the caller can do, returned from event handling.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Requests {
    /// Turn the screen on (first key while off).
    pub wake: bool,
    /// Power tap: screen off and lock.
    pub screen_off: bool,
    /// Power held 1.5 s.
    pub power_menu: bool,
    /// Power held 4 s.
    pub power_off: bool,
    /// Locked key pressed: show the lock screen for 2 s.
    pub lock_notice: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StripKey {
    None,
    Blank,
    Hint(u32),
    Mini { hash: u32, playing: bool, progress: u16, scroll: i16 },
}

/// Ticks are delivered at this period while anything animates.
pub const TICK_MS: u32 = 33;
/// The UI looks at least this often.
pub const REST_MS: u32 = 1000;
/// After a key a player screen looks this often for [`KEY_MS`]: what the
/// key asked for (another track, a seek, a pause) comes from the audio task
/// a moment later, and nothing says so.
pub const AFTER_KEY_MS: u32 = 100;
pub const KEY_MS: u64 = 2000;

/// What the UI loop's rest depends on ([`rest_ms`]).
#[derive(Clone, Copy, Debug)]
pub struct Rest {
    pub screen_on: bool,
    /// Something animates ([`Shell::wants_ticks`]).
    pub ticks: bool,
    /// The screen shows the player's own clock ([`Shell::on_player`]).
    pub player: bool,
    /// Since the last key (ms).
    pub since_key: u64,
    /// While something plays: the place in the track (ms) and the speed in
    /// percent.
    pub playing: Option<(u32, u16)>,
}

/// How long the UI loop may rest (ms) when no event ends it sooner. Each
/// wake-up runs code paged from the NOR: 20 a second for a screen that did
/// not move held the clock at 288 MHz through every MP3, with the screen
/// off as well (2026-12-26).
#[must_use]
pub fn rest_ms(r: Rest) -> u32 {
    if !r.screen_on {
        return REST_MS;
    }
    if r.ticks {
        return TICK_MS;
    }
    if !r.player {
        return REST_MS;
    }
    if r.since_key < KEY_MS {
        return AFTER_KEY_MS;
    }
    // To the next second of the track, and a little over so that it has
    // begun.
    r.playing.map_or(REST_MS, |(pos, percent)| {
        ((1000 - pos % 1000) * 100 / u32::from(percent.max(1)) + 5).clamp(TICK_MS, REST_MS)
    })
}

pub struct Shell<T, S: ?Sized> {
    stack: NavStack,
    top: T,
    pub gate: KeyGate,
    ui: UiRequests,
    sheet: Option<MenuSheet>,
    dialog: Option<Dialog>,
    /// What the open dialog asks about ([`UiRequests::ask`]).
    asked: Option<Event>,
    toast: Option<Toast>,
    toast_drawn: bool,
    volume: Option<VolumeOverlay>,
    volume_drawn: bool,
    content_all: bool,
    status_drawn: Option<Status>,
    /// The microphone's icon is in the last frame.
    mic_drawn: bool,
    /// `mic_wanted` at the last [`Shell::mic_wakes`].
    mic_was: bool,
    strip_drawn: StripKey,
    /// The mini player's title.
    strip_title: Marquee,
    /// When a key last woke the screen; a key came while it was dark.
    woke: Instant,
    dark_key: bool,
    modal_fresh: bool,
    now: Instant,
    /// [`System::list_roll_around`], read at each key.
    roll: bool,
    /// [`System::key_rules`], asked at each key.
    #[cfg(feature = "key-rules")]
    volume_to_screen: bool,
    /// When the open menu or dialog opened: the screen under it is drawn
    /// as of that moment (a marquee or clock under the scrim stays still,
    /// so redrawing it there gives the same frame).
    underlay_at: Instant,
    /// The screen saver's clock as drawn (`None`: not on the panel).
    saver_drawn: Option<(u8, u8)>,
    /// The text size of the last draw (a change redraws everything).
    text: TextSize,
    /// The last volume step (level, max), for the screen reader (said
    /// also with the screen off, where no overlay shows).
    #[cfg(feature = "screen-reader")]
    volume_said: Option<(u8, u8)>,
    _svc: PhantomData<fn(&mut S)>,
}

impl<T: ScreenSet<S>, S: System + ?Sized> Shell<T, S> {
    /// Start at the home screen.
    pub fn new(svc: &mut S, now: Instant) -> Self {
        Self::with_root(svc, T::HOME, Arg(0), now)
    }

    /// Start with `root` as the only screen (boot logo, charging screen).
    /// `Nav::Home` later replaces it with `T::HOME`.
    pub fn with_root(svc: &mut S, root: ScreenId, arg: Arg, now: Instant) -> Self {
        let mut s = Self::unentered(svc, root, arg, now);
        s.enter_root(svc);
        s
    }

    /// [`Shell::with_root`] in two steps, for a caller that keeps the shell
    /// in a static: build it here (the root screen created and on the
    /// navigation stack, not entered), move it into place, then call
    /// [`Shell::enter_root`] on it there. Built and entered in one call,
    /// the whole shell is a temporary in the caller's frame while the root
    /// screen's `enter` runs below it (4.8 KB of the firmware's UI task,
    /// VER-10).
    pub fn unentered(svc: &mut S, root: ScreenId, arg: Arg, now: Instant) -> Self {
        let mut s = Shell {
            stack: NavStack::new(),
            top: T::create(root),
            gate: KeyGate::new(),
            ui: UiRequests::default(),
            sheet: None,
            dialog: None,
            asked: None,
            toast: None,
            toast_drawn: false,
            volume: None,
            volume_drawn: false,
            content_all: true,
            status_drawn: None,
            mic_drawn: false,
            mic_was: false,
            strip_drawn: StripKey::None,
            strip_title: Marquee::new(),
            woke: now,
            dark_key: false,
            modal_fresh: false,
            now,
            roll: svc.list_roll_around(),
            #[cfg(feature = "key-rules")]
            volume_to_screen: true,
            underlay_at: now,
            saver_drawn: None,
            text: svc.text_size(),
            #[cfg(feature = "screen-reader")]
            volume_said: None,
            _svc: PhantomData,
        };
        s.stack.push(NavEntry { id: root, arg, resume: Default::default() });
        s
    }

    /// Enter the root screen of a shell built with [`Shell::unentered`]
    /// (once, before any event).
    pub fn enter_root(&mut self, svc: &mut S) {
        let (now, arg) = (self.now, self.stack.top().map_or(Arg(0), |e| e.arg));
        let mut cx = Cx { svc, ui: &mut self.ui, now, roll: self.roll };
        self.top.enter(&mut cx, arg);
        self.apply_requests(svc, now);
    }

    /// The top screen.
    pub fn top(&self) -> &T {
        &self.top
    }

    pub fn top_mut(&mut self) -> &mut T {
        &mut self.top
    }

    #[must_use]
    pub fn top_name(&self) -> &'static str {
        self.top.name()
    }

    #[must_use]
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    /// Something is drawn over the screen (menu, dialog, toast, volume):
    /// pixels written into the frame buffer by a service would cover it.
    #[must_use]
    pub fn overlay_shown(&self) -> bool {
        self.sheet.is_some() || self.dialog.is_some() || self.toast.is_some() || self.volume.is_some()
    }

    #[must_use]
    pub fn menu_open(&self) -> bool {
        self.sheet.is_some()
    }

    /// The first panel row the open menu sheet covers.
    #[must_use]
    pub fn menu_top(&self) -> Option<i16> {
        self.sheet.as_ref().map(|s| SCREEN.h - s.height(self.text))
    }

    #[must_use]
    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    /// Redraw everything on the next `draw` (theme change, screen back on).
    pub fn invalidate(&mut self) {
        self.content_all = true;
        self.status_drawn = None;
        self.strip_drawn = StripKey::None;
        self.toast_drawn = false;
        self.volume_drawn = false;
        self.saver_drawn = None;
        if self.sheet.is_some() || self.dialog.is_some() {
            self.modal_fresh = true;
        }
    }

    /// The screen on top shows the player's own clock.
    #[must_use]
    pub fn on_player(&self) -> bool {
        self.top.wants().is_player
    }

    /// True while the caller should call [`Shell::tick`] every [`TICK_MS`].
    #[must_use]
    pub fn wants_ticks(&self, svc: &S) -> bool {
        self.top.wants().ticks
            || self.toast.is_some()
            || self.volume.is_some()
            || self.sheet.as_ref().is_some_and(MenuSheet::wants_ticks)
            || (self.strip_title.runs() && svc.mini_player().is_some())
    }

    /// A key event from the [`KeyMapper`](crate::input::KeyMapper).
    // Not inlined: inlined into the firmware's UI task loop it made that
    // task's poll frame 1,168 B, under the deepest path (Settings' events
    // down to the Authenticator's HMAC); out of line the frame is 520 B
    // (VER-13, `xtask stack`: margin 3,920 -> 4,568 B).
    #[inline(never)]
    pub fn key(&mut self, svc: &mut S, k: Key, p: KeyPhase, now: Instant) -> Requests {
        self.now = now;
        self.dark_key |= !self.gate.screen_on;
        self.roll = svc.list_roll_around();
        let mut req = Requests::default();
        #[cfg(feature = "key-rules")]
        {
            let r = svc.key_rules(self.gate.screen_on, self.gate.locked);
            self.gate.dark_keys = r.dark_keys;
            self.volume_to_screen = r.volume_to_screen;
        }
        let gate = self.gate.filter(k, p);
        if !matches!(gate, Gate::Drop) {
            match p {
                KeyPhase::Down => svc.key_click(),
                KeyPhase::Hold => svc.key_hold_click(),
                _ => {}
            }
        }
        match gate {
            Gate::Pass(k, p) => self.key_pass(svc, k, p, now, &mut req),
            Gate::Transport(k, p) => svc.transport(k, p),
            Gate::Wake => req.wake = true,
            Gate::LockNotice => {
                req.lock_notice = true;
                if let Some(id) = T::LOCK_SCREEN
                    && self.top.id() != id
                {
                    self.close_modal();
                    self.apply_nav(svc, Nav::Push(id, Arg(0)), now);
                    self.apply_requests(svc, now);
                }
            }
            Gate::Drop => {}
        }
        req
    }

    fn key_pass(&mut self, svc: &mut S, k: Key, p: KeyPhase, now: Instant, req: &mut Requests) {
        // A screen may take the volume keys (05 §7.18).
        #[cfg(all(feature = "volume-keys", not(feature = "key-rules")))]
        let to_screen = true;
        #[cfg(feature = "key-rules")]
        let to_screen = self.volume_to_screen;
        #[cfg(feature = "volume-keys")]
        if to_screen
            && matches!(k, Key::VolUp | Key::VolDown)
            && self.sheet.is_none()
            && self.dialog.is_none()
            && self.top.wants().volume_keys
        {
            self.deliver(svc, Event::Key(k, p), now);
            return;
        }
        // Volume works everywhere (05 §3).
        if matches!(k, Key::VolUp | Key::VolDown) {
            if matches!(p, KeyPhase::Down | KeyPhase::Repeat) {
                let (level, max) = svc.volume_step(if k == Key::VolUp { 1 } else { -1 });
                #[cfg(feature = "screen-reader")]
                {
                    self.volume_said = Some((level, max));
                }
                if self.gate.screen_on {
                    self.volume = Some(VolumeOverlay { level, max, until: now.add_ms(VOLUME_MS) });
                    self.volume_drawn = false;
                }
            }
            return;
        }
        if k == Key::Power {
            match p {
                KeyPhase::Up { held: false } => {
                    // Off with Power is dark, never the screen saver.
                    self.gate.saver = false;
                    req.screen_off = true;
                }
                KeyPhase::Hold => {
                    req.power_menu = true;
                    if let Some(id) = T::POWER_MENU
                        && self.top.id() != id
                    {
                        self.close_modal();
                        self.apply_nav(svc, Nav::Push(id, Arg(0)), now);
                        self.apply_requests(svc, now);
                    }
                }
                KeyPhase::Long => req.power_off = true,
                _ => {}
            }
            return;
        }
        let ev = Event::Key(k, p);
        if let Some(d) = self.dialog.as_mut() {
            if let DialogResult::Done(b) = d.handle(&ev) {
                let id = d.spec.id;
                let asked = self.asked.take();
                self.close_modal();
                match asked {
                    Some(ev) if b == 1 => {
                        self.ui.agreed = true;
                        self.deliver(svc, ev, now);
                        self.ui.agreed = false;
                    }
                    Some(_) => {}
                    None => self.deliver(svc, Event::Ui(UiEvent::Dialog { id, button: b }), now),
                }
            }
            return;
        }
        if self.sheet.is_some() {
            if ev.is_hold(Key::Back) {
                self.close_modal();
                self.apply_nav(svc, Nav::Home, now);
                return;
            }
            self.sheet_key(svc, &ev, now);
            return;
        }
        if ev.is_hold(Key::Back) {
            self.apply_nav(svc, Nav::Home, now);
            return;
        }
        if k == Key::Menu {
            match p {
                KeyPhase::Hold => {
                    if let Some(q) = T::QUICK_PANEL
                        && self.top.id() != q
                    {
                        self.apply_nav(svc, Nav::Push(q, Arg(0)), now);
                    }
                }
                // A screen that takes Menu itself gets every other phase.
                #[cfg(feature = "menu-key")]
                _ if self.top.wants().menu_key => self.deliver(svc, ev, now),
                KeyPhase::Up { held: false } => self.open_menu(svc, now),
                _ => {}
            }
            return;
        }
        self.deliver(svc, ev, now);
    }

    fn build_menu(&mut self, svc: &mut S, parent: Option<u16>, now: Instant) -> MenuBuilder {
        let mut b = MenuBuilder::new(parent);
        let cx = Cx { svc, ui: &mut self.ui, now, roll: self.roll };
        self.top.menu(&cx, &mut b);
        b
    }

    // Not inlined (PG-3): the menu's builder and sheet (temporaries of
    // hundreds of bytes) sat in `key`'s frame under every key's delivery
    // to the screen, the UI task's deepest path at opt-level "z".
    #[inline(never)]
    fn open_menu(&mut self, svc: &mut S, now: Instant) {
        let b = self.build_menu(svc, None, now);
        if b.is_empty() {
            return;
        }
        self.sheet = Some(MenuSheet::new(b, now));
        self.modal_fresh = true;
        self.underlay_at = now;
    }

    // Not inlined, as `open_menu` (PG-3).
    #[inline(never)]
    fn sheet_key(&mut self, svc: &mut S, ev: &Event, now: Instant) {
        let Some(sheet) = self.sheet.as_mut() else { return };
        match sheet.handle(ev, ListCx { now, roll: self.roll }) {
            SheetResult::None => {}
            SheetResult::Close => self.close_modal(),
            SheetResult::Level(parent) => {
                self.rebuild_sheet(svc, parent, false, now);
                self.modal_fresh = true;
            }
            SheetResult::Pick { id, value, close } => {
                let parent = sheet.parent();
                if close {
                    self.close_modal();
                }
                self.deliver(svc, Event::Ui(UiEvent::Menu { id, value }), now);
                if !close && self.sheet.is_some() {
                    self.rebuild_sheet(svc, parent, true, now);
                }
            }
        }
    }

    /// The open sheet's items built again, in a frame of their own (PG-3):
    /// the builder (hundreds of bytes) was in `sheet_key`'s frame under the
    /// pick's delivery to the screen.
    #[inline(never)]
    fn rebuild_sheet(&mut self, svc: &mut S, parent: Option<u16>, keep: bool, now: Instant) {
        let b = self.build_menu(svc, parent, now);
        if let Some(s) = self.sheet.as_mut() {
            s.rebuild(b, keep, now);
        }
    }

    fn close_modal(&mut self) {
        self.sheet = None;
        if self.dialog.take().is_some() {
            // A tall one covered the status bar.
            self.status_drawn = None;
        }
        self.modal_fresh = false;
        self.content_all = true;
        self.strip_drawn = StripKey::None;
        self.toast_drawn = false;
        self.volume_drawn = false;
    }

    /// A non-key event (service, data). Ticks go through [`Shell::tick`].
    pub fn event(&mut self, svc: &mut S, ev: Event, now: Instant) -> Requests {
        self.now = now;
        // App-wide reactions first (low battery, USB host, card removed).
        self.global_reactions(svc, &ev, now);
        // The volume changed behind the bar that shows it (a computer
        // answering the sound card's volume key, UAC-4).
        if let Event::Service(crate::event::ServiceEvent::Volume(level)) = ev
            && let Some(v) = &mut self.volume
        {
            v.level = level;
            self.volume_drawn = false;
        }
        self.deliver(svc, ev, now);
        Requests::default()
    }

    /// [`Shell::event`]'s app-wide reactions, in a frame of their own
    /// (PG-3): inlined at opt-level "z", their temporaries (416 B) sat in
    /// `event`'s frame under the screen's handler, the UI task's deepest
    /// path (an Authenticator key: its vault read and ChaCha20).
    #[inline(never)]
    fn global_reactions(&mut self, svc: &mut S, ev: &Event, now: Instant) {
        let nav = {
            let mut cx = Cx { svc: &mut *svc, ui: &mut self.ui, now, roll: self.roll };
            T::global(&mut cx, ev)
        };
        if nav != Nav::Stay {
            self.close_modal();
            self.apply_nav(svc, nav, now);
            self.apply_requests(svc, now);
        }
    }

    /// A line over the strip for `ms` milliseconds that no screen asked for
    /// (the firmware's own, e.g. a measurement run's).
    pub fn notice(&mut self, svc: &mut S, text: &str, ms: u16, now: Instant) {
        self.ui.toast_for(text, ms);
        self.apply_requests(svc, now);
    }

    /// Timers: overlay expiry, marquee, and `Event::Tick` for screens that
    /// asked for it.
    pub fn tick(&mut self, svc: &mut S, now: Instant) -> Requests {
        self.now = now;
        if self.toast.is_some_and(|t| now >= t.until) {
            self.drop_toast();
            if self.sheet.is_some() || self.dialog.is_some() {
                self.modal_fresh = true;
            }
        }
        if self.volume.is_some_and(|v| now >= v.until) {
            self.volume = None;
            self.content_all = true;
            if self.sheet.is_some() || self.dialog.is_some() {
                self.modal_fresh = true;
            }
        }
        if self.top.wants().ticks {
            self.deliver(svc, Event::Tick(now), now);
        }
        Requests::default()
    }

    fn deliver(&mut self, svc: &mut S, ev: Event, now: Instant) {
        let nav = {
            let mut cx = Cx { svc: &mut *svc, ui: &mut self.ui, now, roll: self.roll };
            self.top.event(&mut cx, &ev)
        };
        if self.ui.dialog.is_some() {
            self.asked = core::mem::take(&mut self.ui.ask).then_some(ev);
        }
        // The screen under an open menu or dialog may show what this event
        // changed (a toggle picked in a menu that stays open, rows that
        // arrived): it is drawn again, with the scrim and the menu (F-UI-5).
        // Not at each tick: clocks and marquees stand still there.
        if !matches!(ev, Event::Tick(_)) && (self.sheet.is_some() || self.dialog.is_some()) {
            self.modal_fresh = true;
        }
        self.apply_nav(svc, nav, now);
        self.apply_requests(svc, now);
    }

    /// The toast goes, and what is under it is drawn again.
    fn drop_toast(&mut self) {
        if let Some(t) = self.toast.take() {
            self.strip_drawn = StripKey::None;
            // Screens that own the strip area must repaint under the toast.
            let w = self.top.wants();
            if t.two || w.strip == StripUse::Content || w.full_screen {
                self.content_all = true;
            }
        }
    }

    fn apply_requests(&mut self, _svc: &mut S, now: Instant) {
        if let Some(t) = self.ui.toast.take() {
            let mut toast = Toast::new(t, now);
            if let Some(ms) = self.ui.toast_ms.take() {
                toast.until = now.add_ms(u64::from(ms));
            }
            // One line after two: the content under the first is needed.
            self.content_all |= self.toast.is_some_and(|t| t.two);
            self.toast = Some(toast);
            self.toast_drawn = false;
        }
        if core::mem::take(&mut self.ui.invalidate) {
            self.invalidate();
        }
        if let Some(d) = self.ui.dialog.take() {
            self.sheet = None;
            // A toast from before would lie over the buttons.
            self.drop_toast();
            if self.dialog.replace(Dialog::new(d)).is_some() {
                self.status_drawn = None;
            }
            self.modal_fresh = true;
            self.underlay_at = now;
        }
        if core::mem::take(&mut self.ui.redraw) {
            self.content_all = true;
            // Asked for at a tick too (a slideshow's next picture).
            self.modal_fresh |= self.sheet.is_some() || self.dialog.is_some();
        }
    }

    /// The new screen is built in [`Self::replace_top`]'s frame: built here,
    /// the temporary (the size of the largest screen) stayed in this frame
    /// under the new screen's `enter` (VER-10).
    fn rebuild(&mut self, svc: &mut S, e: NavEntry, restore: bool, now: Instant) {
        self.replace_top(e.id);
        let mut cx = Cx { svc, ui: &mut self.ui, now, roll: self.roll };
        self.top.enter(&mut cx, e.arg);
        // Round again on the new screen, or not there at all (Now Playing).
        self.strip_title = Marquee::new();
        if restore {
            self.top.restore(&mut cx, &e.resume);
        }
        self.content_all = true;
        self.strip_drawn = StripKey::None;
        self.status_drawn = None;
        self.sheet = None;
        self.dialog = None;
        self.modal_fresh = false;
        // Asked on being entered: OK is what it would have done.
        self.asked =
            core::mem::take(&mut self.ui.ask).then_some(Event::Key(Key::Ok, KeyPhase::Up { held: false }));
    }

    #[inline(never)]
    fn replace_top(&mut self, id: ScreenId) {
        self.top = T::create(id);
    }

    fn apply_nav(&mut self, svc: &mut S, nav: Nav, now: Instant) {
        match nav {
            Nav::Stay => {}
            Nav::Push(id, arg) => {
                let saved = self.top.save();
                if let Some(t) = self.stack.top_mut() {
                    t.resume = saved;
                }
                let e = NavEntry { id, arg, resume: Default::default() };
                self.stack.push(e);
                self.rebuild(svc, e, false, now);
            }
            Nav::Replace(id, arg) => {
                let e = NavEntry { id, arg, resume: Default::default() };
                if let Some(t) = self.stack.top_mut() {
                    *t = e;
                }
                self.rebuild(svc, e, false, now);
            }
            Nav::Pop => {
                if self.stack.len() > 1 {
                    self.stack.pop();
                    if let Some(e) = self.stack.top().copied() {
                        self.rebuild(svc, e, true, now);
                    }
                }
            }
            Nav::PopTo(id) => {
                let mut popped = false;
                while self.stack.len() > 1 && self.stack.top().is_some_and(|e| e.id != id) {
                    self.stack.pop();
                    popped = true;
                }
                if popped && let Some(e) = self.stack.top().copied() {
                    self.rebuild(svc, e, true, now);
                }
            }
            Nav::Home => {
                if self.stack.len() == 1 && self.top.id() == T::HOME {
                    return;
                }
                self.stack.clear();
                let e = NavEntry { id: T::HOME, arg: Arg(0), resume: Default::default() };
                self.stack.push(e);
                self.rebuild(svc, e, false, now);
            }
        }
    }

    /// Jump to a screen as if `Nav` had been returned (tests, resume at boot).
    pub fn navigate(&mut self, svc: &mut S, nav: Nav, now: Instant) {
        self.apply_nav(svc, nav, now);
        self.apply_requests(svc, now);
    }

    /// Bring the frame buffer up to date. Only changed regions are drawn and
    /// marked dirty in `g`.
    pub fn draw(&mut self, svc: &mut S, g: &mut Gfx<'_>) {
        if !self.gate.screen_on && self.gate.saver {
            self.mic_drawn = false;
            self.draw_saver(svc, g);
            return;
        }
        if self.saver_drawn.take().is_some() {
            self.invalidate();
        }
        g.motion = svc.animations();
        let text = svc.text_size();
        if text != self.text {
            self.text = text;
            self.invalidate();
        }
        g.text = text;
        let now = self.now;
        if core::mem::take(&mut self.dark_key) {
            self.woke = now;
        }
        g.woke = self.woke;
        let wants = self.top.wants();
        let modal = self.sheet.is_some() || self.dialog.is_some();
        g.still = modal;
        let full = wants.full_screen;
        let content = if full {
            SCREEN
        } else if wants.strip == StripUse::Content {
            Rect::from_edges(0, CONTENT.y, CONTENT.w, SCREEN.h)
        } else {
            CONTENT
        };

        let mic = svc.mic_wanted();
        if full && self.mic_drawn && !mic {
            // What is under the badge comes back.
            self.invalidate();
        }
        if !full {
            let status = Status { mic, ..svc.status() };
            if self.status_drawn != Some(status) {
                g.with_area(STATUS_BAR, |g| draw_status_bar(g, &status, wants.title));
                self.status_drawn = Some(status);
                // A tall dialog covers the bar: it goes on top again.
                self.modal_fresh |= self.dialog.is_some();
            }
        } else {
            self.status_drawn = None;
        }

        let underlay_changed = !modal || self.modal_fresh;
        if underlay_changed {
            // Under a fresh scrim everything is redrawn: the previous scrim
            // and sheet must not show through (and must not be dimmed twice).
            let dirty = if self.content_all || self.modal_fresh { Dirty::All } else { Dirty::Changed };
            if self.modal_fresh {
                self.strip_drawn = StripKey::None;
            }
            let top = &mut self.top;
            let at = if modal { self.underlay_at } else { now };
            let cx = Cx { svc: &mut *svc, ui: &mut self.ui, now: at, roll: self.roll };
            g.with_area(content, |g| {
                if dirty == Dirty::All {
                    g.clear(Role::Bg);
                }
                top.draw(&cx, g, dirty);
            });
            self.content_all = false;
            if !full && wants.strip != StripUse::Content {
                self.draw_strip(svc, g, wants.strip, wants.is_player, now);
            }
            if dirty == Dirty::All {
                // A full redraw may have covered the overlays.
                self.volume_drawn = false;
                self.toast_drawn = false;
            }
        }

        if self.modal_fresh {
            let scrim = g.c(Role::Bg);
            let dark = g.pal.is_dark();
            let r = Rect::from_edges(0, if full { 0 } else { CONTENT.y }, SCREEN.w, SCREEN.h);
            g.dim(r, if dark { scrim } else { 0 }, if dark { 150 } else { 110 });
            if let Some(s) = self.sheet.as_mut() {
                s.invalidate();
            }
            if let Some(d) = self.dialog.as_mut() {
                d.invalidate();
            }
            self.modal_fresh = false;
            self.toast_drawn = false;
            self.volume_drawn = false;
        }
        g.still = false;
        if let Some(s) = self.sheet.as_mut() {
            s.draw(g, now);
        }
        if let Some(d) = self.dialog.as_mut() {
            d.draw(g);
        }
        // So may a partial one, or a menu or dialog redrawn under a shown
        // overlay (a focus moving under the volume overlay): draw the
        // overlay on top again (VER-4 finding F-UI-2).
        if self.toast.is_some_and(|t| g.drew_into(t.rect().inset(-2, -1))) {
            self.toast_drawn = false;
        }
        if let Some(t) = &mut self.toast
            && !self.toast_drawn
        {
            t.draw(g);
            self.toast_drawn = true;
        }
        // Asked after the toast: one of two lines reaches under the volume.
        if g.drew_into(VolumeOverlay::rect()) {
            self.volume_drawn = false;
        }
        if let Some(v) = &self.volume
            && !self.volume_drawn
        {
            v.draw(g);
            self.volume_drawn = true;
        }
        if full && mic {
            // Each time: a screen, or a picture decoded into the frame
            // buffer, may have covered it.
            draw_mic_badge(g);
        }
        self.mic_drawn = mic;
    }

    /// The last frame shows that the microphone is recorded, and the panel
    /// shows the frame.
    #[must_use]
    pub const fn mic_shown(&self) -> bool {
        self.mic_drawn && self.gate.screen_on
    }

    /// A computer began to record the microphone since the last call: the
    /// screen comes on for it (the keys stay as they were). True if it did.
    pub fn mic_wakes(&mut self, svc: &S) -> bool {
        let now = svc.mic_wanted();
        let was = core::mem::replace(&mut self.mic_was, now);
        let wakes = now && !was && !self.gate.screen_on;
        if wakes {
            self.gate.screen_on = true;
            self.invalidate();
        }
        wakes
    }

    /// The screen saver (05 §6.3): the clock in dim large numerals on the
    /// background, at a place that moves every minute; redrawn only when
    /// the minute changes.
    fn draw_saver(&mut self, svc: &S, g: &mut Gfx<'_>) {
        let clock = svc.saver_clock();
        let shown = clock.unwrap_or((0xFF, 0xFF));
        if self.saver_drawn == Some(shown) {
            return;
        }
        // Dark in every theme (a light theme's text colour is its darkest).
        let (bg, dim) = if g.pal.is_dark() {
            (Role::Bg, g.c(Role::TextDim))
        } else {
            (Role::Text, g.pal.mix(Role::Text, Role::Bg, 130))
        };
        g.clear(bg);
        if let Some((h, m)) = clock {
            let mut s = crate::text::StrBuf::<8>::new();
            s.push_u32(u32::from(h));
            s.push(':');
            s.push_u32_padded(u32::from(m), 2);
            let w = g.measure(s.as_str(), crate::font::FontId::Num28);
            let (x, y) = saver_spot(u16::from(h) * 60 + u16::from(m), w);
            g.text(x, y, s.as_str(), crate::font::FontId::Num28, dim);
        }
        self.saver_drawn = Some(shown);
    }

    fn draw_strip(&mut self, svc: &S, g: &mut Gfx<'_>, use_: StripUse, is_player: bool, now: Instant) {
        let mini = if is_player { None } else { svc.mini_player() };
        let key = match (&mini, use_) {
            (Some(m), _) => {
                let h = text_id(m.title);
                let over = mini_player_overflow(g, m.title);
                let scroll = self.strip_title.show(g, h, over, now);
                StripKey::Mini { hash: h, playing: m.playing, progress: m.progress, scroll }
            }
            (None, StripUse::Hint(h)) => StripKey::Hint(text_id(h)),
            _ => StripKey::Blank,
        };
        if !matches!(key, StripKey::Mini { .. }) {
            self.strip_title.rest();
        }
        if key == self.strip_drawn {
            return;
        }
        g.with_area(STRIP, |g| match (&mini, key) {
            (Some(m), StripKey::Mini { scroll, .. }) => draw_mini_player(g, m, scroll),
            (None, StripKey::Hint(_)) => {
                if let StripUse::Hint(h) = use_ {
                    draw_hint(g, h);
                }
            }
            _ => draw_blank_strip(g),
        });
        self.strip_drawn = key;
        if self.toast.is_some() {
            self.toast_drawn = false;
        }
    }

    /// The screen id at the top.
    #[must_use]
    pub fn top_id(&self) -> ScreenId {
        self.top.id()
    }

    /// What the screen reader says now (A11Y-1): the open dialog or menu
    /// sheet (with the screen's title under it), else the top screen's own
    /// description ([`Screen::describe`](crate::nav::Screen::describe));
    /// the toast shown and the last volume step.
    #[cfg(feature = "screen-reader")]
    pub fn describe(&mut self, svc: &mut S, d: &mut crate::a11y::Desc) {
        d.clear();
        {
            let cx = Cx { svc: &mut *svc, ui: &mut self.ui, now: self.now, roll: self.roll };
            self.top.describe(&cx, d);
        }
        d.screen = self.top.id().0;
        d.depth = u8::try_from(self.stack.len()).unwrap_or(u8::MAX);
        if self.dialog.is_some() || self.sheet.is_some() {
            let mut o = crate::a11y::Desc::new();
            if let Some(dl) = &self.dialog {
                dl.describe(&mut o);
            } else if let Some(sh) = &self.sheet {
                sh.describe(&mut o);
            }
            o.under = d.title;
            o.screen = d.screen;
            o.depth = d.depth;
            *d = o;
        }
        if let Some(t) = &self.toast {
            d.toast.push_str(t.text.as_str());
            d.toast_at = t.until.0;
        }
        d.volume = self.volume_said;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::{AFTER_KEY_MS, REST_MS, Rest, TICK_MS, rest_ms, saver_spot};

    /// 2026-12-26, on the player: with Now Playing open the UI loop woke 16
    /// to 20 times a second whatever it showed, the screen off or on: 2,600
    /// line loads a second and 288 MHz for an MP3 that takes 96 on Home.
    #[test]
    fn regress_now_playing_woke_the_ui_twenty_times_a_second() {
        let still = Rest {
            screen_on: true,
            ticks: false,
            player: true,
            since_key: 60_000,
            playing: Some((61_250, 100)),
        };
        // Once a second, just after the clock's next second.
        assert_eq!(rest_ms(still), 755);
        assert_eq!(rest_ms(Rest { playing: Some((61_000, 100)), ..still }), REST_MS);
        assert_eq!(rest_ms(Rest { playing: Some((61_999, 100)), ..still }), TICK_MS);
        // At 2x the track's seconds are half as long, at 0.5x twice.
        assert_eq!(rest_ms(Rest { playing: Some((61_000, 200)), ..still }), 505);
        assert_eq!(rest_ms(Rest { playing: Some((61_000, 50)), ..still }), REST_MS);
        assert_eq!(rest_ms(Rest { playing: None, ..still }), REST_MS);
        // A key's effect shows at once; what moves, moves.
        assert_eq!(rest_ms(Rest { since_key: 300, ..still }), AFTER_KEY_MS);
        assert_eq!(rest_ms(Rest { ticks: true, ..still }), TICK_MS);
        assert_eq!(rest_ms(Rest { player: false, since_key: 0, ..still }), REST_MS);
        // Nobody sees an animation on a dark screen.
        for (ticks, since_key) in [(true, 60_000), (false, 0), (true, 0)] {
            assert_eq!(rest_ms(Rest { screen_on: false, ticks, since_key, ..still }), REST_MS);
        }
    }

    /// The screen saver's clock moves every minute and its 28 px numerals
    /// (up to "12:59", 70 px wide) stay on the panel all day.
    #[test]
    fn saver_spot_moves_and_stays_on_the_panel() {
        let mut spots = std::collections::BTreeSet::new();
        for m in 0..1440u16 {
            let (x, y) = saver_spot(m, 70);
            assert!((0..=58).contains(&x) && (30..=124).contains(&y), "{m}: {x},{y}");
            spots.insert((x, y));
            if m > 0 {
                assert_ne!(saver_spot(m - 1, 70), (x, y), "{m}");
            }
        }
        assert!(spots.len() > 500, "{}", spots.len());
    }
}
