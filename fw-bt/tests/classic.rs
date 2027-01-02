use std::collections::VecDeque;
use std::ops::Range;

use ats2851_prototype::PROTOTYPE_IDENTITY;
use ats2851_prototype::a2dp::{SbcConfiguration, SbcSource};
use ats2851_prototype::avdtp::{Endpoint, Seid};
use ats2851_prototype::classic::Classic;
use ats2851_prototype::classic::transport::{Bond, Channel, Error, Event, Radio, Request, RtpSeed, Token};
use orpheus_bt::driver::{Driver, Port};
use orpheus_bt::frame::{Decoder, MAX_TX_FRAME};
use orpheus_bt::proto::{Command, Event as Uart, Key, LinkState};
use orpheus_bt::responder::{Backend, Responder};
use orpheus_bt::transmitter::MAX_FOUND;
use orpheus_bt::transmitter::TrackInfo;
use orpheus_bt::{Addr, Config, Output, State};

const SPEAKER: Addr = Addr([1, 2, 3, 4, 5, 6]);

enum Incoming {
    Event(Event<'static>),
    Sdu(Token, Channel, Vec<u8>),
}

#[derive(Default)]
struct Speaker {
    now: u64,
    previous: Option<Token>,
    link: Option<Token>,
    scan: Option<Token>,
    complete_open: bool,
    complete_scan: bool,
    complete_shutdown: bool,
    hold_close: bool,
    connect_busy: usize,
    hold_names: bool,
    name_busy: bool,
    name_requests: Vec<(Token, Addr)>,
    bonded: bool,
    blocked_media: bool,
    media_mtu: Option<usize>,
    control_mtu: Option<u16>,
    control_opens: usize,
    minimum_bitpool: Option<u8>,
    events: VecDeque<Incoming>,
    media_attempts: Vec<Vec<u8>>,
    received_media: Vec<Vec<u8>>,
    control_responses: Vec<Vec<u8>>,
    signals: Vec<u8>,
    signal_responses: Vec<Vec<u8>>,
}

impl Speaker {
    fn event(&mut self, event: Event<'static>) {
        self.events.push_back(Incoming::Event(event));
    }

    fn sdu(&mut self, token: Token, channel: Channel, data: Vec<u8>) {
        self.events.push_back(Incoming::Sdu(token, channel, data));
    }

    fn open(&mut self) {
        self.event(Event::SignalingOpened { token: self.link.unwrap(), avdtp_13: true });
    }

    fn signal(&mut self, token: Token, bytes: &[u8]) {
        assert_eq!(self.link, Some(token));
        if bytes[0] & 3 != 0 {
            self.signal_responses.push(bytes.to_vec());
            return;
        }
        let id = bytes[1];
        self.signals.push(id);
        if id == 8 && self.hold_close {
            return;
        }
        let mut reply = vec![bytes[0] | 2, id];
        let minimum_bitpool = self.minimum_bitpool.unwrap_or(2);
        match id {
            1 => reply.extend([4, 8]),
            0x0c => reply.extend([1, 0, 7, 6, 0, 0, 0x21, 0x15, minimum_bitpool, 53]),
            3 => assert_eq!(&bytes[2..], &[4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, minimum_bitpool, 53]),
            6..=9 => assert_eq!(bytes[2..], [4]),
            _ => panic!("unexpected AVDTP signal {id}"),
        }
        self.sdu(token, Channel::Signaling, reply);
    }

    fn control(&mut self, token: Token, bytes: &[u8]) {
        assert_eq!(self.link, Some(token));
        if bytes[0] & 2 != 0 {
            self.control_responses.push(bytes.to_vec());
            return;
        }
        let label = bytes[0] | 2;
        let id = bytes[9];
        let (status, result): (u8, &[u8]) = match id {
            0x10 => (0x0c, &[3, 1, 0x0d]),
            0x31 => (0x0f, &[0x0d, 51]),
            0x50 => (0x09, &bytes[13..14]),
            _ => panic!("unexpected AVRCP PDU {id}"),
        };
        self.sdu(token, Channel::Control, vendor(label, status, id, result));
    }
}

impl Radio for Speaker {
    fn now_ms(&self) -> u64 {
        self.now
    }

