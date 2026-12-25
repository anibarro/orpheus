//! Device profiles: `/Peripherals/*.txt` (05 §7.19).
//!
//! A profile names what hangs on the adapter and gives the screen its
//! controls. One statement a line, words separated by spaces, `#` starts a
//! comment, text in double quotes (`\n`, `\r`, `\t`, `\\`, `\"`, `\xHH`):
//!
//! ```text
//! name Camera shutter
//! adapter optocoupler with rectifier
//! level -6                                 # dBFS, for the lines after it
//! button "Shoot" left pulse 200ms tone 10kHz
//! button "Three" left pulse 5ms every 50ms times 3
//! toggle "Relay" right tone 1kHz
//! slider "Arm" left servo 1000us 2000us start 1500us
//! slider "CV" right level 0% 100% tone 10kHz
//! slider "Fan" right pwm 1kHz 0% 80% tone 10kHz step 5%
//! button "Hello" left serial 9600 "HELLO\r\n"
//! button "Beacon" both fsk "CQ"
//! sequence "Every 10 s" repeat 100         # or: repeat forever
//!   press "Shoot"
//!   wait 10s
//! end
//! ```
//!
//! In a sequence: `press`, `on`, `off`, `set "Slider" value`, `wait`.
//! Durations: `us`, `ms`, `s`, `min`, `h`; frequencies `Hz`, `kHz`; one
//! decimal point is allowed.
//!
//! The file is somebody else's text: the parser takes any bytes, keeps
//! within the fixed sizes below, and refuses the file at its first wrong
//! line, with the line's number. Everything a control can ask for is
//! checked against the output's limits here, so a profile that opens has
//! no button that cannot work.

use crate::control::{BAUDS, Contact, Line, MAX_BYTES, Pulses, SERVO_US, Serial, Signal};
use crate::limits::{Limits, Refused};

/// Longest profile file read.
pub const MAX_FILE: usize = 4096;
/// Most controls.
pub const MAX_CONTROLS: usize = 16;
/// Most steps of all sequences together.
pub const MAX_STEPS: usize = 48;
/// Bytes of all names and messages together.
pub const MAX_TEXT: usize = 512;
/// Longest name shown.
pub const MAX_NAME: usize = 32;
/// Longest `adapter` line.
pub const MAX_ADAPTER: usize = 48;
/// The level of a profile that gives none.
pub const DEFAULT_DB10: i16 = -120;
/// Shortest pass of a sequence that repeats.
pub const MIN_PASS_MS: u32 = 10;
/// The longest `wait`: a day.
pub const MAX_WAIT_MS: u32 = 86_400_000;

/// What is wrong with a profile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wrong {
    /// Not text, or a quote that does not end, or a bad `\` code.
    Text,
    /// A word this version does not know.
    Word,
    /// A word is missing or there is one too many.
    Missing,
    /// A number, unit or range that makes no sense.
    Number,
    /// Too many controls, steps or too much text.
    TooMuch,
    /// A sequence names a control that is not there (or cannot do that).
    Name,
    /// `end` missing or a sequence that repeats without waiting.
    Sequence,
    /// No control at all.
    Empty,
    /// The output may not do this.
    Refused(Refused),
}

/// The first wrong line (from 1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProfileError {
    pub line: u16,
    pub what: Wrong,
}

/// A piece of [`Profile`]'s text.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Span {
    at: u16,
    len: u16,
}

/// What a slider moves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    /// The amplitude of a tone, per cent.
    Level { tone: u16 },
    /// A servo's pulse, µs.
    Servo,
    /// The part of a period that is on, per cent.
    Duty { period_us: u32, tone: u16 },
}

/// What a control does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Pulses, once a press.
    Pulse(Pulses),
    /// A message, once a press.
    Send {
        s: Serial,
        text: Span,
    },
    /// A tone on or off.
    Toggle(Signal),
    Slider {
        what: What,
        min: i16,
        max: i16,
        step: i16,
        start: i16,
        db10: i16,
    },
    /// `repeat` 0: until stopped.
    Sequence {
        first: u8,
        len: u8,
        repeat: u16,
    },
}

