//! The clock governor's decision (PWR-2, PWR-5; decision D-4 as revised
//! 2026-11-26 and the owner's Power mode rules of the same day): a pure
//! function of the main executor's idle share over the last step, the
//! current level, the clock floor the audio task asks for, the peripherals
//! in use, and Settings › Power › Power mode. The firmware runs it once a
//! second and carries out the level it returns.
//!
//! * **Battery saver**: "the lowest clocked performance level which is
//!   functional for required peripherals" — pinned at the highest of the
//!   minimum levels ([`PERIPHERAL_MIN`]) of the peripherals in use,
//!   whatever the load; audio floors do not raise it (playback may stutter,
//!   the synth may shed).
//! * **High performance**: pinned at `Max` (288 MHz, 1.3 V).
//! * **Automatic**: "all functionality at minimum battery cost … given the
//!   performance required to keep up". Never below the peripherals'
//!   minimum or the audio floor (which goes up to `Max`: nothing sheds in
//!   Automatic while a higher level would keep up). A saturated level
//!   (idle below [`UP_BELOW`] %: the work is not keeping up and its
//!   demand is not known) climbs ([`climb`]): to at least twice its clock
//!   each step (Low → Base → Mid → Turbo), and to `Max` only from a
//!   saturated `Turbo` — a sustained demand above what 192 MHz carries;
//!   otherwise the level is the one the power model ([`COST`], [`steady`])
//!   says carries the measured demand for the least energy; with nothing
//!   to do that is the peripherals' minimum. Down only after
//!   [`CALM_STEPS`] steps in a row asking for less (to the highest level
//!   asked in that run), so a load near a boundary does not flap.
//!
//! Why steady loads do not race to sleep (02 §5.1): the governor steps
//! once a second, far coarser than the audio blocks, so "racing" a steady
//! stream means sitting at `Max` with the core mostly in WFI. In the model
//! a cycle costs ∝ V² (1.0 V up to 144 MHz, 1.3 V at 288 MHz: 1.69× per
//! cycle) and a level's standing power (leakage, PLL, clock tree) grows
//! with its voltage and clock, so a demand that a 1.0 V level carries is
//! cheapest at the lowest such level. Racing would pay only where
//! finishing sooner lets the player sit in a much cheaper state afterwards
//! for long enough, which the model's figures do not show. The figures are
//! estimates: the datasheet gives no current per level (U-PWR-6) and
//! M13's measured drain replaces them; the decision is this one function.

pub use crate::clock::Level;

/// Settings › Power › Power mode (02 §5.4, owner 2026-11-26).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PowerMode {
    /// The cheapest level that keeps up ([`Governor::step`]).
    #[default]
    Auto,
    /// Battery saver: pinned at the peripherals' minimum.
    Saver,
    /// High performance: pinned at `Max`.
    High,
}

impl PowerMode {
    /// From the stored setting value (0 Automatic, 1 Battery saver, 2 High
    /// performance; anything else is Automatic).
    #[must_use]
    pub const fn from_setting(v: i16) -> PowerMode {
        match v {
            1 => PowerMode::Saver,
            2 => PowerMode::High,
            _ => PowerMode::Auto,
        }
    }

    /// The mode the governor follows: Automatic (the default) while a host
    /// test runs (the test look, a test session or the test mailbox), so a
    /// suite gives the same result on a player the owner left in another
    /// mode; the stored one otherwise.
    #[must_use]
    pub const fn for_governor(stored: i16, under_test: bool) -> PowerMode {
        if under_test { PowerMode::Auto } else { PowerMode::from_setting(stored) }
    }
}

/// Peripherals with a minimum core clock, as bits of [`Input::active`].
pub mod periph {
    /// USB while connected (VBUS present).
    pub const USB: u8 = 1 << 0;
    /// The card (SD0).
    pub const CARD: u8 = 1 << 1;
    /// The display while it is on.
    pub const DISPLAY: u8 = 1 << 2;
    /// The DAC and the audio path while something plays.
    pub const AUDIO: u8 = 1 << 3;
    /// The NOR flash pager.
    pub const PAGER: u8 = 1 << 4;
    /// The keys.
    pub const KEYS: u8 = 1 << 5;
    /// Always in use.
    pub const ALWAYS: u8 = CARD | PAGER | KEYS;
}

/// The lowest level at which each peripheral works (bit order of
/// [`periph`]), with its source:
///
/// * **USB `Base`** (48 MHz) — the lowest level Orpheus's USB has run at
///   [HW] (and the ROM's USB clock); the controller has its own UTMI+ PHY
///   clock (`0xC0001100`) but the datasheet states no minimum core/AHB
///   clock for it. **Unknown: 24 MHz is to be tested (U-PWR-5).** Assumed
///   `Base` meanwhile because a controller that stops answering trips the
///   USB liveness check, which holds the watchdog: the player would restart
///   over and over on the cable. `Low` once the player passes it.
/// * **Card `Low`** — SD0's clock is CK24M or DEVPLL, not the core ([DS]
///   §4.3 `CMU_SD0CLK`; 01 §7); the card runs at 24 MHz from CK24M [HW].
///   The core minimum for its DMA itself: assumed, to be tested (U-PWR-5).
/// * **Display `Low`** — LCD clock CK24M, DMA blit with no HOSC detour
///   (01 §9 U-LCM-1/2 [HW]); the stock firmware drives the panel with the
///   core on HOSC, 24 MHz (system.md §1.5) [code].
/// * **Audio `Low`** — the DAC runs from the audio PLLs ([DS] §4.3; 01 §7),
///   its DMA moves 176 KB/s. The decoders' own needs are the audio
///   floor, not this. Assumed, to be tested (U-PWR-5).
/// * **Pager `Low`** — SPI0 on CK24M at `Low` (24 Mbit/s, half the rate of
///   the PLL levels: page loads take twice as long); the clock self-test
///   passed its NOR DMA CRC at 24 MHz (2026-11-24) [HW].
/// * **Keys `Low`** — LRADC and the key timer run from HOSC (system.md
///   §1.5); the stock UI scans keys at 24 MHz with the screen off [code].
pub const PERIPHERAL_MIN: [Level; 6] =
    [Level::Base, Level::Low, Level::Low, Level::Low, Level::Low, Level::Low];

/// The highest minimum level of the peripherals in `active` ([`periph`]
/// bits); `Low` when none needs more.
#[must_use]
pub const fn peripheral_min(active: u8) -> Level {
    let mut l = Level::Low;
    let mut i = 0;
    while i < PERIPHERAL_MIN.len() {
        if active & (1 << i) != 0 && PERIPHERAL_MIN[i] as u8 > l as u8 {
            l = PERIPHERAL_MIN[i];
        }
        i += 1;
    }
    l
}

/// Below this idle share (percent) the level is saturated ([`climb`]).
pub const UP_BELOW: u32 = 25;
/// A level other than the current one is chosen only if the demand fills
/// at most this share of it (percent), so after a step down the idle share
/// is at least 40 %, well above [`UP_BELOW`].
pub const FIT_PCT: u32 = 60;
/// The same for the step from Max to Turbo while a track above 48 kHz plays
/// ([`Input::high_rate`]). The demand is counted in MHz at the current
/// level, but waits for the memory and for pages take as long at any clock,
/// so at Max it comes out too high; and Max is the only level at 1.3 V.
/// After the step at least 30 % are idle, and one lost half ends it
/// ([`Losses::lost`]).
///
/// A trial (`crate::trial`) starts these tracks at Max; with 60 % one that
/// kept 56 % idle there never came down (2026-12-26: WAV at 96 kHz, 127 MHz
/// of demand; FLAC, less than 115, did).
pub const FIT_HIGH_RATE_PCT: u32 = 70;
/// The current level carries the demand while it fills at most this share
/// (percent; above it the level is saturated).
pub const STAY_PCT: u32 = 100 - UP_BELOW;
/// Steps in a row asking for a lower level before the step down.
pub const CALM_STEPS: u8 = 2;

/// Modelled power of one level (µW): `on` while the level is selected
/// (leakage at its voltage, the PLL and clock tree; the core in WFI), and
/// `per_mhz` for each MHz of busy core on top (dynamic, ∝ V²).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cost {
    pub on_uw: u32,
    pub per_mhz_uw: u32,
}

