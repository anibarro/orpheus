//! The presenter remote (UI-6b, 05 §7.12, 06 §4.3.1; feature `remote`):
//! its service, state and settings. The reports, actions and profiles are
//! `orpheus-hid`; the screens are `screens::remote`.
//!
//! It is a Bluetooth remote (D-10), so a row of the Bluetooth app opens
//! it. The module takes no keys from the player yet (BT-3), so the way
//! that works is the cable: a USB keyboard and consumer control with the
//! module's own report format.
//!
//! # What keeps keys off a computer
//!
//! Every key goes through [`press`], which sends only while all of this
//! holds ([`may_send`]):
//!
//! * the user chose Connect ([`Request::Connect`]) and a computer has set
//!   the remote up ([`Link::Live`]);
//! * the Present screen is the one shown, not a menu's choice, the lock
//!   screen or another app ([`on_enter`]);
//! * the keys are not locked, and the screen is lit or a show runs
//!   ([`key_rules`]).
//!
//! A key is a tap that releases itself (`orpheus_hid::keys`); leaving
//! Present throws away what waits. The owner of the link releases what is
//! down before it gives the computer to something else.
//!
//! # Settings
//!
//! The program, the timer and the screen in the word `0x1580`; the keys of
//! the Custom profile in `0x1581`–`0x1583`.

pub use orpheus_hid::remote::{Action, Button, CUSTOM_DEFAULT, CUSTOM_KEYS, Profile};
use orpheus_hid::{Layout, combo::Report};
use orpheus_ui::event::Instant;
use orpheus_ui::input::{KeyRules, Timeouts};
use orpheus_ui::nav::ScreenId;

use crate::services::SettingsService;
use crate::settings::{self, Choice, Setting, SettingId, Unit, c, r};
use crate::strings::Str;

/// Settings of the remote.
pub mod id {
    use super::SettingId;
    /// The program on the computer (`Profile`).
    pub const PROFILE: SettingId = SettingId(0x1501);
    /// 0 counts up, 1 counts down.
    pub const TIMER: SettingId = SettingId(0x1502);
    /// How long the countdown is.
    pub const LENGTH: SettingId = SettingId(0x1503);
    /// How long before the end the countdown turns amber.
    pub const WARNING: SettingId = SettingId(0x1504);
    /// The screen while a show runs: 0 stays on, 1 goes dark as usual (the
    /// keys keep working).
    pub const SCREEN: SettingId = SettingId(0x1505);
    /// The Custom profile's keys, `CUSTOM_KEYS` of them.
    pub const KEY_0: SettingId = SettingId(0x1510);
    pub const WORD: SettingId = SettingId(0x1580);
}

/// The countdown's lengths and warnings, in minutes.
pub const LENGTHS: [u16; 8] = [5, 10, 15, 20, 30, 45, 60, 90];
pub const WARNINGS: [u16; 4] = [1, 2, 5, 10];

const PROFILES: &[Choice] = &[
    Choice::Lit("PowerPoint"),
    Choice::Lit("PowerPoint, Mac"),
    Choice::Lit("Keynote"),
    Choice::Lit("Google Slides"),
    Choice::Lit("Slides, Mac"),
    Choice::Lit("Impress"),
    Choice::S(Str::RemBrowser),
    Choice::S(Str::RemGeneric),
    Choice::S(Str::RemMedia),
    Choice::S(Str::RemCustom),
];
const TIMERS: &[Choice] = &[Choice::S(Str::RemUp), Choice::S(Str::RemDown)];
const LENGTH_CHOICES: &[Choice] = &mins(LENGTHS);
const WARNING_CHOICES: &[Choice] = &mins(WARNINGS);
const SCREENS: &[Choice] = &[Choice::S(Str::RemStaysOn), Choice::S(Str::RemGoesDark)];
const ACTIONS: &[Choice] = &{
    let mut out = [Choice::Lit(""); Action::ALL.len()];
    let mut i = 0;
    while i < out.len() {
        out[i] = Choice::Lit(Action::ALL[i].label());
        i += 1;
    }
    out
};

const fn mins<const N: usize>(m: [u16; N]) -> [Choice; N] {
    let mut out = [Choice::Mins(0); N];
    let mut i = 0;
    while i < N {
        out[i] = Choice::Mins(m[i]);
        i += 1;
    }
    out
}

/// A word whose default holds the defaults of the fields packed into it.
const fn word(id: u16, default: i16) -> Setting {
    r(id, Str::Remote, i16::MIN, i16::MAX, 1, Unit::None, default)
}

/// Custom key `n`: three to a word, five bits each.
const fn key(n: u16, label: Str) -> Setting {
    c(0x1510 + n, label, ACTIONS, CUSTOM_DEFAULT[n as usize] as i16).packed(
        0x1581 + n / 3,
        (n % 3 * 5) as u8,
        5,
    )
}

