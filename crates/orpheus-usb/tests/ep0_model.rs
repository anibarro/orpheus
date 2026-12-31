//! USB-W1: a model of the ATJ2157 EP0 path under embassy-usb's real
//! control state machine (06-connectivity §2.6).
//!
//! The model keeps exactly the hardware state the HAL driver
//! (`fw/atj2157-hal/src/usb.rs`) relies on — a latched SETUP in the CX FIFO,
//! the level-triggered SETUP interrupt and its mask, a DMA that finishes
//! when the test says so — in two flavours: the driver as it was when the
//! soak wedged (`Before`) and as it is (`After`: the SETUP read unmasks the
//! interrupt however it ends, a bus reset re-arms EP0, a data or status
//! stage that a newer SETUP or a bus event cuts off is given up).
//! Everything above it is embassy-usb 0.7 itself. Until 0.6 embassy-usb
//! ran `select(bus.poll(), control.setup())` and so dropped the SETUP read
//! whenever a bus event won; since `embassy-usb-driver` 0.3 the driver's
//! `Bus::poll` reports both. `Before` keeps the old `select` in its `poll`,
//! so the tests still show the failure; `After` is the HAL's `poll`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use embassy_futures::select::{Either, select};
use embassy_usb::{Builder, Config};
use embassy_usb_driver::{
    Bus as _, Direction, Endpoint, EndpointAddress, EndpointAllocError, EndpointConfig,
    EndpointDisabledError, EndpointError, EndpointIn, EndpointInfo, EndpointInterval, EndpointOut,
    EndpointType, Event, Speed, Unsupported,
};
use orpheus_proto::devchan::{self as dc, Info, REQ_INFO, REQ_TEST};
use orpheus_usb::devchan::{DevChannel, Target};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Flavour {
    Before,
    After,
}

/// What the device put on the bus, tagged with the host transfer it was
/// meant for and the one the host was running.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Out {
    Data { meant: u32, host: u32, len: usize },
    Done { meant: u32, host: u32 },
    Stall { meant: u32, host: u32 },
}

impl Out {
    fn misdirected(&self) -> bool {
        match *self {
            Out::Data { meant, host, .. } | Out::Done { meant, host } | Out::Stall { meant, host } => {
                meant != host
            }
        }
    }
}

#[derive(Default)]
struct Hw {
    flavour: Option<Flavour>,
    /// The SETUP in the CX FIFO and the host transfer number it starts.
    latched: Option<([u8; 8], u32)>,
    /// Host transfers started (SETUPs sent).
    host: u32,
    /// GIMR0 bit 0.
    masked: bool,
    /// SETUP_READY.
    ready: bool,
    /// The running DMA may finish (tests hold it to land a bus event
    /// mid-read).
    dma_go: bool,
    /// Host OUT data waiting in the FIFO.
    out_data: Option<Vec<u8>>,
    events: VecDeque<Event>,
    out: Vec<Out>,
    /// The bytes of the last data stage sent.
    sent: Vec<u8>,
    /// `DMCR` bit 6: the bus runs at high speed.
    high_speed: bool,
    /// The device address (`DAR`).
    address: u8,
    /// The speed the driver told embassy-usb.
    told: Option<Speed>,
    /// The transfer the device is serving.
    serving: u32,
}