/// The power model, by level ([`Level::ALL`] order). **Estimates, not
/// measurements** (U-PWR-6): 100 µW/MHz dynamic at 1.0 V scaled by V²
/// (1.1 V ×1.21, 1.3 V ×1.69); standing 1,000 µW leakage at 1.0 V scaled
/// by V², plus 4 µW/MHz for COREPLL and the clock tree (none at `Low`,
/// PLL off). Only their order matters to the decision; M13 replaces them.
pub const COST: [Cost; 6] = [
    Cost { on_uw: 1_000, per_mhz_uw: 100 },
    Cost { on_uw: 1_000 + 4 * 48, per_mhz_uw: 100 },
    Cost { on_uw: 1_000 + 4 * 96, per_mhz_uw: 100 },
    Cost { on_uw: 1_000 + 4 * 144, per_mhz_uw: 100 },
    Cost { on_uw: 1_210 + 4 * 192, per_mhz_uw: 121 },
    Cost { on_uw: 1_690 + 4 * 288, per_mhz_uw: 169 },
];

/// The idle part of one sleep of the main executor: `slept` µs from its
/// WFE to its wake-up, less `rt` µs the RT executor ran meanwhile (the
/// audio task decodes in an interrupt while thread mode sleeps; that is
/// work, not idle).
#[must_use]
pub const fn sleep_idle_us(slept: u32, rt: u32) -> u32 {
    slept.saturating_sub(rt)
}

/// The idle share in percent from the idle time and the wall time of a
/// step (microseconds); a zero-length step counts as 1 µs.
#[must_use]
pub fn idle_percent(idle_us: u64, dt_us: u64) -> u32 {
    (idle_us.saturating_mul(100) / dt_us.max(1)).min(u64::from(u32::MAX)) as u32
}

/// The demand in MHz of busy core: the busy share of the step at the
/// current level's clock.
#[must_use]
pub const fn demand_mhz(idle_pct: u32, current: Level) -> u32 {
    let busy = 100 - if idle_pct > 100 { 100 } else { idle_pct };
    busy * current.mhz() as u32 / 100
}

/// Modelled power (µW) of carrying `demand` MHz at `l`.
#[must_use]
pub const fn power_uw(l: Level, demand: u32) -> u32 {
    let c = COST[l as usize];
    c.on_uw + demand * c.per_mhz_uw
}

/// The level that carries `demand` MHz for the least modelled power, at
/// or above `floor`: `current` if it fills at most [`STAY_PCT`] of it,
/// any other level if it fills at most [`FIT_PCT`] (`high_rate`: from Max to
/// Turbo [`FIT_HIGH_RATE_PCT`]); `Max` when none does. Ties go to the lower
/// level.
#[must_use]
pub fn steady(demand: u32, floor: Level, current: Level, high_rate: bool) -> Level {
    let (mut best, mut best_uw) = (Level::Max, u32::MAX);
    for l in Level::ALL {
        let fill = match (current, l) {
            _ if l == current => STAY_PCT,
            (Level::Max, Level::Turbo) if high_rate => FIT_HIGH_RATE_PCT,
            _ => FIT_PCT,
        };
        if l >= floor && demand * 100 <= fill * u32::from(l.mhz()) {
            let p = power_uw(l, demand);
            if p < best_uw {
                (best, best_uw) = (l, p);
            }
        }
    }
    best
}

/// The level after a saturated step at `l`: the lowest at least twice its
/// clock (the demand is at least what it carried), but `Max` (1.3 V, the
/// costliest) only from `Turbo`.
#[must_use]
pub const fn climb(l: Level) -> Level {
    match l {
        Level::Low => Level::Base,
        Level::Base => Level::Mid,
        Level::Mid | Level::High => Level::Turbo,
        Level::Turbo | Level::Max => Level::Max,
    }
}

/// The level the audio task raises the clock to at once for its floor
/// (`floor`, a level), if any: never down, and never in a pinned mode
/// (Battery saver stays at the peripherals' minimum whatever the audio
/// needs; High performance is at `Max` already).
#[must_use]
pub fn raise_for_floor(mode: PowerMode, current: Level, floor: Level) -> Option<Level> {
    (mode == PowerMode::Auto && current < floor).then_some(floor)
}

/// The highest level the clock can be raised to in `mode` under `cap`:
/// what a recording may count on (`orpheus_rec::load::fitted`).
#[must_use]
pub fn highest(mode: PowerMode, cap: Level) -> Level {
    capped(if mode == PowerMode::Saver { peripheral_min(periph::ALWAYS) } else { Level::Max }, cap)
}

/// A playback loop that has run this long (µs) without waiting for the DAC
/// cannot keep up at the current level ([`stuck`]). Longer than the
/// longest block's decode (FLAC: 57 ms of a 93-ms block at Base).
pub const STUCK_US: u32 = 100_000;
/// The same when a chore ran meanwhile: it may have been the card that
/// took the time, not the decoder.
pub const STUCK_CHORE_US: u32 = 500_000;

/// The playback loop has not waited for `busy_us`: raise the clock now,
/// from the loop itself. The governor cannot: it steps in thread mode,
/// which runs only while the loop waits, so the level a stream outgrows
/// would stay for as long as the stream needs more (2026-12-25: Opus at
/// High through its hybrid frames, 40 underruns at the start of a track,
/// thread mode held 2.5 s; a longer stretch ends in the watchdog). Once
/// the loop waits again the governor finds the level the stream needs.
#[must_use]
pub const fn stuck(busy_us: u32, chore: bool) -> bool {
    busy_us >= if chore { STUCK_CHORE_US } else { STUCK_US }
}

/// Two losses at most this far apart (ms) are the level's, not chance.
pub const LOSS_WINDOW_MS: u32 = 10_000;

/// Losses at Max that say the full clock is not enough ([`Lost::AtTop`]).
pub const TOP_LOSSES: u8 = 4;
/// Losses at Max closer than this (ms) are one event: a stall of the card or
/// a track's start, with the halves right behind it.
pub const BURST_MS: u32 = 250;

/// A decoder whose calls take this long (µs) again and again leaves too
/// little of the PCM ring (64 ms) for a refill, a chore and the call itself
/// ([`Losses::long_calls`]).
pub const LONG_CALL_US: u32 = 15_000;
/// So many seconds in a row, each with such a call: not the cold code of a
/// song's start or one stop.
pub const LONG_SECONDS: u8 = 3;

/// What a lost half says ([`Losses::lost`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// Chance, so far.
    Once,
    /// The track's floor rose ([`Losses::floor`]).
    Raise,
    /// The sound breaks again and again at the full clock.
    AtTop,
}

impl Lost {
    /// The track goes on at a lower speed, if it is played above 1×
    /// (`speed` in percent). At 1× there is nothing to give up but the
    /// track, and for that whole halves must be missing
    /// (`orpheus_audio::pcm::too_slow`).
    #[must_use]
    pub const fn slower(self, speed: u16) -> bool {
        matches!(self, Lost::AtTop) && speed > 100
    }
}

/// The halves of sound a track lost, as proof that the level is too low.
/// Idle time does not show it: a decoder whose blocks are longer than the
/// PCM ring misses the DAC's deadline and still sleeps between blocks
/// (2026-12-25: 96 kHz ALAC at High, two losses a second, each by a few
/// frames, for as long as it played). One loss can be the card's or a
/// chore's; a second within [`LOSS_WINDOW_MS`] raises the track's floor to
/// the next level, for the rest of the track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Losses {
    /// The loss before (ms).
    last_ms: Option<u32>,
    /// The floor learnt (0: none; [`Level::from_floor`]).
    floor: u8,
    /// Events at Max, each at most [`LOSS_WINDOW_MS`] after the one before,
    /// and when the last one was (ms).
    top: u8,
    top_ms: u32,
    /// Looks in a row that found long calls ([`Losses::long_calls`]).
    long: u8,
}

impl Losses {
    /// A track starts: nothing learnt.
    #[must_use]
    pub const fn new() -> Self {
        Self { last_ms: None, floor: 0, top: 0, top_ms: 0, long: 0 }
    }