/// One control.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ControlDef {
    pub name: Span,
    pub on: Contact,
    pub kind: Kind,
}

impl ControlDef {
    const NONE: ControlDef =
        ControlDef { name: Span { at: 0, len: 0 }, on: Contact::Both, kind: Kind::Toggle(Signal::Off) };

    /// The signal of a slider at `v`, or of a toggle that is on.
    #[must_use]
    pub fn signal(&self, v: i16) -> Signal {
        match self.kind {
            Kind::Toggle(s) => s,
            Kind::Slider { what, min, max, db10, .. } => {
                let v = v.clamp(min, max);
                let part = v.clamp(0, 100).unsigned_abs();
                match what {
                    What::Level { tone } => Signal::Tone { hz: tone, db10, part: part * 10 },
                    What::Servo => Signal::servo(u32::from(v.unsigned_abs()), db10),
                    What::Duty { period_us, tone } => match part {
                        0 => Signal::Off,
                        // All of the time is the tone itself.
                        100 if tone > 0 => Signal::Tone { hz: tone, db10, part: 1000 },
                        _ => Signal::Pulses(Pulses {
                            width_us: (u64::from(period_us) * u64::from(part) / 100) as u32,
                            period_us,
                            count: 0,
                            tone,
                            db10,
                        }),
                    },
                }
            }
            _ => Signal::Off,
        }
    }
}

/// One step of a sequence.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// Press button `0`.
    Press(u8),
    /// Toggle or slider `0` on (a slider at its value).
    On(u8),
    Off(u8),
    /// Slider `0` to a value, and on.
    Set(u8, i16),
    /// Milliseconds until the next step.
    Wait(u32),
}

/// A profile, in a fixed size (no allocation).
#[derive(Clone, Debug)]
pub struct Profile {
    text: [u8; MAX_TEXT],
    used: u16,
    name: Span,
    adapter: Span,
    controls: [ControlDef; MAX_CONTROLS],
    n: u8,
    steps: [Step; MAX_STEPS],
    n_steps: u8,
}

impl Profile {
    /// No controls.
    pub const EMPTY: Profile = Profile {
        text: [0; MAX_TEXT],
        used: 0,
        name: Span { at: 0, len: 0 },
        adapter: Span { at: 0, len: 0 },
        controls: [ControlDef::NONE; MAX_CONTROLS],
        n: 0,
        steps: [Step::Wait(0); MAX_STEPS],
        n_steps: 0,
    };

    /// Forget everything.
    pub fn clear(&mut self) {
        self.used = 0;
        self.name = Span::default();
        self.adapter = Span::default();
        self.n = 0;
        self.n_steps = 0;
    }

    #[must_use]
    pub fn controls(&self) -> &[ControlDef] {
        self.controls.get(..usize::from(self.n)).unwrap_or(&[])
    }

    #[must_use]
    pub fn control(&self, i: usize) -> Option<&ControlDef> {
        self.controls().get(i)
    }

    /// The bytes of a message or name.
    #[must_use]
    pub fn bytes(&self, s: Span) -> &[u8] {
        self.text.get(usize::from(s.at)..usize::from(s.at + s.len)).unwrap_or(&[])
    }

    fn str(&self, s: Span) -> &str {
        core::str::from_utf8(self.bytes(s)).unwrap_or("")
    }

    /// The profile's name (empty: the file's name serves).
    #[must_use]
    pub fn name(&self) -> &str {
        self.str(self.name)
    }

    /// The adapter it is for, as its author wrote it.
    #[must_use]
    pub fn adapter(&self) -> &str {
        self.str(self.adapter)
    }

    #[must_use]
    pub fn label(&self, i: usize) -> &str {
        self.control(i).map_or("", |c| self.str(c.name))
    }

    /// Step `i` of a sequence that starts at `first`.
    #[must_use]
    pub fn step(&self, first: u8, i: u8) -> Option<Step> {
        let k = usize::from(first) + usize::from(i);
        self.steps.get(..usize::from(self.n_steps))?.get(k).copied()
    }

