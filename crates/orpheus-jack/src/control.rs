//! Control signals for adapters (05 §7.19): each contact on its own.
//!
//! * [`Signal::Tone`]: a steady tone while on. It is the "level" and the
//!   "gate" of an output that has not been measured for constant levels:
//!   the adapter rectifies it, the amplitude is the level.
//! * [`Pulses`]: a pulse, a train, PWM, a hobby servo's signal; as a
//!   plain level (short enough for [`crate::guard`]) or as a gated tone.
//! * [`Serial`]: bytes as UART frames (8N1) or Bell 202 style tones.
//! * [`Signal::Level`]: a constant level; refused until U-AUD-15 is
//!   measured.
//!
//! Edges fall on their sample. The width of a plain pulse is kept to
//! 1/256 of a sample: the last sample is as high as the part of it the
//! pulse covers (a servo's 1,500 µs are 72 samples at 48 kHz, 10 µs more
//! are 0.48 of one).

use orpheus_synth::math::sin_phase;

use crate::Frame;
use crate::guard::{HOLD_US, MEAN_MAX, TAU_MS};
use crate::level::{gain, quantize};
use crate::limits::{Limits, Refused};

/// The left contact, the right one, or both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Contact {
    Left,
    Right,
    Both,
}

impl Contact {
    /// Whether contact `c` (0 left, 1 right) is one of them.
    #[must_use]
    pub const fn has(self, c: usize) -> bool {
        matches!((self, c), (Contact::Both, _) | (Contact::Left, 0) | (Contact::Right, 1))
    }
}

/// Pulses of one width.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pulses {
    pub width_us: u32,
    /// From one start to the next.
    pub period_us: u32,
    /// How many (0: until stopped).
    pub count: u16,
    /// A tone of this many hertz while the pulse is on (0: a plain level).
    pub tone: u16,
    pub db10: i16,
}

/// What a contact gives until told otherwise.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Signal {
    #[default]
    Off,
    /// A constant level.
    Level {
        db10: i16,
    },
    /// A tone; `part` thousandths of the level's amplitude.
    Tone {
        hz: u16,
        db10: i16,
        part: u16,
    },
    Pulses(Pulses),
}

/// A hobby servo's period.
pub const SERVO_PERIOD_US: u32 = 20_000;
/// A hobby servo's narrowest and widest pulse.
pub const SERVO_US: (u32, u32) = (500, 2500);
/// Longest pulse or period: an hour.
const LONGEST_US: u32 = 3_600_000_000;

impl Signal {
    /// A hobby servo's signal: a pulse of `width_us` every 20 ms.
    #[must_use]
    pub const fn servo(width_us: u32, db10: i16) -> Signal {
        Signal::Pulses(Pulses { width_us, period_us: SERVO_PERIOD_US, count: 0, tone: 0, db10 })
    }

    /// Whether the output may give this at `rate`.
    ///
    /// # Errors
    /// See [`Refused`]; [`Refused::Dc`] for a plain level that stands too
    /// long or leaves too much of a constant part.
    pub fn check(&self, rate: u32, l: &Limits) -> Result<(), Refused> {
        let tone_ok = |hz: u16| {
            if hz >= 20 && u32::from(hz) * 100 <= rate * 45 { Ok(()) } else { Err(Refused::Frequency) }
        };
        match *self {
            Signal::Off => Ok(()),
            Signal::Level { db10 } => {
                l.check_level(db10)?;
                if l.dc { Ok(()) } else { Err(Refused::Dc) }
            }
            Signal::Tone { hz, db10, .. } => {
                l.check_level(db10)?;
                tone_ok(hz)
            }
            Signal::Pulses(p) => {
                l.check_level(p.db10)?;
                if p.width_us == 0
                    || p.period_us < p.width_us
                    || p.period_us > LONGEST_US
                    || crate::samples(p.period_us, rate) < 2
                {
                    return Err(Refused::Timing);
                }
                if p.tone > 0 {
                    return tone_ok(p.tone);
                }
                if l.dc {
                    return Ok(());
                }
                // The average settles at the duty's share and moves up by
                // at most a pulse's worth above it.
                let (w, t) = (p.width_us as f32, p.period_us as f32);
                let mean = gain(p.db10) * (w / t + w / (TAU_MS * 1000) as f32);
                if p.width_us > HOLD_US / 100 * 98 || p.width_us == p.period_us || mean > MEAN_MAX * 0.95 {
                    return Err(Refused::Dc);
                }
                Ok(())
            }
        }
    }
}