    /// Sound was lost at `now_ms` with the clock at `at` (one call for all
    /// the halves one look at the DMA finds). After a [`Lost::Raise`] the
    /// next step takes two losses again.
    ///
    /// At Max no floor helps: there [`TOP_LOSSES`] events, [`BURST_MS`] or
    /// more apart, are [`Lost::AtTop`].
    ///
    /// `high_rate`: a track above 48 kHz. It came down to Turbo with little
    /// room ([`FIT_HIGH_RATE_PCT`]): the first loss there takes it back to
    /// Max for its rest.
    pub fn lost(&mut self, now_ms: u32, at: Level, high_rate: bool) -> Lost {
        if at == Level::Max {
            let since = now_ms.wrapping_sub(self.top_ms);
            if self.top == 0 || since > LOSS_WINDOW_MS {
                (self.top, self.top_ms) = (1, now_ms);
            } else if since >= BURST_MS {
                (self.top, self.top_ms) = (self.top + 1, now_ms);
            }
            if self.top >= TOP_LOSSES {
                self.top = 0;
                return Lost::AtTop;
            }
        }
        let again = high_rate && at == Level::Turbo
            || self.last_ms.is_some_and(|t| now_ms.wrapping_sub(t) <= LOSS_WINDOW_MS);
        // The level above `at`, as a floor (0 is Base).
        let next = if at < Level::Max { at as u8 } else { 4 };
        if again && next > self.floor {
            (self.last_ms, self.floor) = (None, next);
            return Lost::Raise;
        }
        self.last_ms = Some(now_ms);
        Lost::Once
    }

    /// Once a second: the longest recent call of the decoder took `us`, with
    /// the clock at `at`. After [`LONG_SECONDS`] with more than
    /// [`LONG_CALL_US`] below Turbo the track's floor is Turbo, for its rest:
    /// decided once, so it does not swing. Idle time does not show it (ALAC
    /// of 48 kHz at High: a call of 20 ms and half the time idle). Not to
    /// Max: 1.3 V, for a sound that is whole. True: the floor rose.
    pub fn long_calls(&mut self, us: u32, at: Level) -> bool {
        const TURBO: u8 = Level::Turbo.as_floor();
        if us <= LONG_CALL_US || at >= Level::Turbo || self.floor >= TURBO {
            self.long = 0;
            return false;
        }
        self.long += 1;
        if self.long < LONG_SECONDS {
            return false;
        }
        (self.long, self.floor) = (0, TURBO);
        true
    }

    /// The least floor for the rest of the track.
    #[must_use]
    pub const fn floor(&self) -> u8 {
        self.floor
    }
}

/// How heavy a codec's decoding is, for its clock floor ([`track_floor`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoding {
    /// MP3, WAV, AIFF, Speex and the like: Base carries them.
    Light,
    /// FLAC: one block (4,096 frames and more) is longer than the PCM
    /// ring, and at Base its decode took 57 ms of a 93 ms block on the
    /// player (AQ-0, 2026-11-28): ten underruns a second.
    Blocky,
    /// Vorbis, Opus: decoders that run from paged code.
    Paged,
    /// ALAC: a call takes about 20 ms at High, of 64 ms in the PCM ring.
    /// [`Losses::long_calls`] does not hear of it at 24 bit, where such a
    /// call ends in want of data: it is told of those that end in sound.
    Long,
}

/// A codec track's own floor (`track` of [`audio_floor`]): High for paged
/// decoders and for sources above 48 kHz, which the DSP chain decimates;
/// Mid for FLAC; Turbo for ALAC; else none (the governor follows the load).
#[must_use]
pub const fn track_floor(d: Decoding, rate: u32) -> u8 {
    match d {
        Decoding::Long => 3,
        Decoding::Paged => 2,
        _ if rate > 48_000 => 2,
        Decoding::Blocky => 1,
        Decoding::Light => 0,
    }
}

/// A codec track's floor at a playback speed (`percent`; AU-6): above 1×
/// the decoder makes up to twice the sound a second and the time stretch
/// adds its searches (≤ 15 % of 48 MHz), one level more; at 1× and slower
/// the track's own.
#[must_use]
pub const fn tempo_floor(track: u8, percent: u16) -> u8 {
    if percent > 100 && track < 4 { track + 1 } else { track }
}

/// The audio task's clock floor (0 Base, 1 Mid, 2 High, 3 Turbo, 4 Max:
/// [`Level::from_floor`]): the track's (`track`, the codec's or the
/// synth's), at least Mid while the DSP chain works — **none while the
/// track is paused** (2026-11-26: a track resumed paused at start-up held
/// Mid 96 MHz for nothing); `boost` (a picture decoding, the card task)
/// asks High whatever the track does.
#[must_use]
pub const fn audio_floor(track: u8, dsp_active: bool, paused: bool, boost: bool) -> u8 {
    let t = if paused {
        0
    } else if dsp_active && track == 0 {
        1
    } else {
        track
    };
    if boost && t < 2 { 2 } else { t }
}

/// The clock floor while speech sounds (04 §8 budgets: speech ≈ 11 % of
/// Mid at 48 kHz output, 22 % of Base): Mid (96 MHz).
pub const SPEECH_FLOOR: u8 = 1;

/// The audio floor `f` ([`audio_floor`]) with speech: at least
/// [`SPEECH_FLOOR`] while it sounds (TTS-3), whatever plays. Like every
/// floor it raises the level only in Automatic ([`raise_for_floor`],
/// [`Governor::step`]): Battery saver stays pinned and speech degrades
/// there (gaps, never a hang).
#[must_use]
pub const fn with_speech(f: u8, speaking: bool) -> u8 {
    if speaking && f < SPEECH_FLOOR { SPEECH_FLOOR } else { f }
}

/// The clock floor of a track's change: the highest level. The next song's
/// decoder opens while the DAC plays what is queued (64 ms at most): Vorbis
/// takes 47 ms for it at High and 27 ms at Max, and its first block 23 and
/// 12 ms (measured 2026-12-30, 48 kHz).
pub const JOIN_FLOOR: u8 = 4;
/// So long before a track's end (ms of the track) the clock is at
/// [`JOIN_FLOOR`]: its last blocks fill the DAC's queue at full speed. Above
/// two steps of the governor, at 2x too.
pub const JOIN_LEAD_MS: u32 = 3_000;
/// And so long into the next one: its queue is full again by then.
pub const JOIN_HOLD_MS: u32 = 1_000;

/// The track's floor (`track`) while its last bytes play and the next file
/// is there (`tail`, `orpheus_audio`'s `StreamRing::tail`): [`JOIN_FLOOR`],
/// for [`audio_floor`] (which releases it in a pause). It needs no length,
/// so it is what raises the clock before a Vorbis song's end.
#[must_use]
pub const fn tail_floor(track: u8, tail: bool) -> u8 {
    if tail && track < JOIN_FLOOR { JOIN_FLOOR } else { track }
}

/// The floor `f` with a track's change near: a track plays at `pos_ms` of
/// `len_ms` (0: not known, then only its start counts; [`tail_floor`] and
/// the hand-over itself raise the clock in any case). Not known are Vorbis,
/// Opus and Speex, an MP3 without Xing or VBRI, ADTS: with the hand-over's
/// rise alone 20 of 20 Vorbis joins had no gap, but only 2 to 3 ms of sound
/// left in every second one (measured 2026-12-30). From the position alone,
/// so a seek, a skip and a pause need nothing of their own.
#[must_use]
pub const fn with_join(f: u8, pos_ms: u32, len_ms: u32) -> u8 {
    let near_end = len_ms != 0 && len_ms.saturating_sub(pos_ms) <= JOIN_LEAD_MS;
    if (near_end || pos_ms < JOIN_HOLD_MS) && f < JOIN_FLOOR { JOIN_FLOOR } else { f }
}

/// The floor one step takes (`Input::floor`) from the audio floor `f`
/// ([`audio_floor`]): none (`Low`) when nothing plays — or the track is
/// paused, which the governor treats as nothing playing (the audio
/// peripheral's minimum is `Low`; a key click while paused plays there) —
/// unless the floor asks for more (a picture's boost).
#[must_use]
pub const fn floor_level(f: u8, playing: bool, paused: bool) -> Level {
    if f == 0 && (!playing || paused) { Level::Low } else { Level::from_floor(f) }
}

/// What one step looks at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Input {
    /// Idle share of the main executor since the last step (percent).
    pub idle_pct: u32,
    pub current: Level,
    /// Lowest level the audio task allows (`Low` when nothing plays).
    pub floor: Level,
    /// The peripherals in use ([`periph`] bits).
    pub active: u8,
    /// Highest level allowed, whatever the mode or the demand ([`Level::Max`]
    /// for none): the USB card reader with the card at 48 MHz asks
    /// [`CARD_HS_CAP`].
    pub cap: Level,
    /// A track above 48 kHz plays.
    pub high_rate: bool,
}