    fn request(&mut self, request: Request<'_>) -> Result<(), Error> {
        match request {
            Request::Inquiry(token) => {
                self.scan = Some(token);
                self.event(Event::InquiryResult { token, addr: SPEAKER, cod: [0x24, 4, 0x14], name: b"" });
                if self.complete_scan {
                    self.scan = None;
                    self.event(Event::InquiryComplete(token));
                }
            }
            Request::CancelInquiry(token) => assert_eq!(self.scan, Some(token)),
            Request::RemoteName { token, addr } => {
                if self.name_busy {
                    return Err(Error::Busy);
                }
                self.name_requests.push((token, addr));
                if !self.hold_names {
                    assert_eq!(addr, SPEAKER);
                    self.event(Event::RemoteName { token, name: b"Speaker" });
                }
            }
            Request::Connect { token, addr } => {
                assert_eq!(addr, SPEAKER);
                assert_eq!(self.scan, None);
                if self.connect_busy > 0 {
                    self.connect_busy -= 1;
                    return Err(Error::Busy);
                }
                assert_eq!(self.link.replace(token), None);
                if self.complete_open {
                    self.open();
                }
            }
            Request::OpenMedia(token) => {
                self.bonded = true;
                self.event(Event::MediaOpened {
                    token,
                    peer_mtu: self.media_mtu.unwrap_or(400),
                    seed: RtpSeed { sequence: 7, timestamp: 100, ssrc: 5 },
                });
            }
            Request::CloseMedia(token) => self.event(Event::MediaClosed(token)),
            Request::OpenControl(token) => {
                self.control_opens += 1;
                self.event(Event::ControlOpened { token, peer_mtu: 128 });
            }
            Request::CloseControl(token) => self.event(Event::ControlClosed(token)),
            Request::Disconnect(token) => {
                assert_eq!(self.link.take(), Some(token));
                self.previous = Some(token);
                self.event(Event::LinkClosed(token));
            }
            Request::Send { token, channel: Channel::Signaling, bytes } => self.signal(token, bytes),
            Request::Send { token, channel: Channel::Control, bytes } => self.control(token, bytes),
            Request::Send { token, channel: Channel::Media, bytes } => {
                assert_eq!(self.link, Some(token));
                if bytes.len() > self.media_mtu.unwrap_or(400) {
                    return Err(Error::Failed);
                }
                self.media_attempts.push(bytes.to_vec());
                if self.blocked_media {
                    return Err(Error::Busy);
                }
                self.received_media.push(bytes.to_vec());
            }
            Request::Forget(_) => self.bonded = false,
            Request::Shutdown => {
                if self.complete_shutdown {
                    self.link = None;
                    self.event(Event::ShutdownComplete);
                }
            }
            Request::AwaitMedia(_) => panic!("unexpected peer-initiated open"),
        }
        Ok(())
    }

    fn next_event<'a>(&mut self, output: &'a mut [u8]) -> Option<Event<'a>> {
        match self.events.pop_front()? {
            Incoming::Event(e) => Some(e),
            Incoming::Sdu(token, channel, data) => {
                output[..data.len()].copy_from_slice(&data);
                Some(Event::Sdu { token, channel, bytes: &output[..data.len()] })
            }
        }
    }

    fn bond(&self, index: usize) -> Option<Bond<'_>> {
        (index == 0 && self.bonded).then_some(Bond { addr: SPEAKER, name: b"Speaker" })
    }

    fn control_mtu(&self, token: Token) -> Option<u16> {
        self.control_mtu.filter(|_| self.link == Some(token))
    }
}

fn vendor(label: u8, code: u8, pdu: u8, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![label, 0x11, 0x0e, code, 0x48, 0, 0, 0x19, 0x58, pdu, 0, 0, data.len() as u8];
    packet.extend(data);
    packet
}

struct Bench {
    module: Responder<Classic<Speaker>>,
    rx: VecDeque<u8>,
}

impl Bench {
    fn new(model: Speaker) -> Self {
        let endpoint = Endpoint {
            seid: Seid::new(2).unwrap(),
            sample_rate: 44_100,
            channels: 2,
            preferred_bitpool: 53,
            media_mtu: 672,
            timeout_ms: 500,
        };
        let module = Responder::new(PROTOTYPE_IDENTITY, Classic::new(model, endpoint).unwrap());
        Self { module, rx: VecDeque::new() }
    }

    fn radio(&mut self) -> &mut Speaker {
        self.module.backend_mut().radio_mut()
    }

    fn drive(&mut self, driver: &mut Driver, times: Range<u64>, events: &mut Vec<Output>) {
        for now in times.step_by(10) {
            self.radio().now = now;
            self.module.poll(&mut |bytes| self.rx.extend(bytes));
            driver.poll(now, self, &mut |event| events.push(event));
            self.module.receive(driver.tx_pending(), &mut |bytes| self.rx.extend(bytes));
            driver.tx_sent();
        }
    }

    fn send(&mut self, command: Command<'_>) {
        let mut bytes = [0; MAX_TX_FRAME];
        let len = command.encode(&mut bytes).unwrap();
        self.module.receive(&bytes[..len], &mut |bytes| self.rx.extend(bytes));
    }

    fn events(&mut self) -> Vec<Uart<'static>> {
        self.module.poll(&mut |bytes| self.rx.extend(bytes));
        let mut decoder = Decoder::new();
        let mut events = Vec::new();
        decoder.feed(self.rx.make_contiguous(), |frame| match Uart::parse(&frame) {
            Uart::Ack { cmd } => events.push(Uart::Ack { cmd }),
            Uart::Link { state, extra, addr } => events.push(Uart::Link { state, extra, addr }),
            Uart::CancelConnect { status } => events.push(Uart::CancelConnect { status }),
            Uart::InquiryDone => events.push(Uart::InquiryDone),
            Uart::ShutdownComplete => events.push(Uart::ShutdownComplete),
            _ => {}
        });
        self.rx.clear();
        events
    }
}

impl Port for Bench {
    fn set_enabled(&mut self, enabled: bool) {
        if enabled {
            self.module.ready(&mut |bytes| self.rx.extend(bytes));
        } else {
            self.rx.clear();
        }
    }

