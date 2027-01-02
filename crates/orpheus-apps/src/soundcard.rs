//! The USB sound card's service, settings and helpers (06 §2.7, 05 §6.5,
//! M16; feature `sound-card`). The class, its arithmetic and the shared
//! controls are `orpheus_usb::uac`; the screen is
//! `screens::soundcard`.
//!
//! The service owns the [`Controls`], which the computer sets by class
//! requests. While the card is offered, the player's volume keys go to
//! the computer as media keys (`PlaybackService::volume_step`), whatever
//! the screen shows or whether it is on; the computer changes its volume
//! and sets the card's, so both show the same
//! (`ServiceEvent::Volume` when it did). A computer that ignores the keys
//! leaves the volume alone: Up and Down on the sound card's screen change
//! the player's own ([`volume_step`]).
//!
//! The Bluetooth module takes its audio behind the headphone amplifier
//! (01 §9, U-BT-2): the jack and a connected headset always play the same
//! and neither can be muted alone, so the screen shows the route and
//! offers no choice of it.
//!
//! # Settings
//!
//! Five, packed into the word `0x1480` (the sound card › Menu): what the
//! computer's input is, its channels, the USB Audio version, the monitor,
//! and whether the notice about the headphone jack was read.

use orpheus_ui::event::{Key, KeyPhase};
use orpheus_ui::text::StrBuf;
use orpheus_usb::uac::{CAPTURE_RANGE, Card, Controls, PLAY_RANGE, Version};

pub use orpheus_usb::uac::keys::Key as MediaKey;

use crate::services::SettingsService;
use crate::settings::{Choice, Setting, SettingId, Unit, c, r, t};
use crate::strings::Str;

/// Settings of the sound card.
pub mod id {
    use super::SettingId;
    /// The computer's input: 0 the microphone, 1 the FM radio, 2 what is
    /// played (the computer's own sound, for tests and recording it), 3
    /// none (the computer sees an output only).
    pub const SOURCE: SettingId = SettingId(0x1401);
    /// The input's channels: 0 mono, 1 stereo (the microphone on both).
    pub const CHANNELS: SettingId = SettingId(0x1402);
    /// USB Audio 2.0 (0) or 1.0 (1, older computers).
    pub const VERSION: SettingId = SettingId(0x1403);
    /// The microphone in the headphones.
    pub const MONITOR: SettingId = SettingId(0x1404);
    /// The notice about the headphone jack was read.
    pub const NOTICE_READ: SettingId = SettingId(0x1405);
    /// The word they are packed into.
    pub const WORD: SettingId = SettingId(0x1480);
}

pub const SOURCES: &[Choice] = &[
    Choice::S(Str::Microphone),
    Choice::S(Str::FmRadio),
    Choice::S(Str::CardLoopback),
    Choice::S(Str::CardNoInput),
];
pub const CHANNELS: &[Choice] = &[Choice::S(Str::Mono), Choice::S(Str::Stereo)];
pub const VERSIONS: &[Choice] = &[Choice::Lit("2.0"), Choice::Lit("1.0")];

/// The settings, then their word (every default is 0).
pub const SETTINGS: [Setting; 6] = [
    c(0x1401, Str::RecSource, SOURCES, 0).packed(0x1480, 0, 2),
    c(0x1402, Str::Channels, CHANNELS, 0).packed(0x1480, 2, 1),
    c(0x1403, Str::CardVersion, VERSIONS, 0).packed(0x1480, 3, 1),
    t(0x1404, Str::Monitor, 0).packed(0x1480, 4, 1),
    t(0x1405, Str::CardNoticeRead, 0).packed(0x1480, 5, 1),
    r(0x1480, Str::UsbAudio, i16::MIN, i16::MAX, 1, Unit::None, 0),
];

/// Where the computer's input comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Source {
    #[default]
    Microphone,
    Radio,
    Loopback,
    /// No input: the microphone is refused, whatever the computer does.
    Off,
}

/// The card's options from the settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Options {
    pub source: Source,
    pub stereo: bool,
    pub version: Version,
    pub monitor: bool,
}

pub fn options<S: SettingsService + ?Sized>(s: &S) -> Options {
    Options {
        source: match s.setting(id::SOURCE) {
            1 => Source::Radio,
            2 => Source::Loopback,
            3 => Source::Off,
            _ => Source::Microphone,
        },
        stereo: s.setting(id::CHANNELS) != 0,
        version: if s.setting(id::VERSION) == 0 { Version::Uac2 } else { Version::Uac1 },
        // The microphone only: the radio is heard anyway, and what is
        // played cannot be added to itself.
        monitor: s.setting(id::MONITOR) != 0 && s.setting(id::SOURCE) == 0,
    }
}

impl Options {
    /// The card a computer is shown: both directions (hosts pick; a
    /// direction nobody opens costs no bandwidth), or an output alone.
    #[must_use]
    pub const fn card(&self) -> Card {
        Card::duplex(
            self.version,
            match self.source {
                Source::Off => 0,
                _ if self.stereo => 2,
                _ => 1,
            },
        )
    }

