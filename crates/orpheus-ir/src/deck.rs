//! Everything the IR app holds: the open remote and its file's text, the
//! code being sent, a running macro, a running search.
//!
//! The caller polls [`Deck::poll`] with a clock, does what
//! [`Deck::order`] says to the jack's output, and tells the deck when a
//! code has gone out ([`Deck::ended`]); nothing here does I/O.

use orpheus_jack::limits::{Limits, Refused};

use crate::carrier::{self, JackCode};
use crate::layouts::LAYOUTS;
use crate::own::{self, Step};
use crate::proto::Code;
use crate::remote::{self, Button, Kind, LoadError, MAX_NAME, MAX_TEXT, Remote};
use crate::search::Set;
use crate::signal::Signal;
use crate::text::{Lines, Out};

/// Why a button sent nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SendError {
    /// The code itself.
    Code(LoadError),
    /// The output cannot make this carrier, Hz.
    Carrier(u32),
    /// The output's level is limited to nothing, or another refusal.
    Output,
}

/// A key held longer than this is taken for stuck (its release went to a
/// menu or another screen), ms.
pub const MAX_HOLD: u32 = 20_000;

/// Pause between two buttons of a macro, ms (besides the codes' own gaps).
pub const STEP_PAUSE: u32 = 100;

/// What the output is to do ([`Deck::order`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    /// Send [`Deck::code`] instead of what goes out, repeated until a
    /// release if `held`; asked for again until [`Deck::sent`].
    Send { held: bool },
    /// The key came up.
    Release,
    /// Silence.
    Stop,
}

/// Where the code is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Idle,
    /// Waits for the output; its key is held.
    Ready(bool),
    /// The output has it.
    Sent,
}

/// A macro being sent: the button, the next step, when it goes on.
#[derive(Clone, Copy, Debug)]
struct Running {
    button: u8,
    step: u16,
    at: u32,
}

/// The search.
#[derive(Clone, Copy, Debug)]
pub struct Search {
    pub set: Set,
    /// The code shown: the last one sent, or the next before the first.
    pub index: u16,
    /// Goes on by itself.
    pub running: bool,
    /// Pause between two codes, ms.
    pub pause: u32,
    /// When the next one is due.
    at: u32,
    sent: bool,
}

/// The open remote, the code and what goes on. The fields that make it
/// large are public only so that the player can build it where it lies
/// (`fw/firmware/src/ir.rs`): 21 KB, more than its stack.
pub struct Deck {
    #[doc(hidden)]
    pub text: [u8; MAX_TEXT],
    #[doc(hidden)]
    pub remote: Remote,
    #[doc(hidden)]
    pub signal: Signal,
    #[doc(hidden)]
    pub code: JackCode,
    #[doc(hidden)]
    pub run: Run,
    pub search: Search,
    /// The output's limits; codes are sent at their ceiling.
    pub limits: Limits,
}

/// The small rest of a [`Deck`].
pub struct Run {
    /// Length of the text.
    len: u16,
    out: Stage,
    /// Orders for the output not given yet.
    up: bool,
    cut: bool,
    /// When the key went down.
    down: Option<u32>,
    toggle: bool,
    running: Option<Running>,
    last: ([u8; 64], u8),
}

impl Run {
    #[doc(hidden)]
    #[must_use]
    pub const fn new() -> Run {
        Run {
            len: 0,
            out: Stage::Idle,
            up: false,
            cut: false,
            down: None,
            toggle: false,
            running: None,
            last: ([0; 64], 0),
        }
    }
}

impl Search {
    #[doc(hidden)]
    #[must_use]
    pub const fn new() -> Search {
        Search { set: Set::Known, index: 0, running: false, pause: 1000, at: 0, sent: false }
    }
}

impl Default for Deck {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for Deck {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Deck")
    }
}

/// Whether `now` is at or after `at` on a clock that wraps.
fn due(now: u32, at: u32) -> bool {
    now.wrapping_sub(at) < u32::MAX / 2
}

impl Deck {
    #[must_use]
    pub const fn new() -> Deck {
        Deck {
            text: [0; MAX_TEXT],
            remote: Remote::new(),
            signal: Signal::new(),
            code: JackCode::empty(),
            run: Run::new(),
            search: Search::new(),
            limits: Limits::UNMEASURED,
        }
    }