    fn read(&mut self, bytes: &mut [u8]) -> usize {
        let n = bytes.len().min(self.rx.len()).min(7);
        for (slot, byte) in bytes.iter_mut().zip(self.rx.drain(..n)) {
            *slot = byte;
        }
        n
    }
}

#[test]
fn player_drives_profiles_and_pcm_through_the_uart() {
    let mut bench = Bench::new(Speaker {
        complete_open: true,
        complete_scan: true,
        complete_shutdown: true,
        ..Speaker::default()
    });
    let mut driver =
        Driver::new(Config { auto_reconnect: false, paired_timeout_ms: 100, ..Config::default() });
    let mut events = Vec::new();
    driver.power(true, 0, &mut bench, &mut |event| events.push(event));
    bench.drive(&mut driver, 0..200, &mut events);
    assert_eq!(driver.state(), State::Idle);
    driver
        .request(200, &mut bench, &mut |event| events.push(event), |t, now, tx| t.start_inquiry(now, tx))
        .unwrap();
    bench.drive(&mut driver, 200..400, &mut events);
    assert_eq!(driver.transmitter().found()[0].name(), b"Speaker");
    assert!(events.contains(&Output::InquiryDone));

    driver
        .request(400, &mut bench, &mut |event| events.push(event), |t, now, tx| t.connect(SPEAKER, now, tx))
        .unwrap();
    bench.drive(&mut driver, 400..600, &mut events);
    assert_eq!(driver.state(), State::Connected);
    assert!(events.contains(&Output::Connected(SPEAKER)));
    assert!(events.contains(&Output::AbsVolume(Some(51))));
    assert_eq!(bench.radio().signals, [1, 0x0c, 3, 6]);
    assert!(bench.radio().bonded);
    assert_eq!(bench.module.backend_mut().push_pcm(&[0; 256]), 0);

    driver.request(600, &mut bench, &mut |event| events.push(event), |t, now, tx| {
        t.set_audio_active(true, now, tx)
    });
    bench.drive(&mut driver, 600..700, &mut events);
    assert_eq!(bench.radio().signals.last(), Some(&7));
    bench.radio().blocked_media = true;
    assert_eq!(bench.module.backend_mut().push_pcm(&[0; 512]), 512);
    bench.drive(&mut driver, 700..730, &mut events);
    assert_eq!(bench.radio().media_attempts.len(), 3);
    assert!(bench.radio().received_media.is_empty());
    assert_eq!(bench.module.backend_mut().push_pcm(&[1; 256]), 256);
    bench.radio().blocked_media = false;
    bench.drive(&mut driver, 730..750, &mut events);
    let packet = &bench.radio().received_media[0];
    assert_eq!(&packet[..16], &[0x80, 96, 0, 7, 0, 0, 0, 100, 0, 0, 0, 5, 2, 0x9c, 0xbd, 53]);
    let expected = packet.clone();
    assert!(bench.radio().media_attempts[..4].iter().all(|attempt| *attempt == expected));
    assert_eq!(&bench.radio().received_media[1][2..8], &[0, 8, 0, 0, 1, 100]);

    let track = TrackInfo { length_s: 215, fields: ["Song", "Artist", "Album", "Genre"] };
    assert!(driver.request(750, &mut bench, &mut |event| events.push(event), |t, now, tx| {
        t.sync_track(Some((1, track)), now, tx)
    }));
    bench.drive(&mut driver, 750..1000, &mut events);
    let token = bench.radio().link.unwrap();
    bench.radio().sdu(token, Channel::Control, vendor(0x30, 1, 0x20, &[0; 9]));
    bench.radio().sdu(token, Channel::Control, vec![0x40, 0x11, 0x0e, 0, 0x48, 0x7c, 0x4b, 0]);
    bench.drive(&mut driver, 1000..1050, &mut events);
    assert!(bench.radio().control_responses[0].windows(4).any(|text| text == b"Song"));
    assert!(events.contains(&Output::Key(Key::Next)));

    assert!(driver.request(1050, &mut bench, &mut |event| events.push(event), |t, now, tx| {
        t.sync_track(None, now, tx)
    }));
    bench.drive(&mut driver, 1050..1140, &mut events);
    bench.radio().sdu(token, Channel::Control, vendor(0x50, 1, 0x30, &[]));
    bench.drive(&mut driver, 1140..1170, &mut events);
    let status = bench.radio().control_responses.last().unwrap();
    assert_eq!(status[9], 0x30);
    assert_eq!(&status[13..17], &[0xff; 4]);

    driver.request(1170, &mut bench, &mut |event| events.push(event), |t, now, tx| {
        t.set_audio_active(false, now, tx)
    });
    bench.drive(&mut driver, 1170..1230, &mut events);
    assert_eq!(bench.radio().signals.last(), Some(&9));
    assert_eq!(bench.module.backend_mut().push_pcm(&[0; 256]), 0);
    driver
        .request(1230, &mut bench, &mut |event| events.push(event), |t, now, tx| t.disconnect(now, tx))
        .unwrap();
    bench.drive(&mut driver, 1230..1370, &mut events);
    assert_eq!(bench.radio().signals.last(), Some(&8));
    assert_eq!(driver.state(), State::Idle);
    assert!(events.contains(&Output::Disconnected));
    driver
        .request(1370, &mut bench, &mut |event| events.push(event), |t, now, tx| t.refresh_paired(now, tx))
        .unwrap();
    bench.drive(&mut driver, 1370..1420, &mut events);
    assert_eq!(driver.transmitter().paired()[0].name(), b"Speaker");
    driver
        .request(1420, &mut bench, &mut |event| events.push(event), |t, now, tx| {
            t.forget(Some(SPEAKER), now, tx)
        })
        .unwrap();
    bench.drive(&mut driver, 1420..1470, &mut events);
    assert!(!bench.radio().bonded);
    assert!(driver.begin_shutdown(1470, &mut bench, &mut |event| events.push(event)));
    bench.drive(&mut driver, 1470..1570, &mut events);
    assert!(driver.is_off());
    assert_eq!(driver.stats().shutdowns_completed, 1);
}