    /// The loudest level any control uses, 1/10 dBFS.
    #[must_use]
    pub fn loudest(&self) -> i16 {
        self.controls()
            .iter()
            .filter_map(|c| match c.kind {
                Kind::Pulse(p) => Some(p.db10),
                Kind::Send { s, .. } => Some(s.db10),
                Kind::Toggle(Signal::Tone { db10, .. }) | Kind::Slider { db10, .. } => Some(db10),
                _ => None,
            })
            .max()
            .unwrap_or(crate::level::MIN_DB10)
    }

    fn push_text(&mut self, bytes: impl Iterator<Item = u8>) -> Result<Span, Wrong> {
        let at = self.used;
        for b in bytes {
            *self.text.get_mut(usize::from(self.used)).ok_or(Wrong::TooMuch)? = b;
            self.used += 1;
        }
        Ok(Span { at, len: self.used - at })
    }

    /// Read a profile for an output at `rate`. On an error the profile is
    /// empty.
    ///
    /// # Errors
    /// The first wrong line.
    pub fn parse(&mut self, file: &[u8], rate: u32, limits: &Limits) -> Result<(), ProfileError> {
        self.clear();
        let r = Parser { p: self, rate, limits, db10: DEFAULT_DB10, open: None }.file(file);
        if r.is_err() {
            self.clear();
        }
        r
    }
}

struct Parser<'a> {
    p: &'a mut Profile,
    rate: u32,
    limits: &'a Limits,
    db10: i16,
    /// The sequence being read: its control, and its waits in all.
    open: Option<(u8, u32)>,
}

/// A line's words.
struct Words<'a> {
    rest: &'a [u8],
}

/// A word or a quoted text (raw, its codes not yet read).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a [u8]),
    Quoted(&'a [u8]),
}

impl<'a> Words<'a> {
    fn next(&mut self) -> Result<Option<Token<'a>>, Wrong> {
        let start = self.rest.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(self.rest.len());
        let s = &self.rest[start..];
        let Some(&first) = s.first() else {
            self.rest = s;
            return Ok(None);
        };
        if first == b'#' {
            self.rest = &[];
            return Ok(None);
        }
        if first == b'"' {
            let mut i = 1;
            loop {
                match s.get(i) {
                    None => return Err(Wrong::Text),
                    Some(b'"') => break,
                    Some(b'\\') => i += 2,
                    Some(_) => i += 1,
                }
            }
            self.rest = &s[i + 1..];
            return Ok(Some(Token::Quoted(&s[1..i])));
        }
        let end = s.iter().position(u8::is_ascii_whitespace).unwrap_or(s.len());
        self.rest = &s[end..];
        Ok(Some(Token::Word(&s[..end])))
    }

    fn word(&mut self) -> Result<Option<&'a [u8]>, Wrong> {
        match self.next()? {
            None => Ok(None),
            Some(Token::Word(w)) => Ok(Some(w)),
            Some(Token::Quoted(_)) => Err(Wrong::Word),
        }
    }

    fn need(&mut self) -> Result<&'a [u8], Wrong> {
        self.word()?.ok_or(Wrong::Missing)
    }

    fn quoted(&mut self) -> Result<&'a [u8], Wrong> {
        match self.next()? {
            Some(Token::Quoted(q)) => Ok(q),
            _ => Err(Wrong::Missing),
        }
    }

    fn end(&mut self) -> Result<(), Wrong> {
        if self.next()?.is_some() { Err(Wrong::Missing) } else { Ok(()) }
    }

    /// The rest of the line as it stands, without a comment.
    fn line(&mut self) -> &'a [u8] {
        let end = self.rest.iter().position(|b| *b == b'#').unwrap_or(self.rest.len());
        let s = self.rest[..end].trim_ascii();
        self.rest = &[];
        s
    }
}

/// The bytes of a quoted text.
struct Unquote<'a> {
    s: &'a [u8],
    bad: bool,
}