impl Hw {
    fn after(&self) -> bool {
        self.flavour == Some(Flavour::After)
    }
    /// The level-triggered SETUP interrupt, as `on_irq` handles it.
    fn isr(&mut self) {
        if self.latched.is_some() && !self.masked {
            self.masked = true;
            self.ready = true;
        }
    }
    /// The host sends a SETUP (a newer one replaces a latched one).
    fn host_setup(&mut self, raw: [u8; 8]) {
        self.host += 1;
        self.latched = Some((raw, self.host));
        self.out_data = None;
        self.isr();
    }
    fn bus_reset(&mut self) {
        if self.after() {
            // `hw_bus_reset` (USB-W1): EP0 re-armed.
            self.ready = false;
            self.masked = false;
        }
        self.address = 0;
        self.events.push_back(Event::Reset(self.speed()));
        self.isr();
    }
    fn speed(&self) -> Speed {
        if self.high_speed { Speed::High } else { Speed::Full }
    }
    /// `cut_off`: a newer SETUP waits, or a reset or suspend does.
    fn cut_off(&self) -> bool {
        self.after() && (self.ready || self.stale())
    }
    fn stale(&self) -> bool {
        self.events.iter().any(|e| matches!(e, Event::Reset(_) | Event::Suspend))
    }
}

type Shared = Rc<RefCell<Hw>>;

struct Driver(Shared);
struct Bus(Shared);
struct NoEp(EndpointInfo);

impl<'a> embassy_usb_driver::Driver<'a> for Driver {
    type EndpointOut = NoEp;
    type EndpointIn = NoEp;
    type Bus = Bus;
    fn max_speed(&self) -> Speed {
        Speed::High
    }
    fn alloc_endpoint_out(&mut self, c: &EndpointConfig) -> Result<NoEp, EndpointAllocError> {
        let mut i = EndpointInfo::new(
            c.addr.unwrap_or(EndpointAddress::from(1)),
            c.ep_type,
            c.max_packet_size,
            c.interval,
        );
        i.full_speed_max_packet_size = c.full_speed_max_packet_size;
        Ok(NoEp(i))
    }
    fn alloc_endpoint_in(&mut self, _c: &EndpointConfig) -> Result<NoEp, EndpointAllocError> {
        Err(EndpointAllocError)
    }
    fn start(self, _mps: u16) -> Bus {
        Bus(self.0)
    }
}

impl Endpoint for NoEp {
    fn info(&self) -> EndpointInfo {
        self.0
    }
    async fn wait_enabled(&mut self) {}
    fn is_enabled(&self) -> bool {
        true
    }
    async fn set_stalled(&mut self, _stalled: bool) {}
    fn is_stalled(&self) -> bool {
        false
    }
}
impl EndpointIn for NoEp {
    async fn write_transfer(&mut self, _b: &[u8], _needs_zlp: bool) -> Result<(), EndpointError> {
        Err(EndpointError::Disabled)
    }
}
impl EndpointOut for NoEp {
    async fn read_transfer(&mut self, _b: &mut [u8]) -> Result<usize, EndpointError> {
        Err(EndpointError::Disabled)
    }
}

/// `SetupRead` of the fixed driver: unmask however the read ends.
struct Unmask(Shared);
impl Drop for Unmask {
    fn drop(&mut self) {
        let mut h = self.0.borrow_mut();
        h.masked = false;
        h.isr();
    }
}

impl Bus {
    /// A DMA that finishes when the test lets it.
    async fn dma(&self) {
        let hw = self.0.clone();
        poll_fn(move |_| if hw.borrow().dma_go { Poll::Ready(()) } else { Poll::Pending }).await;
    }

    async fn event(&self) -> Event {
        let hw = self.0.clone();
        poll_fn(move |_| hw.borrow_mut().events.pop_front().map_or(Poll::Pending, Poll::Ready)).await
    }

    async fn setup_ready(&self) {
        let hw = self.0.clone();
        poll_fn(move |_| if hw.borrow().ready { Poll::Ready(()) } else { Poll::Pending }).await;
    }

    /// Before USB-W1: `ControlPipe::setup`; the interrupt is unmasked only
    /// after the read.
    async fn setup_before(&self) -> [u8; 8] {
        loop {
            self.setup_ready().await;
            self.0.borrow_mut().ready = false;
            self.dma().await;
            let mut h = self.0.borrow_mut();
            let got = h.latched.take();
            h.masked = false;
            h.isr();
            if let Some((raw, n)) = got {
                h.serving = n;
                return raw;
            }
        }
    }