#[test]
fn remote_name_queue_retries_in_order_and_ignores_late_replies() {
    let mut bench = Bench::new(Speaker { hold_names: true, name_busy: true, ..Speaker::default() });
    let backend = bench.module.backend_mut();
    let addresses: [Addr; MAX_FOUND] = core::array::from_fn(|i| Addr([i as u8, 1, 2, 3, 4, 5]));
    let overflow = Addr([0xff; 6]);
    let mut replies = Vec::new();
    let record = |replies: &mut Vec<_>, event: Uart<'_>| {
        if let Uart::RemoteName { addr, name } = event {
            replies.push((addr, name.to_vec()));
        }
    };
    for addr in addresses.into_iter().chain([addresses[0], overflow]) {
        backend.command(Command::RemoteName(addr), &mut |event| record(&mut replies, event));
    }
    backend.poll(&mut |event| record(&mut replies, event));
    assert_eq!(replies, [(overflow, vec![])]);
    assert!(backend.radio_mut().name_requests.is_empty());

    backend.radio_mut().now = 4_000;
    backend.radio_mut().name_busy = false;
    backend.poll(&mut |event| record(&mut replies, event));
    let [(first, addr)] = backend.radio_mut().name_requests.as_slice() else { panic!("first lookup") };
    assert_eq!(*addr, addresses[0]);
    let first = *first;
    let radio = backend.radio_mut();
    radio.now = 8_000;
    radio.event(Event::RemoteName { token: first, name: b"first" });
    backend.poll(&mut |event| record(&mut replies, event));
    assert_eq!(replies, [(overflow, vec![]), (addresses[0], b"first".to_vec())]);
    let (second, addr) = backend.radio_mut().name_requests[1];
    assert_eq!(addr, addresses[1]);
    assert_ne!(second, first);

    let radio = backend.radio_mut();
    radio.now = 13_000;
    radio.event(Event::RemoteName { token: first, name: b"late" });
    backend.poll(&mut |event| record(&mut replies, event));
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[2], (addresses[1], vec![]));
    for (i, addr) in addresses.iter().copied().enumerate().skip(2) {
        let radio = backend.radio_mut();
        let (token, requested) = radio.name_requests[i];
        assert_eq!(requested, addr);
        radio.event(Event::RemoteName { token, name: b"next" });
        backend.poll(&mut |event| record(&mut replies, event));
        assert_eq!(replies[i + 1], (addr, b"next".to_vec()));
    }
    assert_eq!(backend.radio_mut().name_requests.len(), MAX_FOUND);
}

#[test]
fn connection_setup_defers_queued_remote_names() {
    let mut bench = Bench::new(Speaker { hold_names: true, ..Speaker::default() });
    bench.send(Command::RemoteName(SPEAKER));
    bench.events();
    let (first, _) = bench.radio().name_requests[0];
    let other = Addr([7, 8, 9, 10, 11, 12]);
    bench.send(Command::RemoteName(other));
    bench.send(Command::Connect(SPEAKER));
    bench.radio().event(Event::RemoteName { token: first, name: b"" });
    bench.events();
    assert_eq!(bench.radio().name_requests.len(), 1);

    bench.radio().now = 6_000;
    bench.events();
    assert_eq!(bench.radio().name_requests.len(), 1);
    bench.radio().open();
    let connected = Uart::Link { state: LinkState::Connected, extra: 0, addr: SPEAKER };
    assert!((0..8).any(|_| bench.events().contains(&connected)));
    assert_eq!(bench.radio().name_requests.len(), 2);
    assert_eq!(bench.radio().name_requests[1].1, other);
}

