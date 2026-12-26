//! Jack tools: the signal generator's and the peripheral control's
//! service, settings and helpers (05 §7.17, §7.19; WPs JACK-0, JACK-1,
//! JACK-3; feature `jack`). The signals, the limits, the profiles and the
//! timed sequences are `orpheus-jack`; the screens are `screens::jack`.
//!
//! The service owns an [`orpheus_jack::Engine`] and renders it into the
//! output while it has a [`Mode`], whatever the screen shows or whether
//! it is on; the screens read a copy of its state ([`JackState`]) and
//! send requests. While the mode is on, music is stopped, the radio and
//! Bluetooth audio are off, the output runs at the fixed DAC and amplifier
//! codes music uses at the highest volume step, and volume, equaliser,
//! ReplayGain and key click do not touch the signal. Everything that ends
//! the mode ends it in silence.
//!
//! # Settings
//!
//! The generator's parameters are settings (each with its entry in
//! `tests/settings/effects.toml`), so it comes back as it was left. They
//! take eleven stored words: the four frequencies and seven packed ones.

pub use orpheus_jack as core;
use orpheus_jack::control::Doing;
use orpheus_jack::generator::{Channels, Config, MAX_IMPULSE_CHZ, MIN_CHZ, Sweep, Tone, Wave, max_chz};
use orpheus_jack::keyed::Code;
use orpheus_jack::limits::{Limits, Refused};
use orpheus_jack::note::{self, nearest};
use orpheus_jack::preset::BuiltIn;
use orpheus_jack::profile::{MAX_CONTROLS, Profile, ProfileError, Wrong};
use orpheus_jack::rig::Progress;
use orpheus_jack::{End, Mode};
use orpheus_ui::text::StrBuf;

use crate::services::{DirId, FileRef, SettingsService};
use crate::settings::{Choice, Setting, SettingId, Unit, c, r, t};
use crate::strings::Str;

/// Segments of the longest keyed code the service takes.
pub const CODE_SEGMENTS: usize = 640;
/// The rate profiles and codes run at.
pub const RATE: u32 = 48_000;
/// The folder of the profiles.
pub const PROFILE_DIR: &str = "/Peripherals";
/// The user's presets.
pub const PRESET_DIR: &str = "/.orpheus/jack";
pub const PRESET_FILE: &str = "/.orpheus/jack/presets.bin";

/// The presets into [`PRESET_FILE`]: the old file or the new one after a
/// power cut or an error (`orpheus_fs::Volume::save`). True: written.
pub async fn save_presets<D: orpheus_fs::BlockDevice>(
    vol: &mut orpheus_fs::Volume<'_, D>,
    slots: &orpheus_jack::preset::Slots,
) -> bool {
    vol.save(PRESET_FILE, &orpheus_jack::preset::write(slots)).await.is_ok()
}

/// What the screens ask for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum JackRequest {
    /// Start the generator, or change it while it runs.
    Generate(Config),
    /// Stop the generator with its ramp.
    Stop,
    /// Read and open a profile (`JackState::open` follows).
    Open(FileRef),
    /// Use control `i` of the open profile.
    Press(u8),
    /// Set slider `i`.
    Set(u8, i16),
    /// Every control off, the profile stays open.
    AllOff,
    /// Take the output for keyed codes ([`JackService::jack_code`]) and
    /// keep it, silent between them, until [`JackRequest::Close`].
    Keep,
    /// Silence, the mode ends, the profile is closed.
    Close,
    /// Keep a configuration as the user's preset `i` (`None`: remove it).
    SavePreset(u8, Option<Config>),
}

/// The open profile.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Opened {
    #[default]
    No,
    /// The card is being read.
    Reading,
    Yes,
    /// The file could not be read.
    Unreadable,
    /// The file has a mistake.
    Wrong(ProfileError),
    /// Something else took the output: closed, silent.
    Interrupted,
}

/// The engine as the screens see it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JackState {
    pub mode: Mode,
    /// A signal is going out.
    pub sounding: bool,
    /// The output is kept for keyed codes ([`JackRequest::Keep`]; set by
    /// the service).
    pub kept: bool,
    /// Why it went silent last.
    pub end: End,
    pub elapsed_s: u32,
    pub opened: Opened,
    /// Bit `i`: control `i` is on.
    pub on: u16,
    pub values: [i16; MAX_CONTROLS],
    /// Left and right.
    pub doing: [Doing; 2],
    pub progress: Option<Progress>,
}