/// How bytes become a signal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Line {
    /// Start bit, eight bits (lowest first), stop bit: the level for 1,
    /// its negative for 0 (`invert`: the other way round, as RS-232).
    /// Silence before and after: the adapter's comparator keeps the 1.
    Uart { baud: u16, invert: bool },
    /// The same frames at 1,200 baud, 1,200 Hz for 1 and 2,200 Hz for 0,
    /// the phase going on (Bell 202's tones).
    Fsk,
}

/// UART speeds offered.
pub const BAUDS: [u16; 6] = [300, 600, 1200, 2400, 4800, 9600];
/// FSK tones for 1 and 0, and the speed.
pub const FSK_HZ: (u32, u32) = (1200, 2200);
pub const FSK_BAUD: u32 = 1200;
/// Most bytes of one message.
pub const MAX_BYTES: usize = 64;

/// A serial line's settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Serial {
    pub line: Line,
    pub db10: i16,
}

impl Serial {
    const fn baud(self) -> u32 {
        match self.line {
            Line::Uart { baud, .. } => baud as u32,
            Line::Fsk => FSK_BAUD,
        }
    }

    /// Bits of 1 before the first start bit and after the last stop bit.
    const fn pad(self) -> (u32, u32) {
        match self.line {
            Line::Uart { .. } => (2, 1),
            Line::Fsk => (24, 4),
        }
    }

    /// Whether these bytes may be sent.
    ///
    /// # Errors
    /// [`Refused::Dc`] when the text leaves too much of a constant part at
    /// this level and speed (FSK never does).
    pub fn check(&self, bytes: &[u8], rate: u32, l: &Limits) -> Result<(), Refused> {
        l.check_level(self.db10)?;
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(Refused::TooLong);
        }
        let Line::Uart { baud, .. } = self.line else { return Ok(()) };
        if !BAUDS.contains(&baud) || rate < 44_100 {
            return Err(Refused::Timing);
        }
        if l.dc {
            return Ok(());
        }
        // The guard's average, bit by bit.
        let k = 1000.0 / (f32::from(baud) * TAU_MS as f32);
        let g = gain(self.db10);
        let mut mean = 0f32;
        for i in 0..self.bits(bytes.len()) {
            mean += (if self.bit(bytes, i) { g } else { -g } - mean) * k;
            if mean.abs() > MEAN_MAX * 0.9 {
                return Err(Refused::Dc);
            }
        }
        Ok(())
    }

    /// Bits of a message of `n` bytes, with the padding.
    fn bits(self, n: usize) -> u32 {
        let (a, b) = self.pad();
        a + b + 10 * n as u32
    }

    /// Bit `i` of the message.
    fn bit(self, bytes: &[u8], i: u32) -> bool {
        let Some(i) = i.checked_sub(self.pad().0) else { return true };
        let Some(&b) = bytes.get((i / 10) as usize) else { return true };
        match i % 10 {
            0 => false,
            9 => true,
            k => b >> (k - 1) & 1 != 0,
        }
    }
}

/// A signal's place in time.
#[derive(Clone, Copy, Debug, Default)]
struct Play {
    /// Samples into the period.
    at: u32,
    /// Pulses begun.
    n: u16,
    phase: u32,
}

/// A signal ready to render.
#[derive(Clone, Copy, Debug, Default)]
struct Ready {
    signal: Signal,
    /// Amplitude now and wanted.
    amp: f32,
    to: f32,
    inc: u32,
    /// Pulse width in 1/256 samples (this pulse, the next one); period in
    /// samples.
    width: u32,
    want: u32,
    period: u32,
    p: Play,
}

fn inc(hz: u32, rate: u32) -> u32 {
    ((u64::from(hz) << 32) / u64::from(rate.max(1))) as u32
}

