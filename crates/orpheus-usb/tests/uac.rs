//! The sound card as a computer sees it (UAC-1): embassy-usb's real device
//! over a driver that answers at once. Golden descriptors of every
//! variant (`tests/uac/*.txt`; `ORPHEUS_BLESS=1` rewrites them), a checker
//! that reads them as a host does and shares no code with their writer,
//! and the class requests over the wire.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use embassy_usb::{Builder, Config};
use embassy_usb_driver::{
    Direction, Endpoint, EndpointAddress, EndpointAllocError, EndpointError, EndpointIn, EndpointInfo,
    EndpointOut, EndpointType, Event, Unsupported,
};
use orpheus_usb::uac::class::{Host, SoundCard};
use orpheus_usb::uac::desc::{self, Map};
use orpheus_usb::uac::{Abilities, Card, Change, Controls, Dir, FIFOS, Version, Width};

// ---- a driver that does nothing but answer EP0 ---------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Reply {
    Data(Vec<u8>),
    Done,
    Stall,
}

#[derive(Default)]
struct Wire {
    events: VecDeque<Event>,
    setup: Option<[u8; 8]>,
    out: Vec<u8>,
    data: Vec<u8>,
    reply: Option<Reply>,
    fifos: Vec<(u8, u16)>,
}
type Shared = Rc<RefCell<Wire>>;

struct Driver(Shared);
struct Bus(Shared);
struct Pipe(Shared);
struct Ep(EndpointInfo);

impl Driver {
    fn alloc(
        &mut self,
        ep_type: EndpointType,
        a: Option<EndpointAddress>,
        mps: u16,
        interval_ms: u8,
    ) -> Result<Ep, EndpointAllocError> {
        let addr = a.ok_or(EndpointAllocError)?;
        let mut w = self.0.borrow_mut();
        if w.fifos.len() == FIFOS {
            return Err(EndpointAllocError);
        }
        w.fifos.push((u8::from(addr), mps));
        Ok(Ep(EndpointInfo { addr, ep_type, max_packet_size: mps, interval_ms }))
    }
}

impl<'a> embassy_usb_driver::Driver<'a> for Driver {
    type EndpointOut = Ep;
    type EndpointIn = Ep;
    type ControlPipe = Pipe;
    type Bus = Bus;
    fn alloc_endpoint_out(
        &mut self,
        t: EndpointType,
        a: Option<EndpointAddress>,
        m: u16,
        i: u8,
    ) -> Result<Ep, EndpointAllocError> {
        assert!(a.is_none_or(|a| a.direction() == Direction::Out));
        self.alloc(t, a, m, i)
    }
    fn alloc_endpoint_in(
        &mut self,
        t: EndpointType,
        a: Option<EndpointAddress>,
        m: u16,
        i: u8,
    ) -> Result<Ep, EndpointAllocError> {
        assert!(a.is_none_or(|a| a.direction() == Direction::In));
        self.alloc(t, a, m, i)
    }
    fn start(self, _mps: u16) -> (Bus, Pipe) {
        (Bus(self.0.clone()), Pipe(self.0))
    }
}

impl Endpoint for Ep {
    fn info(&self) -> &EndpointInfo {
        &self.0
    }
    async fn wait_enabled(&mut self) {}
}
impl EndpointIn for Ep {
    async fn write(&mut self, _b: &[u8]) -> Result<(), EndpointError> {
        Err(EndpointError::Disabled)
    }
}
impl EndpointOut for Ep {
    async fn read(&mut self, _b: &mut [u8]) -> Result<usize, EndpointError> {
        Err(EndpointError::Disabled)
    }
}

impl embassy_usb_driver::Bus for Bus {
    async fn enable(&mut self) {}
    async fn disable(&mut self) {}
    async fn poll(&mut self) -> Event {
        let w = self.0.clone();
        poll_fn(move |_| w.borrow_mut().events.pop_front().map_or(Poll::Pending, Poll::Ready)).await
    }
    fn endpoint_set_enabled(&mut self, _a: EndpointAddress, _e: bool) {}
    fn endpoint_set_stalled(&mut self, _a: EndpointAddress, _s: bool) {}
    fn endpoint_is_stalled(&mut self, _a: EndpointAddress) -> bool {
        false
    }
    async fn remote_wakeup(&mut self) -> Result<(), Unsupported> {
        Err(Unsupported)
    }
}