impl JackState {
    pub const OFF: JackState = JackState {
        mode: Mode::Off,
        sounding: false,
        kept: false,
        end: End::Stopped,
        elapsed_s: 0,
        opened: Opened::No,
        on: 0,
        values: [0; MAX_CONTROLS],
        doing: [Doing::Off; 2],
        progress: None,
    };

    /// The state of `e`; `opened` is the service's.
    #[must_use]
    pub fn of<const N: usize>(e: &orpheus_jack::Engine<N>, opened: Opened) -> JackState {
        let mut s = JackState {
            mode: e.mode(),
            sounding: e.sounding(),
            end: e.end(),
            elapsed_s: e.elapsed_ms() / 1000,
            opened,
            ..JackState::OFF
        };
        if s.mode == Mode::Rig {
            for (i, v) in s.values.iter_mut().enumerate() {
                *v = e.rig.value(i);
                s.on |= u16::from(e.rig.is_on(i)) << i;
            }
            s.doing = [e.rig.doing(0), e.rig.doing(1)];
            s.progress = e.rig.progress();
        }
        s
    }

    #[must_use]
    pub fn is_on(&self, i: usize) -> bool {
        i < MAX_CONTROLS && self.on & (1 << i) != 0
    }
}

impl Default for JackState {
    fn default() -> Self {
        JackState::OFF
    }
}

/// The service (part of `Services` with the feature).
pub trait JackService {
    fn jack(&self) -> JackState;
    /// The open profile (its names and controls), if one is open.
    fn jack_profile(&self, f: &mut dyn FnMut(&Profile));
    /// The user's presets.
    fn jack_preset(&self, i: usize) -> Option<Config>;
    /// Whether the last [`JackRequest::SavePreset`] is on the card; `None`:
    /// it is being written (a `services::other::JACK` event follows).
    fn jack_saved(&self) -> Option<bool>;
    fn jack_request(&mut self, r: JackRequest);
    /// Send a keyed carrier (the IR remote); `held`: until
    /// [`JackService::jack_release`]. False: the output is not the jack's
    /// yet (the player is stopping the music); nothing was sent, a
    /// `services::other::JACK` event comes when it is. The output stays
    /// the jack's until [`JackRequest::Close`].
    fn jack_code(&mut self, code: &Code<CODE_SEGMENTS>, held: bool) -> bool;
    fn jack_release(&mut self);
    /// The card's `/Peripherals`, if it has one.
    fn jack_dir(&mut self) -> Option<DirId>;
}

/// The settings' ids. Each reads and writes under its own key; the packed
/// ones are kept in the words `0x1280..=0x1286`.
pub mod id {
    use crate::settings::SettingId;
    pub const WAVE: SettingId = SettingId(0x1201);
    /// Whole hertz; [`FINE`] adds hundredths.
    pub const FREQ: SettingId = SettingId(0x1202);
    pub const FINE: SettingId = SettingId(0x1203);
    /// Half dBs below full scale.
    pub const LEVEL: SettingId = SettingId(0x1204);
    pub const CHANNELS: SettingId = SettingId(0x1205);
    pub const RIGHT_WAVE: SettingId = SettingId(0x1206);
    pub const RIGHT_FREQ: SettingId = SettingId(0x1207);
    pub const RIGHT_FINE: SettingId = SettingId(0x1208);
    pub const RIGHT_LEVEL: SettingId = SettingId(0x1209);
    pub const PHASE: SettingId = SettingId(0x120A);
    pub const INVERT: SettingId = SettingId(0x120B);
    pub const DUTY: SettingId = SettingId(0x120C);
    pub const FROM: SettingId = SettingId(0x120D);
    pub const TO: SettingId = SettingId(0x120E);
    pub const SECS: SettingId = SettingId(0x120F);
    pub const LOG: SettingId = SettingId(0x1210);
    pub const REPEAT: SettingId = SettingId(0x1211);
    pub const STEPS: SettingId = SettingId(0x1212);
    pub const LINES: SettingId = SettingId(0x1213);
    pub const BURST_ON: SettingId = SettingId(0x1214);
    pub const BURST_OFF: SettingId = SettingId(0x1215);
    pub const RATE: SettingId = SettingId(0x1216);
    pub const HARD: SettingId = SettingId(0x1217);
    pub const TIMER: SettingId = SettingId(0x1218);
    pub const A4: SettingId = SettingId(0x1219);
    /// What Up and Down change the frequency by.
    pub const STEP: SettingId = SettingId(0x121A);
    /// The level above which starting asks first.
    pub const ASK: SettingId = SettingId(0x121B);
    /// Line level: the volume limit does not apply.
    pub const LINE_LEVEL: SettingId = SettingId(0x121C);
    /// The note about USB and the jack was shown (not offered in a menu).
    pub const NOTED: SettingId = SettingId(0x121D);
}

