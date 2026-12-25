//! "A computer is recording the microphone", for the ear (UAC-4, 06 §2.7).
//!
//! The player never lets a computer record its microphone without plainly
//! showing it. With the screen reader on the red icon is not enough: one
//! sentence says that a recording began, one that it ended, on every screen,
//! locked or dark too. [`MicNotice::step`] runs in every loop of the UI, and
//! until it returns true the computer gets silence.
//!
//! * The beginning is said at once, over whatever is being said. The
//!   computer hears the microphone when the sentence has begun to sound.
//! * The end is said once the reader is quiet and the recording has been
//!   over for [`CALM_MS`]. A program that opens and closes the stream again
//!   and again is waited for twice as long after each end that was said, up
//!   to [`CALM_MAX_MS`], until nothing changed for [`FORGET_MS`]. A beginning
//!   is only said after an end was, so this bounds both. What was said last
//!   errs on the safe side: "is recording" while the program pauses.
//! * A sentence cut off by a key or an event is said again when the reader
//!   is quiet; while the computer gets silence for it, after [`WAIT_MS`] at
//!   the latest.

use super::{Config, SpeechService};

/// The sentences.
pub const BEGAN: &str = "A computer is recording the microphone";
pub const ENDED: &str = "The microphone is no longer recorded";

/// How long a recording is over before its end is said: at first, at the
/// most.
pub const CALM_MS: u64 = 1000;
pub const CALM_MAX_MS: u64 = 32_000;
/// A computer that gets silence waits no longer than this for the reader to
/// be quiet.
pub const WAIT_MS: u64 = 3000;
/// The computer kept to one state for so long: the next end is said after
/// [`CALM_MS`] again.
pub const FORGET_MS: u64 = 60_000;

/// How the last notice fares.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Notice {
    /// It waits for its first sample to be heard.
    #[default]
    Waits,
    Sounds,
    /// Heard to its end.
    Over,
    /// Stopped before that; `true`: it had begun to sound.
    Cut(bool),
}

/// A speech service that knows whether one utterance is heard.
pub trait NoticeVoice: SpeechService {
    /// Say `text` now, instead of what is being said.
    fn notice(&mut self, text: &str);
    /// How the last [`NoticeVoice::notice`] fares.
    fn noticed(&self) -> Notice;
    /// Something sounds or waits.
    fn speaking(&self) -> bool;
}

/// See the module documentation.
#[derive(Debug)]
pub struct MicNotice {
    /// The reader is on.
    on: bool,
    /// The computer records.
    was: bool,
    /// The last sentence, said or due: that it does.
    told: bool,
    /// That sentence is to be said (again) once the reader is quiet.
    due: bool,
    due_since: u64,
    /// It was handed to the voice and was not over at the last look.
    pending: bool,
    /// [`BEGAN`] sounded: the computer may hear.
    open: bool,
    /// When `was` changed, and how long an end has to last.
    since: u64,
    calm: u64,
}

impl Default for MicNotice {
    fn default() -> Self {
        Self::new()
    }
}

impl MicNotice {
    #[must_use]
    pub const fn new() -> MicNotice {
        MicNotice {
            on: false,
            was: false,
            told: false,
            due: false,
            due_since: 0,
            pending: false,
            open: false,
            since: 0,
            calm: CALM_MS,
        }
    }

    /// One look. `recorded`: the computer would hear the microphone. Returns
    /// whether it may, as far as the ear is concerned.
    pub fn step(&mut self, now: u64, recorded: bool, cfg: &Config, sp: &mut dyn NoticeVoice) -> bool {
        if !cfg.on {
            *self = Self::new();
            return true;
        }
        if !self.on {
            // The reader introduces itself first.
            *self = Self::new();
            (self.on, self.was, self.since) = (true, recorded, now);
            (self.told, self.due, self.due_since) = (recorded, recorded, now);
            return false;
        }
        if recorded != self.was {
            if now.saturating_sub(self.since) >= FORGET_MS {
                self.calm = CALM_MS;
            }
            (self.was, self.since) = (recorded, now);
        }
        if self.pending {
            let heard = sp.noticed();
            self.pending = matches!(heard, Notice::Waits | Notice::Sounds);
            (self.due, self.due_since) = (matches!(heard, Notice::Cut(_)), now);
            self.open |= self.told && !matches!(heard, Notice::Waits | Notice::Cut(false));
        }
        if self.told && !recorded && !self.pending && !self.open {
            // It is over, and neither the user nor the computer heard any
            // of it.
            (self.told, self.due) = (false, false);
        }
        if recorded && !self.told {
            self.say(true, cfg, sp);
        } else if self.told && !recorded {
            if now >= self.since + self.calm && !sp.speaking() {
                self.calm = (self.calm * 2).min(CALM_MAX_MS);
                self.say(false, cfg, sp);
            }
        } else if self.due && (!sp.speaking() || (recorded && !self.open && now >= self.due_since + WAIT_MS))
        {
            self.say(self.told, cfg, sp);
        }
        self.open
    }