impl embassy_usb_driver::ControlPipe for Pipe {
    fn max_packet_size(&self) -> usize {
        64
    }
    async fn setup(&mut self) -> [u8; 8] {
        let w = self.0.clone();
        poll_fn(move |_| w.borrow_mut().setup.take().map_or(Poll::Pending, Poll::Ready)).await
    }
    async fn data_out(&mut self, buf: &mut [u8], _f: bool, _l: bool) -> Result<usize, EndpointError> {
        let mut w = self.0.borrow_mut();
        let n = w.out.len().min(buf.len()).min(64);
        buf[..n].copy_from_slice(&w.out[..n]);
        w.out.drain(..n);
        Ok(n)
    }
    async fn data_in(&mut self, data: &[u8], _f: bool, last: bool) -> Result<(), EndpointError> {
        let mut w = self.0.borrow_mut();
        w.data.extend_from_slice(data);
        if last {
            let d = std::mem::take(&mut w.data);
            w.reply = Some(Reply::Data(d));
        }
        Ok(())
    }
    async fn accept(&mut self) {
        self.0.borrow_mut().reply = Some(Reply::Done);
    }
    async fn reject(&mut self) {
        self.0.borrow_mut().reply = Some(Reply::Stall);
    }
    async fn accept_set_address(&mut self, _a: u8) {
        self.accept().await;
    }
}

// ---- the player's side ---------------------------------------------------

#[derive(Default)]
struct Player {
    c: Controls,
    changes: Vec<Change>,
    streams: Vec<(Dir, Option<Width>)>,
    configured: bool,
}
struct Side(Rc<RefCell<Player>>);
impl Host for Side {
    fn controls<R>(&mut self, f: impl FnOnce(&mut Controls) -> R) -> R {
        f(&mut self.0.borrow_mut().c)
    }
    fn changed(&mut self, what: Change) {
        self.0.borrow_mut().changes.push(what);
    }
    fn stream(&mut self, dir: Dir, width: Option<Width>) {
        self.0.borrow_mut().streams.push((dir, width));
    }
    fn configured(&mut self, on: bool) {
        self.0.borrow_mut().configured = on;
    }
}

struct Pc<'a> {
    wire: Shared,
    player: Rc<RefCell<Player>>,
    map: Map,
    step: &'a mut dyn FnMut(),
}

impl Pc<'_> {
    fn request(&mut self, setup: [u8; 8], out: &[u8]) -> Reply {
        {
            let mut w = self.wire.borrow_mut();
            w.reply = None;
            w.out = out.to_vec();
            w.setup = Some(setup);
        }
        (self.step)();
        self.wire.borrow_mut().reply.take().expect("answered")
    }
    fn get(&mut self, rt: u8, req: u8, value: u16, index: u16, len: u16) -> Reply {
        let (v, i, l) = (value.to_le_bytes(), index.to_le_bytes(), len.to_le_bytes());
        self.request([rt, req, v[0], v[1], i[0], i[1], l[0], l[1]], &[])
    }
    fn set(&mut self, rt: u8, req: u8, value: u16, index: u16, data: &[u8]) -> Reply {
        let (v, i, l) = (value.to_le_bytes(), index.to_le_bytes(), (data.len() as u16).to_le_bytes());
        self.request([rt, req, v[0], v[1], i[0], i[1], l[0], l[1]], data)
    }
}