/// Units of the generator's settings ([`Unit::Jack`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JackUnit {
    Hz,
    /// 1/100 Hz.
    Hundredths,
    /// Half dBs below full scale.
    HalfDb,
    Degrees,
    Percent,
    Seconds,
    /// Periods.
    Periods,
}

const fn hz(id: u16, label: Str, default: i16) -> Setting {
    r(id, label, 1, 21_599, 1, Unit::Jack(JackUnit::Hz), default)
}

const WAVES: &[Choice] = &[
    Choice::S(Str::JackSine),
    Choice::S(Str::JackSquare),
    Choice::S(Str::JackTriangle),
    Choice::S(Str::JackSaw),
    Choice::S(Str::JackPulse),
    Choice::S(Str::JackWhite),
    Choice::S(Str::JackPink),
    Choice::S(Str::JackSweepWave),
    Choice::S(Str::JackStepsWave),
    Choice::S(Str::JackMulti),
    Choice::S(Str::JackImpulse),
    Choice::S(Str::JackSilence),
];
const CHANNELS: &[Choice] = &[
    Choice::S(Str::JackBoth),
    Choice::S(Str::JackLeft),
    Choice::S(Str::JackRight),
    Choice::S(Str::JackSeparate),
];
const RATES: &[Choice] = &[Choice::Lit("48 kHz"), Choice::Lit("44.1 kHz")];
/// The timer's seconds by the setting's value.
pub const TIMERS: [u16; 10] = [0, 5, 10, 30, 60, 120, 300, 600, 1800, 3600];
const TIMER_CHOICES: &[Choice] = &[
    Choice::S(Str::Off),
    Choice::Secs(5),
    Choice::Secs(10),
    Choice::Secs(30),
    Choice::Mins(1),
    Choice::Mins(2),
    Choice::Mins(5),
    Choice::Mins(10),
    Choice::Mins(30),
    Choice::Mins(60),
];
const STEP_CHOICES: &[Choice] = &[
    Choice::Lit("0.01 Hz"),
    Choice::Lit("0.1 Hz"),
    Choice::Lit("1 Hz"),
    Choice::Lit("10 Hz"),
    Choice::Lit("100 Hz"),
    Choice::Lit("1 kHz"),
    Choice::S(Str::JackNote),
    Choice::S(Str::JackThird),
];
/// The levels above which starting asks, 1/10 dBFS.
pub const ASKS: [i16; 4] = [-300, -200, -120, -60];
const ASK_CHOICES: &[Choice] =
    &[Choice::Lit("−30 dBFS"), Choice::Lit("−20 dBFS"), Choice::Lit("−12 dBFS"), Choice::Lit("−6 dBFS")];

/// Lowest level offered, half dBs below full scale.
pub const LEVEL_MAX: i16 = 120;
/// The longest burst's periods.
const BURST: i16 = 31;

/// A word whose default holds the defaults of the fields packed into it.
const fn word(id: u16, default: u16) -> Setting {
    r(id, Str::AppJackTools, i16::MIN, i16::MAX, 1, Unit::None, default as i16)
}

