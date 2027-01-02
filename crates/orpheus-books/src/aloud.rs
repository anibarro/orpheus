//! Read aloud (05 §7.15, BOOK-3): the reader of the open book.
//!
//! [`Aloud`] stands between the book ([`Shelf`]: its window, its pages,
//! its searches) and the speech voice ([`Voice`]): it hands the text over
//! in small pieces as the voice has room (one utterance to the end of the
//! book: [`crate::say`]), follows the word being spoken with the sentence
//! ([`Aloud::sentence`], what the screen marks) and the page, and moves by
//! sentences, paragraphs and chapters.
//!
//! [`Aloud::step`] does all of it, a little at a time and only what the
//! window allows: it is called when something happened (the voice wants
//! text or passed [`Voice::watch`], the card brought a window, a key), not
//! on a clock. It never waits and needs no memory but its own (≤ 96 B).

use crate::layout::{self, Mark, Metrics};
use crate::say::{self, BEHIND, Speech, Unit};
use crate::shelf::{Phase, Req, Shelf};

/// The most text handed over at once.
pub const PIECE: usize = 64;
/// Not known (yet).
const FAR: u32 = u32::MAX;
/// Back goes to the start of the sentence (paragraph) being read once this
/// much of it was heard, else to the one before.
const GRACE: u32 = 24;
/// A place this much past the page is looked up, not paged to.
const LEAP: u32 = 1500;

/// What became of the text handed to the voice.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Run {
    /// Being spoken (or waiting for more text).
    #[default]
    Going,
    /// Another voice (the screen reader, the clock) took over: the rest is
    /// dropped.
    Cut,
    /// Spoken to its end.
    Done,
}

/// The speech voice, as the reader needs it.
pub trait Voice {
    /// Start a text whose first byte is `base` in the book. False: not now
    /// (something else is being said); asked again at the next step.
    fn start(&mut self, base: u32) -> bool;
    /// Bytes [`Voice::feed`] can take.
    fn room(&self) -> usize;
    /// The next piece (at most [`PIECE`] bytes and [`Voice::room`]).
    fn feed(&mut self, text: &[u8]);
    /// That was all of the text.
    fn finish(&mut self);
    /// Silence, the rest dropped.
    fn stop(&mut self);
    /// The last word spoken of this text (its place in the book; none yet)
    /// and how the text fares.
    fn heard(&self) -> (Option<u32>, Run);
    /// Call [`Aloud::step`] once a word at or after `at` is spoken.
    fn watch(&mut self, at: u32);
}

/// What the reader is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Off,
    Reading,
    /// Silent at its sentence.
    Paused,
}

/// Something to tell the user.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Note {
    /// The book was read to its end (the reader is off).
    End,
    /// The sleep timer paused it.
    Slept,
    /// No further sentence, paragraph or chapter that way.
    NoMore,
    /// Not an English book (the reader is off; D-14).
    NotEnglish,
    /// The book went away (the reader is off).
    Lost,
}

/// When to pause by itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Sleep {
    #[default]
    Off,
    /// After this much reading (ms).
    After(u32),
    /// Before the next heading.
    Chapter,
}

/// The voice's text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Text {
    None,
    /// To start at the sentence as soon as the voice can.
    Wanted,
    Going,
    /// All of the book was handed over.
    All,
}

/// The reader (see the module's text).
#[derive(Clone, Copy, Debug)]
pub struct Aloud {
    state: State,
    /// Started, its place not chosen yet (the window is on its way).
    begin: bool,
    /// Asked the book for a place ([`crate::shelf::Book::found`]).
    seeking: bool,
    /// Asked the book for the page of the sentence.
    placing: bool,
    /// Something shown changed since [`Aloud::take_changed`].
    changed: bool,
    text: Text,
    speech: Speech,
    book: u32,
    /// The sentence: its start and the next one's ([`FAR`]).
    at: u32,
    end: u32,
    /// The last word heard.
    heard: u32,
    /// The next byte to hand over.
    fed: u32,
    /// The view's top, and the next page if known.
    top: u32,
    paged: bool,
    next: Option<Mark>,
    layout: u32,
    sleep: Sleep,
    last: u32,
}

impl Default for Aloud {
    fn default() -> Self {
        Aloud::new()
    }
}

