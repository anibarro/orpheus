//! "Computer connected" (05 §6.5): when to ask the user, or to carry out
//! Settings › USB › When connected, and when a pulled cable ends File
//! transfer.
//!
//! A computer is told from a charger by the SETUP packets it sends. It is
//! announced once for each time the cable is plugged in: a computer
//! enumerates the player again after every personality change, recovery and
//! wake, and a plug with a loose contact drops the link for a moment
//! (seen on a player 2026-12-31: 0.3 s each). Only [`GONE_MS`] without the
//! cable end a connection.

/// The cable must be away this long before the computer counts as gone.
pub const GONE_MS: u32 = 3_000;

/// What the player presents to the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presents {
    /// Charging and the developer channel: nothing chosen yet.
    Nothing,
    /// The card (File transfer).
    Card,
    /// A keyboard or a disk image: chosen in its own app.
    Other,
}

/// One reading, about once a second.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    /// Uptime (ms).
    pub now_ms: u32,
    pub cable: bool,
    /// SETUP packets read since the start (counter).
    pub setups: u32,
    pub presents: Presents,
    /// A host test runs: it must not meet a question.
    pub test: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A computer is there: ask, or do what the setting says.
    Computer,
    /// The cable is gone.
    Gone {
        /// The card was with the computer: take it back.
        take_card: bool,
    },
}

/// Six bytes: it lives in the UI task's static RAM, which is full.
#[derive(Clone, Copy, Debug)]
pub struct Connect {
    /// SETUPs counted when the last connection ended (low bits).
    base: u16,
    /// The cable is away since: uptime in 1/8 s (low bits), while `off`.
    away: u16,
    off: bool,
    state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// No connection, and the player knows it.
    Gone,
    /// The cable is in: no computer seen.
    Cable,
    /// This connection's computer was announced (or needs no question).
    Announced,
}

impl Connect {
    #[must_use]
    pub const fn new() -> Self {
        // `Gone`: a start without the cable is no news.
        Connect { base: 0, away: 0, off: false, state: State::Gone }
    }

    pub fn step(&mut self, s: Sample) -> Option<Event> {
        let (setups, eighths) = (s.setups as u16, (s.now_ms / 125) as u16);
        if !s.cable {
            if !self.off {
                (self.off, self.away) = (true, eighths);
            }
            if u32::from(eighths.wrapping_sub(self.away)) * 125 < GONE_MS {
                return None;
            }
            self.away = eighths.wrapping_sub((GONE_MS / 125) as u16);
            self.base = setups;
            // The card may also have been given away without a cable (the
            // question answered after the plug was pulled).
            let take_card = s.presents == Presents::Card;
            let news = self.state != State::Gone || take_card;
            self.state = State::Gone;
            return news.then_some(Event::Gone { take_card });
        }
        self.off = false;
        if self.state == State::Announced {
            return None;
        }
        self.state = State::Cable;
        if setups == self.base {
            return None;
        }
        self.state = State::Announced;
        (!s.test && s.presents == Presents::Nothing).then_some(Event::Computer)
    }
}

impl Default for Connect {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Sample =
        Sample { now_ms: 0, cable: true, setups: 0, presents: Presents::Nothing, test: false };

    /// The player's UI only ever sent "no computer" (2026-12-30, found on
    /// an owner's player): the "computer connected" question never came and
    /// "When connected" did nothing, so File transfer could not be chosen.
    #[test]
    fn regress_a_computer_was_never_announced() {
        let mut c = Connect::new();
        assert_eq!(c.step(IDLE), None);
        assert_eq!(c.step(Sample { now_ms: 1000, setups: 14, ..IDLE }), Some(Event::Computer));
    }

    #[test]
    fn a_charger_is_no_computer() {
        let mut c = Connect::new();
        for t in 0..100 {
            assert_eq!(c.step(Sample { now_ms: t * 1000, ..IDLE }), None);
        }
    }

    #[test]
    fn once_per_connection_whatever_the_link_does() {
        let mut c = Connect::new();
        assert_eq!(c.step(Sample { setups: 5, ..IDLE }), Some(Event::Computer));
        // Enumerated again; the contact lost for less than GONE_MS.
        for (t, cable) in [(1, true), (2, false), (3, false), (4, true), (5, false), (6, true)] {
            assert_eq!(c.step(Sample { now_ms: t * 1000, cable, setups: 5 + t * 9, ..IDLE }), None, "{t}");
        }
        // Really unplugged, then plugged in again.
        let off = |t: u32| Sample { now_ms: t * 1000, cable: false, setups: 60, ..IDLE };
        assert_eq!(c.step(off(10)), None);
        assert_eq!(c.step(off(12)), None);
        assert_eq!(c.step(off(13)), Some(Event::Gone { take_card: false }));
        assert_eq!(c.step(off(14)), None);
        assert_eq!(c.step(Sample { now_ms: 20_000, setups: 60, ..IDLE }), None);
        assert_eq!(c.step(Sample { now_ms: 21_000, setups: 70, ..IDLE }), Some(Event::Computer));
    }

    /// Once File transfer could be chosen, a pulled cable would have left
    /// the card with the USB task until a restart (found 2026-12-31).
    #[test]
    fn regress_a_pulled_cable_kept_the_card() {
        let mut c = Connect::new();
        c.step(Sample { setups: 5, ..IDLE });
        let off = |t| Sample { now_ms: t, cable: false, setups: 90, presents: Presents::Card, test: false };
        assert_eq!(c.step(off(1000)), None);
        assert_eq!(c.step(off(4000)), Some(Event::Gone { take_card: true }));
        // Chosen after the plug was pulled: taken back as well.
        let mut c = Connect::new();
        assert_eq!(c.step(Sample { presents: Presents::Nothing, ..off(0) }), None);
        assert_eq!(c.step(off(5000)), Some(Event::Gone { take_card: true }));
    }

    #[test]
    fn no_question_in_a_test_or_when_already_chosen() {
        for s in [
            Sample { setups: 5, test: true, ..IDLE },
            Sample { setups: 5, presents: Presents::Other, ..IDLE },
            Sample { setups: 5, presents: Presents::Card, ..IDLE },
        ] {
            let mut c = Connect::new();
            assert_eq!(c.step(s), None);
            // Nor afterwards, when that ends.
            assert_eq!(c.step(Sample { now_ms: 1000, setups: 30, ..IDLE }), None);
        }
    }
}
