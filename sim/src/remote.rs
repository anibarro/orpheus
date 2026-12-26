//! The presenter remote's way to a fake computer (BT-4, UI-6b), which
//! shows the keys it receives by name.
//!
//! The reports take the path they take on the player: `orpheus_hid::keys`
//! releases every tap, `Transport` carries the bytes, and
//! `orpheus_hid::host::RemoteHost` reads them as a computer does.
//!
//! Script: `set:usb=host` plugs the computer in, `set:remotepc=asleep` or
//! `awake`; `expect-keys:F5|Right|Page_Down` checks (and forgets) the keys
//! it got since the last time, `_` for a space, `expect-keys:none` none.

use embassy_futures::block_on;
use orpheus_apps::remote::{Link, Remote, Request};
use orpheus_hid::combo::Report;
use orpheus_hid::host::RemoteHost;
use orpheus_hid::keys::{Keys, step};
use orpheus_hid::remote::Action;
use orpheus_hid::{Layout, Transport};

/// A computer takes this long to set the remote up.
const SETUP_MS: u64 = 300;

struct Wire<'a>(&'a mut RemoteHost);

impl Transport for Wire<'_> {
    type Error = ();
    async fn report(&mut self, b: &[u8]) -> Result<(), ()> {
        self.0.feed(b);
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct SimRemote {
    pub state: Remote,
    link: Link,
    asleep: bool,
    /// Until the computer has set it up, ms.
    setup: u64,
    keys: Keys,
    /// Until the next report, ms.
    pause: u64,
    pub host: RemoteHost,
    /// Presses `expect-keys` has seen.
    seen: u32,
}

impl SimRemote {
    #[must_use]
    pub const fn link(&self) -> Link {
        self.link
    }

    fn set_link(&mut self, l: Link) {
        self.link = l;
        self.keys.link(l == Link::Live);
        self.pause = 0;
    }

    /// Send all that is due, however long it takes.
    fn drain(&mut self) {
        while block_on(step(&mut Wire(&mut self.host), &mut self.keys)).is_some() {}
    }

    /// The remote leaves the computer: what is down is released first.
    fn leave(&mut self, to: Link) {
        self.keys.stop();
        self.drain();
        self.set_link(to);
        self.host.unplug();
    }

    pub fn request(&mut self, r: Request) -> bool {
        match r {
            Request::Connect => {
                if !self.link.is_on() {
                    self.setup = SETUP_MS;
                    self.set_link(Link::Waiting);
                }
                true
            }
            Request::Disconnect => {
                self.leave(Link::Off);
                true
            }
            Request::Tap(r) => self.keys.tap(r),
            Request::Release => {
                self.keys.stop();
                true
            }
        }
    }

    /// Something else on the player has the cable. True if it was the
    /// remote's.
    pub fn taken(&mut self) -> bool {
        let on = self.link.is_on();
        if on {
            self.leave(Link::Taken);
        }
        on
    }

    /// `computer`: one is at the cable. True if the link changed.
    pub fn advance(&mut self, ms: u64, computer: bool) -> bool {
        let was = self.link;
        if was.is_on() {
            if !computer {
                self.setup = SETUP_MS;
                if was != Link::Waiting {
                    // The cable went, and the keyboard with it.
                    self.set_link(Link::Waiting);
                    self.host.unplug();
                }
            } else if self.setup > 0 {
                self.setup = self.setup.saturating_sub(ms);
            } else {
                let to = if self.asleep { Link::Asleep } else { Link::Live };
                if to != was {
                    if to == Link::Asleep {
                        self.keys.stop();
                        self.drain();
                    }
                    self.set_link(to);
                }
            }
        }
        let mut left = ms;
        while self.pause <= left {
            left -= self.pause;
            self.pause = 0;
            match block_on(step(&mut Wire(&mut self.host), &mut self.keys)) {
                Some(p) => self.pause = p.into(),
                None => return self.link != was,
            }
        }
        self.pause -= left;
        self.link != was
    }

    /// `set:remotepc=`; false: not a value.
    pub fn set(&mut self, v: &str) -> bool {
        self.asleep = v == "asleep";
        matches!(v, "asleep" | "awake")
    }

    /// Every key the computer got, by name, on its layout.
    #[must_use]
    pub fn pressed(&self, layout: Layout) -> Vec<&'static str> {
        self.host.presses().map(|r| name(r, layout)).collect()
    }

    /// Those since the last call.
    pub fn news(&mut self, layout: Layout) -> Vec<&'static str> {
        let n = self.host.count() - core::mem::replace(&mut self.seen, self.host.count());
        let all = self.pressed(layout);
        all[all.len() - all.len().min(n as usize)..].to_vec()
    }
}

fn name(r: Report, layout: Layout) -> &'static str {
    Action::of(r, layout).map_or("?", Action::label)
}