    /// The open file's text.
    #[must_use]
    pub fn text(&self) -> &[u8] {
        self.text.get(..usize::from(self.run.len)).unwrap_or(&[])
    }

    /// Where to read a file to, before [`Deck::open`]. Closes the remote.
    pub fn buffer(&mut self) -> &mut [u8; MAX_TEXT] {
        self.stop();
        self.remote.clear();
        self.run.len = 0;
        &mut self.text
    }

    /// Read the buttons from the first `len` bytes of [`Deck::buffer`];
    /// `csv`: the file's name ends so.
    ///
    /// # Errors
    /// [`LoadError`].
    pub fn open(&mut self, len: usize, csv: bool) -> Result<(), LoadError> {
        self.stop();
        self.run.last.1 = 0;
        self.run.len = 0;
        self.remote.clear();
        let text = self.text.get(..len).ok_or(LoadError::TooBig)?;
        self.run.len = u16::try_from(len).map_err(|_| LoadError::TooBig)?;
        self.remote.parse(text, csv, &mut self.signal)
    }

    /// Open a built-in remote.
    ///
    /// # Errors
    /// [`LoadError`] for an index out of range.
    pub fn open_layout(&mut self, i: usize) -> Result<(), LoadError> {
        let text = LAYOUTS.get(i).ok_or(LoadError::NoButtons)?.text.as_bytes();
        self.buffer().get_mut(..text.len()).ok_or(LoadError::TooBig)?.copy_from_slice(text);
        self.open(text.len(), false)
    }

    #[must_use]
    pub fn remote(&self) -> &Remote {
        &self.remote
    }

    /// Button `i`.
    #[must_use]
    pub fn button(&self, i: u8) -> Option<Button> {
        self.remote.buttons().get(usize::from(i)).copied()
    }

    /// Button `i`'s name.
    #[must_use]
    pub fn name(&self, i: u8) -> &str {
        let n = self.button(i).map_or(&b""[..], |b| b.name.of(self.text()));
        core::str::from_utf8(n).unwrap_or("")
    }

    /// The last code sent, as text ("NEC 4 8"); empty before the first.
    #[must_use]
    pub fn last(&self) -> &str {
        let s = self.run.last.0.get(..usize::from(self.run.last.1)).unwrap_or(&[]);
        core::str::from_utf8(s).unwrap_or("")
    }

    /// Whether a code goes out, or is about to.
    #[must_use]
    pub fn sending(&self) -> bool {
        self.run.out != Stage::Idle
    }

    /// The code to send.
    #[must_use]
    pub fn code(&self) -> &JackCode {
        &self.code
    }

    /// What the output is to do now, if anything.
    pub fn order(&mut self) -> Option<Order> {
        let (cut, up) = (core::mem::take(&mut self.run.cut), core::mem::take(&mut self.run.up));
        match self.run.out {
            // Takes the place of whatever goes out.
            Stage::Ready(held) => Some(Order::Send { held }),
            _ if cut => Some(Order::Stop),
            _ => up.then_some(Order::Release),
        }
    }

    /// The output took the code.
    pub fn sent(&mut self) {
        if self.run.out != Stage::Idle {
            self.run.out = Stage::Sent;
        }
    }

    /// The output has a code of ours.
    #[must_use]
    pub fn out(&self) -> bool {
        self.run.out == Stage::Sent
    }

    /// The code went out to its end: the pauses count from here.
    pub fn ended(&mut self, now: u32) {
        self.run.out = Stage::Idle;
        self.run.down = None;
        if let Some(r) = &mut self.run.running {
            r.at = now.wrapping_add(STEP_PAUSE);
        }
        self.search.at = now.wrapping_add(self.search.pause);
    }

    /// Whether anything goes on: a code, a macro or the search.
    #[must_use]
    pub fn active(&self) -> bool {
        self.sending() || self.run.running.is_some() || self.search.running
    }

    /// The macro being sent.
    #[must_use]
    pub fn running(&self) -> Option<u8> {
        self.run.running.map(|r| r.button)
    }