/// The word of the custom keys from `n` on.
const fn keys_word(n: usize) -> i16 {
    let (mut v, mut i) = (0, 0);
    while i < 3 && n + i < CUSTOM_KEYS {
        v |= (CUSTOM_DEFAULT[n + i] as i16) << (i * 5);
        i += 1;
    }
    v
}

/// Words among [`SETTINGS`].
pub const STORED_SETTINGS: usize = 4;

pub const SETTINGS: [Setting; 17] = [
    c(0x1501, Str::RemProgram, PROFILES, 0).packed(0x1580, 0, 4),
    c(0x1502, Str::RemTimer, TIMERS, 0).packed(0x1580, 4, 1),
    c(0x1503, Str::RemLength, LENGTH_CHOICES, 3).packed(0x1580, 5, 3),
    c(0x1504, Str::RemWarning, WARNING_CHOICES, 2).packed(0x1580, 8, 2),
    c(0x1505, Str::RemScreen, SCREENS, 0).packed(0x1580, 10, 1),
    key(0, Str::RemKeyNext),
    key(1, Str::RemKeyPrev),
    key(2, Str::RemKeyOk),
    key(3, Str::RemKeyOkHeld),
    key(4, Str::RemKeyUp),
    key(5, Str::RemKeyDown),
    key(6, Str::RemKeyVolUp),
    key(7, Str::RemKeyVolDown),
    word(0x1580, 3 << 5 | 2 << 8),
    word(0x1581, keys_word(0)),
    word(0x1582, keys_word(3)),
    word(0x1583, keys_word(6)),
];

/// The way to the computer.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Link {
    /// Not connected: nothing is offered to a computer.
    #[default]
    Off,
    /// Offered over the cable; no computer has set it up (no cable, a
    /// charger, or it is about to).
    Waiting,
    /// A computer takes keys.
    Live,
    /// The computer sleeps.
    Asleep,
    /// Something else on the player has the cable now.
    Taken,
}

impl Link {
    /// The player presents itself as a remote.
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Link::Waiting | Link::Live | Link::Asleep)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request {
    /// Be a remote over the cable. The sound card ends for it.
    Connect,
    /// Release every key, then leave the computer.
    Disconnect,
    /// Press and release.
    Tap(Report),
    /// Forget what waits; release what is down.
    Release,
}

/// The remote's part of [`crate::services::Services`].
pub trait RemoteService {
    fn remote(&self) -> &Remote;
    fn remote_mut(&mut self) -> &mut Remote;
    fn remote_link(&self) -> Link;
    /// False if it cannot be done: [`Request::Connect`] while a computer
    /// has the card or a disk image (it would lose the drive).
    fn remote_request(&mut self, r: Request) -> bool;
}

/// Black or white instead of the slide, as far as the remote knows: the
/// program toggles it, and other hands may be at the computer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Blank {
    Black,
    White,
}

/// What the remote knows of the show. It outlives the screens: a menu's
/// choice or the lock screen comes and goes while the show runs.
#[derive(Clone, Copy, Debug)]
pub struct Remote {
    /// Present is the screen shown.
    front: bool,
    /// The app is open (Present may be under a menu's choice).
    open: bool,
    lit: bool,
    locked: bool,
    running: bool,
    /// A show ended: OK goes on from the slide shown.
    ended: bool,
    blank: Option<Blank>,
    slide: u16,
    /// Counted before `since`, ms.
    counted: u32,
    since: Option<Instant>,
}

impl Default for Remote {
    fn default() -> Self {
        Self::new()
    }
}

impl Remote {
    #[must_use]
    pub const fn new() -> Remote {
        Remote {
            front: false,
            open: false,
            lit: true,
            locked: false,
            running: false,
            ended: false,
            blank: None,
            slide: 1,
            counted: 0,
            since: None,
        }
    }

    #[must_use]
    pub const fn running(&self) -> bool {
        self.running
    }

    #[must_use]
    pub const fn blank(&self) -> Option<Blank> {
        self.blank
    }

    #[must_use]
    pub const fn slide(&self) -> u16 {
        self.slide
    }

    /// The timer, in whole seconds.
    #[must_use]
    pub fn seconds(&self, now: Instant) -> u32 {
        let run = self.since.map_or(0, |t| now.since(t));
        u32::try_from((u64::from(self.counted) + run) / 1000).unwrap_or(u32::MAX)
    }

    /// A show begins (`true`) or ends.
    pub fn show(&mut self, on: bool, now: Instant) {
        if self.running == on {
            return;
        }
        self.running = on;
        self.blank = None;
        if on {
            self.since = Some(now);
        } else {
            self.ended = true;
            if let Some(t) = self.since.take() {
                self.counted = self.counted.saturating_add(u32::try_from(now.since(t)).unwrap_or(u32::MAX));
            }
        }
    }