#[test]
fn connect_during_close_starts_after_the_original_attempt_finishes() {
    let mut bench = Bench::new(Speaker::default());
    bench.send(Command::Connect(SPEAKER));
    let previous = bench.radio().link.unwrap();
    bench.events();
    bench.send(Command::CancelConnect);
    bench.send(Command::Connect(SPEAKER));
    assert_eq!(bench.radio().link, None);
    let events = bench.events();
    assert_eq!(
        events,
        [
            Uart::Ack { cmd: 0x29 },
            Uart::Ack { cmd: 0x03 },
            Uart::CancelConnect { status: 0 },
            Uart::Link { state: LinkState::Connecting, extra: 0, addr: SPEAKER },
        ]
    );
    assert_ne!(bench.radio().link.unwrap(), previous);

    bench.send(Command::CancelConnect);
    bench.send(Command::Connect(SPEAKER));
    bench.send(Command::Forget(SPEAKER));
    let events = bench.events();
    assert!(events.contains(&Uart::Link { state: LinkState::Failed, extra: 0, addr: SPEAKER }));
    assert!(!events.contains(&Uart::Link { state: LinkState::Connecting, extra: 0, addr: SPEAKER }));
    assert_eq!(bench.radio().link, None);

    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.send(Command::CancelConnect);
    bench.send(Command::Connect(SPEAKER));
    bench.send(Command::CancelConnect);
    assert_eq!(
        bench.events(),
        [
            Uart::Ack { cmd: 0x29 },
            Uart::Ack { cmd: 0x03 },
            Uart::Ack { cmd: 0x29 },
            Uart::CancelConnect { status: 0 },
        ]
    );
    assert_eq!(bench.radio().link, None);
}

#[test]
fn cancellation_defers_connect_and_ignores_a_previous_links_traffic() {
    let mut bench = Bench::new(Speaker::default());
    bench.send(Command::StartInquiry);
    let scan = bench.radio().scan.unwrap();
    bench.send(Command::StopInquiry);
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    assert!(bench.radio().link.is_none());
    bench.radio().scan = None;
    bench.radio().event(Event::InquiryComplete(scan));
    assert!(bench.events().contains(&Uart::InquiryDone));
    assert!(bench.radio().link.is_some());
    bench.send(Command::CancelConnect);
    assert!(bench.events().contains(&Uart::CancelConnect { status: 0 }));
    let previous = bench.radio().previous.unwrap();
    bench.send(Command::Connect(SPEAKER));
    let next = bench.radio().link.unwrap();
    assert_ne!(previous, next);
    bench.radio().event(Event::LinkClosed(previous));
    bench.radio().event(Event::SignalingOpened { token: previous, avdtp_13: true });
    assert!(!bench.events().contains(&Uart::Link { state: LinkState::Failed, extra: 0, addr: SPEAKER }));
    assert!(bench.radio().signals.is_empty());
    assert_eq!(bench.radio().link, Some(next));
    bench.radio().open();
    bench.events();
    assert!(!bench.radio().signals.is_empty());
}

/// 2026-11-29. Forget All left a Connect request queued behind inquiry,
/// so discovery completion could pair the forgotten device again.
#[test]
fn regress_forget_all_cancels_a_queued_connect() {
    let mut bench = Bench::new(Speaker { bonded: true, ..Speaker::default() });
    bench.send(Command::StartInquiry);
    let scan = bench.radio().scan.unwrap();
    bench.send(Command::Connect(SPEAKER));
    assert!(bench.radio().link.is_none());
    bench.send(Command::ForgetAll);
    assert!(!bench.radio().bonded);
    assert!(bench.events().contains(&Uart::Link { state: LinkState::Failed, extra: 0, addr: SPEAKER }));
    bench.radio().scan = None;
    bench.radio().event(Event::InquiryComplete(scan));
    bench.events();
    assert!(bench.radio().link.is_none());
}

#[test]
fn fragments_an_oversized_sbc_frame_and_retries_without_advancing() {
    let mut bench = Bench::new(Speaker {
        complete_open: true,
        media_mtu: Some(48),
        minimum_bitpool: Some(30),
        ..Speaker::default()
    });
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();

    let pcm: Vec<i16> = (0..256).map(|sample| sample * 100 - 12_000).collect();
    assert_eq!(bench.module.backend_mut().push_pcm(&pcm), 256);
    bench.events();
    bench.radio().blocked_media = true;
    bench.events();
    bench.events();
    let attempts = &bench.radio().media_attempts;
    assert_eq!(attempts[1], attempts[2]);
    bench.radio().blocked_media = false;
    for _ in 0..3 {
        bench.events();
    }

    let received = &bench.radio().received_media;
    assert_eq!(received.len(), 3);
    let mut frame = Vec::new();
    for (index, (packet, header)) in received.iter().zip([0xc3, 0x82, 0xa1]).enumerate() {
        assert_eq!(packet.len(), if index == 2 { 16 } else { 48 });
        assert_eq!(&packet[..13], &[0x80, 96, 0, 7 + index as u8, 0, 0, 0, 100, 0, 0, 0, 5, header]);
        frame.extend_from_slice(&packet[13..]);
    }
    let config = SbcConfiguration::select([0x21, 0x15, 30, 30], 44_100, 2, 30, 400).unwrap();
    let mut encoder = SbcSource::new(config, 7, 100, 5).unwrap();
    let mut expected = [0; 86];
    let packet = encoder.encode(&pcm, &mut expected).unwrap().unwrap();
    assert_eq!(frame, expected[13..packet.bytes]);

    assert_eq!(bench.module.backend_mut().push_pcm(&pcm), 256);
    bench.events();
    bench.radio().blocked_media = true;
    bench.events();
    bench.send(Command::Audio(false));
    bench.events();
    bench.events();
    bench.radio().blocked_media = false;
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();
    assert_eq!(bench.radio().received_media.len(), 4);

    assert_eq!(bench.module.backend_mut().push_pcm(&pcm), 256);
    bench.events();
    let first = &bench.radio().received_media[4];
    assert_eq!(&first[..13], &[0x80, 96, 0, 11, 0, 0, 1, 100, 0, 0, 0, 5, 0xc3]);
}