/// The core's ceiling while the card runs at its 48 MHz high-speed clock
/// and a USB card reader moves data (PERF-SD round 2, 2026-11-27): at Max
/// (288 MHz, `SYSCLK` bit 8) the card's writes failed whenever the USB
/// OUT DMA ran beside the SD write DMA (≈ every write op hung 500 ms, the
/// host saw I/O errors); at Turbo, High, Mid and Base they worked (16 MiB
/// each, integrity checked), Mid as fast as any (reads 14.3 MB/s, writes
/// 6.7 MB/s). Mid also spends the least on the transport's spinning waits.
pub const CARD_HS_CAP: Level = Level::Mid;

/// `want` limited to `cap`.
#[must_use]
pub fn capped(want: Level, cap: Level) -> Level {
    want.min(cap)
}

/// The governor's memory between steps: the run of steps asking for a
/// lower level, and the highest level asked in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Governor {
    calm: u8,
    hold: Level,
}

impl Default for Governor {
    fn default() -> Self {
        Self::new()
    }
}

impl Governor {
    #[must_use]
    pub const fn new() -> Governor {
        Governor { calm: 0, hold: Level::Low }
    }

    /// The level to switch to under `mode`, if any.
    pub fn step(&mut self, i: Input, mode: PowerMode) -> Option<Level> {
        let want = match mode {
            PowerMode::Saver => peripheral_min(i.active),
            PowerMode::High => Level::Max,
            PowerMode::Auto => self.auto(i),
        };
        // A ceiling below Max pins the level: the card reader's session
        // (every switch passes through 24 MHz, where USB does not work).
        let want = if i.cap < Level::Max { i.cap } else { want };
        if mode != PowerMode::Auto {
            self.calm = 0;
        }
        (want != i.current).then_some(want)
    }

    fn auto(&mut self, i: Input) -> Level {
        if i.idle_pct < UP_BELOW {
            self.calm = 0;
            return climb(i.current).max(i.floor).max(peripheral_min(i.active));
        }
        let min = i.floor.max(peripheral_min(i.active));
        let t = steady(demand_mhz(i.idle_pct, i.current), min, i.current, i.high_rate);
        if t >= i.current {
            self.calm = 0;
            return t;
        }
        self.hold = if self.calm == 0 { t } else { self.hold.max(t) };
        self.calm += 1;
        if self.calm < CALM_STEPS {
            return i.current;
        }
        self.calm = 0;
        self.hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Level::*;
    use std::vec::Vec;

    /// Bug (soak seed 20261230, 2026-12-30): every gapless join of a Vorbis
    /// song at 48 kHz had a gap of 8 to 34 ms. The hand-over asked for "the
    /// top clock level" as floor 2, which is High since Turbo and Max exist,
    /// and nothing raised the clock before it: 38 of 38 joins at High lost
    /// sound, none of 2 at Max did.
    #[test]
    fn regress_join_at_half_clock() {
        assert_eq!(Some(&Level::from_floor(JOIN_FLOOR)), Level::ALL.last());
        // The song of the finding: 26 s, 79 MHz of work, floor High; the
        // governor's second falls anywhere in the song's.
        for phase in (0..1000).step_by(50) {
            let (mut g, mut cur) = (Governor::new(), High);
            for s in 0..26u32 {
                let pos = s * 1000 + phase;
                let floor = floor_level(with_join(2, pos, 26_000), true, false);
                let i = input(79, cur, floor, periph::ALWAYS | periph::AUDIO);
                cur = g.step(i, PowerMode::Auto).unwrap_or(cur);
                if pos >= 24_000 {
                    assert_eq!(cur, Max, "{pos} ms");
                }
                if (4_000..23_000).contains(&pos) {
                    assert_eq!(cur, High, "{pos} ms: released");
                }
            }
        }
        // A length not known: the start only. Never below the track's own.
        assert_eq!([with_join(2, 500, 0), with_join(2, 5_000, 0)], [JOIN_FLOOR, 2]);
        // Battery saver stays pinned.
        let i = input(20, Base, Level::from_floor(JOIN_FLOOR), periph::ALWAYS);
        assert_ne!(Governor::new().step(i, PowerMode::Saver), Some(Max));
    }

    /// Bug (measured 2026-12-30 on `ac26c5d4`): the rise before a join
    /// needed the song's length, which Vorbis does not tell: at High until
    /// the hand-over in 19 of 20 joins, 2 to 3 ms of sound left in every
    /// second one. The file's tail raises it, whatever the length.
    #[test]
    fn regress_join_of_a_song_without_a_length() {
        let at = |cur, tail, paused, mode| {
            let f = with_join(audio_floor(tail_floor(2, tail), false, paused, false), 20_000, 0);
            let floor = floor_level(f, true, paused);
            let now = raise_for_floor(mode, cur, Level::from_floor(f));
            (f, now, Governor::new().step(input(60, cur, floor, periph::ALWAYS | periph::AUDIO), mode))
        };
        // At once, not at the governor's next second; and it stays there.
        assert_eq!(at(High, true, false, PowerMode::Auto), (JOIN_FLOOR, Some(Max), Some(Max)));
        assert_eq!(at(Max, true, false, PowerMode::Auto), (JOIN_FLOOR, None, None));
        // No next song, a seek back, the next one cancelled: the track's own.
        assert_eq!(at(High, false, false, PowerMode::Auto).0, 2);
        // A pause in the tail does not hold the full clock.
        assert_eq!(at(Max, true, true, PowerMode::Auto).0, 0);
        // Battery saver stays pinned.
        let (_, now, step) = at(Base, true, false, PowerMode::Saver);
        assert_eq!(now, None);
        assert_ne!(step, Some(Max));
        assert_eq!([tail_floor(0, true), tail_floor(4, false)], [JOIN_FLOOR, 4]);
    }

    /// The idle share a steady `demand` (MHz) leaves at `l`.
    fn idle_at(demand: u32, l: Level) -> u32 {
        100 - (demand * 100 / u32::from(l.mhz())).min(100)
    }

    fn input(demand: u32, cur: Level, floor: Level, active: u8) -> Input {
        Input { idle_pct: idle_at(demand, cur), current: cur, floor, active, cap: Max, high_rate: false }
    }

    /// PERF-SD round 2, 2026-11-27: with the card at its 48 MHz clock, the
    /// card reader's writes failed at Max (the governor climbed there: the
    /// transport's waits spin, the executor is never idle; Power mode High
    /// asks Max outright). The ceiling holds in every mode. (The audio
    /// floor, `raise_for_floor`, never applies then: the card is with the
    /// USB task, nothing plays.)
    #[test]
    fn regress_card_reader_writes_failed_at_max_with_the_card_at_48_mhz() {
        for mode in [PowerMode::Auto, PowerMode::High, PowerMode::Saver] {
            let mut g = Governor::new();
            let mut cur = Base;
            for _ in 0..10 {
                let i = Input { cap: CARD_HS_CAP, ..input(1_000, cur, Low, periph::ALWAYS | periph::USB) };
                if let Some(l) = g.step(i, mode) {
                    cur = l;
                }
                assert!(cur <= CARD_HS_CAP, "{mode:?}: {cur:?}");
            }
        }
    }

    /// 2026-12-31, a player on a Mac: 2 of 4 copies of 100 MB over the card
    /// reader failed (USB transaction errors, then a CSW that never came).
    /// A likely cause: the governor went up and down with the copy's pauses,
    /// and every switch passes through 24 MHz, where USB does not work.
    #[test]
    fn regress_no_clock_switch_while_the_card_reader_runs() {
        for mode in [PowerMode::Auto, PowerMode::High, PowerMode::Saver] {
            let mut g = Governor::new();
            for demand in [0, 1_000, 0, 0, 0, 0, 0, 0, 40, 100, 1_000, 0, 0, 0, 0, 0, 0] {
                let i = Input {
                    cap: CARD_HS_CAP,
                    ..input(demand, CARD_HS_CAP, Low, periph::ALWAYS | periph::USB)
                };
                assert_eq!(g.step(i, mode), None, "{mode:?} at {demand} MHz");
            }
        }
    }

    /// Run a demand per step (MHz) from `start`; the level after each step.
    fn run_with(mode: PowerMode, start: Level, floor: Level, active: u8, demand: &[u32]) -> Vec<Level> {
        let mut g = Governor::new();
        let mut cur = start;
        demand
            .iter()
            .map(|&d| {
                if let Some(l) = g.step(input(d, cur, floor, active), mode) {
                    cur = l;
                }
                cur
            })
            .collect()
    }

    fn run(mode: PowerMode, start: Level, floor: Level, demand: &[u32]) -> Vec<Level> {
        run_with(mode, start, floor, periph::ALWAYS, demand)
    }

    fn auto(start: Level, demand: &[u32]) -> Vec<Level> {
        run(PowerMode::Auto, start, Low, demand)
    }

    /// Where a constant demand settles in Automatic, from `start`.
    fn settles(start: Level, demand: u32) -> Level {
        *auto(start, &[demand; 12]).last().unwrap()
    }

    /// PWR-5: a saturated level climbs (at least doubling its clock, Max
    /// only from Turbo), and a demand that a lower level carries comes back
    /// down after CALM_STEPS.
    #[test]
    fn saturated_work_climbs_and_comes_back() {
        // 30 MHz of work at 24 MHz: saturated → Base, which carries it.
        assert_eq!(auto(Low, &[30; 4]), [Base; 4]);
        // More than anything below Max carries: Max after four steps.
        assert_eq!(auto(Low, &[300; 5]), [Base, Mid, Turbo, Max, Max]);
        assert_eq!(auto(High, &[300; 2]), [Turbo, Max]);
        // 80 MHz: Mid saturates, Turbo carries it, then High is cheaper.
        assert_eq!(auto(Mid, &[80; 4]), [Turbo, Turbo, High, High]);
        for l in Level::ALL {
            assert!(climb(l) > l || l == Max, "{l:?}");
            assert!(climb(l) != Max || l >= Turbo, "{l:?}");
        }
        // The work ends: down to Low (nothing to do) after two steps.
        assert_eq!(auto(Max, &[0, 0, 0]), [Max, Low, Low]);
        assert_eq!(auto(Base, &[1, 1, 1]), [Base, Low, Low]);
    }

    /// PWR-5: Max is kept only for a sustained demand above what Turbo
    /// carries; below it the level steps down within CALM_STEPS and stays
    /// (no flapping), and wherever it settles the work keeps up.
    #[test]
    fn max_only_for_sustained_demand_above_turbo() {
        let turbo_cap = FIT_PCT * 192 / 100;
        for d in (0..=300).step_by(5) {
            for start in Level::ALL {
                let l = auto(start, &[d; 20]);
                let end = l[19];
                assert!(l[12..].iter().all(|x| *x == end), "{d} MHz from {start:?}: {l:?}");
                if d >= 150 {
                    assert_eq!(end, Max, "{d} MHz");
                } else if d <= turbo_cap {
                    assert!(end < Max, "{d} MHz from {start:?} stays at Max: {l:?}");
                }
                // From below, Max only through a saturated Turbo.
                if start < Max && d <= STAY_PCT * 192 / 100 {
                    assert!(!l.contains(&Max), "{d} MHz from {start:?}: {l:?}");
                }
                if d < 288 * STAY_PCT / 100 {
                    assert!(idle_at(d, end) >= UP_BELOW, "{d} MHz at {end:?} does not keep up");
                }
            }
        }
        // Down from Max after the demand drops: within CALM_STEPS.
        let l = auto(Max, &[250, 250, 100, 100, 100, 100]);
        assert_eq!(&l[..3], [Max, Max, Max]);
        assert_eq!(l[3], Turbo, "{l:?}");
    }

    /// The steady level is the cheapest one in the model: with the
    /// estimates, the lowest level carrying the demand at 1.0 V.
    #[test]
    fn steady_demand_runs_at_the_cheapest_level() {
        assert_eq!(settles(Max, 1), Low);
        assert_eq!(settles(Max, 14), Low);
        assert_eq!(settles(Max, 20), Base);
        assert_eq!(settles(Max, 50), Mid);
        assert_eq!(settles(Max, 80), High);
        assert_eq!(settles(Max, 110), Turbo);
        assert_eq!(settles(Max, 200), Max);
        for d in [0, 10, 20] {
            for w in Level::ALL.windows(2) {
                assert!(power_uw(w[0], d) < power_uw(w[1], d), "{d} MHz {w:?}");
            }
        }
        assert_eq!(steady(500, Low, Low, false), Max, "nothing carries it");
        assert_eq!(steady(0, High, Max, false), High, "never below the minimum");
    }

    /// The audio floor holds in Automatic, up to Max (nothing sheds while
    /// a higher level would keep up).
    #[test]
    fn floor_holds_up_to_max() {
        for floor in Level::ALL {
            let l = run(PowerMode::Auto, Max, floor, &[0; 6]);
            assert_eq!(l[5], floor, "floor {floor:?}");
            let l = run(PowerMode::Auto, Low, floor, &[0; 3]);
            assert_eq!(l[0], floor, "a floor above the level raises it at once");
        }
        assert_eq!(raise_for_floor(PowerMode::Auto, Base, Max), Some(Max));
        assert_eq!(raise_for_floor(PowerMode::Auto, High, Turbo), Some(Turbo));
        assert_eq!(raise_for_floor(PowerMode::Auto, Max, High), None, "never down");
        assert_eq!(raise_for_floor(PowerMode::Saver, Low, Max), None, "Battery saver");
        assert_eq!(raise_for_floor(PowerMode::High, Max, Max), None);
        assert_eq!(highest(PowerMode::Auto, Max), Max);
        assert_eq!(highest(PowerMode::High, Turbo), Turbo);
        assert_eq!(highest(PowerMode::Saver, Max), Low);
    }

    /// PWR-5: with the screen off the UI does not draw; whatever moderate
    /// background load comes and goes (up to what Turbo carries), the
    /// governor never chooses Max, and from Max it leaves.
    #[test]
    fn no_max_with_the_screen_off_and_nothing_demanding_it() {
        let mut seed = 0x1234_5678u32;
        for start in Level::ALL {
            for floor in [Low, Base, Mid, High] {
                let mut g = Governor::new();
                let mut cur = start;
                for n in 0..2000 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    // A demand up to 100 MHz (MP3 + DSP, the card task).
                    let d = seed % 101;
                    let r = g.step(input(d, cur, floor, periph::ALWAYS | periph::AUDIO), PowerMode::Auto);
                    assert_ne!(r, Some(Max), "from {start:?}, floor {floor:?}, step {n}, {d} MHz at {cur:?}");
                    if let Some(l) = r {
                        cur = l;
                    }
                    if n >= usize::from(CALM_STEPS) {
                        assert_ne!(cur, Max, "from {start:?}");
                    }
                }
            }
        }
        for start in Level::ALL {
            assert_eq!(settles(start, 0), Low, "an idle player from {start:?}");
        }
    }

