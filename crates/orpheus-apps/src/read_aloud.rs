//! Read aloud in the Books app (05 §7.15, BOOK-3; feature `read-aloud`):
//! the reader of `orpheus_books::aloud` as the services carry it, its
//! commands, its settings.
//!
//! The screens, the locked keys and the sleep timer only leave a command
//! ([`BooksService::read_aloud`](crate::books::BooksService::read_aloud));
//! the host (the firmware's UI task, the simulator) runs [`Reading::step`]
//! once a loop, after the screen reader has looked, with the speech voice,
//! the open book and what goes on around ([`Around`]), and passes on what
//! came of it ([`Out`]).

use orpheus_books::aloud::{Aloud, Note, Sleep, State, Voice};
use orpheus_books::layout::Metrics;
use orpheus_books::say::Unit;
use orpheus_books::shelf::Shelf;
use orpheus_ui::a11y::Config;
use orpheus_ui::event::{Key, KeyPhase};

use crate::books::{self, BooksService};
use crate::services::{SettingsService, reader_config};
use crate::settings::{Choice, Setting, SettingId};
use crate::strings::Str;

/// The settings' ids; stored in one word of their own ([`id::WORD`]).
pub mod id {
    use crate::settings::SettingId;
    /// Quarters (1–40), 0: the screen reader's Speech rate.
    pub const SPEED: SettingId = SettingId(0x0F08);
    /// 0: the screen reader's Voice, else its choice + 1.
    pub const VOICE: SettingId = SettingId(0x0F09);
    pub const WORD: SettingId = SettingId(0x0F81);
}

pub(crate) const VOICES: &[Choice] = &[
    Choice::S(Str::BooksAsReader),
    Choice::S(Str::VoiceNeutral),
    Choice::S(Str::Low),
    Choice::S(Str::VoiceBright),
];

/// The settings the reader menu shows (Speech rate, Voice).
#[must_use]
pub fn menu_settings() -> &'static [Setting] {
    &books::SETTINGS[7..9]
}

/// A setting key of read aloud's.
#[must_use]
pub fn is_setting(k: u16) -> bool {
    [id::SPEED, id::VOICE, id::WORD].contains(&SettingId(k))
}

/// The voice a book is read with: the screen reader's settings with read
/// aloud's own speed and voice where they are set.
pub fn voice_config<S: SettingsService + ?Sized>(s: &S) -> Config {
    let mut c = reader_config(s);
    if let Ok(q @ 1..=40) = u8::try_from(s.setting(id::SPEED)) {
        c.rate = q;
    }
    if let Ok(v @ 1..=3) = u8::try_from(s.setting(id::VOICE)) {
        c.voice = v - 1;
    }
    c
}

/// What a key or a menu asks of the reader.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    /// Start; or pause; or go on.
    Toggle,
    Stop,
    Skip(Unit, bool),
    Chapter(bool),
}

/// The keys of the reading page while it is on (05 §7.15 "As built
/// (BOOK-3)"). `None`: not one of the reader's.
#[must_use]
pub fn key(k: Key, p: KeyPhase) -> Option<Cmd> {
    let tap = p == KeyPhase::Up { held: false };
    match k {
        Key::Ok if tap => Some(Cmd::Toggle),
        Key::Back if tap => Some(Cmd::Stop),
        Key::Next | Key::Prev if tap => Some(Cmd::Skip(Unit::Sentence, k == Key::Next)),
        Key::Next | Key::Prev if p == KeyPhase::Hold => Some(Cmd::Chapter(k == Key::Next)),
        Key::Down | Key::Up if matches!(p, KeyPhase::Down | KeyPhase::Repeat) => {
            Some(Cmd::Skip(Unit::Paragraph, k == Key::Down))
        }
        _ => None,
    }
}

/// OK, Next and Prev while the keys are locked or the screen is off
/// (`services::locked_transport`'s rule): the reader's while it is on.
/// True if it was.
pub fn locked_key<S: BooksService + ?Sized>(s: &mut S, k: Key, p: KeyPhase) -> bool {
    if !s.reading().is_on() || !matches!(k, Key::Ok | Key::Next | Key::Prev) {
        return false;
    }
    if p == (KeyPhase::Up { held: false })
        && let Some(c) = key(k, p)
    {
        s.read_aloud(c);
    }
    true
}

/// What goes on around the reader.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Around {
    /// Settings › Power › Sleep timer (its value).
    pub sleep: i16,
    /// Keep silent for now: an alarm rings, a recording runs, the radio
    /// plays, a key is held with the screen reader on.
    pub hold: bool,
    /// The Books app was left (Home): the reader stops.
    pub left: bool,
    pub now_ms: u32,
}