/// 2026-11-30. After an L2CAP MTU reduction the source kept sending packets
/// sized for the old limit and stopped playback when the transport refused one.
#[test]
fn regress_active_media_repacketizes_after_a_smaller_mtu() {
    let mut bench = Bench::new(Speaker { complete_open: true, ..Speaker::default() });
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();

    let pcm: Vec<i16> = (0..256).map(|sample| sample * 100 - 12_000).collect();
    assert_eq!(bench.module.backend_mut().push_pcm(&pcm), 256);
    bench.events();
    bench.radio().blocked_media = true;
    assert_eq!(bench.module.backend_mut().push_pcm(&pcm), 256);
    bench.events();
    assert!(bench.radio().media_attempts.last().unwrap().len() > 48);
    assert_eq!(bench.module.backend_mut().push_pcm(&pcm), 256);

    let radio = bench.radio();
    let token = radio.link.unwrap();
    radio.blocked_media = false;
    radio.media_mtu = Some(48);
    radio.event(Event::MediaMtuChanged { token, peer_mtu: 48, discarded: false });
    for _ in 0..5 {
        bench.events();
    }

    let received = &bench.radio().received_media;
    assert!(received[0].len() > 48);
    let mut frame = Vec::new();
    let fragments = &received[1..];
    assert!(fragments.len() > 1);
    for (index, packet) in fragments.iter().enumerate() {
        assert!(packet.len() <= 48);
        assert_eq!(&packet[..12], &[0x80, 96, 0, 8 + index as u8, 0, 0, 1, 100, 0, 0, 0, 5]);
        let flags = if index == 0 {
            0xc0
        } else if index + 1 == fragments.len() {
            0xa0
        } else {
            0x80
        };
        assert_eq!(packet[12], flags | (fragments.len() - index) as u8);
        frame.extend_from_slice(&packet[13..]);
    }
    let config = SbcConfiguration::select([0x21, 0x15, 2, 53], 44_100, 2, 53, 400).unwrap();
    let mut encoder = SbcSource::new(config, 8, 356, 5).unwrap();
    let mut expected = [0; 400];
    let packet = encoder.encode(&pcm, &mut expected).unwrap().unwrap();
    assert_eq!(frame, expected[13..packet.bytes]);
}

/// 2026-11-30. Attribute replies kept using the original AVCTP packet size
/// after accepting the peer's smaller MTU mid-session.
#[test]
fn regress_avrcp_reply_uses_the_current_peer_mtu() {
    let mut bench = Bench::new(Speaker { complete_open: true, ..Speaker::default() });
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.events();
    let token = bench.radio().link.unwrap();
    let track =
        TrackInfo { length_s: 215, fields: ["A long song title", "Artist name", "Album title", "Genre"] };
    bench.module.backend_mut().metadata(track, &mut |_| {});
    let query = vendor(0x50, 1, 0x20, &[0; 9]);
    bench.radio().sdu(token, Channel::Control, query.clone());
    bench.events();
    let original = bench.radio().control_responses.pop().unwrap();
    assert!(original.len() > 48);
    assert_eq!(original[..3], [0x52, 0x11, 0x0e]);

    bench.radio().sdu(token, Channel::Control, query);
    bench.radio().control_mtu = Some(48);
    bench.events();
    let responses = &bench.radio().control_responses;
    assert_eq!(responses.len(), 3);
    let first = &responses[0];
    let middle = &responses[1];
    let last = &responses[2];
    assert_eq!(first.len(), 48);
    assert_eq!(first[..4], [0x56, 3, 0x11, 0x0e]);
    assert_eq!(middle.len(), 48);
    assert_eq!(middle[0], 0x5a);
    assert!(last.len() <= 48);
    assert_eq!(last[0], 0x5e);
    assert_eq!([&first[4..], &middle[1..], &last[1..]].concat(), original[3..]);
}