    /// The peripherals' minimum levels: the highest of those in use, in
    /// Automatic (the lowest it goes) and Battery saver (where it stays).
    #[test]
    fn peripheral_minimum() {
        use periph::*;
        assert_eq!(peripheral_min(0), Low);
        assert_eq!(peripheral_min(ALWAYS | DISPLAY | AUDIO), Low);
        assert_eq!(peripheral_min(USB), PERIPHERAL_MIN[0]);
        assert_eq!(peripheral_min(ALWAYS | USB), PERIPHERAL_MIN[0]);
        assert_eq!(PERIPHERAL_MIN[0], Base, "U-PWR-5 unanswered: USB assumed to need 48 MHz");
        for (i, l) in PERIPHERAL_MIN.iter().enumerate() {
            assert_eq!(peripheral_min(1 << i), *l);
            assert!(*l < Max);
        }
        let usb = ALWAYS | USB;
        assert_eq!(run_with(PowerMode::Auto, Max, Low, usb, &[0; 4])[3], Base);
        assert_eq!(run_with(PowerMode::Saver, Max, Low, usb, &[200; 3]), [Base; 3]);
        assert_eq!(run_with(PowerMode::Saver, Max, Low, ALWAYS, &[200; 3]), [Low; 3]);
        // The cable comes and goes: Battery saver follows at once.
        let mut g = Governor::new();
        assert_eq!(g.step(input(0, Low, Low, usb), PowerMode::Saver), Some(Base));
        assert_eq!(g.step(input(0, Base, Low, ALWAYS), PowerMode::Saver), Some(Low));
    }