impl Aloud {
    #[must_use]
    pub const fn new() -> Aloud {
        Aloud {
            state: State::Off,
            begin: false,
            seeking: false,
            placing: false,
            changed: false,
            text: Text::None,
            speech: Speech::new(),
            book: 0,
            at: 0,
            end: FAR,
            heard: 0,
            fed: 0,
            top: 0,
            paged: false,
            next: None,
            layout: 0,
            sleep: Sleep::Off,
            last: 0,
        }
    }

    #[must_use]
    pub fn state(&self) -> State {
        self.state
    }

    /// Reading or paused.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.state != State::Off
    }

    /// The sentence being read (from its first byte to the next one's; the
    /// end may be past the window), once it is known.
    #[must_use]
    pub fn sentence(&self) -> Option<(u32, u32)> {
        (self.is_on() && !self.begin).then_some((self.at, self.end))
    }

    /// Something shown changed since the last call.
    pub fn take_changed(&mut self) -> bool {
        core::mem::take(&mut self.changed)
    }

    /// The sleep timer (counted while reading only).
    pub fn set_sleep(&mut self, s: Sleep) {
        self.sleep = s;
    }

    #[must_use]
    pub fn sleep(&self) -> Sleep {
        self.sleep
    }

    /// Start reading the open book: at the sentence read last if the book
    /// is still there, else at the first line shown. `now` in ms.
    pub fn start(&mut self, sh: &Shelf, now: u32) {
        if sh.book.phase != Phase::Ready || self.is_on() {
            return;
        }
        *self = Aloud {
            state: State::Reading,
            begin: true,
            changed: true,
            book: sh.book.id,
            sleep: self.sleep,
            last: now,
            ..Aloud::new()
        };
    }

    /// Stop; the sentence is kept with the book.
    pub fn stop(&mut self, sh: &mut Shelf, v: &mut dyn Voice) {
        if self.is_on() {
            self.pause(sh, v);
            self.state = State::Off;
            self.sleep = Sleep::Off;
        }
    }

    pub fn pause(&mut self, sh: &mut Shelf, v: &mut dyn Voice) {
        if self.state == State::Reading {
            self.follow(sh, v);
            self.silence(v);
            self.heard = self.at;
            self.state = State::Paused;
            self.changed = true;
            sh.request(Req::Save);
        }
    }

    /// Go on from the start of the sentence.
    pub fn resume(&mut self, now: u32) {
        if self.state == State::Paused {
            self.state = State::Reading;
            self.text = Text::Wanted;
            self.last = now;
            self.changed = true;
        }
    }

    fn silence(&mut self, v: &mut dyn Voice) {
        if matches!(self.text, Text::Going | Text::All) {
            v.stop();
        }
        self.text = Text::None;
    }

    /// The next or previous sentence or paragraph. (Back within one goes
    /// to its start first.)
    pub fn skip(&mut self, sh: &mut Shelf, v: &mut dyn Voice, unit: Unit, next: bool) -> Option<Note> {
        if !self.is_on() || self.begin {
            return None;
        }
        self.follow(sh, v);
        let held = sh.book.window().map(|(base, w, at_end)| {
            let low = if base == 0 { 0 } else { BEHIND };
            (base, w, at_end, low)
        });
        // The answer from the window, or where the search goes on.
        let found = if next {
            let from = self.at + 1;
            match held {
                Some((base, w, at_end, low)) if from as usize >= base as usize + low => {
                    match say::next_start(w, (from - base) as usize, at_end, unit) {
                        Ok(i) => Ok(base + i as u32),
                        Err(_) if at_end => return Some(Note::NoMore),
                        Err(i) => Err(base + i as u32),
                    }
                }
                _ => Err(from),
            }
        } else {
            let back = |to: u32| match held {
                Some((base, w, _, low)) if to >= base && to as usize <= base as usize + w.len() => {
                    match say::prev_start(w, low, (to - base) as usize, unit) {
                        Some(i) => Ok(base + i as u32),
                        None => Err(to.min(base + low as u32)),
                    }
                }
                _ => Err(to),
            };
            match back(self.at + 1) {
                // Hardly begun: the one before.
                Ok(here) if here == self.at && self.heard < here + GRACE => back(here),
                Err(from) if self.heard < self.at + GRACE => Err(from.min(self.at)),
                r => r,
            }
        };
        match found {
            Ok(at) => self.go(sh, v, at),
            Err(0) => return Some(Note::NoMore),
            Err(from) => {
                sh.request(Req::Seek { from, unit, back: !next });
                self.seeking = true;
            }
        }
        None
    }

    /// The next or previous heading.
    pub fn chapter(&mut self, sh: &mut Shelf, v: &mut dyn Voice, next: bool) -> Option<Note> {
        if !self.is_on() || self.begin {
            return None;
        }
        if sh.book.toc_count == 0 {
            return Some(Note::NoMore);
        }
        self.follow(sh, v);
        sh.request(Req::ChapterFrom(next, self.at));
        self.seeking = true;
        None
    }

    /// Read from `at`.
    fn go(&mut self, sh: &mut Shelf, v: &mut dyn Voice, at: u32) {
        self.silence(v);
        if self.state == State::Reading {
            self.text = Text::Wanted;
        }
        self.at = at;
        self.end = FAR;
        self.heard = at;
        self.changed = true;
        sh.request(Req::Said(Some(at)));
        self.find_end(sh);
    }

    /// Where the sentence at `self.at` ends, if the window tells.
    fn find_end(&mut self, sh: &Shelf) {
        let Some((base, w, at_end)) = sh.book.window() else { return };
        let low = if base == 0 { 0 } else { base + BEHIND as u32 };
        if sh.book.top.offset < low || (self.at + 1 < low && !matches!(self.text, Text::Going | Text::All)) {
            // The window of before, or its start too near to tell: the
            // next one. (A sentence being read that began pages ago ends
            // where this window says.)
            return;
        }
        let from = (self.at + 1).max(low) - base;
        if from as usize <= w.len() {
            self.end = match say::next_start(w, from as usize, at_end, Unit::Sentence) {
                Ok(i) => base + i as u32,
                Err(_) if at_end => sh.book.text_len,
                Err(_) => FAR,
            };
            self.changed = true;
        }
    }

    /// The sentence of the word being spoken. True if a chapter ended: a
    /// heading was reached after text (not after another heading).
    fn follow(&mut self, sh: &mut Shelf, v: &dyn Voice) -> bool {
        if !matches!(self.text, Text::Going | Text::All) {
            return false;
        }
        let (Some(word), _) = v.heard() else { return false };
        self.heard = word;
        let mut ended = false;
        loop {
            if self.end == FAR {
                self.find_end(sh);
            }
            if word < self.end || self.end >= sh.book.text_len {
                break;
            }
            if let Some((base, w, _)) = sh.book.window() {
                let heading = |at: u32| at.checked_sub(base).is_some_and(|i| say::heading(w, i as usize));
                ended |= heading(self.end) && !heading(self.at);
            }
            self.at = self.end;
            self.end = FAR;
            self.changed = true;
            sh.request(Req::Said(Some(self.at)));
        }
        ended
    }

    /// One step (see the module's text): `hold` keeps silent for now (an
    /// alarm rings, a recording runs), `now` is in ms.
    pub fn step(
        &mut self,
        sh: &mut Shelf,
        v: &mut dyn Voice,
        m: &dyn Metrics,
        hold: bool,
        now: u32,
    ) -> Option<Note> {
        if !self.is_on() {
            return None;
        }
        if sh.book.phase != Phase::Ready || sh.book.id != self.book {
            self.silence(v);
            self.state = State::Off;
            self.sleep = Sleep::Off;
            self.changed = true;
            return Some(Note::Lost);
        }
        let since = now.wrapping_sub(self.last);
        self.last = now;
        let mut note = None;

        // What was heard.
        if matches!(self.text, Text::Going | Text::All) {
            let chapter = self.follow(sh, v);
            match v.heard().1 {
                Run::Going => {}
                Run::Cut => self.text = Text::Wanted,
                Run::Done if self.text == Text::All => {
                    self.text = Text::None;
                    self.state = State::Off;
                    self.sleep = Sleep::Off;
                    self.changed = true;
                    // The next start is the book's.
                    sh.request(Req::Said(None));
                    sh.request(Req::Save);
                    return Some(Note::End);
                }
                Run::Done => self.text = Text::Wanted,
            }
            let slept = match &mut self.sleep {
                Sleep::Off => false,
                Sleep::Chapter => chapter,
                Sleep::After(left) => {
                    *left = left.saturating_sub(since);
                    *left == 0
                }
            };
            if slept {
                self.sleep = Sleep::Off;
                self.pause(sh, v);
                note = Some(Note::Slept);
            }
        }

        // A place asked for.
        if self.seeking && !sh.book.jumping() {
            self.seeking = false;
            match sh.book.found.take() {
                Some(at) => {
                    if sh.book.top.offset != self.top {
                        // A chapter: its heading is the view's top.
                        self.top = sh.book.top.offset;
                        self.paged = false;
                    }
                    self.go(sh, v, at);
                }
                None => note = Some(Note::NoMore),
            }
        }
        if self.placing && !sh.book.jumping() {
            self.placing = false;
            self.top = sh.book.top.offset;
            self.paged = false;
        }

        // The page, until it shows the word (each turn needs the window).
        for _ in 0..16 {
            let top = sh.book.top;
            let key = sh.params.map_or(0, |p| p.key());
            if top.offset != self.top && !self.begin && !self.seeking && !self.placing {
                // Moved by the user (contents, bookmark, per cent).
                self.top = top.offset;
                self.paged = false;
                self.go(sh, v, top.offset);
            }
            if !self.paged || key != self.layout {
                let (Some((base, w, at_end)), Some(p)) = (sh.book.window(), sh.params) else { return note };
                let info = layout::page(w, base, at_end, top, sh.book.skip, p, m, &mut |_, _| {});
                if info.short {
                    return note;
                }
                self.top = top.offset;
                self.layout = key;
                self.next = info.next;
                self.paged = true;
                if self.begin {
                    let text = w.get((top.offset - base) as usize..).unwrap_or(&[]);
                    let lang = sh.book.lang;
                    if !say::readable(lang) || (lang[0] == 0 && !say::mostly_latin(text)) {
                        self.state = State::Off;
                        self.changed = true;
                        return Some(Note::NotEnglish);
                    }
                    self.begin = false;
                    let first = info.first.map_or(top.offset, |f| f.offset);
                    let said = sh.book.state.said.filter(|&s| s < sh.book.text_len);
                    self.go(sh, v, said.unwrap_or(first));
                } else if let Some(first) = info.first {
                    // The reading position, and the sentence with it.
                    sh.request(Req::Seen(first));
                    sh.request(Req::Said(Some(self.at)));
                }
            }
            // (A page asked for would drop the jump.)
            if self.placing || self.seeking || sh.book.jumping() {
                break;
            }
            let word = if self.text == Text::Going || self.text == Text::All { self.heard } else { self.at };
            match self.next {
                _ if word < self.top => {
                    sh.request(Req::At(word));
                    self.placing = true;
                }
                Some(n) if word >= n.offset.saturating_add(LEAP) => {
                    sh.request(Req::At(word));
                    self.placing = true;
                }
                Some(n) if word >= n.offset => {
                    sh.request(Req::Show(n));
                    self.top = n.offset;
                    self.paged = false;
                    self.changed = true;
                    continue;
                }
                _ => {}
            }
            break;
        }

        self.hand_over(sh, v, hold);
        note
    }

    /// The voice's text: started, fed, finished; and where to look again.
    fn hand_over(&mut self, sh: &Shelf, v: &mut dyn Voice, hold: bool) {
        if hold {
            let had = self.text != Text::None;
            self.silence(v);
            if had {
                self.text = Text::Wanted;
            }
            return;
        }
        let Some((base, w, at_end)) = sh.book.window() else { return };
        let len = w.len() as u32;
        if self.text == Text::Wanted {
            // The sentence must be in the window (its page is, or is on
            // its way).
            if self.placing || self.at < base || self.at >= base + len || !v.start(self.at) {
                return;
            }
            self.fed = self.at;
            self.heard = self.at;
            self.speech = Speech::new();
            self.text = Text::Going;
        }
        if self.text == Text::Going && self.fed >= base {
            let mut buf = [0u8; PIECE];
            while v.room() >= PIECE {
                let n = self.speech.write(w, (self.fed - base) as usize, &mut buf);
                if n == 0 {
                    if at_end {
                        // (A character cut at the end of a damaged file is
                        // left out.)
                        v.finish();
                        self.text = Text::All;
                    }
                    break;
                }
                v.feed(&buf[..n]);
                self.fed += n as u32;
            }
        }
        if self.text != Text::None {
            if self.end == FAR {
                self.find_end(sh);
            }
            v.watch(self.end.min(self.next.map_or(FAR, |n| n.offset)));
        }
    }
}