    /// The timer at 0, the first slide; the next show starts from its
    /// beginning. A running show goes on.
    pub fn reset(&mut self, now: Instant) {
        self.counted = 0;
        self.since = self.running.then_some(now);
        self.slide = 1;
        self.ended = false;
    }
}

fn num<S: SettingsService + ?Sized>(s: &S, k: SettingId) -> usize {
    usize::try_from(s.setting(k)).unwrap_or(0)
}

pub fn profile<S: SettingsService + ?Sized>(s: &S) -> Profile {
    Profile::from_index(num(s, id::PROFILE) as u8)
}

/// The setting of the Custom profile's key `n`.
#[must_use]
pub const fn key_id(n: usize) -> SettingId {
    SettingId(id::KEY_0.0 + n as u16)
}

/// What the profile in use does with `b`.
pub fn action<S: SettingsService + ?Sized>(s: &S, b: Button) -> Action {
    let p = profile(s);
    let mut custom = CUSTOM_DEFAULT;
    if p == Profile::Custom {
        custom[b.custom()] = Action::from_index(num(s, key_id(b.custom())) as u8);
    }
    p.action(b, &custom)
}

/// The computer's keyboard layout (Settings › USB).
fn layout<S: SettingsService + ?Sized>(s: &S) -> Layout {
    Layout::ALL[num(s, settings::id::KBD_LAYOUT).min(Layout::ALL.len() - 1)]
}

/// How the timer stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Normal,
    /// The countdown is within its warning time.
    Amber,
    /// It is over; the seconds shown count what it is over by.
    Red,
}

/// The timer as shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Clock {
    pub seconds: u32,
    pub level: Level,
    /// How much of the countdown is left, in thousandths.
    pub left: Option<u16>,
}

pub fn clock<S: SettingsService + RemoteService + ?Sized>(s: &S, now: Instant) -> Clock {
    let t = s.remote().seconds(now);
    if s.setting(id::TIMER) == 0 {
        return Clock { seconds: t, level: Level::Normal, left: None };
    }
    let all = u32::from(LENGTHS[num(s, id::LENGTH).min(LENGTHS.len() - 1)]) * 60;
    let warn = u32::from(WARNINGS[num(s, id::WARNING).min(WARNINGS.len() - 1)]) * 60;
    if t >= all {
        return Clock { seconds: t - all, level: Level::Red, left: Some(0) };
    }
    let left = all - t;
    // A warning as long as the countdown would be there from the start.
    let level = if left <= warn && warn < all { Level::Amber } else { Level::Normal };
    Clock { seconds: left, level, left: Some((left * 1000 / all) as u16) }
}

/// The backlight flashes: for three seconds when a running countdown
/// reaches its warning time, and when it reaches zero.
pub fn flash<S: SettingsService + RemoteService + ?Sized>(s: &S, now: Instant) -> bool {
    let r = s.remote();
    if !r.running || !r.front {
        return false;
    }
    let before = Instant(now.0.saturating_sub(3000));
    let (a, b) = (clock(s, now).level, clock(s, before).level);
    // Three seconds ago the show may not have run: `seconds` is 0 then.
    a != b
}

/// A key pressed on Present may go to the computer.
pub fn may_send<S: RemoteService + ?Sized>(s: &S) -> bool {
    let r = s.remote();
    r.front && !r.locked && (r.lit || r.running) && s.remote_link() == Link::Live
}

/// The owner of the shell passes `System::key_rules` on.
pub fn key_rules<S: SettingsService + RemoteService + ?Sized>(
    s: &mut S,
    screen_on: bool,
    locked: bool,
) -> KeyRules {
    let r = s.remote_mut();
    (r.lit, r.locked) = (screen_on, locked);
    let send = may_send(s);
    let r = s.remote();
    KeyRules { dark_keys: r.front && r.running && send, volume_to_screen: !r.front || send }
}

/// The screen timers while a show runs: the screen stays on, or goes dark
/// without locking the keys ([`id::SCREEN`]). The Power key locks as ever.
pub fn timeouts<S: SettingsService + RemoteService + ?Sized>(s: &S, t: Timeouts) -> Timeouts {
    let r = s.remote();
    if !r.running || !r.front {
        t
    } else if s.setting(id::SCREEN) == 0 {
        t.keep_on(true)
    } else {
        Timeouts { lock_ms: None, ..t }
    }
}

/// Send `a` if it may be sent.
fn send<S: SettingsService + RemoteService + ?Sized>(s: &mut S, a: Action) -> bool {
    if !may_send(s) {
        return false;
    }
    match a.report(layout(s)) {
        Some(r) => s.remote_request(Request::Tap(r)),
        None => true,
    }
}