/// The settings: the signal, the right channel, sweeps and tones, the
/// output ([`PAGES`]), the note, then the words.
pub const SETTINGS: [Setting; 36] = [
    // Signal.
    c(0x1201, Str::JackWave, WAVES, 0).packed(0x1280, 0, 4),
    hz(0x1202, Str::JackFreq, 1000),
    r(0x1203, Str::JackFine, 0, 99, 1, Unit::Jack(JackUnit::Hundredths), 0).packed(0x1280, 4, 7),
    r(0x1204, Str::Level, 0, LEVEL_MAX, 1, Unit::Jack(JackUnit::HalfDb), 40).packed(0x1281, 0, 7),
    c(0x1205, Str::JackChannels, CHANNELS, 0).packed(0x1280, 11, 2),
    r(0x120C, Str::JackDuty, 1, 99, 1, Unit::Jack(JackUnit::Percent), 25).packed(0x1283, 9, 7),
    c(0x121A, Str::JackStep, STEP_CHOICES, 3).packed(0x1286, 4, 3),
    r(0x1219, Str::JackA4, 400, 480, 1, Unit::Jack(JackUnit::Hz), 440).packed(0x1285, 0, 9),
    // Right channel.
    c(0x1206, Str::JackWave, WAVES, 0).packed(0x1282, 0, 4),
    hz(0x1207, Str::JackFreq, 1000),
    r(0x1208, Str::JackFine, 0, 99, 1, Unit::Jack(JackUnit::Hundredths), 0).packed(0x1282, 4, 7),
    r(0x1209, Str::Level, 0, LEVEL_MAX, 1, Unit::Jack(JackUnit::HalfDb), 40).packed(0x1281, 7, 7),
    r(0x120A, Str::JackPhase, 0, 359, 1, Unit::Jack(JackUnit::Degrees), 0).packed(0x1283, 0, 9),
    t(0x120B, Str::JackInvert, 0).packed(0x1281, 14, 1),
    // Sweeps, steps, multi-tones, bursts.
    hz(0x120D, Str::JackFrom, 20),
    hz(0x120E, Str::JackTo, 20_000),
    r(0x120F, Str::JackSecs, 1, 120, 1, Unit::Jack(JackUnit::Seconds), 10).packed(0x1284, 0, 7),
    t(0x1210, Str::JackLog, 1).packed(0x1280, 13, 1),
    t(0x1211, Str::JackRepeat, 1).packed(0x1280, 14, 1),
    r(0x1212, Str::JackSteps, 2, 31, 1, Unit::None, 10).packed(0x1282, 11, 5),
    r(0x1213, Str::JackLines, 2, 8, 1, Unit::None, 4).packed(0x1284, 7, 4),
    r(0x1214, Str::JackBurstOn, 0, BURST, 1, Unit::Jack(JackUnit::Periods), 0).packed(0x1284, 11, 5),
    r(0x1215, Str::JackBurstOff, 1, BURST, 1, Unit::Jack(JackUnit::Periods), 10).packed(0x1285, 9, 5),
    // Output.
    c(0x1218, Str::JackTimer, TIMER_CHOICES, 0).packed(0x1286, 0, 4),
    c(0x1216, Str::JackRate, RATES, 0).packed(0x1280, 15, 1),
    t(0x1217, Str::JackHard, 0).packed(0x1281, 15, 1),
    c(0x121B, Str::JackAsk, ASK_CHOICES, 2).packed(0x1285, 14, 2),
    t(0x121C, Str::JackLineLevel, 0).packed(0x1286, 7, 1),
    // Not offered.
    t(0x121D, Str::JackGroundQ, 0).packed(0x1286, 8, 1),
    word(0x1280, 1 << 13 | 1 << 14),
    word(0x1281, 40 | 40 << 7),
    word(0x1282, 10 << 11),
    word(0x1283, 25 << 9),
    word(0x1284, 10 | 4 << 7),
    word(0x1285, 440 | 10 << 9 | 2 << 14),
    word(0x1286, 3 << 4),
];

/// Stored items of [`SETTINGS`]: four frequencies and seven words.
pub const STORED_SETTINGS: usize = 11;

/// The settings' pages: title, first and one past the last of
/// [`SETTINGS`].
pub const PAGES: [(Str, usize, usize); 4] = [
    (Str::JackSignal, 0, 8),
    (Str::JackRightPage, 8, 14),
    (Str::JackSweepPage, 14, 23),
    (Str::JackOutput, 23, 28),
];

/// The settings page `p` shows.
#[must_use]
pub fn page(p: usize) -> &'static [Setting] {
    PAGES.get(p).and_then(|(_, a, b)| SETTINGS.get(*a..*b)).unwrap_or(&[])
}