    /// The computer would hear the microphone with its recording `open`
    /// and the input not muted: the player has to show it
    /// (`System::mic_wanted`).
    #[must_use]
    pub const fn mic(&self, open: bool, mute: bool) -> bool {
        open && !mute && matches!(self.source, Source::Microphone)
    }

    /// Changing from `old` to these needs the computer to enumerate the
    /// card again (other descriptors).
    #[must_use]
    pub fn reconnects(&self, old: &Options) -> bool {
        self.card() != old.card()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Phase {
    /// The card is not offered.
    #[default]
    Off,
    /// Offered; no computer has set it up.
    Waiting,
    /// Set up, no stream open.
    Ready,
    /// The computer plays or records.
    Active,
    /// The computer sleeps.
    Asleep,
    /// The player could not offer the card (its code or its memory was not
    /// to be had); not on.
    Failed,
}

impl Phase {
    /// The card is offered to a computer.
    #[must_use]
    pub const fn is_on(self) -> bool {
        !matches!(self, Phase::Off | Phase::Failed)
    }
}

/// An open stream's format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    pub rate: u32,
    pub bits: u8,
}

/// A direction's level in dBFS (−60 = silence).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Meter {
    pub bar: [i8; 2],
    pub hold: [i8; 2],
    pub clip: bool,
}

impl Default for Meter {
    fn default() -> Self {
        Meter { bar: [-60; 2], hold: [-60; 2], clip: false }
    }
}

/// What the screen shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Info {
    pub phase: Phase,
    /// The open streams.
    pub play: Option<Format>,
    pub capture: Option<Format>,
    pub controls: Controls,
    pub out: Meter,
    pub input: Meter,
    /// Gaps in the sound since the card was started, both directions.
    pub gaps: u32,
}