impl Ready {
    fn new(signal: Signal, rate: u32) -> Ready {
        let mut r = Ready { signal, ..Ready::default() };
        match signal {
            Signal::Off => {}
            Signal::Level { db10 } => r.to = gain(db10),
            Signal::Tone { hz, db10, part } => {
                r.to = gain(db10) * f32::from(part.min(1000)) / 1000.0;
                r.inc = inc(u32::from(hz), rate);
            }
            Signal::Pulses(p) => {
                r.to = gain(p.db10);
                r.inc = inc(u32::from(p.tone), rate);
                r.period = crate::samples(p.period_us, rate).max(1);
                let w = u64::from(p.width_us) * u64::from(rate) * 256 / 1_000_000;
                // A gated tone switches on whole samples.
                let w = if p.tone > 0 { (w + 128) & !255 } else { w };
                r.width = w.clamp(1, (u64::from(r.period) * 256).min(u64::from(u32::MAX))) as u32;
                r.want = r.width;
            }
        }
        r.amp = r.to;
        r
    }

    /// Whether `s` is this signal with another amount (level, width), so
    /// that it can go on without a break.
    fn like(&self, s: &Signal) -> bool {
        match (self.signal, *s) {
            (Signal::Tone { hz: a, .. }, Signal::Tone { hz: b, .. }) => a == b,
            (Signal::Pulses(a), Signal::Pulses(b)) => {
                a.period_us == b.period_us && a.tone == b.tone && a.count == 0 && b.count == 0
            }
            _ => false,
        }
    }

    /// The next sample; `None` when a counted train is over.
    fn next(&mut self) -> Option<f32> {
        match self.signal {
            Signal::Off => Some(0.0),
            Signal::Level { .. } => Some(self.to),
            Signal::Tone { .. } => {
                self.amp += (self.to - self.amp) * 0.02;
                let v = sin_phase(self.p.phase);
                self.p.phase = self.p.phase.wrapping_add(self.inc);
                Some(v * self.amp)
            }
            Signal::Pulses(p) => {
                if self.p.at == 0 {
                    if p.count > 0 && self.p.n >= p.count {
                        return None;
                    }
                    self.p.n = if p.count > 0 { self.p.n + 1 } else { 0 };
                    self.p.phase = self.inc / 2;
                    // A changed width or level counts from the next pulse
                    // on: taken at once, a wider one would give the pulse
                    // just ended a second part.
                    self.width = self.want;
                    self.amp = self.to;
                }
                let covered = (u64::from(self.width).saturating_sub(u64::from(self.p.at) * 256)).min(256);
                self.p.at += 1;
                if self.p.at >= self.period {
                    self.p.at = 0;
                }
                let v = covered as f32 / 256.0 * self.amp;
                if p.tone == 0 {
                    return Some(v);
                }
                let s = sin_phase(self.p.phase);
                self.p.phase = self.p.phase.wrapping_add(self.inc);
                Some(v * s)
            }
        }
    }

    /// A counted train whose last pulse is out (the rest of its period
    /// need not be waited for).
    fn over(&self) -> bool {
        match self.signal {
            Signal::Pulses(p) => {
                p.count > 0
                    && self.p.n >= p.count
                    && (self.p.at == 0 || u64::from(self.p.at) * 256 >= u64::from(self.width))
            }
            _ => false,
        }
    }
}

/// A message being sent.
#[derive(Clone, Copy, Debug)]
struct Message {
    on: Contact,
    s: Serial,
    buf: [u8; MAX_BYTES],
    len: u8,
    bit: u32,
    /// Samples sent.
    at: u32,
    phase: u32,
}

/// What a contact is doing, for the screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Doing {
    #[default]
    Off,
    Level,
    Tone,
    Pulses,
    Serial,
}

/// Both contacts.
#[derive(Clone, Copy, Debug)]
pub struct Control {
    rate: u32,
    base: [Ready; 2],
    /// Counted pulses, over the base signal while they last.
    shot: [Option<Ready>; 2],
    msg: Option<Message>,
}

impl Control {
    #[must_use]
    pub fn new(rate: u32) -> Control {
        Control { rate, base: [Ready::default(); 2], shot: [None; 2], msg: None }
    }