    /// The key on button `i` went down. A macro starts and goes on by
    /// itself; a code is repeated until [`Deck::release`].
    ///
    /// # Errors
    /// [`SendError`].
    pub fn press(&mut self, i: u8, now: u32) -> Result<(), SendError> {
        self.stop();
        let b = self.button(i).ok_or(SendError::Code(LoadError::Code))?;
        if matches!(b.kind, Kind::Macro(_)) {
            self.run.running = Some(Running { button: i, step: 0, at: now });
            self.describe(b.kind);
            self.poll(now)
        } else {
            self.send(b.kind, true, now)
        }
    }

    /// The key came up: the frame being sent is the last.
    pub fn release(&mut self) {
        self.run.down = None;
        match self.run.out {
            Stage::Idle => {}
            Stage::Ready(_) => self.run.out = Stage::Ready(false),
            Stage::Sent => self.run.up = true,
        }
    }

    /// Stop everything at once.
    pub fn stop(&mut self) {
        self.silence();
        self.run.running = None;
        self.search.running = false;
    }

    fn silence(&mut self) {
        self.run.cut |= self.run.out == Stage::Sent;
        self.run.out = Stage::Idle;
        self.run.down = None;
    }

    fn describe(&mut self, kind: Kind) {
        let mut o = Out::new(&mut self.run.last.0);
        remote::describe(self.text.get(..usize::from(self.run.len)).unwrap_or(&[]), kind, &mut o);
        self.run.last.1 = o.done().unwrap_or(0) as u8;
    }

    fn send(&mut self, kind: Kind, held: bool, now: u32) -> Result<(), SendError> {
        self.describe(kind);
        self.silence();
        let text = self.text.get(..usize::from(self.run.len)).unwrap_or(&[]);
        remote::encode(text, kind, self.run.toggle, &mut self.signal).map_err(SendError::Code)?;
        self.run.toggle = !self.run.toggle;
        let level = self.limits.ceiling_db10;
        carrier::fill(&mut self.code, &self.signal, level, &self.limits).map_err(|e| match e {
            Refused::Frequency => SendError::Carrier(self.signal.carrier),
            Refused::TooLong => SendError::Code(LoadError::TooLong),
            _ => SendError::Output,
        })?;
        self.run.out = Stage::Ready(held);
        self.run.down = held.then_some(now);
        Ok(())
    }

    /// Go on with a macro or the search, and let go of a stuck key.
    ///
    /// # Errors
    /// [`SendError`] when a step cannot be sent; the macro or search ends.
    pub fn poll(&mut self, now: u32) -> Result<(), SendError> {
        if self.run.down.is_some_and(|d| due(now, d.wrapping_add(MAX_HOLD))) {
            self.release();
        }
        if self.sending() {
            return Ok(());
        }
        if let Some(r) = self.run.running {
            if due(now, r.at) {
                return self.step(r, now);
            }
        } else if self.search.running && due(now, self.search.at) {
            return self.search_next(now);
        }
        Ok(())
    }

    /// One step of the macro.
    fn step(&mut self, r: Running, now: u32) -> Result<(), SendError> {
        let step = self.button(r.button).and_then(|b| match b.kind {
            Kind::Macro(s) => own::steps(self.text(), s).nth(usize::from(r.step)),
            _ => None,
        });
        let next = Running { step: r.step + 1, ..r };
        match step {
            None => self.run.running = None,
            Some(Step::Pause(ms)) => self.run.running = Some(Running { at: now.wrapping_add(ms), ..next }),
            Some(Step::Button(name)) => {
                let kind = self
                    .remote
                    .find(self.text(), name.of(self.text()))
                    .and_then(|i| self.button(i))
                    .map(|b| b.kind)
                    .filter(|k| !matches!(k, Kind::Macro(_)));
                let sent = match kind {
                    Some(k) => self.send(k, false, now),
                    None => Err(SendError::Code(LoadError::Code)),
                };
                if sent.is_err() {
                    self.run.running = None;
                    return sent;
                }
                self.run.running = Some(next);
            }
        }
        Ok(())
    }

    /// Start or go on with the search through `set`, a code every `pause`
    /// ms.
    pub fn search_start(&mut self, set: Set, pause: u32, now: u32) {
        self.stop();
        if self.search.set != set {
            self.search.set = set;
            self.search.index = 0;
            self.search.sent = false;
        }
        self.search.pause = pause;
        self.search.at = now;
        self.search.running = true;
    }