impl Default for Info {
    fn default() -> Self {
        Info {
            phase: Phase::Off,
            play: None,
            capture: None,
            controls: Controls::DEFAULT,
            out: Meter::default(),
            input: Meter::default(),
            gaps: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request {
    /// Offer the card. What has the output or the microphone ends (music,
    /// the radio unless it is the source, the Recorder, the Jack tools) or
    /// waits (a book being read); 06 §2.7 has the whole table.
    Start,
    /// Take it away; the computer sees it unplugged.
    Stop,
    /// A media key for the computer.
    Key(MediaKey),
    /// The player's own volume, in steps ([`volume_step`]).
    Volume(i8),
    /// The input gain, dB (one of [`GAINS`]).
    Gain(i8),
    /// Mute the player's own output.
    MuteOutput(bool),
    MuteInput(bool),
    /// The settings changed ([`options`]): apply them, reconnecting where
    /// they need it.
    Apply,
}

/// The sound card, part of [`crate::services::Services`].
pub trait SoundCardService {
    fn sound_card(&self) -> Info;
    fn sound_card_request(&mut self, r: Request);
}

/// OK, Next and Prev while the keys are locked or the screen is off, as
/// `services::locked_transport`: the computer's while the card is offered.
/// True if it was.
pub fn locked_key<S: SoundCardService + ?Sized>(s: &mut S, k: Key, p: KeyPhase) -> bool {
    if !s.sound_card().phase.is_on() {
        return false;
    }
    let k = match k {
        Key::Ok => MediaKey::PlayPause,
        Key::Next => MediaKey::Next,
        Key::Prev => MediaKey::Previous,
        _ => return false,
    };
    if p == (KeyPhase::Up { held: false }) {
        s.sound_card_request(Request::Key(k));
    }
    true
}

/// Playback volume steps shown by the volume bar: 2 dB each from −60 dB.
pub const VOLUME_STEPS: u8 = 30;

/// Where the volume stands, `(level, max)`, for the volume bar.
#[must_use]
pub fn volume_level(c: &Controls) -> (u8, u8) {
    let v = i32::from(c.play.volume) - i32::from(PLAY_RANGE.min);
    let level = ((v + 256) / 512).clamp(0, i32::from(VOLUME_STEPS));
    (if c.play.mute { 0 } else { level as u8 }, VOLUME_STEPS)
}

/// The player's own volume a step of 2 dB up or down, unmuting on the way
/// up; as [`volume_level`].
pub fn volume_step(c: &mut Controls, delta: i8) -> (u8, u8) {
    const STEP: i32 = 512;
    let min = i32::from(PLAY_RANGE.min);
    // From where the computer left it to the next whole step.
    let level = (i32::from(c.play.volume) - min + STEP / 2) / STEP + i32::from(delta);
    let level = level.clamp(0, i32::from(VOLUME_STEPS));
    if delta > 0 {
        c.play.mute = false;
    }
    c.play.volume = PLAY_RANGE.snap((min + level * STEP) as i16);
    volume_level(c)
}

/// The input gains the menu offers, dB from the microphone's default.
pub const GAINS: [i8; 5] = [-18, -12, -6, 0, 6];
/// [`GAINS`] as the menu shows them.
pub const GAIN_LABELS: [&str; 5] = ["−18 dB", "−12 dB", "−6 dB", "0 dB", "+6 dB"];

/// Set the input gain to `db`.
pub fn set_gain(c: &mut Controls, db: i8) {
    c.capture.volume = CAPTURE_RANGE.snap(i16::from(db) * 256);
}

/// "−12 dB" of a value in 1/256 dB, to the nearest whole dB.
pub fn push_db<const N: usize>(v: i16, plus: bool, out: &mut StrBuf<N>) {
    let db = (i32::from(v) + if v < 0 { -128 } else { 128 }) / 256;
    if db < 0 {
        out.push('−');
    } else if plus && db > 0 {
        out.push('+');
    }
    out.push_u32(db.unsigned_abs());
    out.push_str(" dB");
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::settings::{SettingsCache, all, def};

    struct S(SettingsCache);
    impl SettingsService for S {
        fn setting(&self, id: SettingId) -> i16 {
            self.0.get(id)
        }
        fn set_setting(&mut self, id: SettingId, v: i16) {
            self.0.set(id, v);
        }
        fn factory_reset(&mut self) {}
    }

    /// Every setting is in the table, packed without overlaps, valid by
    /// default and in the effects manifest (VER-13); one store key.
    #[test]
    fn settings_table() {
        let manifest = include_str!("../../../tests/settings/effects.toml");
        let mut used = 0u16;
        for s in &SETTINGS {
            assert!(def(s.id).is_some_and(|d| d.id == s.id), "{:#06x}", s.id.0);
            assert_eq!(s.validate(s.default), s.default);
            let key = std::format!("id = \"0x{:04X}\"", s.id.0);
            assert!(manifest.contains(&key), "{key} missing from tests/settings/effects.toml");
            if let Some((w, shift, bits)) = s.pack {
                assert_eq!(w, id::WORD);
                let mask = ((1u16 << bits) - 1) << shift;
                assert_eq!(used & mask, 0, "{:#06x} overlaps", s.id.0);
                used |= mask;
            }
        }
        assert_eq!(all().filter(|s| (s.id.0 >> 8) == 0x14 && s.stored()).count(), 1);
    }

    #[test]
    fn options_follow_the_settings() {
        let mut s = S(SettingsCache::new());
        let d = options(&s);
        assert_eq!(d, Options::default());
        s.set_setting(id::MONITOR, 1);
        assert!(options(&s).monitor && !options(&s).reconnects(&d));
        s.set_setting(id::SOURCE, 2);
        let o = options(&s);
        assert!(o.source == Source::Loopback && !o.monitor, "only the microphone is monitored");
        assert!(!o.reconnects(&d));
        s.set_setting(id::CHANNELS, 1);
        assert!(options(&s).reconnects(&d));
        s.set_setting(id::CHANNELS, 0);
        s.set_setting(id::VERSION, 1);
        assert!(options(&s).reconnects(&d));
        assert_eq!(options(&s).card().version, Version::Uac1);
        assert_eq!(d.card().capture, 1);
    }

    /// The volume keys reach both ends in whole steps from any value the
    /// computer may have set, and up unmutes.
    #[test]
    fn volume_keys() {
        for start in [i16::MIN, PLAY_RANGE.min, -9000, -960, -100, 0] {
            let mut c = Controls::DEFAULT;
            c.play.volume = PLAY_RANGE.snap(start);
            let mut last = c.play.volume;
            for _ in 0..VOLUME_STEPS {
                volume_step(&mut c, 1);
                assert!(c.play.volume >= last);
                last = c.play.volume;
            }
            assert_eq!(volume_step(&mut c, 1), (VOLUME_STEPS, VOLUME_STEPS));
            assert_eq!(c.play.volume, 0);
            for _ in 0..VOLUME_STEPS {
                volume_step(&mut c, -1);
            }
            assert_eq!((volume_step(&mut c, -1).0, c.play.volume), (0, PLAY_RANGE.min));
        }
        let mut c = Controls::DEFAULT;
        c.play.mute = true;
        assert_eq!(volume_step(&mut c, -1).0, 0);
        assert!(c.play.mute);
        assert!(volume_step(&mut c, 1).0 > 0 && !c.play.mute);
    }

    #[test]
    fn gains_and_decibels() {
        let text = |v, plus| {
            let mut b = StrBuf::<16>::new();
            push_db(v, plus, &mut b);
            std::string::String::from(b.as_str())
        };
        // Every gain of the menu reads as itself on the ADC's steps.
        for (db, t) in GAINS.into_iter().zip(GAIN_LABELS) {
            let mut c = Controls::DEFAULT;
            set_gain(&mut c, db);
            assert_eq!(text(c.capture.volume, true), t);
        }
        assert_eq!(text(-12 * 256, false), "−12 dB");
        assert_eq!(text(270, true), "+1 dB");
        assert_eq!(text(0, true), "0 dB");
        assert_eq!(text(-100, true), "0 dB");
    }
}