    /// `Bus::read_setup` of the HAL.
    async fn read_setup(&self) -> Option<Event> {
        {
            let mut h = self.0.borrow_mut();
            if !h.events.is_empty() || !h.ready {
                return None;
            }
            if h.address == 0 && h.told != Some(h.speed()) {
                h.told = Some(h.speed());
                return Some(Event::Reset(h.speed()));
            }
            h.ready = false;
        }
        let guard = Unmask(self.0.clone());
        self.dma().await;
        let got = self.0.borrow_mut().latched.take();
        let stale = self.0.borrow().stale();
        drop(guard);
        let (raw, n) = got?;
        if stale {
            return None;
        }
        self.0.borrow_mut().serving = n;
        Some(Event::Setup(raw))
    }

    fn status(&self, out: fn(u32, u32) -> Out) {
        let mut h = self.0.borrow_mut();
        if !h.cut_off() {
            let o = out(h.serving, h.host);
            h.out.push(o);
        }
    }
}

impl embassy_usb_driver::Bus for Bus {
    async fn enable(&mut self) {}
    async fn disable(&mut self) {}
    async fn poll(&mut self) -> Event {
        if !self.0.borrow().after() {
            // What embassy-usb 0.6 did above the driver.
            return match select(self.event(), pin!(self.setup_before())).await {
                Either::First(e) => e,
                Either::Second(raw) => Event::Setup(raw),
            };
        }
        loop {
            match select(self.event(), self.setup_ready()).await {
                Either::First(e) => {
                    if let Event::Reset(s) = e {
                        self.0.borrow_mut().told = Some(s);
                    }
                    return e;
                }
                Either::Second(()) => {
                    if let Some(e) = self.read_setup().await {
                        return e;
                    }
                }
            }
        }
    }

    fn control_max_packet_size(&self) -> usize {
        64
    }