/// What came of a step.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Out {
    /// The value of the service event `other::ALOUD` to deliver: 0
    /// something shown changed, else [`note_of`]'s.
    pub event: Option<u32>,
    /// The sleep timer paused it: the setting goes to Off, music stops too.
    pub slept: bool,
}

/// The event value of a note.
const fn note_value(n: Note) -> u32 {
    match n {
        Note::End => 1,
        Note::Slept => 2,
        Note::NoMore => 3,
        Note::NotEnglish => 4,
        Note::Lost => 5,
    }
}

/// What the reading page says of an `other::ALOUD` event.
#[must_use]
pub fn note_text(v: u32) -> Option<Str> {
    match v {
        1 | 3 => Some(Str::BooksEnd),
        2 => Some(Str::SleepTimer),
        4 => Some(Str::BooksOnlyEnglish),
        _ => None,
    }
}

/// The reader and what was asked of it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reading {
    pub aloud: Aloud,
    cmd: Option<Cmd>,
    /// The sleep timer's setting last taken over.
    sleep: i16,
}

impl Reading {
    #[must_use]
    pub const fn new() -> Reading {
        Reading { aloud: Aloud::new(), cmd: None, sleep: 0 }
    }

    pub fn ask(&mut self, c: Cmd) {
        self.cmd = Some(c);
    }

    /// The reader is on or was asked for: [`step`](Self::step) has work.
    #[must_use]
    pub fn awake(&self) -> bool {
        self.aloud.is_on() || self.cmd.is_some()
    }

    /// Off, and asked to start.
    #[must_use]
    pub fn starts(&self) -> bool {
        self.cmd == Some(Cmd::Toggle) && !self.aloud.is_on()
    }

    /// It speaks (or is about to).
    #[must_use]
    pub fn speaks(&self) -> bool {
        self.aloud.state() == State::Reading
    }

    /// One step: what was asked, then the reader's own.
    pub fn step(&mut self, sh: &mut Shelf, v: &mut dyn Voice, m: &dyn Metrics, a: &Around) -> Out {
        let was_on = self.aloud.is_on();
        let mut note = None;
        if a.left {
            self.cmd = None;
            self.aloud.stop(sh, v);
        }
        match self.cmd.take() {
            Some(Cmd::Toggle) => match self.aloud.state() {
                State::Off => self.aloud.start(sh, a.now_ms),
                State::Reading => self.aloud.pause(sh, v),
                State::Paused => self.aloud.resume(a.now_ms),
            },
            Some(Cmd::Stop) => self.aloud.stop(sh, v),
            Some(Cmd::Skip(u, next)) => note = self.aloud.skip(sh, v, u, next),
            Some(Cmd::Chapter(next)) => note = self.aloud.chapter(sh, v, next),
            None => {}
        }
        if self.aloud.is_on() && (a.sleep != self.sleep || !was_on) {
            self.aloud.set_sleep(match a.sleep {
                i @ 1..=5 => Sleep::After([15, 30, 45, 60, 90][usize::from(i.unsigned_abs()) - 1] * 60_000),
                6 => Sleep::Chapter,
                _ => Sleep::Off,
            });
        }
        self.sleep = a.sleep;
        let stepped = self.aloud.step(sh, v, m, a.hold, a.now_ms);
        // (At the start of the book there is nothing to say of Prev.)
        let note = stepped.or(note.filter(|_| sh.book.top.offset > 0));
        let changed = self.aloud.take_changed();
        Out { event: note.map(note_value).or(changed.then_some(0)), slept: note == Some(Note::Slept) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SettingsCache;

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

    /// 0 means the screen reader's (the table: `books::tests`).
    #[test]
    fn settings() {
        use crate::settings::id::{READER_VOICE, SPEECH_RATE};
        assert_eq!([menu_settings()[0].id, menu_settings()[1].id], [id::SPEED, id::VOICE]);
        let mut s = S(SettingsCache::new());
        s.set_setting(SPEECH_RATE, 6);
        s.set_setting(READER_VOICE, 2);
        assert_eq!((voice_config(&s).rate, voice_config(&s).voice), (6, 2));
        s.set_setting(id::SPEED, 40);
        s.set_setting(id::VOICE, 1);
        assert_eq!((voice_config(&s).rate, voice_config(&s).voice), (40, 0));
        assert_eq!((reader_config(&s).rate, reader_config(&s).voice), (6, 2), "the reader's stay");
    }
}
