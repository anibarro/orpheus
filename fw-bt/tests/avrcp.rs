use ats2851_prototype::avrcp::{Playback, Session};
use orpheus_bt::frame::MAX_TX_FRAME;
use orpheus_bt::proto::{Command, Event, Key};
use orpheus_bt::responder::{Backend, Identity, Responder};
use orpheus_bt::transmitter::TrackInfo;

#[derive(Default)]
struct Bridge {
    control: Session,
    packets: Vec<Vec<u8>>,
    pending_events: Vec<Event<'static>>,
    now: u64,
}

impl Backend for Bridge {
    fn command(&mut self, command: Command<'_>, event: &mut impl FnMut(Event<'_>)) {
        self.control.uart_command(
            command,
            self.now,
            &mut |bytes| self.packets.push(bytes.to_vec()),
            &mut |e| event(e),
        );
    }

    fn metadata(&mut self, track: TrackInfo<'_>, _: &mut impl FnMut(Event<'_>)) {
        self.control.track(Some(track), &mut |bytes| self.packets.push(bytes.to_vec()));
    }

    fn shutdown(&mut self, _: &mut impl FnMut(Event<'_>)) {}

    fn poll(&mut self, event: &mut impl FnMut(Event<'_>)) {
        for queued in self.pending_events.drain(..) {
            event(queued);
        }
    }
}

impl Bridge {
    fn connect(mtu: usize) -> Self {
        let mut fixture = Self::default();
        assert!(fixture.control.connected(mtu, 0, &mut |bytes| fixture.packets.push(bytes.to_vec())));
        fixture
    }

    fn receive(&mut self, sdu: &[u8]) {
        self.now += 1;
        self.control.receive(sdu, self.now, &mut |bytes| self.packets.push(bytes.to_vec()), &mut |e| {
            self.pending_events.push(e)
        });
    }

    fn vendor(&mut self, header: u8, code: u8, pdu: u8, params: &[u8]) {
        self.receive(&vendor(header, code, pdu, params));
    }

    fn take_packet(&mut self) -> Vec<u8> {
        assert_eq!(self.packets.len(), 1);
        self.packets.pop().unwrap()
    }
}

fn vendor(header: u8, code: u8, pdu: u8, params: &[u8]) -> Vec<u8> {
    let [hi, lo] = (params.len() as u16).to_be_bytes();
    let mut packet = vec![header, 0x11, 0x0e, code, 0x48, 0, 0, 0x19, 0x58, pdu, 0, hi, lo];
    packet.extend_from_slice(params);
    packet
}

fn uart(bridge: &mut Responder<Bridge>, command: Command<'_>) -> Vec<u8> {
    let mut bytes = [0; MAX_TX_FRAME];
    let count = command.encode(&mut bytes).unwrap();
    let mut reply = Vec::new();
    bridge.receive(&bytes[..count], &mut |packet| reply.extend_from_slice(packet));
    reply
}

#[test]
fn headset_key_press_reaches_the_legacy_uart_once() {
    let mut state = Bridge::connect(128);
    state.take_packet();
    let mut bridge = Responder::new(Identity { build: 1, baud_index: 6, tx_power: 7 }, state);
    let press = [0x30, 0x11, 0x0e, 0, 0x48, 0x7c, 0x4b, 0];
    let release = [0x40, 0x11, 0x0e, 0, 0x48, 0x7c, 0xcb, 0];
    bridge.backend_mut().receive(&press);
    assert_eq!(bridge.backend_mut().take_packet(), [0x32, 0x11, 0x0e, 9, 0x48, 0x7c, 0x4b, 0]);
    bridge.backend_mut().receive(&press);
    bridge.backend_mut().receive(&release);
    assert_eq!(bridge.backend_mut().pending_events, [Event::Key(Key::Next)]);
    let mut events = Vec::new();
    bridge.poll(&mut |packet| events.extend_from_slice(packet));
    assert_eq!(events, [0xaa, 0, 2, 1, 0x4b, 0xb2]);

    bridge.backend_mut().receive(&press);
    assert_eq!(bridge.backend_mut().pending_events, [Event::Key(Key::Next)]);
    bridge.backend_mut().packets.clear();
    bridge.backend_mut().receive(&[0x70, 0x11, 0xff, 0, 0x48, 0x7c, 0x4b, 0]);
    assert_eq!(bridge.backend_mut().take_packet(), [0x73, 0x11, 0xff]);
}

#[test]
fn uart_metadata_is_reported_with_fragmentation_and_notifications() {
    let mut state = Bridge::connect(48);
    state.take_packet();
    let mut bridge = Responder::new(Identity { build: 1, baud_index: 6, tx_power: 7 }, state);
    bridge.backend_mut().vendor(0x30, 3, 0x31, &[2, 0, 0, 0, 0]);
    assert_eq!(
        bridge.backend_mut().take_packet(),
        vendor(0x32, 0xf, 0x31, &[2, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
    );
    let title = "é".repeat(36);
    let album = "Album with more than twenty bytes";
    let fields = [&title[..], album, "Genre", "Artist"];
    uart(&mut bridge, Command::MetaBegin);
    uart(&mut bridge, Command::MetaLength(215));
    for (index, text) in fields.into_iter().enumerate() {
        uart(&mut bridge, Command::MetaField(index as u8, text));
    }
    uart(&mut bridge, Command::MetaEnd);
    assert_eq!(bridge.backend_mut().take_packet(), vendor(0x32, 0x0d, 0x31, &[2, 0, 0, 0, 0, 0, 0, 0, 0]));

    // A long command asks for all seven attribute IDs explicitly.
    let mut args = vec![0; 9];
    args[8] = 7;
    args.extend((1u32..=7).flat_map(u32::to_be_bytes));
    let request = vendor(0x40, 1, 0x20, &args);
    let mut first = vec![0x44, 2, 0x11, 0x0e];
    first.extend_from_slice(&request[3..47]);
    let mut last = vec![0x4c];
    last.extend_from_slice(&request[47..]);
    bridge.backend_mut().receive(&first);
    assert!(bridge.backend_mut().packets.is_empty());
    bridge.backend_mut().receive(&last);
    let packets = core::mem::take(&mut bridge.backend_mut().packets);
    assert!(packets.len() > 1);
    assert_eq!(packets[0][..4], [0x46, packets.len() as u8, 0x11, 0x0e]);
    assert_eq!(packets.last().unwrap()[0], 0x4e);
    assert!(packets.iter().all(|packet| packet.len() <= 48));
    let avc: Vec<u8> =
        packets[0][4..].iter().chain(packets[1..].iter().flat_map(|packet| &packet[1..])).copied().collect();
    assert_eq!(&avc[..8], &[0x0c, 0x48, 0, 0, 0x19, 0x58, 0x20, 0]);
    let mut values = vec![7];
    for (id, text) in (1u32..=7).zip([&title[..], "Artist", album, "", "", "Genre", "215000"]) {
        values.extend_from_slice(&id.to_be_bytes());
        values.extend_from_slice(&[0, 106, 0, text.len() as u8]);
        values.extend_from_slice(text.as_bytes());
    }
    assert_eq!(&avc[8..10], &(values.len() as u16).to_be_bytes());
    assert_eq!(avc[10..], values);

    let state = bridge.backend_mut();
    state.vendor(0x50, 3, 0x31, &[1, 0, 0, 0, 0]);
    assert_eq!(state.take_packet(), vendor(0x52, 0x0f, 0x31, &[1, 0]));
    state.control.playback(Playback::Playing, Some(12_345), &mut |bytes| state.packets.push(bytes.to_vec()));
    assert_eq!(state.take_packet(), vendor(0x52, 0x0d, 0x31, &[1, 1]));
    state.vendor(0x60, 1, 0x30, &[]);
    let mut play = 215_000u32.to_be_bytes().to_vec();
    play.extend_from_slice(&12_345u32.to_be_bytes());
    play.push(1);
    assert_eq!(state.take_packet(), vendor(0x62, 0x0c, 0x30, &play));
}

#[test]
fn volume_query_set_and_changed_events_reach_the_uart() {
    let mut state = Bridge::connect(128);
    assert_eq!(state.take_packet(), vendor(0, 1, 0x10, &[3]));
    let mut bridge = Responder::new(Identity { build: 1, baud_index: 6, tx_power: 7 }, state);
    assert_eq!(uart(&mut bridge, Command::ReadAbsVolume), [0xaa, 0, 2, 0, 0x25, 0xd9]);
    uart(&mut bridge, Command::SetAbsVolume(60));
    uart(&mut bridge, Command::SetAbsVolume(88));
    let state = bridge.backend_mut();
    assert!(state.packets.is_empty());
    state.vendor(0x02, 0x0c, 0x10, &[3, 1, 0xd]);
    assert_eq!(state.take_packet(), vendor(0x10, 3, 0x31, &[0xd, 0, 0, 0, 0]));
    state.vendor(0x12, 0x0f, 0x31, &[0xd, 49]);
    assert_eq!(state.take_packet(), vendor(0x20, 0, 0x50, &[88]));
    let mut events = Vec::new();
    bridge.poll(&mut |frame| events.extend_from_slice(frame));
    assert_eq!(events, [0xaa, 0, 2, 0x25, 49, 0xa8]);

    uart(&mut bridge, Command::SetAbsVolume(90));
    uart(&mut bridge, Command::SetAbsVolume(100));
    let state = bridge.backend_mut();
    assert!(state.packets.is_empty());
    state.vendor(0x22, 0x09, 0x50, &[83]);
    assert_eq!(state.take_packet(), vendor(0x30, 0, 0x50, &[100]));
    state.vendor(0x32, 0x09, 0x50, &[99]);
    assert!(state.pending_events.is_empty());
    state.vendor(0x12, 0x0d, 0x31, &[0xd, 0x80 | 47]);
    assert_eq!(state.take_packet(), vendor(0x40, 3, 0x31, &[0xd, 0, 0, 0, 0]));
    let mut events = Vec::new();
    bridge.poll(&mut |frame| events.extend_from_slice(frame));
    assert_eq!(events, [0xaa, 0, 2, 0x26, 47, 0xa9]);
}

#[test]
fn pending_volume_query_finishes_on_timeout_or_disconnect() {
    let mut state = Bridge::connect(128);
    state.take_packet();
    let mut events = Vec::new();
    assert!(
        state.control.uart_command(Command::ReadAbsVolume, 0, &mut |_| {}, &mut |event| events.push(event))
    );
    state.control.poll(999, &mut |_| {}, &mut |event| events.push(event));
    assert!(events.is_empty());
    state.control.poll(1000, &mut |_| {}, &mut |event| events.push(event));
    assert_eq!(events, [Event::AbsVolume(None)]);
    state.vendor(0x02, 0x0c, 0x10, &[3, 1, 0xd]);
    assert!(state.packets.is_empty());

    state.control.disconnected(&mut |_| {});
    assert!(state.control.connected(128, 1001, &mut |_| {}));
    state.control.uart_command(Command::ReadAbsVolume, 1002, &mut |_| {}, &mut |event| events.push(event));
    state.control.disconnected(&mut |event| events.push(event));
    assert_eq!(events, [Event::AbsVolume(None), Event::AbsVolume(None)]);
}
