//! When the next build is wanted (the card task asks before it idles).

/// A build wanted from some time on, in milliseconds since the start.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Wanted(Option<u64>);

impl Wanted {
    #[must_use]
    pub const fn new() -> Wanted {
        Wanted(None)
    }

    /// A build is wanted at `ms`. While one runs: another one after it, as
    /// it may have passed the folder that changed.
    pub fn ask(&mut self, ms: u64) {
        self.0 = Some(ms);
    }

    /// A build begins: it answers what was asked until now, and nothing
    /// that is asked later.
    pub fn begin(&mut self) {
        self.0 = None;
    }

    /// No build is wanted any more.
    pub fn cancel(&mut self) {
        self.0 = None;
    }

    #[must_use]
    pub fn is_wanted(&self) -> bool {
        self.0.is_some()
    }

    /// How long to wait for the next piece of work, 0 for now; `None`:
    /// nothing to do. `building`: a build is begun and not at its end.
    #[must_use]
    pub fn wait(&self, now: u64, building: bool) -> Option<u64> {
        if building { Some(0) } else { self.0.map(|at| at.saturating_sub(now)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// VER-2, 2026-12-26: a recording saved while the library was scanned
    /// asked for another scan; the end of the running one took that for its
    /// own, and the recording was not listed until the next start.
    #[test]
    fn regress_a_scan_asked_for_during_a_scan_was_forgotten() {
        let mut w = Wanted::new();
        assert_eq!((w.wait(100, false), w.is_wanted()), (None, false));
        w.ask(500);
        assert_eq!((w.wait(100, false), w.wait(900, false)), (Some(400), Some(0)));
        w.begin();
        // It runs, is put aside, goes on; then something new is saved.
        assert_eq!(w.wait(1000, true), Some(0));
        w.ask(1200);
        assert_eq!(w.wait(1200, true), Some(0));
        // Its end: the next one is due, and after that nothing.
        assert_eq!(w.wait(1300, false), Some(0));
        w.begin();
        assert_eq!(w.wait(1400, false), None);
        w.ask(5);
        w.cancel();
        assert_eq!(w.wait(1400, false), None);
    }
}