    /// Give `s` on a contact until told otherwise (counted pulses: once,
    /// then what was there before).
    ///
    /// # Errors
    /// When the output may not ([`Signal::check`]); nothing changes then.
    pub fn set(&mut self, on: Contact, s: Signal, l: &Limits) -> Result<(), Refused> {
        s.check(self.rate, l)?;
        for c in (0..2).filter(|c| on.has(*c)) {
            let r = Ready::new(s, self.rate);
            if matches!(s, Signal::Pulses(p) if p.count > 0) {
                self.shot[c] = Some(r);
            } else if self.base[c].like(&s) {
                let b = &mut self.base[c];
                (b.signal, b.to, b.want) = (s, r.to, r.want);
            } else {
                self.base[c] = r;
            }
        }
        Ok(())
    }

    /// Send bytes on a contact, over what it gives. `Ok(false)`: another
    /// message is still being sent.
    ///
    /// # Errors
    /// When the output may not ([`Serial::check`]).
    pub fn send(&mut self, on: Contact, s: Serial, bytes: &[u8], l: &Limits) -> Result<bool, Refused> {
        s.check(bytes, self.rate, l)?;
        if self.msg.is_some() {
            return Ok(false);
        }
        let mut buf = [0; MAX_BYTES];
        for (d, b) in buf.iter_mut().zip(bytes) {
            *d = *b;
        }
        self.msg = Some(Message { on, s, buf, len: bytes.len() as u8, bit: 0, at: 0, phase: 0 });
        Ok(true)
    }

    /// Whether a message is being sent.
    #[must_use]
    pub fn sending(&self) -> bool {
        self.msg.is_some()
    }

    /// Everything off, at once.
    pub fn off(&mut self) {
        *self = Control::new(self.rate);
    }

    /// Nothing on either contact.
    #[must_use]
    pub fn quiet(&self) -> bool {
        (0..2).all(|c| self.doing(c) == Doing::Off)
    }

    /// What contact `c` is doing.
    #[must_use]
    pub fn doing(&self, c: usize) -> Doing {
        if self.msg.is_some_and(|m| m.on.has(c)) {
            return Doing::Serial;
        }
        if self.shot[c].is_some() {
            return Doing::Pulses;
        }
        match self.base[c].signal {
            Signal::Off => Doing::Off,
            Signal::Level { .. } => Doing::Level,
            Signal::Tone { .. } => Doing::Tone,
            Signal::Pulses(_) => Doing::Pulses,
        }
    }

    /// The next sample of the message.
    fn message(&mut self) -> Option<f32> {
        let m = self.msg.as_mut()?;
        let bytes = m.buf.get(..usize::from(m.len))?;
        if m.bit >= m.s.bits(bytes.len()) {
            self.msg = None;
            return None;
        }
        let one = m.s.bit(bytes, m.bit);
        let v = match m.s.line {
            Line::Uart { invert, .. } => {
                if one != invert {
                    1.0
                } else {
                    -1.0
                }
            }
            Line::Fsk => {
                let v = sin_phase(m.phase);
                m.phase = m.phase.wrapping_add(inc(if one { FSK_HZ.0 } else { FSK_HZ.1 }, self.rate));
                v
            }
        };
        m.at += 1;
        // Bit `i` ends at the sample nearest (i + 1) × rate / baud.
        let baud = m.s.baud();
        let edge = ((m.bit + 1) * 2 * self.rate + baud) / (2 * baud);
        if m.at >= edge {
            m.bit += 1;
        }
        Some(v * gain(m.s.db10))
    }

    /// The next frame.
    pub fn frame(&mut self) -> Frame {
        let on = self.msg.map(|m| m.on);
        let msg = self.message();
        let mut f = [0i16; 2];
        for (c, o) in f.iter_mut().enumerate() {
            let mut v = self.base[c].next().unwrap_or(0.0);
            if let Some(s) = &mut self.shot[c] {
                v = s.next().unwrap_or(0.0);
                if s.over() {
                    self.shot[c] = None;
                }
            }
            if let (Some(m), Some(on)) = (msg, on)
                && on.has(c)
            {
                v = m;
            }
            *o = quantize(v);
        }
        f
    }
}