    /// VER-13: Settings › Power › Power mode (0x0401) — the values as the
    /// governor takes them and their effect on the same load: Battery
    /// saver pins the peripherals' minimum (24 MHz without USB) whatever the
    /// load or the audio floor; High performance pins Max (288 MHz) whatever
    /// happens, idle included; Automatic takes the work to Max while it
    /// does not keep up and idles at the minimum.
    #[test]
    fn power_mode_setting_values() {
        assert_eq!(PowerMode::from_setting(0), PowerMode::Auto);
        assert_eq!(PowerMode::from_setting(1), PowerMode::Saver);
        assert_eq!(PowerMode::from_setting(2), PowerMode::High);
        assert_eq!(PowerMode::from_setting(9), PowerMode::Auto);
        // Work, then nothing.
        let load = [300, 300, 300, 300, 300, 0, 0, 0, 0];
        for start in Level::ALL {
            for floor in Level::ALL {
                assert_eq!(run(PowerMode::Saver, start, floor, &load), [Low; 9], "{start:?} {floor:?}");
                assert_eq!(run(PowerMode::High, start, floor, &load), [Max; 9], "{start:?} {floor:?}");
            }
            let a = run(PowerMode::Auto, start, Low, &load);
            assert_eq!((a[4], a[5], a[8]), (Max, Max, Low), "{start:?}: {a:?}");
        }
        let [s, h, a] =
            [PowerMode::Saver, PowerMode::High, PowerMode::Auto].map(|m| run(m, Base, Low, &load));
        assert!(s != h && h != a && a != s);
        // The pinned modes leave a level found elsewhere at once (a test's
        // `clock` pin, a mode just changed).
        let mut g = Governor::new();
        for l in Level::ALL {
            let i = Input {
                idle_pct: 50,
                current: l,
                floor: Max,
                active: periph::ALWAYS,
                cap: Max,
                high_rate: false,
            };
            assert_eq!(g.step(i, PowerMode::Saver), (l != Low).then_some(Low));
            assert_eq!(g.step(i, PowerMode::High), (l != Max).then_some(Max));
        }
    }

    /// Regression (2026-11-26, owner): a suite run on a player the owner
    /// left in Battery saver would have run at 24 MHz (or with High
    /// performance at 288 MHz) and failed its timings; under a host test
    /// the governor follows Automatic, the default.
    #[test]
    fn regress_tests_follow_automatic_whatever_the_owner_chose() {
        for v in [0, 1, 2, 7] {
            assert_eq!(PowerMode::for_governor(v, true), PowerMode::Auto);
            assert_eq!(PowerMode::for_governor(v, false), PowerMode::from_setting(v));
        }
    }

    /// Regression (2026-11-26, the lead on the player, build `8240f128`):
    /// a track loaded but **paused** (resumed paused at start-up) kept its
    /// clock floor — Mid 96 MHz (an MP3 with the DSP chain on) — with
    /// nothing to play. Paused, the floor is released and the governor
    /// comes down to the peripherals' minimum (Low; Base on the cable);
    /// on play the floor is back at once (`raise_for_floor`). Fails with
    /// the old rule (the floor `max(codec, dsp)` whatever the pause, and a
    /// loaded track never below Base).
    #[test]
    fn regress_paused_track_keeps_clock_floor() {
        let playing = audio_floor(0, true, false, false);
        assert_eq!(floor_level(playing, true, false), Mid);
        let paused = audio_floor(0, true, true, false);
        assert_eq!(paused, 0);
        let fl = floor_level(paused, true, true);
        assert_eq!(fl, Low);
        let on_battery = run_with(PowerMode::Auto, Mid, fl, periph::ALWAYS | periph::DISPLAY, &[1; 6]);
        assert_eq!(*on_battery.last().unwrap(), Low);
        let on_cable = run_with(PowerMode::Auto, Mid, fl, periph::ALWAYS | periph::USB, &[1; 6]);
        assert_eq!(*on_cable.last().unwrap(), Base);
        // Play again: back to Mid at once, not a governor step later.
        assert_eq!(raise_for_floor(PowerMode::Auto, Low, floor_level(playing, true, false)), Some(Mid));
        // Every track floor (Vorbis High, the synth up to Max) likewise.
        for t in 1..=4 {
            assert_eq!(audio_floor(t, false, true, false), 0);
            assert_eq!(audio_floor(t, true, false, false), t);
            assert_eq!(floor_level(audio_floor(t, false, false, false), true, false), Level::from_floor(t));
        }
    }

    /// AQ-0, 2026-11-28, on the player: the main executor counted the whole
    /// of each WFE as idle, also the time the RT executor (the audio task,
    /// in an interrupt) decoded meanwhile. A FLAC of the demo card played
    /// at Base 48 MHz with ten underruns a second (audible as clicks) while
    /// `dev stats` showed 74 % idle, and the governor never raised the
    /// clock. A sleep's idle part is its time less the RT executor's.
    #[test]
    fn regress_rt_executor_counted_as_idle() {
        assert_eq!(sleep_idle_us(10_000, 0), 10_000);
        assert_eq!(sleep_idle_us(10_000, 7_400), 2_600);
        assert_eq!(sleep_idle_us(1_000, 1_200), 0);
        // A second of sleeps, 74 % of it the RT executor: 26 % idle, and
        // the governor wants more than Base.
        let idle = (0..100).map(|_| sleep_idle_us(10_000, 7_400)).sum::<u32>();
        let pct = idle_percent(u64::from(idle), 1_000_000);
        assert_eq!(pct, 26);
        assert!(demand_mhz(pct, Level::Base) > 30);
    }

    /// TTS-3b, 2026-11-28, on the player with the cable in (Base 48 MHz):
    /// the demo card's "05 Variatio 4 (complete, 96 kHz 24 bit).flac"
    /// started at floor 0 (only Vorbis and Opus had one), decoded at
    /// 46 ms a 42.7 ms block, underran at once and was given up ("decoder
    /// too slow for this player") before the governor's once-a-second
    /// step could raise the clock; started from the UI it lived only
    /// because its cover art's decode asked High meanwhile. A source the
    /// DSP chain decimates (above 48 kHz) now asks High from its first block.
    #[test]
    fn regress_hires_flac_given_up_at_base() {
        use Decoding::{Blocky, Light, Paged};
        assert_eq!(track_floor(Blocky, 96_000), 2);
        assert_eq!(track_floor(Light, 88_200), 2);
        assert_eq!(track_floor(Blocky, 192_000), 2);
        assert_eq!(track_floor(Light, 48_000), 0);
        assert_eq!(track_floor(Light, 44_100), 0);
        assert_eq!(track_floor(Paged, 44_100), 2);
        // Playback speed: one level more above 1×.
        assert_eq!([50, 100, 110, 200].map(|p| tempo_floor(track_floor(Paged, 44_100), p)), [2, 2, 3, 3]);
        assert_eq!((tempo_floor(4, 200), tempo_floor(0, 125)), (4, 1));
        assert_eq!(audio_floor(track_floor(Blocky, 96_000), false, false, false), 2);
        assert_eq!(audio_floor(track_floor(Blocky, 96_000), false, true, false), 0);
    }

    /// AQ-0, 2026-11-28, on the player (the cable in, the governor fixed
    /// as in `regress_rt_executor_counted_as_idle`): the demo card's
    /// 44.1 kHz FLAC still underran 30 times in its first seconds at Base
    /// (`ub: dec=`), until the governor's once-a-second steps had raised
    /// the clock. FLAC asks Mid from its first block.
    #[test]
    fn regress_flac_underran_at_base_before_the_governor_rose() {
        assert_eq!(track_floor(Decoding::Blocky, 44_100), 1);
        assert_eq!(track_floor(Decoding::Blocky, 48_000), 1);
        assert_eq!(floor_level(track_floor(Decoding::Blocky, 44_100), true, false), Level::Mid);
    }

    /// The floor's parts: the track's, Mid for the DSP chain, the picture
    /// boost (High, also while a track is paused or none is loaded).
    #[test]
    fn audio_floor_parts() {
        assert_eq!(audio_floor(0, false, false, false), 0);
        assert_eq!(audio_floor(0, true, false, false), 1);
        assert_eq!(audio_floor(2, true, false, false), 2);
        assert_eq!(audio_floor(0, false, false, true), 2);
        assert_eq!(audio_floor(0, true, true, true), 2);
        assert_eq!(audio_floor(4, false, false, true), 4);
        assert_eq!(floor_level(0, false, false), Low);
        assert_eq!(floor_level(2, false, false), High);
        assert_eq!(floor_level(0, true, false), Base);
        assert_eq!(floor_level(2, true, true), High);
    }

    #[test]
    fn speech_floor_is_mid_and_only_in_automatic() {
        assert_eq!(with_speech(0, true), 1);
        assert_eq!(with_speech(0, false), 0);
        assert_eq!(with_speech(3, true), 3);
        // Nothing playing, speech alone: Mid, not Low.
        assert_eq!(floor_level(with_speech(0, true), false, false), Mid);
        assert_eq!(floor_level(with_speech(0, true), true, true), Mid);
        assert_eq!(
            raise_for_floor(PowerMode::Auto, Base, Level::from_floor(with_speech(0, true))),
            Some(Mid)
        );
        assert_eq!(raise_for_floor(PowerMode::Saver, Low, Level::from_floor(with_speech(0, true))), None);
    }