#[test]
fn dma_blocks_coalesce_and_resume_after_media_backpressure() {
    let mut bench = Bench::new(Speaker { complete_open: true, ..Speaker::default() });
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();

    let input: Vec<i16> = (0..3072).map(|index| ((index * 149) % 30_000) as i16 - 15_000).collect();
    assert_eq!(bench.module.backend_mut().push_pcm(&input[..101]), 100);
    bench.events();
    assert!(bench.radio().received_media.is_empty());
    assert_eq!(bench.module.backend_mut().push_pcm(&input[100..]), 1948);
    assert_eq!(bench.module.backend_mut().push_pcm(&input[2048..]), 0);
    bench.radio().blocked_media = true;
    bench.events();
    let first = bench.radio().media_attempts[0].clone();
    assert_eq!(bench.module.backend_mut().push_pcm(&input[2048..]), 768);
    bench.events();
    assert_eq!(bench.radio().media_attempts, [first.clone(), first]);

    bench.radio().blocked_media = false;
    for _ in 0..5 {
        bench.events();
    }
    let config = SbcConfiguration::select([0x21, 0x15, 2, 53], 44_100, 2, 53, 400).unwrap();
    let mut reference = SbcSource::new(config, 7, 100, 5).unwrap();
    assert_eq!(bench.radio().received_media.len(), 4);
    let mut remaining = &input[..2816];
    let mut expected = [0; 400];
    for media in &bench.radio().received_media {
        let packet = reference.encode(remaining, &mut expected).unwrap().unwrap();
        assert_eq!(media, &expected[..packet.bytes]);
        remaining = &remaining[packet.consumed..];
    }
    assert!(remaining.is_empty());

    assert_eq!(bench.module.backend_mut().push_pcm(&input[2816..2944]), 128);
    bench.send(Command::Audio(false));
    bench.events();
    bench.events();
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();
    assert_eq!(bench.module.backend_mut().push_pcm(&input[2944..]), 128);
    bench.events();
    assert_eq!(bench.radio().received_media.len(), 4);
    assert_eq!(bench.module.backend_mut().push_pcm(&input[..128]), 128);
    bench.events();
    assert_eq!(bench.radio().received_media.len(), 5);
}

/// 2026-11-30. A control channel opened before AVDTP discovery was
/// ignored and the player later tried to open a second AVRCP channel.
#[test]
fn regress_keeps_avrcp_opened_before_avdtp_discovery() {
    let mut bench = Bench::new(Speaker::default());
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    let token = bench.radio().link.unwrap();
    bench.radio().event(Event::ControlOpened { token, peer_mtu: 128 });
    bench.radio().sdu(token, Channel::Control, vendor(0x50, 1, 0x30, &[]));
    assert!(bench.events().iter().all(|event| !matches!(event, Uart::Link { .. })));
    assert_eq!(bench.radio().control_responses[0][9], 0x30);

    bench.radio().open();
    let states: Vec<_> = (0..4)
        .flat_map(|_| bench.events())
        .filter_map(|event| match event {
            Uart::Link { state, .. } => Some(state),
            _ => None,
        })
        .collect();
    assert_eq!(states, [LinkState::Connected, LinkState::ControlUp]);
    assert_eq!(bench.radio().control_opens, 0);
}

#[test]
fn link_loss_drops_queued_media_and_resets_playback_on_the_new_link() {
    let mut bench = Bench::new(Speaker { complete_open: true, connect_busy: 2, ..Speaker::default() });
    bench.send(Command::Connect(SPEAKER));
    assert!(bench.radio().link.is_none());
    bench.events();
    assert!(bench.radio().link.is_none());
    bench.events();
    let old = bench.radio().link.unwrap();
    bench.events();
    bench.events();
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();
    let track = TrackInfo { length_s: 1, fields: ["Song", "Artist", "Album", "Genre"] };
    bench.module.backend_mut().metadata(track, &mut |_| {});
    let play_status = |bench: &mut Bench, token| {
        bench.radio().sdu(token, Channel::Control, vendor(0x50, 1, 0x30, &[]));
        bench.events();
        bench.radio().control_responses.pop().unwrap()
    };
    let playing = vendor(0x52, 0x0c, 0x30, &[0, 0, 3, 232, 0xff, 0xff, 0xff, 0xff, 1]);
    assert_eq!(play_status(&mut bench, old), playing);
    bench.radio().event(Event::ControlClosed(old));
    bench.radio().event(Event::ControlOpened { token: old, peer_mtu: 128 });
    bench.events();
    assert_eq!(play_status(&mut bench, old), playing);
    assert_eq!(bench.module.backend_mut().push_pcm(&[1; 256]), 256);
    bench.radio().blocked_media = true;
    bench.events();
    assert_eq!(bench.radio().media_attempts.len(), 1);
    assert_eq!(bench.module.backend_mut().push_pcm(&[2; 256]), 256);

    bench.radio().link = None;
    bench.radio().event(Event::LinkClosed(old));
    assert!(bench.events().contains(&Uart::Link { state: LinkState::Disconnected, extra: 0, addr: SPEAKER }));
    bench.radio().blocked_media = false;
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.events();
    let new = bench.radio().link.unwrap();
    assert_ne!(new, old);
    assert_eq!(
        play_status(&mut bench, new),
        vendor(0x52, 0x0c, 0x30, &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0])
    );
    assert_eq!(bench.module.backend_mut().push_pcm(&[2; 256]), 0);
    assert_eq!(bench.radio().media_attempts.len(), 1);
    assert!(bench.radio().received_media.is_empty());
}

