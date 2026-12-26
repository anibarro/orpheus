//! The plan file (`/.orpheus/meas/plan.bin`), compiled by `xtask meas`.
//!
//! Little-endian, at most [`MAX_FILE`] bytes:
//!
//! ```text
//! header 32 B   0 magic "OMP1"   4 version u16   6 run u16
//!               8 steps u8       9 flags u8 (bit 0 discharge, bit 1 loud)
//!              10 floor mV u16  12 start delay s u16  14 text bytes u16
//!              16 longest run s u32               20..32 zero
//! step   24 B   0 kind u8   1 volume u8   2 clock u8   3 power mode u8
//!               4 screen u8 5 light u8    6 Bluetooth u8  7 source u8
//!               8 seconds u32  12 loops u16  14 until mV u16
//!              16 kHz u32      20 text at u16  22 text length u8  23 zero
//! text          the steps' paths and key scripts, one after another
//! CRC-32        of everything before it
//! ```
//!
//! [`Plan::parse`] accepts a file only if every field of every step is one
//! the engine can carry out; nothing is checked later. Unused fields and
//! bits must be zero, so that a plan of a later version is refused and not
//! half understood.

use orpheus_power::clock::Level;
use orpheus_power::governor::PowerMode;
use orpheus_proto::hash::crc32;

pub const MAGIC: [u8; 4] = *b"OMP1";
pub const VERSION: u16 = 1;
pub const HEADER: usize = 32;
pub const STEP: usize = 24;
/// Largest plan file.
pub const MAX_FILE: usize = 4096;
pub const MAX_STEPS: usize = 48;
/// Longest path or key script of a step.
pub const MAX_TEXT: usize = 64;
/// Lowest voltage floor of a plan without the discharge flag, mV.
pub const FLOOR_MV: u16 = 3550;
/// The firmware switches off below this (its own low-battery rule), so a
/// floor under it would never be reached.
pub const CUTOFF_MV: u16 = 3300;
/// Highest voltage a floor or a step's end can be given as.
pub const TOP_MV: u16 = 4200;
/// A run starts only this far above its floor, mV: enough for its first
/// step not to end at once.
pub const MARGIN_MV: u16 = 100;
/// Time to plug the jack after the cable went, s.
pub const DELAY_S: core::ops::RangeInclusive<u16> = 20..=600;
/// Longest run, s (four days: a standby run).
pub const MAX_RUN_S: u32 = 4 * 24 * 3600;
pub const MAX_VOLUME: u8 = 30;
/// Louder than this (−18 dB, 1.5 dB a step) needs the plan's `loud` flag.
pub const QUIET_VOLUME: u8 = 20;

/// Why a plan is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Shorter or longer than its header says, or too long.
    Length,
    /// Not a plan file, or of another version.
    Magic,
    /// Damaged.
    Crc,
    /// A header field out of range.
    Header,
    /// The floor is under [`FLOOR_MV`] without the discharge flag.
    Floor,
    /// This step (from 0) is louder than [`QUIET_VOLUME`] without the loud
    /// flag.
    Loud(u8),
    /// A field of this step.
    Step(u8),
}