    /// "Where am I" said it.
    pub fn named(&mut self) {
        if self.open {
            (self.pending, self.due) = (false, false);
        }
    }

    /// When to look again, if nothing else happens.
    #[must_use]
    pub fn next_look(&self, now: u64) -> Option<u64> {
        if self.pending && self.told && !self.open {
            Some(now + 20)
        } else if self.told && !self.was {
            Some((self.since + self.calm).max(now + 250))
        } else {
            self.due.then_some(now + 250)
        }
    }

    fn say(&mut self, began: bool, cfg: &Config, sp: &mut dyn NoticeVoice) {
        sp.configure(cfg);
        sp.notice(if began { BEGAN } else { ENDED });
        (self.told, self.due, self.pending) = (began, false, true);
        self.open &= began;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::super::Earcon;
    use super::*;
    use std::vec::Vec;

    /// A voice: 100 ms until a sentence sounds, 2 s of it, in steps of
    /// 10 ms.
    #[derive(Default)]
    struct Mouth {
        now: u64,
        said: Vec<(u64, &'static str)>,
        notice: Notice,
        until: u64,
    }

    impl SpeechService for Mouth {
        fn stop(&mut self) {
            self.notice = match self.notice {
                Notice::Waits => Notice::Cut(false),
                Notice::Sounds => Notice::Cut(true),
                n => n,
            };
            self.until = 0;
        }
        fn say(&mut self, _: &str) {
            self.until = self.until.max(self.now) + 2000;
        }
        fn earcon(&mut self, _: Earcon) {}
    }

    impl NoticeVoice for Mouth {
        fn notice(&mut self, text: &str) {
            self.stop();
            self.said.push((self.now, if text == BEGAN { "began" } else { "ended" }));
            self.notice = Notice::Waits;
            self.until = self.now + 2100;
        }
        fn noticed(&self) -> Notice {
            self.notice
        }
        fn speaking(&self) -> bool {
            self.now < self.until
        }
    }

    struct Bench {
        m: MicNotice,
        v: Mouth,
        cfg: Config,
        open: bool,
    }

    impl Bench {
        fn new() -> Bench {
            let cfg = Config { on: true, ..Config::DEFAULT };
            let mut b = Bench { m: MicNotice::new(), v: Mouth::default(), cfg, open: false };
            b.run(100, false);
            b
        }
        fn run(&mut self, ms: u64, recorded: bool) {
            for _ in 0..ms / 10 {
                self.v.now += 10;
                let at = self.v.now;
                if self.v.speaking() && self.v.notice == Notice::Waits && at + 2000 >= self.v.until {
                    self.v.notice = Notice::Sounds;
                } else if !self.v.speaking() && self.v.notice == Notice::Sounds {
                    self.v.notice = Notice::Over;
                }
                self.open = self.m.step(at, recorded, &self.cfg, &mut self.v);
            }
        }
        fn words(&self) -> Vec<&'static str> {
            self.v.said.iter().map(|s| s.1).collect()
        }
    }

    #[test]
    fn a_call() {
        let mut b = Bench::new();
        b.v.say("a long text");
        b.run(90, true);
        assert_eq!((b.words(), b.open), (["began"].to_vec(), false), "at once, over the text");
        b.run(30, true);
        assert!(b.open, "it sounds");
        b.run(600_000, true);
        assert!(b.open);
        b.run(980, false);
        assert_eq!(b.v.said.len(), 1);
        b.run(40, false);
        assert_eq!((b.words(), b.open), (["began", "ended"].to_vec(), false));
        b.run(600_000, false);
        assert_eq!(b.v.said.len(), 2);
    }

    /// Whatever the period of a program that opens and closes the stream
    /// for ten minutes: few sentences, the last one true, and the computer
    /// never hears a recording that was not said.
    #[test]
    fn a_program_that_flaps() {
        for (on, off) in
            [(10, 10), (50, 500), (200, 900), (100, 1100), (1500, 1500), (3000, 5000), (100, 20_000)]
        {
            let mut b = Bench::new();
            for _ in 0..600_000 / (on + off) {
                b.run(on, true);
                b.run(off, false);
                assert!(!b.open || b.v.said.last().unwrap().1 == "began", "{on}/{off}");
            }
            assert!(b.v.said.len() <= 12, "{on}/{off}: {}", b.v.said.len());
            b.run(40_000, false);
            assert_eq!(b.words().last(), Some(&"ended"), "{on}/{off}");
            assert!(b.words().windows(2).all(|w| w[0] != w[1]), "{on}/{off}");
            // Forgotten after a quiet minute.
            b.run(FORGET_MS, false);
            b.run(5000, true);
            let n = b.v.said.len();
            b.run(CALM_MS + 50, false);
            assert_eq!(b.v.said.len(), n + 1);
        }
    }

    /// A key cuts the sentence: said again in the next quiet, and nothing
    /// goes to the computer if none of it sounded.
    #[test]
    fn cut_off() {
        for (after, open) in [(50, false), (500, true)] {
            let mut b = Bench::new();
            b.run(after, true);
            b.v.stop();
            b.v.say("Files");
            b.run(1900, true);
            assert_eq!((b.v.said.len(), b.open), (1, open), "{after}");
            b.run(300, true);
            assert_eq!((b.words(), b.open), (["began", "began"].to_vec(), true));
            b.run(9000, true);
            assert_eq!(b.v.said.len(), 2, "heard");
        }
    }

    /// Over before a word of it was heard: nothing more is said.
    #[test]
    fn over_before_it_sounded() {
        let mut b = Bench::new();
        b.run(50, true);
        b.v.stop();
        b.run(9000, false);
        assert_eq!((b.words(), b.open), (["began"].to_vec(), false));
    }

    /// The reader comes on in a recording: its own words first, silence for
    /// the computer until ours. Off: the icon is enough.
    #[test]
    fn the_reader_comes_on_and_goes() {
        let mut b = Bench::new();
        b.cfg.on = false;
        b.run(100, true);
        assert!(b.open && b.v.said.is_empty());
        b.cfg.on = true;
        b.run(10, true);
        b.v.say("Screen reader on");
        b.run(1980, true);
        assert_eq!((b.v.said.len(), b.open), (0, false));
        b.run(200, true);
        assert_eq!((b.words(), b.open), (["began"].to_vec(), true));
        b.cfg.on = false;
        b.run(10, true);
        assert!(b.open);
    }

    /// Someone who keeps the reader talking from the moment it comes on: the
    /// computer waits three seconds.
    #[test]
    fn does_not_wait_for_ever() {
        let mut b = Bench::new();
        b.cfg.on = false;
        b.run(10, true);
        b.cfg.on = true;
        for _ in 0..29 {
            b.v.say("Files");
            b.run(100, true);
        }
        assert_eq!((b.v.said.len(), b.open), (0, false));
        b.v.say("Files");
        b.run(300, true);
        assert_eq!((b.words(), b.open), (["began"].to_vec(), true));
    }

    /// "Where am I" cuts the sentence and says it itself.
    #[test]
    fn named_by_where_am_i() {
        let mut b = Bench::new();
        b.run(500, true);
        b.v.stop();
        b.v.say("Home, a computer is recording the microphone");
        b.m.named();
        b.run(9000, true);
        assert_eq!((b.v.said.len(), b.open), (1, true));
    }

    /// The UI looks again in time without anything else to wake it.
    #[test]
    fn looks_again() {
        let mut b = Bench::new();
        assert_eq!(b.m.next_look(0), None);
        b.run(10, true);
        assert_eq!(b.m.next_look(b.v.now), Some(b.v.now + 20), "to let the computer hear");
        b.run(5000, true);
        assert_eq!(b.m.next_look(b.v.now), None);
        b.run(10, false);
        assert_eq!(b.m.next_look(b.v.now), Some(b.v.now + CALM_MS), "to say the end");
    }
}