    async fn control_data_out(&mut self, buf: &mut [u8]) -> Result<usize, EndpointError> {
        // The OUT DMA runs until the CX FIFO holds something or the
        // transfer is cut off.
        let hw = self.0.clone();
        poll_fn(move |_| {
            let h = hw.borrow();
            if h.cut_off() || (h.dma_go && (h.out_data.is_some() || h.latched.is_some())) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        let mut h = self.0.borrow_mut();
        if h.cut_off() {
            return Err(EndpointError::Disabled);
        }
        // The OUT DMA drains the CX FIFO: the host's data, or the newer
        // SETUP when the host gave up and moved on.
        let bytes = match h.out_data.take() {
            Some(d) => d,
            None => match h.latched {
                Some((raw, _)) if !h.after() => {
                    h.latched = None;
                    raw.to_vec()
                }
                _ => return Err(EndpointError::Disabled),
            },
        };
        let n = bytes.len().min(buf.len());
        buf[..n].copy_from_slice(&bytes[..n]);
        Ok(n)
    }

    async fn control_data_in(&mut self, data: &[u8], _z: bool) -> Result<(), EndpointDisabledError> {
        let mut h = self.0.borrow_mut();
        if h.cut_off() {
            return Err(EndpointDisabledError);
        }
        let (meant, host) = (h.serving, h.host);
        h.out.push(Out::Data { meant, host, len: data.len() });
        h.out.push(Out::Done { meant, host });
        h.sent = data.to_vec();
        Ok(())
    }

    async fn control_accept(&mut self) {
        self.status(|meant, host| Out::Done { meant, host });
    }

    async fn control_reject(&mut self) {
        self.status(|meant, host| Out::Stall { meant, host });
    }

    async fn control_accept_set_address(&mut self, a: u8) {
        self.0.borrow_mut().address = a;
        self.control_accept().await;
    }

    async fn endpoint_set_enabled(&mut self, _a: EndpointAddress, _e: bool) {}
    fn endpoint_is_enabled(&mut self, _a: EndpointAddress) -> bool {
        true
    }
    async fn endpoint_set_stalled(&mut self, _a: EndpointAddress, _s: bool) {}
    fn endpoint_is_stalled(&mut self, _a: EndpointAddress) -> bool {
        false
    }
    async fn remote_wakeup(&mut self) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
}

struct Fw;
impl Target for Fw {
    fn info(&mut self) -> Info {
        Info { version: dc::VERSION, ..Info::default() }
    }
    fn read_mem(&mut self, _a: u32, b: &mut [u8]) -> bool {
        b.fill(0);
        true
    }
    fn read_frame(&mut self, _o: u32, _b: &mut [u8]) -> usize {
        0
    }
    fn read_log(&mut self, _o: u32, _b: &mut [u8]) -> usize {
        0
    }
    fn stats(&mut self, _g: u16, _o: &mut [u32]) -> usize {
        0
    }
    fn keys(&mut self, _e: &[(u8, bool)]) {}
    fn request_reboot(&mut self, _t: u16) {}
    fn development(&self) -> bool {
        true
    }
    fn test_command(&mut self, _d: &[u8]) -> bool {
        true
    }
}

fn vendor(dir_in: bool, request: u8, length: u16) -> [u8; 8] {
    let l = length.to_le_bytes();
    [0x40 | if dir_in { 0x80 } else { 0 }, request, 0, 0, 0, 0, l[0], l[1]]
}

/// Run embassy-usb's device over the model; `script` acts between polls.
fn run(flavour: Flavour, script: impl FnOnce(&Shared, &mut dyn FnMut())) -> Vec<Out> {
    let hw: Shared = Rc::new(RefCell::new(Hw { flavour: Some(flavour), dma_go: true, ..Hw::default() }));
    let mut cfg_desc = [0u8; 256];
    let mut bos = [0u8; 256];
    let mut msos = [0u8; 256];
    let mut ctl = [0u8; 1024];
    let mut chan = DevChannel::new(Fw);
    let mut b = Builder::new(
        Driver(hw.clone()),
        Config::new(dc::DEV_VID, dc::DEV_PID),
        &mut cfg_desc,
        &mut bos,
        &mut msos,
        &mut ctl,
    );
    b.handler(&mut chan);
    // (Its bulk OUT endpoint: the descriptor tests read its packet size.)
    let _ = orpheus_usb::webusb::dev_interface(&mut b, true);
    let mut dev = b.build();
    let mut fut = pin!(dev.run());
    let mut cx = Context::from_waker(Waker::noop());
    let mut step = || {
        for _ in 0..8 {
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
    };
    hw.borrow_mut().events.push_back(Event::PowerDetected);
    step();
    hw.borrow_mut().bus_reset();
    step();
    script(&hw, &mut step);
    hw.borrow().out.clone()
}

/// The host asks INFO; true when the device answered it.
fn info_answered(hw: &Shared, step: &mut dyn FnMut()) -> bool {
    let n = hw.borrow().out.len();
    hw.borrow_mut().host_setup(vendor(true, REQ_INFO, 32));
    step();
    let h = hw.borrow();
    let host = h.host;
    h.out[n..].iter().any(|o| matches!(o, Out::Done { meant, host: hh } if *meant == host && *hh == host))
}

/// A bus event (suspend, then resume) while the SETUP read's DMA runs.
fn event_during_setup_read(hw: &Shared, step: &mut dyn FnMut()) {
    hw.borrow_mut().dma_go = false;
    hw.borrow_mut().host_setup(vendor(true, REQ_INFO, 32));
    step();
    hw.borrow_mut().events.push_back(Event::Suspend);
    step();
    hw.borrow_mut().events.push_back(Event::Resume);
    step();
    hw.borrow_mut().dma_go = true;
    step();
}

#[test]
fn both_flavours_answer_normally() {
    for f in [Flavour::Before, Flavour::After] {
        run(f, |hw, step| {
            for _ in 0..5 {
                assert!(info_answered(hw, step), "{f:?}");
            }
        });
    }
}

#[test]
fn before_w1_a_bus_event_during_the_setup_read_deafens_ep0_for_good() {
    let out = run(Flavour::Before, |hw, step| {
        assert!(info_answered(hw, step));
        event_during_setup_read(hw, step);
        // The read was dropped with the interrupt masked: SETUP
        // packets are latched, never read; a bus reset (re-plug) does not
        // help.
        assert!(hw.borrow().masked);
        assert!(!info_answered(hw, step));
        hw.borrow_mut().bus_reset();
        step();
        assert!(!info_answered(hw, step));
        assert!(!info_answered(hw, step));
    });
    assert_eq!(out.iter().filter(|o| matches!(o, Out::Done { .. })).count(), 1);
}

/// Regression: the USB stack went deaf until a restart (bug USB-W1,
/// 2026-11-24, found by the first soak: "error -71" on set-address even
/// after the cable went in again). A bus event during the SETUP read left
/// its interrupt masked for good (the `Before` flavour:
/// `before_w1_a_bus_event_during_the_setup_read_deafens_ep0_for_good`).
#[test]
fn regress_usb_w1_setup_read_is_drop_safe() {
    run(Flavour::After, |hw, step| {
        assert!(info_answered(hw, step));
        event_during_setup_read(hw, step);
        assert!(!hw.borrow().masked);
        assert!(info_answered(hw, step));
        assert!(info_answered(hw, step));
    });
}

/// The host gives up on a TEST OUT the device is slow with (its data
/// stage not read yet) and sends the next request, an IN.
fn cancelled_out_then_in(hw: &Shared, step: &mut dyn FnMut()) {
    // The device reads the SETUP; the data stage has not reached it yet.
    hw.borrow_mut().host_setup(vendor(false, REQ_TEST, 6));
    step();
    // Host timeout: the next SETUP replaces the transfer.
    hw.borrow_mut().host_setup(vendor(true, REQ_INFO, 32));
    step();
}

#[test]
fn before_w1_a_late_status_lands_on_the_next_transfer() {
    let out = run(Flavour::Before, |hw, step| {
        assert!(info_answered(hw, step));
        cancelled_out_then_in(hw, step);
    });
    // The old OUT DMA swallowed the INFO SETUP as its data and finished
    // the old transfer while the host ran the new one: the host sees a
    // status stage where it wants data (the soak's PEEK "Stall").
    assert!(out.iter().any(Out::misdirected), "{out:?}");
}

/// Regression: USB-W1 (2026-11-24): the soak's PEEK stalled after a
/// cancelled TEST OUT, because the old transfer's status stage landed on
/// the next one (`before_w1_a_late_status_lands_on_the_next_transfer`).
#[test]
fn regress_usb_w1_overtaken_transfer_is_given_up() {
    let out = run(Flavour::After, |hw, step| {
        assert!(info_answered(hw, step));
        cancelled_out_then_in(hw, step);
        assert!(info_answered(hw, step));
    });
    assert!(!out.iter().any(Out::misdirected), "{out:?}");
    // The INFO that overtook the TEST was answered too.
    let host = 3;
    assert!(out.contains(&Out::Done { meant: host, host }), "{out:?}");
}

/// Regression: USB-W1 (2026-11-24): a bus reset (the cable out and in
/// again) did not bring a deaf EP0 back.
#[test]
fn regress_usb_w1_bus_reset_re_arms_ep0() {
    run(Flavour::After, |hw, step| {
        // Whatever left the interrupt masked, a reset clears it.
        hw.borrow_mut().masked = true;
        assert!(!info_answered(hw, step));
        hw.borrow_mut().bus_reset();
        step();
        assert!(info_answered(hw, step));
    });
}

/// `Bus::poll` is dropped with the SETUP read's DMA running (the
/// personality ends): the interrupt is unmasked, and the next SETUP is
/// read by the next `poll`.
#[test]
fn a_poll_dropped_during_the_setup_read_leaves_ep0_armed() {
    let hw: Shared = Rc::new(RefCell::new(Hw { flavour: Some(Flavour::After), ..Hw::default() }));
    let mut bus = Bus(hw.clone());
    hw.borrow_mut().told = Some(Speed::Full);
    hw.borrow_mut().host_setup(vendor(true, REQ_INFO, 32));
    {
        let mut read = pin!(bus.poll());
        assert!(read.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
        assert!(hw.borrow().masked);
    }
    assert!(!hw.borrow().masked || hw.borrow().ready);
    hw.borrow_mut().dma_go = true;
    let next = vendor(false, REQ_TEST, 6);
    hw.borrow_mut().host_setup(next);
    let got = embassy_futures::block_on(bus.poll());
    assert_eq!(got, Event::Setup(next));
}

/// The bus is suspended while the device waits for an OUT request's data:
/// the request is given up at once, and embassy-usb still hears of the
/// suspend (the driver must not swallow it), so the next SETUP is served.
#[test]
fn a_suspend_cuts_a_data_stage_off_and_is_still_reported() {
    let out = run(Flavour::After, |hw, step| {
        hw.borrow_mut().host_setup(vendor(false, REQ_TEST, 6));
        step();
        assert!(hw.borrow().out.is_empty(), "still waiting for the data");
        hw.borrow_mut().events.push_back(Event::Suspend);
        step();
        assert!(hw.borrow().events.is_empty(), "the suspend was taken");
        hw.borrow_mut().events.push_back(Event::Resume);
        step();
        assert!(info_answered(hw, step));
    });
    assert!(!out.iter().any(|o| matches!(o, Out::Done { meant: 1, .. })), "{out:?}");
}

/// The bulk endpoint's packet size in the configuration the device sends.
fn configured_mps(hw: &Shared, step: &mut dyn FnMut()) -> u16 {
    hw.borrow_mut().host_setup([0x80, 6, 0, 2, 0, 0, 255, 0]);
    step();
    let d = hw.borrow().sent.clone();
    let mut i = 0;
    while d[i + 1] != 5 {
        i += usize::from(d[i]);
    }
    u16::from_le_bytes([d[i + 4], d[i + 5]])
}

/// The reset interrupt comes before the high-speed handshake is over, so
/// the reset is reported with full speed; the first SETUP proves the speed
/// and corrects it. (With the wrong one the card reader would be described
/// with 64 B packets on a high-speed bus.)
#[test]
fn the_first_setup_corrects_the_speed_of_the_reset() {
    run(Flavour::After, |hw, step| {
        assert_eq!(configured_mps(hw, step), 64);
        for (hs, mps) in [(true, 512), (false, 64), (true, 512)] {
            // Reported with the speed of before ...
            hw.borrow_mut().bus_reset();
            step();
            // ... and then the handshake ends.
            hw.borrow_mut().high_speed = hs;
            assert_eq!(configured_mps(hw, step), mps);
        }
        // Once addressed, the speed is settled: no reset is made up.
        hw.borrow_mut().host_setup([0, 5, 9, 0, 0, 0, 0, 0]);
        step();
        assert_eq!(hw.borrow().address, 9);
        hw.borrow_mut().high_speed = false;
        assert_eq!(configured_mps(hw, step), 512);
    });
}

#[test]
fn endpoints_are_unused() {
    let e = NoEp(EndpointInfo::new(
        EndpointAddress::from_parts(1, Direction::In),
        EndpointType::Bulk,
        64,
        EndpointInterval::NONE,
    ));
    assert_eq!(e.info().max_packet_size, 64);
}