    #[test]
    fn helpers() {
        assert_eq!(idle_percent(500_000, 1_000_000), 50);
        assert_eq!(idle_percent(5, 0), 500);
        assert_eq!(demand_mhz(500, Max), 0);
        assert_eq!(demand_mhz(0, Max), 288);
        assert_eq!(demand_mhz(50, High), 72);
        assert_eq!(Governor::default(), Governor::new());
    }

    /// A stream of 20-ms frames against the DAC's ring (64 ms), the
    /// governor stepping once a second but only when the loop has waited
    /// since (thread mode). `mcycles` and `loads_us` a frame: what it costs
    /// at any level, and the NOR's part, the same at the PLL levels.
    /// Returns the longest time without a wait (µs) and the audio lost (µs).
    fn stream(kcycles: u32, loads_us: u32, frames: u32, rule: impl Fn(u32) -> bool) -> (u32, u32) {
        const FRAME: i64 = 20_000;
        const RING: i64 = 64_000;
        let mut g = Governor::new();
        let mut level = High;
        let (mut t, mut head, mut lost, mut longest) = (0i64, RING, 0i64, 0i64);
        let (mut waited, mut stepped, mut idle) = (0i64, 0i64, 0i64);
        for _ in 0..frames {
            let work = i64::from(kcycles * 1_000 / u32::from(level.mhz()) + loads_us);
            t += work;
            head += FRAME - work;
            if head < 0 {
                lost -= head;
                head = 0;
            }
            if head > RING {
                longest = longest.max(t - waited);
                let w = head - RING;
                (t, head, idle) = (t + w, RING, idle + w);
                waited = t;
                if t - stepped >= 1_000_000 {
                    let idle_pct = (idle * 100 / (t - stepped)) as u32;
                    let i = Input {
                        idle_pct,
                        current: level,
                        floor: High,
                        active: periph::AUDIO,
                        cap: Max,
                        high_rate: false,
                    };
                    level = g.step(i, PowerMode::Auto).unwrap_or(level);
                    (stepped, idle) = (t, 0);
                }
            } else if rule((t - waited) as u32) {
                level = raise_for_floor(PowerMode::Auto, level, Max).unwrap_or(level);
            }
        }
        (longest.max(t - waited) as u32, lost as u32)
    }

    /// Regression (2026-12-25, "Vesti la giubba (1907).opus", whose first
    /// 1.4 s are hybrid frames): 40 underruns at the start of the track
    /// and once a reset. The frames took more than their time at the
    /// codec's floor, High, and the governor never ran to raise it.
    #[test]
    fn regress_a_stream_too_heavy_for_its_level_kept_the_governor_from_raising_it() {
        // As measured with the equaliser on: 33 ms a frame at High, 19 at Max.
        let (held, lost) = stream(3_900, 5_500, 600, |busy| stuck(busy, false));
        assert!(held < 1_500_000, "thread mode held {held} us");
        assert!(lost < 64_000, "{lost} us of audio lost");
        // Without the rule: never a wait, past the watchdog's 5.6 s.
        let (held, lost) = stream(3_900, 5_500, 600, |_| false);
        assert!(held > 5_600_000 && lost > 5_000_000, "{held} {lost}");
        // A stream the floor carries is left alone.
        assert!(!stuck(57_000, false) && !stuck(300_000, true) && stuck(STUCK_CHORE_US, true));
    }

    /// 2026-12-25: 96 kHz ALAC on the player at High: a 31 ms block decoded
    /// in one piece came 4-16 frames late twice a second, while thread mode
    /// idled more than half the time: the governor saw a level that keeps up
    /// and stayed.
    #[test]
    fn regress_lost_halves_left_the_clock_where_it_was() {
        let mut g = Governor::new();
        let (mut l, mut at, mut losses) = (Losses::new(), Level::High, 0);
        for ms in (0..30_000).step_by(500) {
            if at < Level::Turbo {
                losses += 1;
                l.lost(ms, at, true);
            }
            let floor = Level::from_floor(l.floor().max(track_floor(Decoding::Blocky, 96_000)));
            at = at.max(floor);
            if ms % 1000 == 0 {
                let demand = 144 * 45 / 100;
                let i = Input {
                    idle_pct: 100 - demand * 100 / u32::from(at.mhz()),
                    current: at,
                    floor,
                    active: periph::USB,
                    cap: Level::Max,
                    high_rate: true,
                };
                at = g.step(i, PowerMode::Auto).unwrap_or(at);
            }
        }
        assert_eq!((losses, at), (2, Level::Turbo));
    }

    /// 2026-12-31, the player: ALAC of 48 kHz/24 bit (1.9 Mbit/s) at High
    /// had 320 to 340 frames left again and again, 244 at worst, and lost 12
    /// once after a seek (`ub=fill:4ms dec=20ms`): one call of the decoder
    /// takes 20 ms, and half the time is idle, so the governor stayed.
    #[test]
    fn regress_a_decoder_with_long_calls_stayed_at_high() {
        // `call` ms at 144 MHz, `busy` MHz: the levels from 1 s to 60 s.
        let play = |call: u32, busy: u32, mode: PowerMode, start: Level| {
            let (mut g, mut l, mut at) = (Governor::new(), Losses::new(), start);
            let mut levels = Vec::new();
            for s in 0..60 {
                l.long_calls(call * 144_000 / u32::from(at.mhz()), at);
                let floor = Level::from_floor(l.floor().max(track_floor(Decoding::Blocky, 48_000)));
                at = raise_for_floor(mode, at, floor).unwrap_or(at);
                let idle_pct = 100 - (busy * 100 / u32::from(at.mhz())).min(100);
                let (active, cap) = (periph::USB | periph::ALWAYS, Level::Max);
                let i = Input { idle_pct, current: at, floor, active, cap, high_rate: false };
                at = g.step(i, mode).unwrap_or(at);
                if s >= 8 {
                    levels.push(at);
                }
            }
            levels.dedup();
            levels
        };
        // ALAC 48/24, 48/16 and 44.1/16; from the join's Max too.
        for (call, busy) in [(20, 63), (22, 66), (18, 60)] {
            for start in [High, Turbo, Max] {
                assert_eq!(play(call, busy, PowerMode::Auto, start), [Turbo], "{call} ms from {start:?}");
            }
        }
        // FLAC (12 ms at Mid), and Battery saver whatever the call takes.
        assert_eq!(play(8, 42, PowerMode::Auto, High), [Mid]);
        assert_eq!(play(22, 40, PowerMode::Saver, Base), [Base]);
        // One long call is chance, and so are two seconds of a cold start.
        let mut l = Losses::new();
        for us in [23_000, 16_000, 9_000, 23_000, 16_000, 15_000] {
            assert!(!l.long_calls(us, High));
        }
        assert_eq!(l.floor(), 0);
        // What losses taught stays: Max.
        l.lost(0, Turbo, true);
        assert!(l.floor() == 4 && !(0..9).any(|_| l.long_calls(40_000, High)) && l.floor() == 4);
    }

    /// 2026-12-31, the player (ed00c06f): an ALAC of 48 kHz/24 bit stayed at
    /// High in two runs, 70 s each, where three before had risen to Turbo.
    /// Its calls take 20 ms there, 12 a second, but end in want of data (a
    /// frame is longer than the stream ring), and the loop tells
    /// [`Losses::long_calls`] of those that end in sound. 52 frames were
    /// lost after the seek, 236 to 388 left at the least.
    #[test]
    fn regress_alac_at_24_bit_stayed_at_high() {
        for rate in [44_100, 48_000, 96_000] {
            assert_eq!(Level::from_floor(track_floor(Decoding::Long, rate)), Turbo);
        }
        let mut l = Losses::new();
        // What it was told: the longest of the short calls.
        assert!((0..70).all(|_| !l.long_calls(1_500, High)) && l.floor() == 0);
        // From its first second, whatever the load says; not in Battery saver.
        let floor = Level::from_floor(track_floor(Decoding::Long, 48_000));
        assert_eq!(raise_for_floor(PowerMode::Auto, High, floor), Some(Turbo));
        assert_eq!(raise_for_floor(PowerMode::Saver, Base, floor), None);
        // FLAC as before.
        assert_eq!(track_floor(Decoding::Blocky, 48_000), 1);
    }