/// `b` on Present: its key goes to the computer and the show's state
/// follows. False: nothing was sent.
pub fn press<S: SettingsService + RemoteService + ?Sized>(s: &mut S, b: Button, now: Instant) -> bool {
    let p = profile(s);
    let r = *s.remote();
    // One key starts the show; which, depends on whether one ended.
    let b = if b == Button::Start && r.ended { Button::Resume } else { b };
    let starts = matches!(b, Button::Start | Button::Resume);
    if starts && r.running && p != Profile::Custom {
        // It runs. F11 would end it.
        return false;
    }
    if b == Button::End && !r.running && p == Profile::Browser {
        // F11 again would start it.
        return false;
    }
    if !send(s, action(s, b)) {
        return false;
    }
    let r = s.remote_mut();
    match b {
        Button::Next | Button::Previous if p.has_show() => {
            r.blank = None;
            r.slide = if b == Button::Next { r.slide.saturating_add(1) } else { r.slide.max(2) - 1 };
        }
        Button::Start | Button::Resume if p.has_show() => r.show(true, now),
        Button::End => r.show(false, now),
        Button::Up | Button::Down if p.blanks() => {
            let to = if b == Button::Up { Blank::White } else { Blank::Black };
            r.blank = if r.blank == Some(to) { None } else { Some(to) };
        }
        _ => {}
    }
    true
}

/// A screen opened. Only Present sends keys; leaving it throws away what
/// waits. The connection outlasts the app (until Disconnect), but only to
/// a computer that has it: the next one the cable meets is asked about
/// first.
pub fn on_enter<S: RemoteService + ?Sized>(s: &mut S, screen: ScreenId) {
    use crate::screens::{
        ALERT, CHOICE, LOCK, NOTICE, POWER_MENU, QUICK_PANEL, REMOTE, REMOTE_KEYS, REMOTE_PRESENT,
    };
    let r = s.remote_mut();
    let was = core::mem::replace(&mut r.front, screen == REMOTE_PRESENT);
    let front = r.front;
    r.open = match screen {
        REMOTE | REMOTE_KEYS | REMOTE_PRESENT => true,
        ALERT | CHOICE | LOCK | NOTICE | POWER_MENU | QUICK_PANEL => r.open,
        _ => false,
    };
    if was && !front {
        s.remote_request(Request::Release);
    }
    link_changed(s);
}

/// The link changed (`other::REMOTE`), wherever the user is.
pub fn link_changed<S: RemoteService + ?Sized>(s: &mut S) {
    if s.remote_link() == Link::Waiting && !s.remote().open {
        s.remote_request(Request::Disconnect);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::settings::{SettingsCache, all, def};

    /// Every setting is in the table, packed without overlaps, valid by
    /// default and in the effects manifest (VER-13); four store keys, whose
    /// defaults hold those of their fields.
    #[test]
    fn settings_table() {
        let manifest = include_str!("../../../tests/settings/effects.toml");
        let cache = SettingsCache::new();
        let mut used = std::collections::BTreeMap::<u16, u16>::new();
        for s in &SETTINGS {
            assert!(def(s.id).is_some_and(|d| d.id == s.id), "{:#06x}", s.id.0);
            assert_eq!(s.validate(s.default), s.default);
            assert_eq!(cache.get(s.id), s.default, "{:#06x}", s.id.0);
            let key = std::format!("id = \"0x{:04X}\"", s.id.0);
            assert!(manifest.contains(&key), "{key} missing from tests/settings/effects.toml");
            if let Some((w, shift, bits)) = s.pack {
                assert!(def(w).is_some_and(Setting::stored));
                let mask = (((1u32 << bits) - 1) << shift) as u16;
                let u = used.entry(w.0).or_default();
                assert_eq!(*u & mask, 0, "{:#06x} overlaps", s.id.0);
                *u |= mask;
            }
        }
        assert_eq!(all().filter(|s| (s.id.0 >> 8) == 0x15 && s.stored()).count(), STORED_SETTINGS);
        assert_eq!((PROFILES.len(), ACTIONS.len()), (Profile::ALL.len(), 32));
        assert_eq!(key_id(CUSTOM_KEYS - 1), SettingId(0x1517));
    }

    /// The timer: it runs with the show, keeps its time between shows, and
    /// a reset during a show starts it over.
    #[test]
    fn the_show() {
        let s = |n: u64| Instant(n * 1000);
        let mut r = Remote::new();
        r.show(true, s(10));
        r.show(true, s(20));
        assert_eq!(r.seconds(s(25)), 15, "started once");
        r.show(false, s(30));
        assert_eq!(r.seconds(s(99)), 20);
        r.show(true, s(100));
        assert_eq!(r.seconds(s(105)), 25);
        r.reset(s(110));
        assert!(r.running() && r.seconds(s(112)) == 2);
        r.show(false, s(112));
        r.reset(s(113));
        assert_eq!(r.seconds(s(120)), 0);
    }
}
