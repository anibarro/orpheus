//! A carrier keyed on and off by a list of segments.
//!
//! ```
//! use orpheus_jack::keyed::{Carrier, Code, Keyed, Segment};
//! use orpheus_jack::{SILENCE, limits::Limits};
//!
//! // 38 kHz for an IR LED pair between left and right, at 48 kHz.
//! let carrier = Carrier::antiphase(38_000, 48_000, 0, &Limits::UNMEASURED).unwrap();
//! let mut code = Code::<128>::new(carrier);
//! code.extend_first([(true, 432), (false, 216), (true, 27), (false, 1920)]).unwrap();
//! code.extend_repeat([(true, 432), (false, 4000)]).unwrap();
//! let mut k = Keyed::new(code, true);          // the key is down
//! let mut block = [SILENCE; 256];
//! let n = k.render(&mut block);                // 256: more follows
//! k.release();                                 // the frame being sent is finished
//! while k.render(&mut block) == block.len() {} // short: the end, rest silent
//! assert!(k.finished());
//! ```
//!
//! * A [`Segment`] is a state (carrier on or off) and a duration in
//!   samples: the protocol's encoder decides the rounding ([`Clock`] keeps
//!   a list of microsecond durations from drifting).
//! * The *first* list is sent once, whole, however short the key press.
//!   Then the *repeat* list is sent again and again while the key is held
//!   ([`Keyed::release`] ends it after the list being sent), at least
//!   [`Code::min_repeats`] times.
//! * The carrier starts at the same phase at the start of every mark, so
//!   two equal marks are equal sample for sample, and it goes on through
//!   neighbouring marks (a long mark may be given in pieces).
//! * [`Carrier::antiphase`]: the LED pair of an IR adapter sits between
//!   the two contacts, one LED each way round. With the left and right
//!   signals in opposite phase at *half* the carrier frequency each LED
//!   lights in its half wave, so light comes at the full carrier
//!   frequency from a 48 kHz DAC.

use orpheus_synth::math::sin_phase;

use crate::level::{gain, quantize};
use crate::limits::{Limits, Refused};
use crate::{Frame, SILENCE};

/// The carrier on or off for a number of samples.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    /// The carrier is on (a mark), else silence (a space).
    pub on: bool,
    /// How long, samples.
    pub samples: u32,
}

impl From<(bool, u32)> for Segment {
    fn from((on, samples): (bool, u32)) -> Self {
        Segment { on, samples }
    }
}

/// A sine carrier on the two contacts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Carrier {
    /// Phase step per sample (2³² = one turn).
    inc: u32,
    /// Amplitude on the left and right contact, −1..=1 (a negative one is
    /// the opposite phase).
    amp: [f32; 2],
}

/// Highest tone the DAC makes cleanly, as a fraction of the sample rate.
const MAX_TONE: (u64, u64) = (45, 100);

fn phase_inc(num: u64, den: u64) -> Option<u32> {
    // Within 0 < num/den ≤ MAX_TONE.
    if num == 0 || den == 0 || num * MAX_TONE.1 > den * MAX_TONE.0 {
        return None;
    }
    Some((((num << 32) + den / 2) / den) as u32)
}

impl Carrier {
    /// The carrier of an IR adapter: `hz` seen by the LED pair, made as
    /// `hz`/2 in opposite phase on left and right, at peak `level_db10`.
    /// At 48 kHz up to 43.2 kHz.
    ///
    /// # Errors
    /// [`Refused`] when the rate, the level or the frequency is not
    /// possible.
    pub fn antiphase(hz: u32, rate: u32, level_db10: i16, limits: &Limits) -> Result<Carrier, Refused> {
        limits.check_rate(rate)?;
        limits.check_level(level_db10)?;
        let inc = phase_inc(u64::from(hz), 2 * u64::from(rate)).ok_or(Refused::Frequency)?;
        let a = gain(level_db10);
        Ok(Carrier { inc, amp: [a, -a] })
    }

    /// The same tone of `hz` on the contacts chosen (left, right), for an
    /// adapter that detects a tone.
    ///
    /// # Errors
    /// [`Refused`] when the rate, the level or the frequency is not
    /// possible.
    pub fn tone(
        hz: u32,
        rate: u32,
        level_db10: i16,
        on: [bool; 2],
        limits: &Limits,
    ) -> Result<Carrier, Refused> {
        limits.check_rate(rate)?;
        limits.check_level(level_db10)?;
        let inc = phase_inc(u64::from(hz), u64::from(rate)).ok_or(Refused::Frequency)?;
        let a = gain(level_db10);
        Ok(Carrier { inc, amp: on.map(|o| if o { a } else { 0.0 }) })
    }