/// Enumerate the card and run `f` as the computer; returns the
/// configuration descriptor.
fn with(card: Card, f: impl FnOnce(&mut Pc)) -> Vec<u8> {
    let wire: Shared = Rc::default();
    let player: Rc<RefCell<Player>> = Rc::default();
    let (mut cfg, mut bos, mut msos, mut ctl) = ([0u8; 640], [0u8; 64], [0u8; 64], [0u8; 128]);
    let mut config = Config::new(0x1209, 0x0001);
    config.composite_with_iads = true;
    config.device_class = 0xEF;
    config.device_sub_class = 2;
    config.device_protocol = 1;
    let mut class = None;
    let mut b = Builder::new(Driver(wire.clone()), config, &mut cfg, &mut bos, &mut msos, &mut ctl);
    let built = desc::build(&mut b, &card);
    let map = built.map;
    assert_eq!(wire.borrow().fifos.len(), card.fifos(), "{card:?}");
    let class = class.insert(SoundCard::new(card, map, Side(player.clone())));
    b.handler(class);
    let mut dev = b.build();
    let mut fut = pin!(dev.run());
    let mut cx = Context::from_waker(Waker::noop());
    let mut step = || {
        for _ in 0..12 {
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
    };
    wire.borrow_mut().events.push_back(Event::PowerDetected);
    step();
    wire.borrow_mut().events.push_back(Event::Reset);
    step();
    let mut pc = Pc { wire: wire.clone(), player, map, step: &mut step };
    assert_eq!(pc.set(0, 5, 7, 0, &[]), Reply::Done);
    let Reply::Data(d) = pc.get(0x80, 6, 0x0200, 0, 1024) else { panic!("no configuration") };
    assert_eq!(pc.set(0, 9, 1, 0, &[]), Reply::Done);
    assert!(pc.player.borrow().configured);
    f(&mut pc);
    d
}

const GOOD: Abilities = Abilities { feedback: true, shared_interrupt: true };
const PLAIN: Abilities = Abilities { feedback: true, shared_interrupt: false };
const POOR: Abilities = Abilities { feedback: false, shared_interrupt: false };

fn variants() -> Vec<(String, Card)> {
    let mut v = Vec::new();
    for (n, version) in [("uac2", Version::Uac2), ("uac1", Version::Uac1)] {
        for (m, playback, capture, can) in [
            ("duplex", true, 1, PLAIN),
            ("duplex-shared", true, 2, GOOD),
            ("play", true, 0, PLAIN),
            ("capture", false, 1, PLAIN),
            ("no-feedback", true, 1, POOR),
        ] {
            v.push((format!("{n}-{m}"), Card::plan(version, playback, capture, can)));
        }
    }
    v
}

fn split(d: &[u8]) -> Vec<&[u8]> {
    let (mut i, mut v) = (0, Vec::new());
    while i < d.len() {
        let n = usize::from(d[i]);
        assert!(n >= 2 && i + n <= d.len(), "descriptor at {i}");
        v.push(&d[i..i + n]);
        i += n;
    }
    v
}

#[test]
fn golden_descriptors() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/uac");
    for (name, card) in variants() {
        let d = with(card, |_| {});
        let mut text = String::new();
        for x in split(&d) {
            let line: Vec<String> = x.iter().map(|b| format!("{b:02x}")).collect();
            writeln!(text, "{}", line.join(" ")).unwrap();
        }
        let path = format!("{dir}/{name}.txt");
        if std::env::var_os("ORPHEUS_BLESS").is_some() {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(&path, &text).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap_or_default(), text, "{name}");
    }
}

fn u16at(d: &[u8], i: usize) -> usize {
    usize::from(d[i]) | usize::from(d[i + 1]) << 8
}

