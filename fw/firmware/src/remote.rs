//! The presenter remote over USB (UI-6b, BT-4; 06 §4.3.1; feature
//! `remote`): a personality of its own, with the module's report format
//! (`orpheus_hid::combo`) on the keyboard's one interrupt endpoint. The
//! Authenticator's boot keyboard stays as it is.
//!
//! The UI hands taps to [`KEYS`] (`orpheus_hid::keys`: each releases
//! itself); [`pump`] sends what is due. Before the computer loses the
//! remote to another personality, [`release`] lets the pump send the
//! releases. A suspended bus takes none: the first reports after it wakes
//! release everything.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use critical_section::Mutex;
use embassy_futures::select::select;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use embassy_usb::class::hid::ReportId;
use embassy_usb::class::hid::device::{HidWriter, RequestHandler};
use embassy_usb::control::OutResponse;
use orpheus_apps::remote::{Link, Request};
use orpheus_hid::Transport;
use orpheus_hid::combo::{KEYBOARD_ID, Report};
use orpheus_hid::keys::Keys;

use crate::usbdev::{CURRENT, CURRENT_CARD_READER, CURRENT_IMAGE, CURRENT_REMOTE, MODE, Personality};

static KEYS: Mutex<RefCell<Keys>> = Mutex::new(RefCell::new(Keys::new()));
/// Something for the pump to do.
static WAKE: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// [`Link`] as a number.
static LINK: AtomicU8 = AtomicU8::new(0);
/// The user chose Connect, and not Disconnect since.
static WANTED: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static SUSPENDED: AtomicBool = AtomicBool::new(false);

const LINKS: [Link; 5] = [Link::Off, Link::Waiting, Link::Live, Link::Asleep, Link::Taken];

/// A report the computer does not fetch by then is given up; the release
/// after it is tried again.
const SEND_TIMEOUT: Duration = Duration::from_millis(50);
/// How long another personality waits for the releases: a tap's length and
/// two reports.
const RELEASE_TIMEOUT: Duration = Duration::from_millis(150);

fn keys<R>(f: impl FnOnce(&mut Keys) -> R) -> R {
    critical_section::with(|cs| f(&mut KEYS.borrow(cs).borrow_mut()))
}

#[must_use]
pub fn link() -> Link {
    LINKS[usize::from(LINK.load(Relaxed)).min(LINKS.len() - 1)]
}

fn set_link(l: Link) {
    if link() != l {
        keys(|k| k.link(l == Link::Live));
        LINK.store(l as u8, Relaxed);
    }
}

/// `RemoteService::remote_request`.
pub fn request(r: Request) -> bool {
    match r {
        Request::Connect => {
            if matches!(CURRENT.load(Relaxed), CURRENT_CARD_READER | CURRENT_IMAGE) {
                return false;
            }
            if !link().is_on() {
                WANTED.store(true, Relaxed);
                set_link(Link::Waiting);
                MODE.signal(Personality::Remote);
            }
            return true;
        }
        Request::Disconnect => {
            WANTED.store(false, Relaxed);
            if CURRENT.load(Relaxed) == CURRENT_REMOTE || link().is_on() {
                MODE.signal(Personality::Dev);
            }
            if CURRENT.load(Relaxed) != CURRENT_REMOTE {
                set_link(Link::Off);
            }
            keys(Keys::stop);
        }
        Request::Tap(r) => {
            if !keys(|k| k.tap(r)) {
                return false;
            }
        }
        Request::Release => keys(Keys::stop),
    }
    WAKE.signal(());
    true
}

/// The USB task begins a personality: the remote's, or another that has
/// the cable from now on.
pub fn personality(remote: bool) {
    if !remote && link() != Link::Off {
        set_link(if WANTED.swap(false, Relaxed) { Link::Taken } else { Link::Off });
    } else if remote {
        // (Again: a Disconnect may have crossed this Connect.)
        WANTED.store(true, Relaxed);
        set_link(Link::Waiting);
    }
}

/// Release what is down (the pump must be running beside this).
pub async fn release() {
    keys(Keys::stop);
    WAKE.signal(());
    let idle = async {
        while link() == Link::Live && !keys(|k| k.idle()) {
            // WAITS: same executor (`pump`; the UI and the USB task are thread mode)
            Timer::after_millis(2).await;
        }
    };
    let _ = with_timeout(RELEASE_TIMEOUT, idle).await;
}