    /// The frame at `phase`.
    #[inline]
    fn at(&self, phase: u32) -> Frame {
        let s = sin_phase(phase);
        self.amp.map(|a| quantize(a * s))
    }
}

/// Microsecond durations to samples without drift: each edge is rounded to
/// the nearest sample of its exact time, so a list of any length is never
/// more than half a sample off.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    rate: u32,
    /// Time of the last edge, µs.
    us: u64,
    /// The same edge, samples.
    at: u64,
}

impl Clock {
    #[must_use]
    pub const fn new(rate: u32) -> Clock {
        Clock { rate, us: 0, at: 0 }
    }

    /// The segment of the next `us` microseconds.
    pub fn segment(&mut self, on: bool, us: u32) -> Segment {
        self.us += u64::from(us);
        let edge = (self.us * u64::from(self.rate) + 500_000) / 1_000_000;
        let samples = (edge - self.at) as u32;
        self.at = edge;
        Segment { on, samples }
    }
}

/// Longest segment of one piece, samples (a longer one takes several).
const LONGEST: u32 = 0x7FFF;

/// What to send: a carrier, the first list, the repeat list. `N` segments
/// in both together, 2 bytes each; segments of no samples are left out.
#[derive(Clone, Copy, Debug)]
pub struct Code<const N: usize> {
    carrier: Carrier,
    /// The first list, then the repeat list. Bit 15: on; 15 bits of
    /// samples.
    items: [u16; N],
    /// Length of the first list, of both.
    first: u16,
    len: u16,
    /// Repeat lists sent even when the key is released at once (a protocol
    /// that wants every code three times has 2 here).
    pub min_repeats: u16,
}

/// What is in it, not what an earlier code left behind the end.
impl<const N: usize> PartialEq for Code<N> {
    fn eq(&self, o: &Self) -> bool {
        self.carrier == o.carrier
            && self.list(false) == o.list(false)
            && self.list(true) == o.list(true)
            && self.min_repeats == o.min_repeats
    }
}

impl<const N: usize> Code<N> {
    /// Nothing to send yet.
    #[must_use]
    pub const fn new(carrier: Carrier) -> Self {
        Code { carrier, items: [0; N], first: 0, len: 0, min_repeats: 0 }
    }

    /// Nothing, with a carrier that is silent: a place for
    /// [`Code::reset`] and [`Code::copy_from`].
    #[must_use]
    pub const fn empty() -> Self {
        Code::new(Carrier { inc: 0, amp: [0.0; 2] })
    }

    /// Empty it for another code, where it is: a code is some KB, too much
    /// to pass by value on a small stack.
    pub fn reset(&mut self, carrier: Carrier) {
        self.carrier = carrier;
        self.first = 0;
        self.len = 0;
        self.min_repeats = 0;
    }

    /// Become `o`; only the segments it has are copied.
    pub fn copy_from(&mut self, o: &Self) {
        self.reset(o.carrier);
        let n = usize::from(o.len);
        if let (Some(d), Some(s)) = (self.items.get_mut(..n), o.items.get(..n)) {
            d.copy_from_slice(s);
            self.first = o.first;
            self.len = o.len;
        }
        self.min_repeats = o.min_repeats;
    }

    /// The first or the repeat list.
    fn list(&self, repeat: bool) -> &[u16] {
        let (a, b) = if repeat { (self.first, self.len) } else { (0, self.first) };
        self.items.get(usize::from(a)..usize::from(b)).unwrap_or(&[])
    }

    fn get(&self, repeat: bool, i: u16) -> Option<Segment> {
        let v = *self.list(repeat).get(usize::from(i))?;
        Some(Segment { on: v & 0x8000 != 0, samples: u32::from(v & 0x7FFF) })
    }

    fn push(&mut self, repeat: bool, s: Segment) -> Result<(), Refused> {
        let mut left = s.samples;
        let on = if s.on { 0x8000 } else { 0 };
        while left > 0 {
            let n = left.min(LONGEST);
            let end = usize::from(self.len);
            if end >= N {
                return Err(Refused::TooLong);
            }
            let at = if repeat { end } else { usize::from(self.first) };
            if at < end {
                // The repeat list makes room.
                self.items.copy_within(at..end, at + 1);
            }
            if let Some(x) = self.items.get_mut(at) {
                *x = on | n as u16;
            }
            self.len += 1;
            self.first += u16::from(!repeat);
            left -= n;
        }
        Ok(())
    }

    /// Add segments to the list sent once.
    ///
    /// # Errors
    /// [`Refused::TooLong`] when they do not fit in `N`; what fitted stays.
    pub fn extend_first<S: Into<Segment>>(
        &mut self,
        list: impl IntoIterator<Item = S>,
    ) -> Result<(), Refused> {
        list.into_iter().try_for_each(|s| self.push(false, s.into()))
    }