impl Iterator for Unquote<'_> {
    type Item = u8;
    fn next(&mut self) -> Option<u8> {
        let (&b, rest) = self.s.split_first()?;
        self.s = rest;
        if b != b'\\' {
            return Some(b);
        }
        let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
        let (v, n) = match rest.first() {
            Some(b'n') => (b'\n', 1),
            Some(b'r') => (b'\r', 1),
            Some(b't') => (b'\t', 1),
            Some(b'\\') => (b'\\', 1),
            Some(b'"') => (b'"', 1),
            Some(b'x') => match (hex(rest.get(1)), hex(rest.get(2))) {
                (Some(h), Some(l)) => ((h * 16 + l) as u8, 3),
                _ => {
                    self.bad = true;
                    return None;
                }
            },
            _ => {
                self.bad = true;
                return None;
            }
        };
        self.s = rest.get(n..).unwrap_or(&[]);
        Some(v)
    }
}

/// A number in thousandths and its unit.
fn number(w: &[u8]) -> Result<(u64, &[u8]), Wrong> {
    let digits = |s: &[u8]| s.iter().take_while(|b| b.is_ascii_digit()).count();
    let n = digits(w);
    // Nine digits are enough with every unit (hours may still not fit:
    // `micros`).
    if n == 0 || n > 9 {
        return Err(Wrong::Number);
    }
    let whole = w[..n].iter().fold(0u64, |a, b| a * 10 + u64::from(b - b'0'));
    let mut rest = &w[n..];
    let mut frac = 0;
    if let Some(f) = rest.strip_prefix(b".") {
        let k = digits(f);
        if k == 0 || k > 3 {
            return Err(Wrong::Number);
        }
        frac = f[..k].iter().fold(0u64, |a, b| a * 10 + u64::from(b - b'0')) * 10u64.pow(3 - k as u32);
        rest = &f[k..];
    }
    Ok((whole * 1000 + frac, rest))
}

/// A duration in µs.
fn micros(w: &[u8]) -> Result<u64, Wrong> {
    let (v, unit) = number(w)?;
    let us = match unit {
        b"us" => 1,
        b"ms" => 1_000,
        b"s" => 1_000_000,
        b"min" => 60_000_000,
        b"h" => 3_600_000_000,
        _ => return Err(Wrong::Number),
    };
    v.checked_mul(us).map(|x| x / 1000).ok_or(Wrong::Number)
}

/// A duration in µs that fits 32 bits.
fn micros32(w: &[u8]) -> Result<u32, Wrong> {
    u32::try_from(micros(w)?).map_err(|_| Wrong::Number)
}

/// A frequency in thousandths of a hertz.
fn millihertz(w: &[u8]) -> Result<u64, Wrong> {
    let (v, unit) = number(w)?;
    match unit {
        b"Hz" | b"hz" => Ok(v),
        b"kHz" | b"khz" => Ok(v * 1000),
        _ => Err(Wrong::Number),
    }
}

/// A tone's frequency in whole hertz.
fn tone(w: &[u8]) -> Result<u16, Wrong> {
    let v = millihertz(w)?;
    if v == 0 || v % 1000 != 0 {
        return Err(Wrong::Number);
    }
    u16::try_from(v / 1000).map_err(|_| Wrong::Number)
}

fn per_cent(w: &[u8]) -> Result<i16, Wrong> {
    let (v, unit) = number(w)?;
    if unit != b"%" || v % 1000 != 0 || v > 100_000 {
        return Err(Wrong::Number);
    }
    Ok((v / 1000) as i16)
}

fn count(w: &[u8]) -> Result<u16, Wrong> {
    let (v, unit) = number(w)?;
    if !unit.is_empty() || v % 1000 != 0 || v == 0 {
        return Err(Wrong::Number);
    }
    u16::try_from(v / 1000).map_err(|_| Wrong::Number)
}

fn contact(w: &[u8]) -> Result<Contact, Wrong> {
    match w {
        b"left" => Ok(Contact::Left),
        b"right" => Ok(Contact::Right),
        b"both" => Ok(Contact::Both),
        _ => Err(Wrong::Word),
    }
}

impl From<Refused> for Wrong {
    fn from(r: Refused) -> Wrong {
        Wrong::Refused(r)
    }
}