    /// Choose what to search, from its start.
    pub fn search_reset(&mut self, set: Set) {
        self.stop();
        self.search.set = set;
        self.search.index = 0;
        self.search.sent = false;
    }

    /// Send the code `by` places on (0: the same again), by hand.
    ///
    /// # Errors
    /// [`SendError`].
    pub fn search_step(&mut self, by: i16, now: u32) -> Result<(), SendError> {
        self.stop();
        let last = self.search.set.count().saturating_sub(1);
        self.search.index = self.search.index.saturating_add_signed(by).min(last);
        self.search_send(now)
    }

    fn search_next(&mut self, now: u32) -> Result<(), SendError> {
        if self.search.sent {
            if self.search.index + 1 >= self.search.set.count() {
                self.search.running = false;
                return Ok(());
            }
            self.search.index += 1;
        }
        let r = self.search_send(now);
        self.search.running &= r.is_ok();
        r
    }

    fn search_send(&mut self, now: u32) -> Result<(), SendError> {
        let c = self.search_code().ok_or(SendError::Code(LoadError::Code))?;
        self.search.sent = true;
        self.send(Kind::Code(c), false, now)
    }

    /// The search's current code.
    #[must_use]
    pub fn search_code(&self) -> Option<Code> {
        self.search.set.code(self.search.index)
    }

    /// The line of the favourites file for button `i` of the remote called
    /// `of`, with its line end, written behind the open file's text. `None`
    /// if it does not fit there, or for a macro: it needs the other buttons
    /// of its remote.
    pub fn favourite(&mut self, i: u8, of: &str) -> Option<&[u8]> {
        let b = self.button(i)?;
        let (text, free) = self.text.split_at_mut_checked(usize::from(self.run.len))?;
        if matches!(b.kind, Kind::Macro(_)) {
            return None;
        }
        let mut o = Out::new(free);
        favourite_name(b.name.of(text), of, &mut o);
        let code = match b.kind {
            Kind::Code(c) => Some(c),
            Kind::Pronto(s) => crate::pronto::predefined(s.of(text)),
            _ => None,
        };
        if let Some(c) = code {
            c.write(&mut o);
        } else {
            remote::encode(text, b.kind, false, &mut self.signal).ok()?;
            o.str("raw ");
            own::write_raw(&self.signal, &mut o);
        }
        o.str("\n");
        let n = o.done()?;
        free.get(..n)
    }

    /// The favourites line for the search's current code.
    pub fn favourite_found(&mut self, name: &str) -> Option<&[u8]> {
        let code = self.search_code()?;
        let free = self.text.get_mut(usize::from(self.run.len)..)?;
        let mut o = Out::new(free);
        favourite_name(name.as_bytes(), "", &mut o);
        code.write(&mut o);
        o.str("\n");
        let n = o.done()?;
        free.get(..n)
    }

    /// Take button `i`'s line out of the text (the favourites file, one
    /// line for each button) and read it again; the text is then to be
    /// written back.
    ///
    /// # Errors
    /// [`LoadError::NoButtons`] when it was the last one.
    pub fn remove(&mut self, i: u8) -> Result<(), LoadError> {
        let at = self.button(i).ok_or(LoadError::Code)?.name.start();
        let len = usize::from(self.run.len);
        let line = Lines::new(self.text(), 0).map(|(s, _)| s).take_while(|&s| s <= at).last();
        let start = line.ok_or(LoadError::Code)?;
        let end = Lines::new(self.text(), start).nth(1).map_or(len, |(s, _)| s);
        self.text.copy_within(end..len, start);
        self.open(len - (end - start), false)
    }
}

/// "Power · TV = ", cut to [`MAX_NAME`].
fn favourite_name(name: &[u8], of: &str, o: &mut Out<'_>) {
    let mut buf = [0u8; MAX_NAME];
    let mut n = 0;
    let parts = [core::str::from_utf8(name).unwrap_or("?"), if of.is_empty() { "" } else { " · " }, of];
    for c in parts.iter().flat_map(|p| p.chars()) {
        let Some(d) = buf.get_mut(n..n + c.len_utf8()) else { break };
        c.encode_utf8(d);
        n += c.len_utf8();
    }
    own::write_name(buf.get(..n).unwrap_or(&[]), o);
    o.str(" = ");
}