    /// Add segments to the list sent while the key is held.
    ///
    /// # Errors
    /// [`Refused::TooLong`] when they do not fit in `N`; what fitted stays.
    pub fn extend_repeat<S: Into<Segment>>(
        &mut self,
        list: impl IntoIterator<Item = S>,
    ) -> Result<(), Refused> {
        list.into_iter().try_for_each(|s| self.push(true, s.into()))
    }

    /// While held, send the first list again (codes without a repeat frame
    /// of their own).
    ///
    /// # Errors
    /// [`Refused::TooLong`] when it does not fit twice; the repeat list is
    /// empty then.
    pub fn repeat_first(&mut self) -> Result<(), Refused> {
        let n = usize::from(self.first);
        self.len = self.first;
        if 2 * n > N {
            return Err(Refused::TooLong);
        }
        self.items.copy_within(..n, n);
        self.len *= 2;
        Ok(())
    }

    /// Length of the first and the repeat list, samples.
    #[must_use]
    pub fn samples(&self) -> (u64, u64) {
        let sum = |l: &[u16]| l.iter().map(|v| u64::from(v & 0x7FFF)).sum();
        (sum(self.list(false)), sum(self.list(true)))
    }
}

/// A [`Code`] being sent.
#[derive(Clone, Copy, Debug)]
pub struct Keyed<const N: usize> {
    code: Code<N>,
    held: bool,
    /// In the repeat list (else the first).
    repeating: bool,
    /// Next segment of the list.
    next: u16,
    /// The segment being sent: on, samples left.
    on: bool,
    left: u32,
    phase: u32,
    /// Repeat lists sent whole.
    sent: u16,
    done: bool,
}

impl<const N: usize> Keyed<N> {
    /// Start sending `code`; `held`: the key is down (else once).
    #[must_use]
    pub fn new(code: Code<N>, held: bool) -> Self {
        Keyed { code, held, repeating: false, next: 0, on: false, left: 0, phase: 0, sent: 0, done: false }
    }

    /// Nothing to send (finished), for [`Keyed::start`].
    #[must_use]
    pub const fn idle() -> Self {
        Keyed {
            code: Code::empty(),
            held: false,
            repeating: false,
            next: 0,
            on: false,
            left: 0,
            phase: 0,
            sent: 0,
            done: true,
        }
    }

    /// Start sending `code` instead of whatever is being sent: [`Keyed::new`]
    /// in place.
    pub fn start(&mut self, code: &Code<N>, held: bool) {
        self.code.copy_from(code);
        self.held = held;
        self.repeating = false;
        self.next = 0;
        self.on = false;
        self.left = 0;
        self.phase = 0;
        self.sent = 0;
        self.done = false;
    }

    /// The key came up: the list being sent is finished, then (after
    /// [`Code::min_repeats`]) it ends.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// End now, whatever is being sent.
    pub fn cancel(&mut self) {
        self.held = false;
        self.done = true;
    }

    /// Nothing more to send.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.done
    }

    /// Repeat lists sent whole so far.
    #[must_use]
    pub fn repeats(&self) -> u16 {
        self.sent
    }

    /// The next segment, or the end.
    fn advance(&mut self) -> bool {
        loop {
            if let Some(s) = self.code.get(self.repeating, self.next) {
                self.next += 1;
                if s.on && !self.on {
                    // Half a step in: the first and the last sample of a
                    // half wave are equally far from the zero crossing.
                    self.phase = self.code.carrier.inc / 2;
                }
                self.on = s.on;
                self.left = s.samples;
                return true;
            }
            if self.repeating {
                self.sent = self.sent.saturating_add(1);
            }
            let more = self.held || self.sent < self.code.min_repeats;
            if !more || self.code.list(true).is_empty() {
                self.done = true;
                return false;
            }
            self.repeating = true;
            self.next = 0;
        }
    }

    /// The next frames. Returns how many belong to the code: fewer than
    /// `out.len()` at its end, the rest of `out` is silent.
    pub fn render(&mut self, out: &mut [Frame]) -> usize {
        let mut n = 0;
        while n < out.len() {
            if self.done || (self.left == 0 && !self.advance()) {
                break;
            }
            let k = (self.left as usize).min(out.len() - n);
            let piece = &mut out[n..n + k];
            if self.on {
                for f in piece {
                    *f = self.code.carrier.at(self.phase);
                    self.phase = self.phase.wrapping_add(self.code.carrier.inc);
                }
            } else {
                piece.fill(SILENCE);
            }
            self.left -= k as u32;
            n += k;
        }
        if let Some(rest) = out.get_mut(n..) {
            rest.fill(SILENCE);
        }
        n
    }
}