    #[test]
    fn a_single_loss_raises_nothing() {
        let mut l = Losses::new();
        // One every 11 s: chance.
        for ms in [0, 11_000, 22_000, 33_000] {
            assert_eq!(l.lost(ms, Level::Mid, false), Lost::Once);
        }
        assert_eq!(l.floor(), 0);
        // Across the wrap of the milliseconds, and step by step up to Max.
        let mut l = Losses::new();
        let mut two = |a, b, at| (l.lost(a, at, false), l.lost(b, at, false), Level::from_floor(l.floor()));
        assert_eq!(two(u32::MAX - 100, 400, Level::Base), (Lost::Once, Lost::Raise, Level::Mid));
        assert_eq!(two(500, 600, Level::Mid), (Lost::Once, Lost::Raise, Level::High));
        assert_eq!(two(700, 800, Level::Turbo), (Lost::Once, Lost::Raise, Level::Max));
        // At Max the clock has nothing more to give.
        assert_eq!(two(900, 950, Level::Max), (Lost::Once, Lost::Once, Level::Max));
        // Learnt at High, lost again at a lower level (the governor off):
        // never down.
        assert_eq!(two(1000, 1100, Level::Mid), (Lost::Once, Lost::Once, Level::Max));
    }

    /// Play a track above 48 kHz from the end of its trial (at Max), a step
    /// a second: `demand(n)` MHz, `lost(n)` halves lost before step `n`.
    fn high_rate(n: u32, demand: impl Fn(u32) -> u32, lost: impl Fn(u32) -> u32) -> Vec<Level> {
        let own = track_floor(Decoding::Light, 96_000);
        let (mut g, mut l, mut at) = (Governor::new(), Losses::new(), Max);
        (0..n)
            .map(|n| {
                for k in 0..lost(n) {
                    if l.lost(n * 1000 + k * 40, at, true) == Lost::Raise {
                        let f = Level::from_floor(own.max(l.floor()));
                        at = raise_for_floor(PowerMode::Auto, at, f).unwrap_or(at);
                    }
                }
                let floor = Level::from_floor(own.max(l.floor()));
                let i = Input { high_rate: true, ..input(demand(n), at, floor, periph::ALWAYS) };
                at = g.step(i, PowerMode::Auto).unwrap_or(at);
                at
            })
            .collect()
    }

    /// 2026-12-26: a WAV at 96 kHz stayed at 288 MHz with 56 % idle for as
    /// long as it played: the trial had raised the clock, and the step down
    /// asked for more room than Turbo has. FLAC, a little lighter, came down.
    #[test]
    fn regress_max_was_kept_after_the_trial() {
        // Idle at Max, from the player: 56 %.
        for (idle, want) in [(60, Turbo), (56, Turbo), (54, Turbo), (52, Max), (40, Max)] {
            let demand = demand_mhz(idle, Max);
            let l = high_rate(60, |_| demand, |_| 0);
            assert!(l[2..].iter().all(|x| *x == want), "{idle} % idle: {l:?}");
            assert!(want == Max || idle_at(demand, Turbo) >= UP_BELOW + 5, "{idle}");
        }
        // Only these tracks, and only this step.
        for high_rate in [false, true] {
            for (from, to) in [(Turbo, High), (High, Mid), (Mid, Base)] {
                let d = u32::from(to.mhz()) * 65 / 100;
                assert_eq!(steady(d, Low, from, high_rate), from, "{from:?}");
            }
        }
        assert_eq!(steady(127, High, Max, false), Max, "the rest as before");
    }

    /// The room at Turbo is enough for a load that wavers; a lasting climb of
    /// the load goes back up, once.
    #[test]
    fn a_track_above_48_khz_does_not_swing() {
        for seed in 1..50u32 {
            let mut x = seed;
            let noise: Vec<u32> = (0..600)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x % 21
                })
                .collect();
            // 127 MHz, 8 % up and down.
            let l = high_rate(600, |n| 117 + noise[n as usize], |_| 0);
            let changes = l.windows(2).filter(|w| w[0] != w[1]).count();
            assert!(changes <= 1 && l[599] == Turbo, "seed {seed}: {changes} changes");
        }
        let l = high_rate(60, |n| if n < 20 { 127 } else { 160 }, |_| 0);
        assert_eq!((l[19], l[20], l[59]), (Turbo, Max, Max));
        assert_eq!(l.windows(2).filter(|w| w[0] != w[1]).count(), 2, "{l:?}");
    }

    /// One lost half at Turbo: back at Max at once, and there for the rest of
    /// the track, whatever the idle share says.
    #[test]
    fn a_loss_at_turbo_takes_a_high_rate_track_back_for_good() {
        for halves in [1, 4] {
            let l = high_rate(600, |_| 100, |n| if n == 30 { halves } else { 0 });
            assert!(l[2..30].iter().all(|x| *x == Turbo), "{l:?}");
            assert!(l[30..].iter().all(|x| *x == Max), "{l:?}");
        }
        // Other tracks as before: a single loss is chance.
        assert_eq!(Losses::new().lost(0, Turbo, false), Lost::Once);
        assert_eq!(Losses::new().lost(0, High, true), Lost::Once);
    }

    /// When (ms) losses at these times at Max slow a track at `speed` down.
    fn slowed(speed: u16, times: impl IntoIterator<Item = u32>) -> Option<u32> {
        let mut l = Losses::new();
        times.into_iter().find(|&ms| l.lost(ms, Max, false).slower(speed))
    }

    /// 2026-12-26: Vorbis at 2x with the equaliser lost 18 halves in 8 s and
    /// played on like that; 2x flat ran at 1.95 with 22 lost (2026-12-25). It
    /// keeps up on average and is late by parts of a half, and the fall-back
    /// counted only whole ones.
    #[test]
    fn regress_broken_sound_above_1x_played_on() {
        for lost in [18, 22] {
            let times = || (0..lost).map(|n| n * 8_000 / lost);
            assert_eq!(slowed(200, times()), Some(3 * 8_000 / lost), "{lost} lost in 8 s");
            // At 1x the track is not given up for this.
            assert_eq!(slowed(100, times()), None);
        }
        // Many, close together: a second's worth of them at most.
        assert!(slowed(125, (0..100).map(|n| n * 60)).is_some_and(|ms| ms <= 1_000));
        // One every 11 s is chance.
        assert_eq!(slowed(200, (0..50).map(|n| n * 11_000)), None);
        // In a ring of two halves (44.1 kHz at 2x), blocks at 78 % and every
        // 20th late by a quarter of a half: the trial sees nothing.
        const HALF: i32 = 34_830;
        const HEARD: i32 = 23_220;
        let (mut t, mut l) = (crate::trial::Trial::new(), Losses::new());
        let (mut ahead, mut now, mut late) = (2 * HALF, 0, 0);
        for n in 1.. {
            let work = HEARD * 78 / 100 + if n % 20 == 0 { 2 * HALF - HALF / 4 } else { 0 };
            let v = t.block(2 * HEARD as u32, (work * 3 / 4) as u32, (work / 4) as u32, 200);
            assert_ne!(v, crate::trial::Verdict::Short);
            now += work;
            ahead -= work;
            if ahead < 0 {
                assert!(ahead > -HALF, "never a whole half");
                late += 1;
                if l.lost((now / 1000) as u32, Max, false).slower(200) {
                    break;
                }
                ahead = 0;
            }
            now += (ahead + HEARD - 2 * HALF).max(0);
            ahead = (ahead + HEARD).min(2 * HALF);
        }
        assert!(late == 4 && now < 2_500_000, "{late} losses, {now} us");
    }

    /// One stall of the card, or a start, is one event however many halves it
    /// costs: the look after it finds them all (`orpheus_audio::pcm`,
    /// `the_dma_past_the_writers_half_counts_every_half_in_between`), and what the writer loses
    /// while it catches up comes right behind.
    #[test]
    fn a_burst_of_losses_slows_nothing_down() {
        let burst = |at: u32| [at, at + 1, at + 33, at + 65, at + 97, at + 130, at + 200];
        assert_eq!(slowed(200, burst(0)), None, "a start");
        assert_eq!(slowed(200, burst(40_000)), None, "a stall");
        // A start and two stalls soon after are still three events.
        assert_eq!(slowed(200, [0, 3_000, 6_000].into_iter().flat_map(burst)), None);
        // Stalls that go on are the track's trouble, whatever their cause.
        assert_eq!(slowed(200, [0, 2_000, 4_000, 6_000].into_iter().flat_map(burst)), Some(6_000));
    }
}