/// Before the player switches off or restarts.
pub async fn release_for_shutdown() {
    release().await;
    request(Request::Disconnect);
}

pub struct Requests;

impl RequestHandler for Requests {
    fn set_report(&mut self, _id: ReportId, _data: &[u8]) -> OutResponse {
        OutResponse::Accepted
    }
    fn get_report(&mut self, id: ReportId, buf: &mut [u8]) -> Option<usize> {
        let r = match id {
            ReportId::In(KEYBOARD_ID) => Report::KEYS_RELEASED,
            ReportId::In(_) => Report::MEDIA_RELEASED,
            _ => return None,
        };
        let (b, n) = r.bytes();
        let n = n.min(buf.len());
        buf[..n].copy_from_slice(&b[..n]);
        Some(n)
    }
}

pub struct Bus;

impl embassy_usb::Handler for Bus {
    fn reset(&mut self) {
        READY.store(false, Relaxed);
        SUSPENDED.store(false, Relaxed);
        WAKE.signal(());
    }
    fn suspended(&mut self, suspended: bool) {
        SUSPENDED.store(suspended, Relaxed);
        WAKE.signal(());
    }
    fn configured(&mut self, configured: bool) {
        READY.store(configured, Relaxed);
        WAKE.signal(());
    }
}

struct Usb<'a, 'd>(&'a mut HidWriter<'d, atj2157_hal::usb::Driver, 8>);

impl Transport for Usb<'_, '_> {
    type Error = ();
    async fn report(&mut self, b: &[u8]) -> Result<(), ()> {
        match with_timeout(SEND_TIMEOUT, self.0.write(b)).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(()),
        }
    }
}

/// What the bus says of the computer.
fn seen() -> Link {
    if !crate::state::snapshot().cable {
        // Unplugged: the bus only seems to sleep.
        READY.store(false, Relaxed);
    }
    match (READY.load(Relaxed), SUSPENDED.load(Relaxed)) {
        (false, _) => Link::Waiting,
        (true, true) => Link::Asleep,
        (true, false) => Link::Live,
    }
}

/// The remote's side of its personality, until another one begins.
pub async fn pump(w: &mut HidWriter<'_, atj2157_hal::usb::Driver, 8>) {
    READY.store(false, Relaxed);
    SUSPENDED.store(false, Relaxed);
    loop {
        let now = seen();
        if now != Link::Live {
            set_link(now);
            let _ = select(WAKE.wait(), Timer::after_millis(100)).await;
            continue;
        }
        if link() != Link::Live {
            // Let the computer's driver bind and start to poll.
            let _ = with_timeout(Duration::from_secs(1), w.ready()).await;
            Timer::after_millis(300).await;
            if seen() == Link::Live {
                set_link(Link::Live);
            }
            continue;
        }
        let Some(o) = keys(Keys::due) else {
            let _ = select(WAKE.wait(), Timer::after_millis(100)).await;
            continue;
        };
        let ok = Usb(w).send_remote(&o.report).await.is_ok();
        keys(|k| k.sent(ok));
        Timer::after_millis(u64::from(o.wait_ms)).await;
    }
}

/// Developer channel: `remote connect|off|status`, `remote tap <n>` (an
/// action's number): for `/dev/hidraw*` on the workstation.
pub fn test_command(rest: &[u8]) -> bool {
    let ok = match rest {
        b"connect" => request(Request::Connect),
        b"off" => request(Request::Disconnect),
        b"status" => true,
        _ => {
            let Some(n) = rest.strip_prefix(b"tap ").filter(|n| n.iter().all(u8::is_ascii_digit)) else {
                return false;
            };
            let n = n.iter().fold(0u8, |a, d| a.saturating_mul(10).saturating_add(d - b'0'));
            orpheus_apps::remote::Action::from_index(n)
                .report(orpheus_hid::Layout::Us)
                .is_some_and(|r| request(Request::Tap(r)))
        }
    };
    crate::audio::reply(|w| {
        w.s(b"remote: ok=").u(u64::from(ok));
        w.s(b" link=").u(u64::from(LINK.load(Relaxed)));
        w.s(b" idle=").u(u64::from(keys(|k| k.idle())));
    });
    true
}