impl Parser<'_> {
    fn file(&mut self, file: &[u8]) -> Result<(), ProfileError> {
        let err = |line: usize, what| ProfileError { line: line.min(65_535) as u16, what };
        if file.len() > MAX_FILE {
            return Err(err(1, Wrong::TooMuch));
        }
        // A byte-order mark is what some editors put first.
        let file = file.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(file);
        let mut last = 0;
        for (i, l) in file.split(|b| *b == b'\n').enumerate() {
            last = i + 1;
            self.line(l).map_err(|w| err(i + 1, w))?;
        }
        if self.open.is_some() {
            return Err(err(last, Wrong::Sequence));
        }
        if self.p.n == 0 {
            return Err(err(last, Wrong::Empty));
        }
        Ok(())
    }

    fn line(&mut self, l: &[u8]) -> Result<(), Wrong> {
        let l = core::str::from_utf8(l).map_err(|_| Wrong::Text)?;
        if l.chars().any(|c| c.is_control() && c != '\t' && c != '\r') {
            return Err(Wrong::Text);
        }
        let mut w = Words { rest: l.as_bytes() };
        let Some(first) = w.word()? else { return Ok(()) };
        if self.open.is_some() {
            return self.step(first, &mut w);
        }
        match first {
            b"name" | b"adapter" => {
                let t = w.line();
                if t.is_empty() {
                    return Err(Wrong::Missing);
                }
                let max = if first == b"name" { MAX_NAME } else { MAX_ADAPTER };
                let s = self.name(t.iter().copied(), max)?;
                if first == b"name" {
                    self.p.name = s;
                } else {
                    self.p.adapter = s;
                }
                Ok(())
            }
            b"level" => {
                // −x dBFS, in tenths.
                let v = w.need()?;
                let v = match v.strip_prefix(b"-") {
                    Some(v) => v,
                    None if v == b"0" => v,
                    None => return Err(Wrong::Number),
                };
                let (n, unit) = number(v)?;
                if !(unit.is_empty() || unit == b"dB") || n > 90_000 || n % 100 != 0 {
                    return Err(Wrong::Number);
                }
                w.end()?;
                self.db10 = -((n / 100) as i16);
                self.limits.check_level(self.db10)?;
                Ok(())
            }
            b"button" => self.button(&mut w),
            b"toggle" => self.toggle(&mut w),
            b"slider" => self.slider(&mut w),
            b"sequence" => self.sequence(&mut w),
            _ => Err(Wrong::Word),
        }
    }

    /// A name: at most `max` bytes of printable text.
    fn name(&mut self, bytes: impl Iterator<Item = u8>, max: usize) -> Result<Span, Wrong> {
        let s = self.p.push_text(bytes)?;
        if s.len == 0 {
            return Err(Wrong::Missing);
        }
        if usize::from(s.len) > max {
            return Err(Wrong::TooMuch);
        }
        match core::str::from_utf8(self.p.bytes(s)) {
            Ok(t) if !t.chars().any(char::is_control) => Ok(s),
            _ => Err(Wrong::Text),
        }
    }

    fn quoted_text(&mut self, w: &mut Words<'_>, name: bool) -> Result<Span, Wrong> {
        let mut u = Unquote { s: w.quoted()?, bad: false };
        let s = if name { self.name(&mut u, MAX_NAME) } else { self.p.push_text(&mut u) };
        if u.bad { Err(Wrong::Text) } else { s }
    }

    fn add(&mut self, name: Span, on: Contact, kind: Kind) -> Result<u8, Wrong> {
        let n = self.p.n;
        *self.p.controls.get_mut(usize::from(n)).ok_or(Wrong::TooMuch)? = ControlDef { name, on, kind };
        self.p.n += 1;
        Ok(n)
    }

    /// `tone F` after a pulse, or nothing (a plain level); other words are
    /// the caller's.
    fn button(&mut self, w: &mut Words<'_>) -> Result<(), Wrong> {
        let name = self.quoted_text(w, true)?;
        let on = contact(w.need()?)?;
        let kind = match w.need()? {
            b"pulse" => {
                let width_us = micros32(w.need()?)?;
                let mut p = Pulses { width_us, period_us: width_us, count: 1, tone: 0, db10: self.db10 };
                let mut every = false;
                while let Some(o) = w.word()? {
                    match o {
                        b"every" => {
                            p.period_us = micros32(w.need()?)?;
                            every = true;
                        }
                        b"times" => p.count = count(w.need()?)?,
                        b"tone" => p.tone = tone(w.need()?)?,
                        _ => return Err(Wrong::Word),
                    }
                }
                if !every {
                    if p.count > 1 {
                        return Err(Wrong::Missing);
                    }
                    // Room for the edge after a single pulse.
                    p.period_us = p.period_us.saturating_mul(2);
                }
                Signal::Pulses(p).check(self.rate, self.limits)?;
                Kind::Pulse(p)
            }
            k @ (b"serial" | b"fsk") => {
                let line = if k == b"fsk" {
                    Line::Fsk
                } else {
                    let baud = count(w.need()?)?;
                    if !BAUDS.contains(&baud) {
                        return Err(Wrong::Number);
                    }
                    Line::Uart { baud, invert: false }
                };
                let text = self.quoted_text(w, false)?;
                let line = match (w.word()?, line) {
                    (None, l) => l,
                    (Some(b"inverted"), Line::Uart { baud, .. }) => Line::Uart { baud, invert: true },
                    _ => return Err(Wrong::Word),
                };
                let s = Serial { line, db10: self.db10 };
                if usize::from(text.len) > MAX_BYTES {
                    return Err(Wrong::TooMuch);
                }
                s.check(self.p.bytes(text), self.rate, self.limits)?;
                Kind::Send { s, text }
            }
            _ => return Err(Wrong::Word),
        };
        w.end()?;
        self.add(name, on, kind).map(|_| ())
    }

    fn toggle(&mut self, w: &mut Words<'_>) -> Result<(), Wrong> {
        let name = self.quoted_text(w, true)?;
        let on = contact(w.need()?)?;
        let s = match w.need()? {
            b"tone" => Signal::Tone { hz: tone(w.need()?)?, db10: self.db10, part: 1000 },
            // A constant level: known, and refused until it is measured.
            b"dc" => Signal::Level { db10: self.db10 },
            _ => return Err(Wrong::Word),
        };
        w.end()?;
        s.check(self.rate, self.limits)?;
        self.add(name, on, Kind::Toggle(s)).map(|_| ())
    }

    fn slider(&mut self, w: &mut Words<'_>) -> Result<(), Wrong> {
        let name = self.quoted_text(w, true)?;
        let on = contact(w.need()?)?;
        let kind = w.need()?;
        let servo = kind == b"servo";
        let mut period_us = 0;
        match kind {
            b"servo" | b"level" => {}
            b"pwm" => {
                let f = millihertz(w.need()?)?;
                if !(1_000..=10_000_000).contains(&f) {
                    return Err(Wrong::Number);
                }
                period_us = (1_000_000_000 / f) as u32;
            }
            _ => return Err(Wrong::Word),
        }
        let value = |w: &[u8]| -> Result<i16, Wrong> {
            if servo { i16::try_from(micros(w)?).map_err(|_| Wrong::Number) } else { per_cent(w) }
        };
        let (min, max) = (value(w.need()?)?, value(w.need()?)?);
        let mut step = if servo { 10 } else { 5 };
        let mut start = if servo { min.midpoint(max) } else { min };
        let mut hz = 0;
        while let Some(o) = w.word()? {
            match o {
                b"start" => start = value(w.need()?)?,
                b"step" => step = value(w.need()?)?,
                b"tone" if !servo => hz = tone(w.need()?)?,
                _ => return Err(Wrong::Word),
            }
        }
        if min >= max || step < 1 || step > max - min || !(min..=max).contains(&start) {
            return Err(Wrong::Number);
        }
        let what = match kind {
            b"servo" => {
                if u32::from(min.unsigned_abs()) < SERVO_US.0 || u32::from(max.unsigned_abs()) > SERVO_US.1 {
                    return Err(Wrong::Number);
                }
                What::Servo
            }
            b"pwm" => What::Duty { period_us, tone: hz },
            // Without a tone it would be a constant level.
            _ if hz == 0 => return Err(Wrong::Refused(Refused::Dc)),
            _ => What::Level { tone: hz },
        };
        let c = ControlDef { name, on, kind: Kind::Slider { what, min, max, step, start, db10: self.db10 } };
        // Every value it can take (the ends are the worst, but the list is
        // short).
        for v in min..=max {
            c.signal(v).check(self.rate, self.limits)?;
        }
        self.add(name, on, c.kind).map(|_| ())
    }

    fn sequence(&mut self, w: &mut Words<'_>) -> Result<(), Wrong> {
        let name = self.quoted_text(w, true)?;
        let mut repeat = 1;
        if let Some(o) = w.word()? {
            if o != b"repeat" {
                return Err(Wrong::Word);
            }
            let n = w.need()?;
            repeat = if n == b"forever" { 0 } else { count(n)? };
        }
        w.end()?;
        let first = self.p.n_steps;
        let c = self.add(name, Contact::Both, Kind::Sequence { first, len: 0, repeat })?;
        self.open = Some((c, 0));
        Ok(())
    }

    /// The control a step names, above the sequence.
    fn named(&self, w: &mut Words<'_>, seq: u8) -> Result<u8, Wrong> {
        let q = w.quoted()?;
        let i = (0..seq).find(|&i| {
            let mut u = Unquote { s: q, bad: false };
            let have = self.p.label(usize::from(i)).as_bytes();
            have.iter().all(|b| u.next() == Some(*b)) && u.next().is_none() && !u.bad
        });
        i.ok_or(Wrong::Name)
    }

    fn step(&mut self, first: &[u8], w: &mut Words<'_>) -> Result<(), Wrong> {
        let Some((seq, total)) = self.open else { return Ok(()) };
        if first == b"end" {
            w.end()?;
            self.open = None;
            let n = self.p.n_steps;
            let Some(ControlDef { kind: Kind::Sequence { first, len, repeat }, .. }) =
                self.p.controls.get_mut(usize::from(seq))
            else {
                return Err(Wrong::Sequence);
            };
            *len = n - *first;
            if *len == 0 || (*repeat != 1 && total < MIN_PASS_MS) {
                return Err(Wrong::Sequence);
            }
            return Ok(());
        }
        let kind = |p: &Profile, c: u8| p.control(usize::from(c)).map(|c| c.kind);
        let s = match first {
            b"wait" => {
                let us = micros(w.need()?)?;
                let ms = u32::try_from(us / 1000).map_err(|_| Wrong::Number)?;
                if us % 1000 != 0 || ms == 0 || ms > MAX_WAIT_MS {
                    return Err(Wrong::Number);
                }
                self.open = Some((seq, total.saturating_add(ms)));
                Step::Wait(ms)
            }
            b"press" => {
                let c = self.named(w, seq)?;
                match kind(self.p, c) {
                    Some(Kind::Pulse(_) | Kind::Send { .. }) => Step::Press(c),
                    _ => return Err(Wrong::Name),
                }
            }
            b"on" | b"off" => {
                let c = self.named(w, seq)?;
                match kind(self.p, c) {
                    Some(Kind::Toggle(_) | Kind::Slider { .. }) if first == b"on" => Step::On(c),
                    Some(Kind::Toggle(_) | Kind::Slider { .. }) => Step::Off(c),
                    _ => return Err(Wrong::Name),
                }
            }
            b"set" => {
                let c = self.named(w, seq)?;
                let Some(Kind::Slider { what, min, max, .. }) = kind(self.p, c) else {
                    return Err(Wrong::Name);
                };
                let v = w.need()?;
                let v = if what == What::Servo {
                    i16::try_from(micros(v)?).map_err(|_| Wrong::Number)?
                } else {
                    per_cent(v)?
                };
                if !(min..=max).contains(&v) {
                    return Err(Wrong::Number);
                }
                Step::Set(c, v)
            }
            _ => return Err(Wrong::Word),
        };
        w.end()?;
        *self.p.steps.get_mut(usize::from(self.p.n_steps)).ok_or(Wrong::TooMuch)? = s;
        self.p.n_steps += 1;
        Ok(())
    }
}