/// Read each configuration as the specifications say a host does.
#[test]
fn descriptors_hold_together() {
    for (name, card) in variants() {
        let two = card.version == Version::Uac2;
        let d = with(card, |_| {});
        assert_eq!(u16at(&d, 2), d.len(), "{name}: wTotalLength");
        let all = split(&d);
        // The interface association covers audio control and its streams.
        let iad = all.iter().find(|x| x[1] == 0x0B && x[4] == 1).expect("association");
        let streams = u8::from(card.playback) + u8::from(card.capture > 0);
        assert_eq!((iad[2], iad[3], iad[6]), (0, 1 + streams, if two { 0x20 } else { 0 }), "{name}");
        let (mut iface, mut alt, mut class) = (0u8, 0u8, (0u8, 0u8));
        let mut eps_left = 0;
        let mut ids = std::collections::BTreeMap::new();
        let mut ac = Vec::new();
        let mut addresses = std::collections::BTreeSet::new();
        for x in &all {
            match (x[1], class) {
                (0x04, _) => {
                    assert_eq!(eps_left, 0, "{name}: endpoints of {iface}.{alt}");
                    (iface, alt, eps_left, class) = (x[2], x[3], x[4], (x[5], x[6]));
                    if class == (1, 2) {
                        assert_eq!(eps_left == 0, alt == 0, "{name}: alternate 0 has no bandwidth");
                    }
                }
                (0x24, (1, 1)) => {
                    ac.push(*x);
                    if x[2] != 1 {
                        assert!(ids.insert(x[3], *x).is_none(), "{name}: entity {} twice", x[3]);
                    }
                }
                (0x24, (1, 2)) if x[2] == 1 => {
                    let t = ids[&x[3]];
                    assert!(t[2] == 2 || t[2] == 3, "{name}: stream of a terminal");
                    assert_eq!(u16at(t, 4), 0x0101, "{name}: the USB terminal");
                    assert_eq!(x.len(), if two { 16 } else { 7 });
                }
                (0x24, (1, 2)) => {
                    let (slot, bits) = if two { (x[4], x[5]) } else { (x[5], x[6]) };
                    assert_eq!(bits, if alt == 1 { 16 } else { 24 });
                    assert!(slot * 8 >= bits);
                }
                (0x05, _) => {
                    eps_left -= 1;
                    addresses.insert(x[2]);
                    let mps = u16at(x, 4);
                    match class {
                        (1, 2) => {
                            assert_eq!(x[3] & 3, 1, "{name}: isochronous");
                            assert!(mps <= if two { 1024 } else { 1023 });
                            // 1 ms at either speed.
                            assert_eq!(x[6], if two { 4 } else { 1 });
                            assert_eq!(x.len(), if two { 7 } else { 9 });
                            if x[2] == 0x01 {
                                let sync = (x[3] >> 2) & 3;
                                assert_eq!(sync, if card.feedback { 1 } else { 2 }, "{name}");
                                if !two {
                                    assert_eq!(x[8], if card.feedback { 0x81 } else { 0 });
                                }
                            }
                            if x[2] == 0x81 {
                                assert_eq!(x[3], if two { 0x11 } else { 0x01 });
                                assert_eq!(mps, if two { 4 } else { 3 });
                            }
                        }
                        _ => assert_eq!(x[3] & 3, 3, "{name}: interrupt"),
                    }
                }
                _ => {}
            }
        }
        assert_eq!(eps_left, 0);
        assert_eq!(
            addresses.len(),
            card.fifos() + usize::from(card.shares_interrupt()),
            "{name}: {addresses:x?}"
        );
        // The class-specific control descriptors: their total, and every
        // reference to a source or a clock.
        let total: usize = ac.iter().map(|x| x.len()).sum();
        assert_eq!(u16at(ac[0], if two { 6 } else { 5 }), total, "{name}: control total");
        if !two {
            assert_eq!(ac[0][7], streams);
        }
        let clock = |id: u8| matches!(ids.get(&id).map(|x| x[2]), Some(0x0A | 0x0B));
        for x in &ac[1..] {
            match (x[2], two) {
                (2, true) => assert!(clock(x[7]) && x.len() == 17, "{name}"),
                (2, false) => assert_eq!(x.len(), 12),
                (3, true) => assert!(clock(x[8]) && ids[&x[7]][2] == 6 && x.len() == 12, "{name}"),
                (3, false) => assert!(ids[&x[7]][2] == 6 && x.len() == 9, "{name}"),
                (6, _) => {
                    let ch = if x[4] == 4 { 2 } else { usize::from(card.capture) };
                    assert_eq!(ids[&x[4]][2], 2, "{name}: fed by an input terminal");
                    assert_eq!(x.len(), if two { 6 + 4 * (ch + 1) } else { 7 + ch + 1 }, "{name}");
                }
                (0x0A, true) => assert_eq!(x.len(), 8),
                (0x0B, true) => {
                    assert_eq!(x.len(), 7 + usize::from(x[4]));
                    assert!(x[5..5 + usize::from(x[4])].iter().all(|c| clock(*c)));
                }
                other => panic!("{name}: descriptor {other:?}"),
            }
        }
    }
}