/// A value of [`Unit::Jack`].
pub fn push_unit<const N: usize>(b: &mut StrBuf<N>, v: i16, u: JackUnit) {
    let n = u32::from(v.unsigned_abs());
    match u {
        JackUnit::Hz => {
            b.push_u32(n);
            b.push_str(" Hz");
        }
        JackUnit::Hundredths => {
            b.push_str("+0.");
            b.push_u32_padded(n, 2);
            b.push_str(" Hz");
        }
        JackUnit::HalfDb => push_level(b, -5 * v.clamp(0, 200)),
        JackUnit::Degrees => {
            b.push_u32(n);
            b.push('°');
        }
        JackUnit::Percent => {
            b.push_u32(n);
            b.push_str(" %");
        }
        JackUnit::Seconds => {
            b.push_u32(n);
            b.push_str(" s");
        }
        JackUnit::Periods => {
            b.push_u32(n);
        }
    }
}

/// "−20.0 dBFS".
pub fn push_level<const N: usize>(b: &mut StrBuf<N>, db10: i16) {
    if db10 < 0 {
        b.push('−');
    }
    let n = u32::from(db10.unsigned_abs());
    b.push_u32(n / 10);
    b.push('.');
    b.push_u32(n % 10);
    b.push_str(" dBFS");
}

/// "1000", "440.5", "27.32": 1/100 Hz without its unit.
pub fn push_chz<const N: usize>(b: &mut StrBuf<N>, chz: u32) {
    b.push_u32(chz / 100);
    let f = chz % 100;
    if f != 0 {
        b.push('.');
        if f % 10 == 0 {
            b.push_u32(f / 10);
        } else {
            b.push_u32_padded(f, 2);
        }
    }
}

/// "A4", "B5 +21 ct".
pub fn push_note<const N: usize>(b: &mut StrBuf<N>, chz: u32, a4: u16) {
    let n = nearest(chz, a4);
    b.push_str(n.name());
    b.push_i32(i32::from(n.octave()));
    if n.cents != 0 {
        b.push_str(if n.cents > 0 { " +" } else { " −" });
        b.push_u32(u32::from(n.cents.unsigned_abs()));
        b.push_str(" ct");
    }
}

fn get<S: SettingsService + ?Sized>(s: &S, id: SettingId) -> u16 {
    s.setting(id).max(0).unsigned_abs()
}

/// The reference A4, Hz.
pub fn a4<S: SettingsService + ?Sized>(s: &S) -> u16 {
    get(s, id::A4)
}

/// What the output may do now: the unmeasured output's limits, and the
/// volume limit unless "Line level" is on.
pub fn limits<S: SettingsService + ?Sized>(s: &S) -> Limits {
    let l = Limits::UNMEASURED;
    if s.setting(id::LINE_LEVEL) != 0 {
        return l;
    }
    let step = u8::try_from(s.setting(crate::settings::id::VOLUME_LIMIT)).unwrap_or(0);
    l.with_volume_limit(step)
}

/// The level above which a start asks, 1/10 dBFS.
pub fn ask_above<S: SettingsService + ?Sized>(s: &S) -> i16 {
    ASKS.get(usize::from(get(s, id::ASK))).copied().unwrap_or(ASKS[0])
}

/// One channel's frequency, 1/100 Hz, inside what its wave and the rate
/// allow.
fn chz<S: SettingsService + ?Sized>(s: &S, right: bool, wave: Wave, rate: u32) -> u32 {
    let (f, fine) = if right { (id::RIGHT_FREQ, id::RIGHT_FINE) } else { (id::FREQ, id::FINE) };
    let max = if wave == Wave::Impulse { MAX_IMPULSE_CHZ } else { max_chz(rate) };
    (u32::from(get(s, f)) * 100 + u32::from(get(s, fine))).clamp(MIN_CHZ, max)
}

/// The generator's configuration from the settings.
pub fn config<S: SettingsService + ?Sized>(s: &S) -> Config {
    let rate = if get(s, id::RATE) == 1 { 44_100 } else { 48_000 };
    let tone = |right: bool| {
        let (w, l) = if right { (id::RIGHT_WAVE, id::RIGHT_LEVEL) } else { (id::WAVE, id::LEVEL) };
        let wave = Wave::ALL.get(usize::from(get(s, w))).copied().unwrap_or_default();
        Tone { wave, chz: chz(s, right, wave, rate), db10: -5 * s.setting(l).clamp(0, LEVEL_MAX) }
    };
    let hz = |i| (u32::from(get(s, i)) * 100).clamp(MIN_CHZ, max_chz(rate));
    Config {
        left: tone(false),
        right: tone(true),
        channels: match get(s, id::CHANNELS) {
            1 => Channels::Left,
            2 => Channels::Right,
            3 => Channels::Separate,
            _ => Channels::Both,
        },
        phase: get(s, id::PHASE),
        invert: get(s, id::INVERT) != 0,
        duty: get(s, id::DUTY) as u8,
        sweep: Sweep {
            from: hz(id::FROM),
            to: hz(id::TO),
            secs: get(s, id::SECS),
            log: get(s, id::LOG) != 0,
            repeat: get(s, id::REPEAT) != 0,
            steps: get(s, id::STEPS) as u8,
            lines: get(s, id::LINES) as u8,
        },
        burst_on: get(s, id::BURST_ON),
        burst_off: get(s, id::BURST_OFF),
        rate,
        hard: get(s, id::HARD) != 0,
        timer: TIMERS.get(usize::from(get(s, id::TIMER))).copied().unwrap_or(0),
    }
}

