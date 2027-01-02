use std::collections::VecDeque;

use orpheus_bt::driver::{Driver, Port};
use orpheus_bt::frame::{self, Decoder};
use orpheus_bt::proto::{Event, LinkState};
use orpheus_bt::responder::{Backend, Identity, Responder};
use orpheus_bt::transmitter::TrackInfo;
use orpheus_bt::{Addr, Command, Config, Output, State};

const SPEAKER: Addr = Addr([1, 2, 3, 4, 5, 6]);
const IDENTITY: Identity = Identity { build: 0x8000_0001, baud_index: 6, tx_power: 7 };

#[derive(Default)]
struct ModelRadio {
    pending: VecDeque<Event<'static>>,
    delivered: Vec<u8>,
    tracks: Vec<(u16, [String; 4])>,
    volume: Option<u8>,
}

impl Backend for ModelRadio {
    fn command(&mut self, command: Command<'_>, event: &mut impl FnMut(Event<'_>)) {
        self.delivered.push(command.id());
        match command {
            Command::ReadPaired => {
                event(Event::Paired { total: 1, extra: 0, addr: SPEAKER, name: b"Speaker" });
            }
            Command::StartInquiry => {
                self.pending.push_back(Event::InquiryResult {
                    addr: SPEAKER,
                    extra: 0,
                    cod: [0x24, 4, 0x14],
                    name: b"Speaker",
                });
                self.pending.push_back(Event::InquiryDone);
            }
            Command::Connect(addr) if addr == SPEAKER => {
                event(Event::Link { state: LinkState::Connecting, extra: 0, addr });
                self.pending.push_back(Event::Link { state: LinkState::Connected, extra: 0, addr });
            }
            Command::SetAbsVolume(level) => {
                self.volume = Some(level);
                event(Event::SinkVolume(level));
            }
            _ => {}
        }
    }

    fn metadata(&mut self, track: TrackInfo<'_>, _: &mut impl FnMut(Event<'_>)) {
        self.tracks.push((track.length_s, track.fields.map(str::to_owned)));
    }

    fn shutdown(&mut self, event: &mut impl FnMut(Event<'_>)) {
        self.pending.clear();
        event(Event::ShutdownComplete);
    }

    fn poll(&mut self, event: &mut impl FnMut(Event<'_>)) {
        if let Some(next) = self.pending.pop_front() {
            event(next);
        }
    }
}

#[test]
fn metadata_larger_than_player_receive_limit_reaches_module() {
    let mut module = Responder::new(IDENTITY, ModelRadio::default());
    let title = "é".repeat(36);
    let mut request = [0; frame::MAX_TX_FRAME];
    let mut output = Vec::new();
    let commands = [
        Command::MetaBegin,
        Command::MetaLength(215),
        Command::MetaField(0, &title),
        Command::MetaField(1, "Album"),
        Command::MetaField(2, ""),
        Command::MetaField(3, "Artist"),
        Command::MetaEnd,
        Command::MetaEnd,
        Command::MetaBegin,
        Command::MetaLength(16),
        Command::MetaEnd,
    ];
    for command in &commands {
        let n = command.encode(&mut request).unwrap();
        if matches!(command, Command::MetaField(0, _)) {
            assert_eq!(n, frame::MAX_TX_FRAME);
        }
        for bytes in request[..n].chunks(3) {
            module.receive(bytes, &mut |frame| output.extend_from_slice(frame));
        }
    }
    assert_eq!(module.stats().bad_length, 0);
    assert_eq!(output, [0xaa, 0, 2, 0, 0x31, 0xcd].repeat(commands.len()));
    assert_eq!(module.backend_mut().tracks, [(215, [title, "Artist".into(), "Album".into(), "".into()])]);
}

#[test]
fn upgrade_and_persistent_settings_requests_do_not_reach_the_backend() {
    let mut module = Responder::new(IDENTITY, ModelRadio::default());
    let mut output = Vec::new();
    for id in [0x20, 0x21, 0x22, 0x23, 0x28, 0x7f] {
        let checksum = frame::checksum(&[0, 1, id]);
        module.receive(&[0xaa, 0, 1, id, checksum], &mut |frame| output.extend_from_slice(frame));
    }
    assert!(module.backend_mut().delivered.is_empty());
    assert!(output.is_empty());
    assert_eq!(module.stats().frames, 6);
}

struct BenchPort {
    module: Responder<ModelRadio>,
    incoming: VecDeque<u8>,
}

impl Port for BenchPort {
    fn set_enabled(&mut self, enabled: bool) {
        if enabled {
            self.incoming.push_back(0);
            self.module.ready(&mut |frame| self.incoming.extend(frame));
        } else {
            self.incoming.clear();
        }
    }

    fn read(&mut self, bytes: &mut [u8]) -> usize {
        let n = self.incoming.len().min(bytes.len()).min(7);
        for slot in &mut bytes[..n] {
            *slot = self.incoming.pop_front().unwrap();
        }
        n
    }
}

impl BenchPort {
    fn cycle(&mut self, driver: &mut Driver, times: impl Iterator<Item = u64>, output: &mut Vec<Output>) {
        for now in times {
            self.module.poll(&mut |frame| self.incoming.extend(frame));
            driver.poll(now, self, &mut |event| output.push(event));
            self.module.receive(driver.tx_pending(), &mut |frame| self.incoming.extend(frame));
            driver.tx_sent();
        }
    }
}

#[test]
fn module_responder_interoperates_with_player_driver() {
    let mut port =
        BenchPort { module: Responder::new(IDENTITY, ModelRadio::default()), incoming: VecDeque::new() };
    let mut driver = Driver::new(Config::default());
    let mut events = Vec::new();
    driver.power(true, 0, &mut port, &mut |event| events.push(event));
    port.cycle(&mut driver, (0..200).step_by(10), &mut events);
    assert_eq!(driver.state(), State::Idle);
    assert_eq!(driver.transmitter().identity(), b"ATS2851\0");
    assert_eq!(driver.transmitter().paired()[0].addr, SPEAKER);

    driver
        .request(200, &mut port, &mut |event| events.push(event), |transmitter, now, tx| {
            transmitter.start_inquiry(now, tx)
        })
        .unwrap();
    port.cycle(&mut driver, (200..400).step_by(10), &mut events);
    assert_eq!(driver.transmitter().found()[0].name(), b"Speaker");
    assert!(events.contains(&Output::InquiryDone));

    driver
        .request(400, &mut port, &mut |event| events.push(event), |transmitter, now, tx| {
            transmitter.connect(SPEAKER, now, tx)
        })
        .unwrap();
    port.cycle(&mut driver, (400..600).step_by(10), &mut events);
    assert_eq!(driver.state(), State::Connected);
    assert!(events.contains(&Output::Connected(SPEAKER)));

    let track = TrackInfo { length_s: 183, fields: ["Été", "", "", ""] };
    let tagged = TrackInfo { fields: ["Été", "Björk", "Début", "Art pop"], ..track };
    let next = TrackInfo { length_s: 91, fields: ["Next track", "", "", ""] };
    let sync = |driver: &mut Driver, port: &mut BenchPort, now, update| {
        driver.request(now, port, &mut |_| {}, |transmitter, now, tx| transmitter.sync_track(update, now, tx))
    };
    assert!(sync(&mut driver, &mut port, 600, Some((1, track))));
    assert!(!sync(&mut driver, &mut port, 601, Some((2, tagged))));
    port.cycle(&mut driver, (600..1400).step_by(10), &mut events);
    assert_eq!(port.module.backend_mut().tracks, [(track.length_s, track.fields.map(str::to_owned))]);
    assert!(!sync(&mut driver, &mut port, 1400, Some((1, track))));
    assert!(sync(&mut driver, &mut port, 1400, Some((2, tagged))));
    port.cycle(&mut driver, (1400..1600).step_by(10), &mut events);

    port.module.ready(&mut |frame| port.incoming.extend(frame));
    port.cycle(&mut driver, (1600..1800).step_by(10), &mut events);
    assert_eq!(driver.state(), State::Connected);
    assert!(sync(&mut driver, &mut port, 1800, Some((2, tagged))));
    port.cycle(&mut driver, (1800..2000).step_by(10), &mut events);
    assert!(sync(&mut driver, &mut port, 2000, Some((3, next))));
    port.cycle(&mut driver, (2000..2200).step_by(10), &mut events);
    assert!(sync(&mut driver, &mut port, 2200, None));
    port.cycle(&mut driver, (2200..2400).step_by(10), &mut events);
    assert!(!sync(&mut driver, &mut port, 2400, None));
    assert_eq!(
        port.module.backend_mut().tracks,
        [track, tagged, tagged, next, TrackInfo::default()]
            .map(|info| (info.length_s, info.fields.map(str::to_owned)))
    );

    assert!(driver.begin_shutdown(2400, &mut port, &mut |event| events.push(event)));
    port.cycle(&mut driver, (2400..2600).step_by(10), &mut events);
    assert!(driver.is_off());
    assert_eq!(driver.stats().shutdowns_completed, 1);
    assert_eq!(driver.stats().tx_dropped, 0);
}

#[test]
fn names_stay_within_the_player_event_limit() {
    struct LongName;
    impl Backend for LongName {
        fn command(&mut self, _: Command<'_>, event: &mut impl FnMut(Event<'_>)) {
            event(Event::RemoteName { addr: SPEAKER, name: &[b'x'; 100] });
        }
        fn shutdown(&mut self, _: &mut impl FnMut(Event<'_>)) {}
    }
    let mut module = Responder::new(IDENTITY, LongName);
    let mut request = [0; frame::MAX_TX_FRAME];
    let n = Command::RemoteName(SPEAKER).encode(&mut request).unwrap();
    let mut decoder = Decoder::new();
    let mut have_name = false;
    module.receive(&request[..n], &mut |reply| {
        decoder.feed(reply, |frame| {
            if let Event::RemoteName { addr, name } = Event::parse(&frame) {
                assert_eq!(addr, SPEAKER);
                assert_eq!(name, &[b'x'; frame::MAX_RX_PARAMS - 6]);
                have_name = true;
            }
        });
    });
    assert!(have_name);
    assert_eq!(decoder.stats.bad_length, 0);
}