#[test]
fn a_computer_sets_the_uac2_card_up() {
    let card = Card::plan(Version::Uac2, true, 1, GOOD);
    with(card, |pc| {
        // Clock: what rates, which now, set, read back.
        let Reply::Data(r) = pc.get(0xA1, 2, 0x0100, 0x0100, 64) else { panic!() };
        assert_eq!(r.len(), 26);
        assert_eq!(r[..2], [2, 0]);
        assert_eq!(r[2..6], 44_100u32.to_le_bytes());
        assert_eq!(r[14..18], 48_000u32.to_le_bytes());
        // Hosts ask for the count alone first.
        assert_eq!(pc.get(0xA1, 2, 0x0100, 0x0100, 2), Reply::Data(vec![2, 0]));
        assert_eq!(pc.set(0x21, 1, 0x0100, 0x0100, &44_100u32.to_le_bytes()), Reply::Done);
        assert_eq!(pc.get(0xA1, 1, 0x0100, 0x0100, 4), Reply::Data(44_100u32.to_le_bytes().into()));
        assert_eq!(pc.get(0xA1, 1, 0x0200, 0x0100, 1), Reply::Data(vec![1]));
        // A rate that is not offered is refused and changes nothing.
        assert_eq!(pc.set(0x21, 1, 0x0100, 0x0100, &96_000u32.to_le_bytes()), Reply::Stall);
        assert_eq!(pc.player.borrow().c.play_rate, 44_100);
        // The capture clock is its own; the selector switches it.
        assert_eq!(pc.set(0x21, 1, 0x0100, 0x0200, &16_000u32.to_le_bytes()), Reply::Done);
        assert_eq!(pc.player.borrow().c.effective_capture_rate(), 16_000);
        assert_eq!(pc.set(0x21, 1, 0x0100, 0x0300, &[2]), Reply::Done);
        assert_eq!(pc.player.borrow().c.effective_capture_rate(), 44_100);
        assert_eq!(pc.set(0x21, 1, 0x0100, 0x0300, &[3]), Reply::Stall);
        // Volume: range, a value off the grid, "silence"; mute.
        let Reply::Data(r) = pc.get(0xA1, 2, 0x0200, 0x0500, 8) else { panic!() };
        assert_eq!(r[..2], [1, 0]);
        assert_eq!(i16::from_le_bytes([r[2], r[3]]), -60 * 256);
        assert_eq!(pc.set(0x21, 1, 0x0200, 0x0500, &(-1000i16).to_le_bytes()), Reply::Done);
        assert_eq!(pc.player.borrow().c.play.volume, -960);
        assert_eq!(pc.set(0x21, 1, 0x0200, 0x0500, &0x8000u16.to_le_bytes()), Reply::Done);
        assert_eq!(pc.player.borrow().c.play.volume, -60 * 256);
        assert_eq!(pc.set(0x21, 1, 0x0100, 0x0800, &[1]), Reply::Done);
        assert!(pc.player.borrow().c.capture.mute);
        assert_eq!(pc.set(0x21, 1, 0x0100, 0x0800, &[2]), Reply::Stall);
        assert_eq!(
            pc.player.borrow().changes,
            [
                Change::PlayRate,
                Change::CaptureRate,
                Change::CaptureClock,
                Change::PlayVolume,
                Change::PlayVolume,
                Change::CaptureMute
            ]
        );
    });
}