/// Set a channel's frequency, 1/100 Hz.
pub fn set_chz<S: SettingsService + ?Sized>(s: &mut S, right: bool, chz: u32) {
    let rate = if get(s, id::RATE) == 1 { 44_100 } else { 48_000 };
    let v = chz.clamp(MIN_CHZ, max_chz(rate));
    let (f, fine) = if right { (id::RIGHT_FREQ, id::RIGHT_FINE) } else { (id::FREQ, id::FINE) };
    s.set_setting(f, (v / 100) as i16);
    s.set_setting(fine, (v % 100) as i16);
}

/// The frequency one step up or down by the step setting; `fast` (a held
/// key) five steps, notes and third octaves always one.
#[must_use]
pub fn step_chz(now: u32, step: u16, a4: u16, up: bool, fast: bool) -> u32 {
    let by = match step {
        0..=5 => 10u32.pow(u32::from(step)) * if fast { 5 } else { 1 },
        6 => return note::step(now, a4, up),
        _ => return note::third(now, up),
    };
    if up { now.saturating_add(by) } else { now.saturating_sub(by) }.max(MIN_CHZ)
}

/// Make the settings give `cfg` (a preset).
pub fn apply<S: SettingsService + ?Sized>(s: &mut S, cfg: &Config) {
    let b = i16::from;
    let half = |db10: i16| (-db10 / 5).clamp(0, LEVEL_MAX);
    s.set_setting(id::RATE, b(cfg.rate == 44_100));
    s.set_setting(id::WAVE, cfg.left.wave as i16);
    s.set_setting(id::RIGHT_WAVE, cfg.right.wave as i16);
    set_chz(s, false, cfg.left.chz);
    set_chz(s, true, cfg.right.chz);
    s.set_setting(id::LEVEL, half(cfg.left.db10));
    s.set_setting(id::RIGHT_LEVEL, half(cfg.right.db10));
    s.set_setting(id::CHANNELS, cfg.channels as i16);
    s.set_setting(id::PHASE, cfg.phase as i16);
    s.set_setting(id::INVERT, b(cfg.invert));
    s.set_setting(id::DUTY, i16::from(cfg.duty));
    s.set_setting(id::FROM, (cfg.sweep.from / 100) as i16);
    s.set_setting(id::TO, (cfg.sweep.to / 100) as i16);
    s.set_setting(id::SECS, cfg.sweep.secs as i16);
    s.set_setting(id::LOG, b(cfg.sweep.log));
    s.set_setting(id::REPEAT, b(cfg.sweep.repeat));
    s.set_setting(id::STEPS, i16::from(cfg.sweep.steps));
    s.set_setting(id::LINES, i16::from(cfg.sweep.lines));
    s.set_setting(id::BURST_ON, cfg.burst_on as i16);
    s.set_setting(id::BURST_OFF, cfg.burst_off as i16);
    s.set_setting(id::HARD, b(cfg.hard));
    let t = TIMERS.iter().position(|t| *t >= cfg.timer).unwrap_or(TIMERS.len() - 1);
    s.set_setting(id::TIMER, t as i16);
}

/// A built-in preset's name.
#[must_use]
pub const fn preset_name(p: BuiltIn) -> &'static str {
    match p {
        BuiltIn::Reference => "1 kHz −20 dBFS",
        BuiltIn::A440 => "440 Hz (A4)",
        BuiltIn::Sweep => "Sweep 20 Hz–20 kHz",
        BuiltIn::Pink => "Pink noise",
        BuiltIn::Sides => "L 440 Hz, R 880 Hz",
        BuiltIn::Polarity => "Polarity 100 Hz",
        BuiltIn::Distortion => "997 Hz −1 dBFS",
        BuiltIn::Response => "10 steps to 20 kHz",
    }
}