/// 2026-11-29: a sink Suspend caused an immediate source Start because the
/// player still wanted audio. The source should hold until either end resumes.
#[test]
fn regress_peer_suspend_holds_audio_until_resume() {
    let mut bench = Bench::new(Speaker { complete_open: true, ..Speaker::default() });
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.events();
    let token = bench.radio().link.unwrap();
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();
    assert_eq!(bench.module.backend_mut().push_pcm(&[1; 128]), 128);
    let last = bench.radio().signals.len();

    bench.radio().sdu(token, Channel::Signaling, vec![0xb0, 9, 8]);
    for _ in 0..3 {
        bench.events();
    }
    assert_eq!(bench.radio().signal_responses, [vec![0xb2, 9]]);
    assert_eq!(bench.radio().signals.len(), last);
    assert_eq!(bench.module.backend_mut().push_pcm(&[2; 256]), 0);

    bench.radio().sdu(token, Channel::Signaling, vec![0xc0, 7, 8]);
    bench.events();
    assert_eq!(bench.radio().signal_responses.last().unwrap(), &[0xc2, 7]);
    assert_eq!(bench.module.backend_mut().push_pcm(&[3; 128]), 128);
    bench.events();
    assert!(bench.radio().received_media.is_empty()); // The first half was discarded.
    assert_eq!(bench.module.backend_mut().push_pcm(&[4; 128]), 128);
    bench.events();
    assert_eq!(bench.radio().received_media.len(), 1);

    bench.radio().sdu(token, Channel::Signaling, vec![0xd0, 9, 8]);
    bench.events();
    assert_eq!(bench.radio().signals.len(), last);
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();
    assert_eq!(&bench.radio().signals[last..], &[7]);
    assert_eq!(bench.module.backend_mut().push_pcm(&[5; 256]), 256);
    bench.events();
    assert_eq!(bench.radio().received_media.len(), 2);
}

/// 2026-11-29: discarding encoded PCM on pause used to leave a hole
/// in the sequence numbers of packets the sink actually received.
#[test]
fn regress_pause_reclaims_rtp_number_from_unsubmitted_packet() {
    let mut bench = Bench::new(Speaker { complete_open: true, ..Speaker::default() });
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.events();
    bench.send(Command::Audio(true));
    bench.events();
    bench.events();
    assert_eq!(bench.module.backend_mut().push_pcm(&[12_000; 256]), 256);
    bench.events();
    assert_eq!(bench.radio().received_media.len(), 1);

    bench.radio().blocked_media = true;
    assert_eq!(bench.module.backend_mut().push_pcm(&[20_000; 256]), 256);
    bench.events();
    assert_eq!(&bench.radio().media_attempts.last().unwrap()[2..4], &8u16.to_be_bytes());
    bench.send(Command::Audio(false));
    bench.events();
    bench.events();
    bench.radio().blocked_media = false;

    bench.send(Command::Audio(true));
    bench.events();
    bench.events();
    let fresh_pcm = [-1500; 256];
    assert_eq!(bench.module.backend_mut().push_pcm(&fresh_pcm), fresh_pcm.len());
    bench.events();
    assert_eq!(bench.radio().received_media.len(), 2);
    let media = bench.radio().received_media.last().unwrap();
    assert_eq!(&media[2..4], &8u16.to_be_bytes());
    assert_eq!(&media[4..8], &356u32.to_be_bytes()); // Two encoded 128-frame blocks elapsed.

    let config = SbcConfiguration::select([0x21, 0x15, 2, 53], 44_100, 2, 53, 400).unwrap();
    let mut clean = SbcSource::new(config, 8, 356, 5).unwrap();
    let mut expected = [0; 400];
    let encoded = clean.encode(&fresh_pcm, &mut expected).unwrap().unwrap();
    assert_eq!(media, &expected[..encoded.bytes]);
}

#[test]
fn shutdown_without_transport_completion_uses_the_players_timeout() {
    let mut bench = Bench::new(Speaker::default());
    let mut driver =
        Driver::new(Config { auto_reconnect: false, paired_timeout_ms: 100, ..Config::default() });
    let mut output = Vec::new();
    driver.power(true, 0, &mut bench, &mut |e| output.push(e));
    bench.drive(&mut driver, 0..200, &mut output);
    assert!(driver.begin_shutdown(200, &mut bench, &mut |e| output.push(e)));
    bench.drive(&mut driver, 200..1200, &mut output);
    assert!(!driver.is_off());
    bench.drive(&mut driver, 1200..1220, &mut output);
    assert!(driver.is_off());
    assert_eq!(driver.stats().shutdowns_completed, 0);
}

/// AVDTP shutdown ordering, 2026-11-29. The old backend dropped the media
/// channel while the peer's stream was still Open. A missing Close reply
/// must still allow the radio power-down request before the UART timeout.
#[test]
fn regress_shutdown_asks_the_peer_to_close_before_stopping_the_radio() {
    let mut bench = Bench::new(Speaker {
        complete_open: true,
        complete_shutdown: true,
        hold_close: true,
        ..Speaker::default()
    });
    bench.send(Command::Connect(SPEAKER));
    bench.events();
    bench.events();
    bench.module.receive(&[0xaa, 0, 1, 0x24, 0xdb], &mut |frame| bench.rx.extend(frame));
    assert!(!bench.events().contains(&Uart::ShutdownComplete));
    assert_eq!(bench.radio().signals.last(), Some(&8));
    assert!(bench.radio().link.is_some());
    bench.radio().now = 299;
    assert!(!bench.events().contains(&Uart::ShutdownComplete));
    bench.radio().now = 300;
    assert!(bench.events().contains(&Uart::ShutdownComplete));
    assert!(bench.radio().link.is_none());
}