#[test]
fn streams_open_and_close_with_their_width() {
    for version in [Version::Uac2, Version::Uac1] {
        with(Card::plan(version, true, 1, PLAIN), |pc| {
            let (p, c) = (pc.map.play_if.unwrap().into(), pc.map.capture_if.unwrap().into());
            pc.player.borrow_mut().streams.clear();
            for (i, alt) in [(p, 1), (c, 2), (p, 0), (p, 2), (c, 0), (p, 0)] {
                assert_eq!(pc.set(1, 11, alt, i, &[]), Reply::Done);
            }
            // An alternate setting that does not exist is not a stream.
            assert_eq!(pc.set(1, 11, 3, p, &[]), Reply::Stall);
            assert_eq!(
                pc.player.borrow().streams,
                [
                    (Dir::Playback, Some(Width::S16)),
                    (Dir::Capture, Some(Width::S24)),
                    (Dir::Playback, None),
                    (Dir::Playback, Some(Width::S24)),
                    (Dir::Capture, None),
                    (Dir::Playback, None)
                ]
            );
            pc.wire.borrow_mut().events.push_back(Event::Reset);
            (pc.step)();
            assert!(!pc.player.borrow().configured);
        });
    }
}

#[test]
fn a_computer_sets_the_uac1_card_up() {
    with(Card::plan(Version::Uac1, true, 1, PLAIN), |pc| {
        // Sampling frequency lives at the endpoint.
        let f = 44_100u32.to_le_bytes();
        assert_eq!(pc.set(0x22, 1, 0x0100, 0x01, &f[..3]), Reply::Done);
        assert_eq!(pc.get(0xA2, 0x81, 0x0100, 0x01, 3), Reply::Data(f[..3].into()));
        assert_eq!(pc.set(0x22, 1, 0x0100, 0x82, &16_000u32.to_le_bytes()[..3]), Reply::Done);
        assert_eq!(pc.player.borrow().c.capture_rate, 16_000);
        // The feedback endpoint has no controls.
        assert_eq!(pc.set(0x22, 1, 0x0100, 0x81, &f[..3]), Reply::Stall);
        for (req, v) in [(0x82, -60 * 256), (0x83, 0i16), (0x84, 96)] {
            assert_eq!(pc.get(0xA1, req, 0x0200, 0x0500, 2), Reply::Data(v.to_le_bytes().into()));
        }
        assert_eq!(pc.set(0x21, 1, 0x0200, 0x0500, &(-960i16).to_le_bytes()), Reply::Done);
        assert_eq!(pc.get(0xA1, 0x81, 0x0200, 0x0500, 2), Reply::Data((-960i16).to_le_bytes().into()));
        // There are no clocks in 1.0.
        assert_eq!(pc.get(0xA1, 1, 0x0100, 0x0100, 4), Reply::Stall);
    });
}

#[test]
fn the_media_keys_enumerate() {
    with(Card::plan(Version::Uac2, true, 1, PLAIN), |pc| {
        let i = pc.map.keys_if.unwrap().into();
        let Reply::Data(r) = pc.get(0x81, 6, 0x2200, i, 255) else { panic!() };
        assert_eq!(r, orpheus_usb::uac::keys::REPORT_DESCRIPTOR);
        let Reply::Data(h) = pc.get(0x81, 6, 0x2100, i, 255) else { panic!() };
        assert_eq!(h, [9, 0x21, 0x11, 1, 0, 1, 0x22, r.len() as u8, 0]);
        assert_eq!(pc.set(0x21, 0x0A, 0x0500, i, &[]), Reply::Done);
        assert_eq!(pc.get(0xA1, 0x02, 0, i, 1), Reply::Data(vec![5]));
        assert_eq!(pc.get(0xA1, 0x01, 0x0100, i, 1), Reply::Data(vec![0]));
        // Boot protocol and output reports: not a boot device.
        assert_eq!(pc.set(0x21, 0x0B, 0, i, &[]), Reply::Stall);
        assert_eq!(pc.set(0x21, 0x09, 0x0200, i, &[0]), Reply::Stall);
    });
}