impl Refused {
    #[must_use]
    pub fn text(self) -> &'static [u8] {
        match self {
            Refused::Length => b"plan: wrong length",
            Refused::Magic => b"plan: not one of this version",
            Refused::Crc => b"plan: damaged",
            Refused::Header => b"plan: header",
            Refused::Floor => b"plan: voltage floor too low",
            Refused::Loud(_) => b"plan: loud without the flag, step ",
            Refused::Step(_) => b"plan: step ",
        }
    }

    #[must_use]
    pub fn step(self) -> Option<u8> {
        match self {
            Refused::Loud(i) | Refused::Step(i) => Some(i),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The run's number: its folder on the card, and in the markers.
    pub run: u16,
    pub steps: u8,
    /// The run may go down to the firmware's own switch-off (D-13).
    pub discharge: bool,
    /// Steps may be louder than [`QUIET_VOLUME`].
    pub loud: bool,
    /// The run ends at this voltage (0, only with `discharge`: never).
    pub floor_mv: u16,
    /// From the cable's going to the first step.
    pub delay_s: u16,
    pub max_s: u32,
}

impl Header {
    /// The least voltage to start at.
    #[must_use]
    pub fn start_mv(&self) -> u16 {
        self.floor_mv.max(CUTOFF_MV) + MARGIN_MV
    }
}

/// What a recording step records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Mic,
    Line,
    /// The radio, at this frequency in kHz.
    Fm(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bt {
    Off,
    On,
    /// Connected to a device paired before; the music goes there.
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A file, or with a `/` at the end a folder.
    Play,
    /// The FM radio at this frequency, kHz.
    Radio(u32),
    Record(Source),
    /// A script of keys, one a second ([`key_of`]).
    Keys,
    /// Nothing (with the screen off: standby).
    Idle,
}

/// What a step sets, whatever it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub volume: u8,
    /// Pinned; `None`: the governor's.
    pub clock: Option<Level>,
    pub power: PowerMode,
    /// The backlight's level; `None`: the screen is off.
    pub light: Option<u8>,
}

impl Look {
    /// Before, between and after: silent, dark, the governor free.
    pub const DARK: Look = Look { volume: 0, clock: None, power: PowerMode::Auto, light: None };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub kind: Kind,
    pub look: Look,
    pub bt: Bt,
    /// Ends after this time, after so many passes of its file or script, or
    /// at this voltage, whichever is first (0: not by this).
    pub secs: u32,
    pub loops: u16,
    pub until_mv: u16,
}

/// The key a script's letter presses: `u d l r` Up, Down, Prev, Next; `o`
/// OK, `b` Back, `m` Menu, `+ -` volume. `.` (`Some(None)`) waits a second.
/// Not Power: its long press leads to the power menu.
#[must_use]
pub fn key_of(c: u8) -> Option<Option<orpheus_input::Key>> {
    use orpheus_input::Key as K;
    Some(Some(match c {
        b'u' => K::Up,
        b'd' => K::Down,
        b'l' => K::Prev,
        b'r' => K::Next,
        b'o' => K::Ok,
        b'b' => K::Back,
        b'm' => K::Menu,
        b'+' => K::VolUp,
        b'-' => K::VolDown,
        b'.' => return Some(None),
        _ => return None,
    }))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A path to read: from the root, no empty name, no `.` or `..`, nothing
/// hidden but `/.orpheus` itself, printable.
fn path_ok(p: &str) -> bool {
    let Some(rest) = p.strip_prefix('/') else { return false };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    p.chars().all(|c| !c.is_control() && !matches!(c, '\\' | ':'))
        && rest.split('/').enumerate().all(|(i, n)| {
            !n.is_empty() && (!n.starts_with('.') || i == 0 && n == ".orpheus" && rest.len() > n.len())
        })
}

fn station(khz: u32) -> bool {
    (64_000..=108_000).contains(&khz)
}

/// A checked plan.
#[derive(Clone, Copy, Debug)]
pub struct Plan<'a> {
    pub header: Header,
    /// The file's own CRC: the plan armed is the plan run.
    pub crc: u32,
    steps: &'a [u8],
    text: &'a [u8],
}

impl<'a> Plan<'a> {
    /// Check a whole plan file.
    ///
    /// # Errors
    /// The first thing wrong with it.
    pub fn parse(b: &'a [u8]) -> Result<Plan<'a>, Refused> {
        if b.len() > MAX_FILE {
            return Err(Refused::Length);
        }
        let head: &[u8; HEADER] = b.get(..HEADER).and_then(|h| h.try_into().ok()).ok_or(Refused::Length)?;
        let h = |at| u16_at(head, at).unwrap_or(0);
        if head[..4] != MAGIC || h(4) != VERSION {
            return Err(Refused::Magic);
        }
        let (n, flags) = (head[8], head[9]);
        let at_text = HEADER + usize::from(n) * STEP;
        let end = at_text + usize::from(h(14));
        if b.len() != end + 4 {
            return Err(Refused::Length);
        }
        let (Some(steps), Some(text), Some(crc)) =
            (b.get(HEADER..at_text), b.get(at_text..end), u32_at(b, end))
        else {
            return Err(Refused::Length);
        };
        if crc != crc32(b.get(..end).unwrap_or(&[])) {
            return Err(Refused::Crc);
        }
        let header = Header {
            run: h(6),
            steps: n,
            discharge: flags & 1 != 0,
            loud: flags & 2 != 0,
            floor_mv: h(10),
            delay_s: h(12),
            max_s: u32_at(head, 16).unwrap_or(0),
        };
        if header.run == 0
            || !(1..=MAX_STEPS).contains(&usize::from(n))
            || flags & !3 != 0
            || !DELAY_S.contains(&header.delay_s)
            || !(1..=MAX_RUN_S).contains(&header.max_s)
            || head[20..].iter().any(|&z| z != 0)
        {
            return Err(Refused::Header);
        }
        let low = if header.discharge { CUTOFF_MV } else { FLOOR_MV };
        if !(low..=TOP_MV).contains(&header.floor_mv) && !(header.discharge && header.floor_mv == 0) {
            return Err(Refused::Floor);
        }
        let p = Plan { header, crc, steps, text };
        for i in 0..n {
            match p.step(i) {
                None => return Err(Refused::Step(i)),
                Some((s, _)) if s.look.volume > QUIET_VOLUME && !header.loud => {
                    return Err(Refused::Loud(i));
                }
                Some(_) => {}
            }
        }
        Ok(p)
    }

    /// A step uses Bluetooth: a device must be paired before the run.
    #[must_use]
    pub fn needs_bt(&self) -> bool {
        (0..self.header.steps).any(|i| self.step(i).is_some_and(|s| s.0.bt != Bt::Off))
    }

    /// Step `i` and its path or key script. `None` past the last one (in a
    /// parsed plan; while parsing also for one that is not valid).
    #[must_use]
    pub fn step(&self, i: u8) -> Option<(Step, &'a str)> {
        let at = usize::from(i) * STEP;
        let b: &[u8; STEP] = self.steps.get(at..at + STEP)?.try_into().ok()?;
        let &[kind, volume, clock, power, screen, light, bt, source, ..] = b;
        let (secs, loops, until_mv) = (u32_at(b, 8)?, u16_at(b, 12)?, u16_at(b, 14)?);
        let (khz, len) = (u32_at(b, 16)?, usize::from(b[22]));
        let from = usize::from(u16_at(b, 20)?);
        let text = core::str::from_utf8(self.text.get(from..from + len)?).ok()?;
        let kind = match (kind, source) {
            (1, 0) if path_ok(text) => Kind::Play,
            (2, 0) if station(khz) => Kind::Radio(khz),
            (3, 1) => Kind::Record(Source::Mic),
            (3, 2) => Kind::Record(Source::Line),
            (3, 3) if station(khz) => Kind::Record(Source::Fm(khz)),
            (4, 0) if !text.is_empty() && text.bytes().all(|c| key_of(c).is_some()) => Kind::Keys,
            (5, 0) => Kind::Idle,
            _ => return None,
        };
        let radio = matches!(kind, Kind::Radio(_) | Kind::Record(Source::Fm(_)));
        let texts = matches!(kind, Kind::Play | Kind::Keys);
        let look = Look {
            volume,
            clock: match clock {
                0 => None,
                1..=6 => Some(Level::from_index(clock - 1)),
                _ => return None,
            },
            power: match power {
                0 => PowerMode::Auto,
                1 => PowerMode::Saver,
                2 => PowerMode::High,
                _ => return None,
            },
            light: match (screen, light) {
                (0, 0) => None,
                (1, 1..=11) => Some(light),
                _ => return None,
            },
        };
        let bt = match bt {
            0 => Bt::Off,
            1 => Bt::On,
            2 => Bt::Stream,
            _ => return None,
        };
        let ok = (secs != 0 || until_mv != 0 || loops != 0)
            && volume <= MAX_VOLUME
            && b[23] == 0
            && len <= MAX_TEXT
            && (texts || len == 0 && loops == 0 && from == 0)
            && (radio || khz == 0)
            && secs <= MAX_RUN_S
            && (until_mv == 0 || (CUTOFF_MV..=TOP_MV).contains(&until_mv))
            // At 24 MHz no decoder keeps up; thread mode would starve and
            // the watchdog end the run.
            && !(look.clock == Some(Level::Low) && matches!(kind, Kind::Play | Kind::Record(_)));
        ok.then_some((Step { kind, look, bt, secs, loops, until_mv }, text))
    }
}

/// Write a plan file into `out`; its length.
///
/// # Errors
/// Why [`Plan::parse`] would refuse it.
pub fn write(h: &Header, steps: &[(Step, &str)], out: &mut [u8]) -> Result<usize, Refused> {
    let text: usize = steps.iter().map(|s| s.1.len()).sum();
    let at_text = HEADER + steps.len() * STEP;
    let end = at_text + text;
    if end + 4 > MAX_FILE.min(out.len()) || steps.len() > MAX_STEPS {
        return Err(Refused::Length);
    }
    let b = &mut out[..end + 4];
    b.fill(0);
    let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
    put(0, &MAGIC);
    put(4, &VERSION.to_le_bytes());
    put(6, &h.run.to_le_bytes());
    put(8, &[steps.len() as u8, u8::from(h.discharge) | u8::from(h.loud) << 1]);
    put(10, &h.floor_mv.to_le_bytes());
    put(12, &h.delay_s.to_le_bytes());
    put(14, &(text as u16).to_le_bytes());
    put(16, &h.max_s.to_le_bytes());
    let mut from = 0usize;
    for (i, (s, t)) in steps.iter().enumerate() {
        if t.len() > MAX_TEXT {
            return Err(Refused::Step(i as u8));
        }
        let at = HEADER + i * STEP;
        let (kind, source, khz) = match s.kind {
            Kind::Play => (1, 0, 0),
            Kind::Radio(k) => (2, 0, k),
            Kind::Record(Source::Mic) => (3, 1, 0),
            Kind::Record(Source::Line) => (3, 2, 0),
            Kind::Record(Source::Fm(k)) => (3, 3, k),
            Kind::Keys => (4, 0, 0),
            Kind::Idle => (5, 0, 0),
        };
        let bt = match s.bt {
            Bt::Off => 0,
            Bt::On => 1,
            Bt::Stream => 2,
        };
        let power = match s.look.power {
            PowerMode::Auto => 0,
            PowerMode::Saver => 1,
            PowerMode::High => 2,
        };
        let clock = s.look.clock.map_or(0, |l| l as u8 + 1);
        let (screen, light) = s.look.light.map_or((0, 0), |l| (1, l));
        put(at, &[kind, s.look.volume, clock, power, screen, light, bt, source]);
        put(at + 8, &s.secs.to_le_bytes());
        put(at + 12, &s.loops.to_le_bytes());
        put(at + 14, &s.until_mv.to_le_bytes());
        put(at + 16, &khz.to_le_bytes());
        if !t.is_empty() {
            put(at + 20, &(from as u16).to_le_bytes());
        }
        put(at + 22, &[t.len() as u8]);
        put(at_text + from, t.as_bytes());
        from += t.len();
    }
    let crc = crc32(&b[..end]);
    b[end..].copy_from_slice(&crc.to_le_bytes());
    Plan::parse(b).map(|_| end + 4)
}