/// A wave's name.
#[must_use]
pub fn wave_label(w: Wave) -> Str {
    match WAVES.get(w as usize) {
        Some(Choice::S(s)) => *s,
        _ => Str::JackSilence,
    }
}

/// Why the output did not start.
#[must_use]
pub const fn refused_text(r: Refused) -> Str {
    match r {
        Refused::Dc => Str::JackRefDc,
        Refused::Low => Str::JackRefLow,
        Refused::Rate => Str::JackRefRate,
        Refused::Level => Str::JackRefLevel,
        Refused::Frequency => Str::JackRefFreq,
        Refused::Timing => Str::JackRefTiming,
        Refused::TooLong => Str::JackRefLong,
    }
}

/// What is wrong with a profile's line.
#[must_use]
pub const fn wrong_text(w: Wrong) -> Str {
    match w {
        Wrong::Text => Str::JackBadText,
        Wrong::Word => Str::JackBadWord,
        Wrong::Missing => Str::JackBadMissing,
        Wrong::Number => Str::JackBadNumber,
        Wrong::TooMuch => Str::JackBadMuch,
        Wrong::Name => Str::JackBadName,
        Wrong::Sequence => Str::JackBadSequence,
        Wrong::Empty => Str::JackBadEmpty,
        Wrong::Refused(r) => refused_text(r),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::settings::{Kind, SettingsCache, all, def};
    use std::string::String;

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

    fn text(f: impl FnOnce(&mut StrBuf<32>)) -> String {
        let mut b = StrBuf::new();
        f(&mut b);
        String::from(b.as_str())
    }

    /// Every setting is in the table and the manifest; the packed fields
    /// fit their bits, do not overlap, and the words' defaults hold their
    /// defaults.
    #[test]
    fn settings_table() {
        let manifest = include_str!("../../../tests/settings/effects.toml");
        let mut used = [0u16; 7];
        let mut word = [0u16; 7];
        for s in &SETTINGS {
            assert!(def(s.id).is_some(), "{:#06x} in the table", s.id.0);
            assert_eq!(s.validate(s.default), s.default);
            let key = std::format!("id = \"0x{:04X}\"", s.id.0);
            assert!(manifest.contains(&key), "{key} missing from tests/settings/effects.toml");
            let Some((w, shift, bits)) = s.pack else { continue };
            let w = usize::from(w.0 - 0x1280);
            let max = ((1u32 << bits) - 1) as u16;
            let mask = max << shift;
            assert!(u32::from(shift) + u32::from(bits) <= 16);
            assert_eq!(used[w] & mask, 0, "{:#06x} overlaps", s.id.0);
            used[w] |= mask;
            word[w] |= s.default.unsigned_abs() << shift;
            let top = match s.kind {
                Kind::Choice(c) => c.len() as i16 - 1,
                Kind::Range { min, max, .. } => {
                    assert!(min >= 0);
                    max
                }
                _ => 1,
            };
            assert!(top.unsigned_abs() <= max, "{:#06x}: its values fit its bits", s.id.0);
        }
        for (i, w) in word.iter().enumerate() {
            assert_eq!(def(SettingId(0x1280 + i as u16)).unwrap().default, *w as i16, "word {i}");
        }
        assert_eq!(all().filter(|s| (s.id.0 >> 8) == 0x12 && s.stored()).count(), STORED_SETTINGS);
        let c = S(SettingsCache::new());
        for s in &SETTINGS {
            assert_eq!(c.setting(s.id), s.default, "{:#06x} default through its word", s.id.0);
        }
        // The pages show every setting once, but the note's mark and the
        // words.
        let shown: usize = (0..PAGES.len()).map(|p| page(p).len()).sum();
        assert_eq!(shown, SETTINGS.len() - 8);
        assert!(page(9).is_empty());
    }

    #[test]
    fn the_defaults_are_the_reference_tone() {
        let c = S(SettingsCache::new());
        assert_eq!(config(&c), Config::DEFAULT);
        assert_eq!(limits(&c), Limits::UNMEASURED);
        assert_eq!(ask_above(&c), -120);
    }

    /// Every preset comes back from the settings as it was, also over the
    /// settings of another one.
    #[test]
    fn presets_go_through_the_settings() {
        let mut s = S(SettingsCache::new());
        let odd = Config {
            left: Tone { wave: Wave::Pulse, chz: 123_456, db10: -335 },
            right: Tone { wave: Wave::Triangle, chz: 1_900_001, db10: -5 },
            channels: Channels::Separate,
            phase: 359,
            invert: true,
            duty: 7,
            sweep: Sweep {
                from: 3_000,
                to: 1_900_000,
                secs: 120,
                log: false,
                repeat: false,
                steps: 31,
                lines: 8,
            },
            burst_on: 31,
            burst_off: 9,
            rate: 44_100,
            hard: true,
            timer: 3600,
        };
        for b in BuiltIn::ALL {
            apply(&mut s, &odd);
            assert_eq!(config(&s), odd);
            apply(&mut s, &b.config());
            assert_eq!(config(&s), b.config(), "{b:?}");
        }
    }

    /// Whatever the settings hold, the configuration is one the generator
    /// can judge: never a frequency, timing or rate it cannot make.
    #[test]
    fn no_setting_gives_an_impossible_signal() {
        let mut s = S(SettingsCache::new());
        for v in [1i16, 20, 1000, 19_845, 21_599] {
            for rate in 0..2 {
                for wave in 0..12 {
                    for i in [id::FREQ, id::RIGHT_FREQ, id::FROM, id::TO] {
                        s.set_setting(i, v);
                    }
                    s.set_setting(id::FINE, 99);
                    s.set_setting(id::RATE, rate);
                    s.set_setting(id::WAVE, wave);
                    s.set_setting(id::LEVEL, LEVEL_MAX);
                    let r = config(&s).check(&Limits::UNMEASURED);
                    assert!(matches!(r, Ok(()) | Err(Refused::Low)), "{v} {rate} {wave}: {r:?}");
                }
            }
        }
    }

    #[test]
    fn the_volume_limit_applies_unless_line_level() {
        let mut s = S(SettingsCache::new());
        s.set_setting(crate::settings::id::VOLUME_LIMIT, 20);
        assert_eq!(limits(&s).ceiling_db10, -150);
        s.set_setting(id::LINE_LEVEL, 1);
        assert_eq!(limits(&s), Limits::UNMEASURED);
    }

    #[test]
    fn texts() {
        assert_eq!(text(|b| push_level(b, -205)), "−20.5 dBFS");
        assert_eq!(text(|b| push_level(b, 0)), "0.0 dBFS");
        assert_eq!(text(|b| push_unit(b, 41, JackUnit::HalfDb)), "−20.5 dBFS");
        assert_eq!(text(|b| push_unit(b, 5, JackUnit::Hundredths)), "+0.05 Hz");
        assert_eq!(text(|b| push_chz(b, 100_000)), "1000");
        assert_eq!(text(|b| push_chz(b, 44_050)), "440.5");
        assert_eq!(text(|b| push_chz(b, 2_732)), "27.32");
        assert_eq!(text(|b| push_chz(b, 2_705)), "27.05");
        assert_eq!(text(|b| push_note(b, 100_000, 440)), "B5 +21 ct");
        assert_eq!(text(|b| push_note(b, 44_000, 440)), "A4");
        assert_eq!(text(|b| push_note(b, 100, 440)), "C-4 −38 ct");
    }

    #[test]
    fn frequency_steps() {
        assert_eq!(step_chz(100_000, 3, 440, true, false), 101_000);
        assert_eq!(step_chz(100_000, 3, 440, true, true), 105_000);
        assert_eq!(step_chz(100, 5, 440, false, false), MIN_CHZ);
        assert_eq!(step_chz(100_000, 0, 440, false, false), 99_999);
        assert_eq!(step_chz(44_000, 6, 440, true, true), 46_616);
        assert_eq!(step_chz(100_000, 7, 440, true, false), 125_000);
        let mut s = S(SettingsCache::new());
        set_chz(&mut s, false, 44_051);
        assert_eq!((s.setting(id::FREQ), s.setting(id::FINE)), (440, 51));
        assert_eq!(config(&s).left.chz, 44_051);
        set_chz(&mut s, true, u32::MAX);
        assert_eq!(config(&s).right.chz, max_chz(48_000));
    }
}
