//! The remote's keys on their way to a computer (BT-4, 06 §4.3.1).
//!
//! The remote only taps: a key goes down and comes up again
//! [`HOLD_MS`] later without anybody asking, so the longest a key can be
//! down on the computer is that and the time one report takes. Holding a
//! key of the player repeats the tap.
//!
//! [`Keys`] knows what may be down there. A press counts from the moment
//! it is handed out ([`Keys::due`]), whatever became of it, until a
//! release was sent ([`Keys::sent`]). [`Keys::stop`] throws away what
//! waits and leaves the release to be sent, if one is due. A link that
//! went takes the keys with it (a computer releases the keys of a
//! keyboard that is gone); the next one begins with releases all the same.

use crate::combo::Report;

/// A tap's length and the pause after it.
pub const HOLD_MS: u16 = 24;
pub const GAP_MS: u16 = 12;
/// Taps that can wait. More are refused: they would come out long after
/// the key was pressed.
pub const QUEUE: usize = 6;

/// A report to send and the pause after it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Out {
    pub report: Report,
    pub wait_ms: u16,
}

#[derive(Clone, Copy, Debug)]
pub struct Keys {
    queue: [Report; QUEUE],
    n: u8,
    /// Keys, consumer keys may be down on the computer.
    down: [bool; 2],
    /// Handed out by `due`, not answered yet.
    out: Option<Report>,
    live: bool,
}

impl Default for Keys {
    fn default() -> Self {
        Self::new()
    }
}

const fn kind(r: &Report) -> usize {
    matches!(r, Report::Media(_)) as usize
}

impl Keys {
    #[must_use]
    pub const fn new() -> Keys {
        Keys { queue: [Report::KEYS_RELEASED; QUEUE], n: 0, down: [false; 2], out: None, live: false }
    }

    /// A computer takes reports (`true`), or no longer does.
    pub fn link(&mut self, live: bool) {
        self.n = 0;
        self.out = None;
        self.live = live;
        self.down = [live; 2];
    }

    #[must_use]
    pub const fn live(&self) -> bool {
        self.live
    }

    /// Press and release what is down in `r`. False: no computer, nothing
    /// to press, or too many waiting; nothing is sent then.
    pub fn tap(&mut self, r: Report) -> bool {
        let n = usize::from(self.n);
        if !self.live || r.is_released() || n == QUEUE {
            return false;
        }
        self.queue[n] = r;
        self.n += 1;
        true
    }

    /// Nothing more is pressed; what may be down is released.
    pub fn stop(&mut self) {
        self.n = 0;
    }

    /// The report to send now; [`Keys::sent`] follows. Releases go first.
    pub fn due(&mut self) -> Option<Out> {
        if !self.live {
            return None;
        }
        let (report, wait_ms) = if self.down[0] {
            (Report::KEYS_RELEASED, GAP_MS)
        } else if self.down[1] {
            (Report::MEDIA_RELEASED, GAP_MS)
        } else if self.n > 0 {
            let r = self.queue[0];
            self.queue.copy_within(1.., 0);
            self.n -= 1;
            self.down[kind(&r)] = true;
            (r, HOLD_MS)
        } else {
            return None;
        };
        self.out = Some(report);
        Some(Out { report, wait_ms })
    }

    /// What became of the report [`Keys::due`] gave. Not calling it is as
    /// `false`: a release is sent again.
    pub fn sent(&mut self, ok: bool) {
        if let Some(r) = self.out.take()
            && ok
            && r.is_released()
        {
            self.down[kind(&r)] = false;
        }
    }

    /// Nothing waits, and nothing is down on a computer.
    #[must_use]
    pub const fn idle(&self) -> bool {
        self.n == 0 && !self.down[0] && !self.down[1]
    }
}

/// Send what is due over `t`; the pause to make, `None`: nothing was due.
pub async fn step<T: crate::Transport>(t: &mut T, k: &mut Keys) -> Option<u16> {
    let o = k.due()?;
    let ok = t.send_remote(&o.report).await.is_ok();
    k.sent(ok);
    Some(o.wait_ms)
}

/// The Bluetooth module as a way to the computer: not available. Its HID
/// service takes [`crate::combo`]'s reports, but the command that feeds
/// it is not known (BT-3, docs/hw/bluetooth.md), so nothing is sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Bluetooth;

/// Why [`Bluetooth`] sends nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NotAvailable;

impl Bluetooth {
    /// Whether the remote can offer it.
    pub const AVAILABLE: bool = false;
}

impl crate::Transport for Bluetooth {
    type Error = NotAvailable;
    async fn report(&mut self, _bytes: &[u8]) -> Result<(), NotAvailable> {
        Err(NotAvailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combo::media;

    #[test]
    fn a_tap_releases_itself() {
        let mut k = Keys::new();
        assert!(!k.tap(Report::key(0, 4)), "no computer");
        assert_eq!(k.due(), None);
        k.link(true);
        // The first reports of a link release everything.
        for r in [Report::KEYS_RELEASED, Report::MEDIA_RELEASED] {
            assert_eq!(k.due().unwrap().report, r);
            k.sent(true);
        }
        assert!(k.idle());
        assert!(k.tap(Report::key(2, 4)) && k.tap(Report::Media(media::NEXT)));
        let want = [
            (Report::key(2, 4), HOLD_MS),
            (Report::KEYS_RELEASED, GAP_MS),
            (Report::Media(media::NEXT), HOLD_MS),
            (Report::MEDIA_RELEASED, GAP_MS),
        ];
        for (report, wait_ms) in want {
            assert_eq!(k.due(), Some(Out { report, wait_ms }));
            k.sent(true);
        }
        assert_eq!(k.due(), None);
        assert!(!k.tap(Report::KEYS_RELEASED), "nothing to press");
    }

    #[test]
    fn stop_and_failures_release() {
        let mut k = Keys::new();
        k.link(true);
        while k.due().is_some() {
            k.sent(true);
        }
        for _ in 0..QUEUE {
            assert!(k.tap(Report::key(0, 5)));
        }
        assert!(!k.tap(Report::key(0, 5)), "full");
        // The press failed, perhaps after it had arrived.
        assert!(!k.due().unwrap().report.is_released());
        k.sent(false);
        k.stop();
        assert!(!k.idle());
        // A release that fails is sent again; so is one nobody answered for.
        assert_eq!(k.due().unwrap().report, Report::KEYS_RELEASED);
        k.sent(false);
        assert_eq!(k.due().unwrap().report, Report::KEYS_RELEASED);
        assert_eq!(k.due().unwrap().report, Report::KEYS_RELEASED);
        k.sent(true);
        assert!(k.idle() && k.due().is_none());
    }

    #[test]
    fn bluetooth_says_no() {
        const { assert!(!Bluetooth::AVAILABLE) };
        let mut k = Keys::new();
        k.link(true);
        assert!(embassy_futures::block_on(step(&mut Bluetooth, &mut k)).is_some());
        assert!(!k.idle(), "nothing was sent");
    }
}
