use ats2851_prototype::classic::gap::{CommandStall, Error, Event, Gap, InquiryName};
use ats2851_prototype::classic::hci::{Buffers, Handle};
use orpheus_bt::Addr;

const PEER: Addr = Addr([1, 2, 3, 4, 5, 6]);
const ACL: Handle = Handle::new(0x123).unwrap();
const BUFFER_SIZE: [u8; 13] = [0x0e, 11, 1, 5, 16, 0, 64, 0, 0, 2, 0, 0, 0];

fn sent(gap: &mut Gap<u32>, now: u64) -> Vec<u8> {
    let mut packet = Vec::new();
    assert!(gap.send(now, |data| {
        packet.extend_from_slice(data);
        true
    }));
    packet
}

fn ingest(gap: &mut Gap<u32>, now: u64, packet: &[u8], expect: Option<Event<'_, u32>>) {
    let mut seen = false;
    gap.receive(packet, now, |event| {
        assert!(!seen);
        assert_eq!(Some(event), expect);
        seen = true;
    })
    .unwrap();
    assert_eq!(seen, expect.is_some());
}

fn ready() -> Gap<u32> {
    let mut gap = Gap::new(0xcc18, 1);
    assert_eq!(sent(&mut gap, 0), [5, 16, 0]);
    ingest(&mut gap, 0, &BUFFER_SIZE, None);
    assert_eq!(gap.buffers(), Buffers::new(64, 2));
    gap
}

fn ack(gap: &mut Gap<u32>, opcode: u8) {
    ingest(gap, 0, &[0x0f, 4, 0, 1, opcode, 4], None);
}

fn connected(gap: &mut Gap<u32>, token: u32) {
    gap.connect(token, PEER, 0).unwrap();
    assert_eq!(sent(gap, 0), [5, 4, 13, 1, 2, 3, 4, 5, 6, 0x18, 0xcc, 2, 0, 0, 0, 1]);
    ack(gap, 5);
    ingest(
        gap,
        0,
        &[3, 11, 0, 0x23, 1, 1, 2, 3, 4, 5, 6, 1, 0],
        Some(Event::Connected { token, addr: PEER, handle: ACL }),
    );
}

#[test]
fn matches_command_acknowledgments_and_preserves_zero_credits() {
    let mut gap = Gap::new(0xcc18, 1);
    gap.inquiry(1, 0).unwrap();
    assert!(!gap.send(0, |data| {
        assert_eq!(data, [5, 16, 0]);
        false
    }));
    assert_eq!(sent(&mut gap, 0), [5, 16, 0]);
    ingest(&mut gap, 0, &[0x0e, 4, 1, 3, 12, 0], None);
    assert!(!gap.send(0, |_| panic!("waiting for matching opcode")));
    let mut no_credit = BUFFER_SIZE;
    no_credit[2] = 0;
    ingest(&mut gap, 0, &no_credit, None);
    assert!(!gap.send(0, |_| panic!("controller has no command credit")));
    ingest(&mut gap, 1, &[0x0e, 3, 1, 0, 0], None);
    assert_eq!(sent(&mut gap, 1), [1, 4, 5, 0x33, 0x8b, 0x9e, 8, 0]);
}

#[test]
fn reads_inquiry_batches_extended_names_and_latest_paging_hints() {
    let mut gap = ready();
    gap.inquiry(1, 0).unwrap();
    assert_eq!(gap.connect(2, PEER, 0), Err(Error::Busy));
    assert_eq!(sent(&mut gap, 0), [1, 4, 5, 0x33, 0x8b, 0x9e, 8, 0]);
    ack(&mut gap, 1);
    let batch = [
        2, 29, 2, 1, 2, 3, 4, 5, 6, 2, 0, 0, 0x24, 4, 0x14, 0x34, 0x12, 7, 8, 9, 10, 11, 12, 0, 0, 0, 0, 1,
        0x20, 0, 0,
    ];
    let mut seen = 0;
    gap.receive(&batch, 1, |event| {
        let (addr, cod) =
            if seen == 0 { (PEER, [0x24, 4, 0x14]) } else { (Addr([7, 8, 9, 10, 11, 12]), [0, 1, 0x20]) };
        assert_eq!(event, Event::InquiryResult { token: 1, addr, cod, name: InquiryName::Unknown });
        seen += 1;
    })
    .unwrap();
    assert_eq!(seen, 2);
    let mut extended = [0; 257];
    extended[..17].copy_from_slice(&[0x2f, 255, 1, 1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x14, 0x2b, 0x1a, 0xb0]);
    extended[17..21].copy_from_slice(b"\x03\x08Si");
    let result = |name| Event::InquiryResult { token: 1, addr: PEER, cod: [0x24, 4, 0x14], name };
    ingest(&mut gap, 1, &extended, Some(result(InquiryName::Shortened(b"Si"))));
    extended[21..27].copy_from_slice(b"\x05\x09Sink");
    ingest(&mut gap, 1, &extended, Some(result(InquiryName::Complete(b"Sink"))));
    ingest(&mut gap, 2, &[1, 1, 0], Some(Event::InquiryComplete(1)));
    gap.remote_name(3, PEER, 3).unwrap();
    assert_eq!(sent(&mut gap, 3), [0x19, 4, 10, 1, 2, 3, 4, 5, 6, 1, 0, 0x2b, 0x9a]);
    ack(&mut gap, 0x19);
    let mut name = [0; 257];
    name[..13].copy_from_slice(&[7, 255, 0, 1, 2, 3, 4, 5, 6, 83, 105, 110, 107]);
    name[3] = 9;
    ingest(&mut gap, 3, &name, None);
    name[3] = 1;
    ingest(&mut gap, 4, &name, Some(Event::RemoteName { token: 3, addr: PEER, name: b"Sink" }));

    gap.connect(4, PEER, 31_000).unwrap();
    assert_eq!(sent(&mut gap, 31_000)[11..], [2, 0, 0, 0, 1]);
}

#[test]
fn inquiry_cancel_waits_for_status_and_completes_once() {
    let mut gap = ready();
    gap.inquiry(4, 0).unwrap();
    assert_eq!(sent(&mut gap, 0)[0..2], [1, 4]);
    gap.cancel_inquiry(4, 0, |_| panic!("inquiry is already on the wire")).unwrap();
    assert!(!gap.send(0, |_| panic!("waiting for command status")));
    ack(&mut gap, 1);
    assert_eq!(sent(&mut gap, 0), [2, 4, 0]);
    ingest(&mut gap, 0, &[0x0e, 4, 1, 2, 4, 0], Some(Event::InquiryComplete(4)));
    ingest(&mut gap, 0, &[1, 1, 0], None);

    gap.inquiry(5, 0).unwrap();
    gap.cancel_inquiry(5, 0, |event| assert_eq!(event, Event::InquiryComplete(5))).unwrap();
    assert!(!gap.send(0, |_| panic!("local cancellation sends no HCI command")));
}

#[test]
fn late_connection_success_is_torn_down_without_connect_notification() {
    let mut gap = ready();
    gap.connect(6, PEER, 0).unwrap();
    assert_eq!(sent(&mut gap, 0)[0..2], [5, 4]);
    ack(&mut gap, 5);
    gap.disconnect(6, 1, |_| panic!("pending page")).unwrap();
    assert_eq!(sent(&mut gap, 1), [8, 4, 6, 1, 2, 3, 4, 5, 6]);
    ingest(&mut gap, 2, &[3, 11, 0, 0x23, 1, 1, 2, 3, 4, 5, 6, 1, 0], None);
    assert!(!gap.send(2, |_| panic!("cancel command has not completed")));
    ingest(&mut gap, 3, &[0x0e, 10, 1, 8, 4, 0x0b, 1, 2, 3, 4, 5, 6], None);
    assert_eq!(sent(&mut gap, 3), [6, 4, 3, 0x23, 1, 0x13]);
    ack(&mut gap, 6);
    ingest(&mut gap, 4, &[5, 4, 0, 0x24, 1, 0x13], None);
    assert_eq!(gap.link_token(), Some(6));
    ingest(&mut gap, 5, &[5, 4, 0, 0x23, 1, 0x16], Some(Event::LinkClosed(6)));
    ingest(&mut gap, 6, &[5, 4, 0, 0x23, 1, 0x16], None);
    assert_eq!(gap.link_token(), None);
    connected(&mut gap, 7);
}

#[test]
fn a_canceled_page_remains_owned_until_connection_complete() {
    let mut gap = ready();
    gap.connect(1, PEER, 0).unwrap();
    sent(&mut gap, 0);
    ack(&mut gap, 5);
    gap.disconnect(1, 0, |_| panic!("pending page")).unwrap();
    sent(&mut gap, 0);
    ingest(&mut gap, 0, &[0x0e, 10, 1, 8, 4, 0, 1, 2, 3, 4, 5, 6], None);
    assert_eq!(gap.connect(2, PEER, 0), Err(Error::Busy));
    ingest(&mut gap, 0, &[3, 11, 2, 0, 0, 1, 2, 3, 4, 5, 6, 0, 0], Some(Event::LinkClosed(1)));
    connected(&mut gap, 2);
}

/// 2026-11-29. Time waiting for Create Connection Status shortened
/// the terminal wait for a later Create Connection Cancel.
#[test]
fn regress_gap_cancel_waits_from_controller_acceptance() {
    let mut gap = ready();
    gap.connect(1, PEER, 0).unwrap();
    assert_eq!(sent(&mut gap, 0)[..2], [5, 4]);
    gap.disconnect(1, 1, |_| panic!("pending page")).unwrap();
    assert!(!gap.send(1, |_| panic!("Create Connection Status still outstanding")));

    ingest(&mut gap, 900, &[0x0f, 4, 0, 1, 5, 4], None);
    assert_eq!(sent(&mut gap, 901), [8, 4, 6, 1, 2, 3, 4, 5, 6]);
    ingest(&mut gap, 902, &[0x0e, 10, 1, 8, 4, 0, 1, 2, 3, 4, 5, 6], None);
    gap.expire(2_100, |_| panic!("terminal event is still within the admitted cancel deadline"));
    assert_eq!(gap.connect(2, PEER, 2_100), Err(Error::Busy));
    ingest(&mut gap, 2_200, &[3, 11, 2, 0, 0, 1, 2, 3, 4, 5, 6, 0, 0], Some(Event::LinkClosed(1)));
    gap.connect(2, PEER, 2_201).unwrap();
    assert_eq!(sent(&mut gap, 2_201)[..2], [5, 4]);

    ingest(&mut gap, 2_202, &[0x0f, 4, 0, 1, 5, 4], None);
    gap.disconnect(2, 2_203, |_| panic!("pending page")).unwrap();
    for now in [3_000, 4_202] {
        assert!(!gap.send(now, |packet| {
            assert_eq!(packet[..2], [8, 4]);
            false
        }));
        gap.expire(now, |_| panic!("transport refusal is still within the dispatch deadline"));
    }
    gap.expire(4_203, |event| assert_eq!(event, Event::ControllerFault));
    assert_eq!(gap.connect(3, PEER, 4_204), Err(Error::ControllerFault));
}

#[test]
fn timeouts_fail_closed_and_controller_reset_releases_state() {
    let mut gap = ready();
    gap.remote_name(1, PEER, 0).unwrap();
    sent(&mut gap, 0);
    ack(&mut gap, 0x19);
    gap.expire(4_000, |_| panic!("name still in flight"));
    assert_eq!(sent(&mut gap, 4_000), [0x1a, 4, 6, 1, 2, 3, 4, 5, 6]);
    ingest(&mut gap, 4_001, &[0x0e, 10, 1, 0x1a, 4, 0, 1, 2, 3, 4, 5, 6], None);
    let mut name = [0; 257];
    name[..13].copy_from_slice(&[7, 255, 0, 1, 2, 3, 4, 5, 6, 83, 105, 110, 107]);
    ingest(&mut gap, 4_002, &name, Some(Event::RemoteName { token: 1, addr: PEER, name: b"" }));

    connected(&mut gap, 2);
    gap.disconnect(2, 5_000, |_| panic!("active ACL")).unwrap();
    sent(&mut gap, 5_000);
    gap.expire(6_000, |event| assert_eq!(event, Event::ControllerFault));
    assert_eq!(gap.connect(3, PEER, 7_000), Err(Error::ControllerFault));
    gap.expire(7_000, |_| panic!("same fault already reported"));
    gap.reset(1);
    assert_eq!(gap.link_token(), None);
    assert_eq!(sent(&mut gap, 8_000), [5, 16, 0]);
}

#[test]
fn malformed_event_neither_releases_a_link_nor_grants_a_command_slot() {
    let mut gap = ready();
    gap.connect(1, PEER, 0).unwrap();
    sent(&mut gap, 0);
    assert_eq!(gap.receive(&[0x0f, 3, 0, 1, 5], 0, |_| panic!()), Err(Error::MalformedEvent));
    assert!(!gap.send(0, |_| panic!("waiting for Command Status")));
    ingest(&mut gap, 0, &[0x0f, 4, 4, 1, 5, 4], Some(Event::LinkClosed(1)));
    connected(&mut gap, 2);
    ingest(&mut gap, 1, &[5, 4, 2, 0x23, 1, 0], None);
    assert_eq!(gap.link_token(), Some(2));
}

const SSP: u64 = 1 << 51;
const ENCRYPTION: u64 = 1 << 2;
const RSSI: u64 = 1 << 30;
const EIR: u64 = 1 << 48;
const PAUSE_ENCRYPTION: u64 = 1 << 42;
const BASIC_FEATURES: u64 = SSP | ENCRYPTION;
const OUR_ADDR: Addr = Addr([6, 5, 4, 3, 2, 1]);
const RESET: [u8; 3] = [3, 0x0c, 0];

fn complete(gap: &mut Gap<u32>, opcode: u16, status: u8, returns: &[u8], expect: Option<Event<'_, u32>>) {
    let [lo, hi] = opcode.to_le_bytes();
    let mut event = vec![0x0e, (4 + returns.len()) as u8, 1, lo, hi, status];
    event.extend_from_slice(returns);
    ingest(gap, 0, &event, expect);
}

fn start_through_ssp(gap: &mut Gap<u32>, features: u64) -> u64 {
    assert_eq!(sent(gap, 0), RESET);
    assert_eq!(gap.buffers(), None);
    assert!(!gap.send(0, |_| panic!("Reset Complete is still pending")));
    complete(gap, 0x0c03, 0, &[], None);
    assert_eq!(sent(gap, 0), [3, 0x10, 0]);
    complete(gap, 0x1003, 0, &features.to_le_bytes(), None);
    assert_eq!(sent(gap, 0), [9, 0x10, 0]);
    complete(gap, 0x1009, 0, &OUR_ADDR.0, None);
    assert_eq!(gap.local_addr(), None);
    let mask = sent(gap, 0);
    assert_eq!(mask[..3], [1, 0x0c, 8]);
    complete(gap, 0x0c01, 0, &[], None);
    assert_eq!(sent(gap, 0), [0x56, 0x0c, 1, 1]);
    complete(gap, 0x0c56, 0, &[], None);
    u64::from_le_bytes(mask[3..].try_into().unwrap())
}

#[test]
fn cold_start_discovers_features_before_allowing_outgoing_link_commands() {
    let mut gap = Gap::cold();
    gap.connect(1, PEER, 0).unwrap();
    assert!(!gap.send_command(0, &[0x11, 4, 2, 0x23, 1], |_| panic!("boot is unfinished")));
    let features = BASIC_FEATURES | RSSI | EIR | PAUSE_ENCRYPTION | 3 | (1 << 25) | (1 << 39);
    let mask = start_through_ssp(&mut gap, features);
    for code in [0x01, 0x02, 0x03, 0x05, 0x06, 0x07, 0x08, 0x10, 0x17, 0x18, 0x22, 0x2f, 0x30, 0x31, 0x36] {
        assert_ne!(mask & (1 << (code - 1)), 0, "missing event {code:02x}");
    }
    for code in [0x04, 0x0e, 0x0f, 0x13, 0x3e] {
        assert_eq!(mask & (1 << (code - 1)), 0, "unexpected mask bit for {code:02x}");
    }
    assert_eq!(sent(&mut gap, 0), [0x45, 0x0c, 1, 2]);
    complete(&mut gap, 0x0c45, 0, &[], None);
    assert_eq!(sent(&mut gap, 0), [5, 0x10, 0]);
    assert_eq!(gap.local_addr(), None);
    ingest(&mut gap, 0, &BUFFER_SIZE, None);
    assert_eq!(gap.local_addr(), Some(OUR_ADDR));
    assert_eq!(gap.buffers(), Buffers::new(64, 2));

    let packet = sent(&mut gap, 0);
    assert_eq!(packet[..9], [5, 4, 13, 1, 2, 3, 4, 5, 6]);
    // BR 3- and 5-slot, EDR 2 Mb/s for 1 and 3 slots only.
    assert_eq!(packet[9..11], 0xfe14u16.to_le_bytes());
}

#[test]
fn cold_start_falls_back_when_optional_inquiry_mode_is_unavailable() {
    for reply in [[0x0e, 4, 1, 0x45, 0x0c, 0x11], [0x0f, 4, 0x01, 1, 0x45, 0x0c]] {
        let mut gap = Gap::cold();
        let mask = start_through_ssp(&mut gap, BASIC_FEATURES | RSSI);
        assert_ne!(mask & (1 << (0x22 - 1)), 0);
        assert_eq!(mask & (1 << (0x2f - 1)), 0);
        assert_eq!(sent(&mut gap, 0), [0x45, 0x0c, 1, 1]);
        ingest(&mut gap, 0, &reply, None);
        assert_eq!(sent(&mut gap, 0), [5, 0x10, 0]);
        ingest(&mut gap, 0, &BUFFER_SIZE, None);
        gap.inquiry(1, 0).unwrap();
        assert_eq!(sent(&mut gap, 0), [1, 4, 5, 0x33, 0x8b, 0x9e, 8, 0]);
    }
}

#[test]
fn cold_start_rejects_unsuitable_controllers_and_can_be_reset() {
    for features in [SSP, ENCRYPTION, BASIC_FEATURES | (1 << 37)] {
        let mut gap = Gap::cold();
        sent(&mut gap, 0);
        complete(&mut gap, 0x0c03, 0, &[], None);
        sent(&mut gap, 0);
        complete(&mut gap, 0x1003, 0, &features.to_le_bytes(), Some(Event::ControllerFault));
        assert_eq!(gap.buffers(), None);
        assert_eq!(gap.inquiry(1, 0), Err(Error::ControllerFault));
        assert!(!gap.send(0, |_| panic!("unsupported controller was quarantined")));
        gap.reset(1);
        assert_eq!(sent(&mut gap, 0), RESET);
    }

    let mut gap = Gap::cold();
    sent(&mut gap, 0);
    ingest(&mut gap, 0, &[0x0f, 4, 0, 1, 3, 0x0c], Some(Event::ControllerFault));
    assert_eq!(gap.local_addr(), None);
}

#[test]
fn startup_resumes_if_the_controller_restores_credit_before_the_deadline() {
    let mut gap = Gap::<u32>::cold();
    assert_eq!(sent(&mut gap, 0), RESET);
    ingest(&mut gap, 1, &[0x0e, 4, 0, 3, 0x0c, 0], None);
    assert!(!gap.send(1, |_| panic!("no command credit")));
    ingest(&mut gap, 1000, &[0x0e, 3, 1, 0, 0], None);
    gap.expire(1000, |_| panic!("command credit recovered"));
    assert_eq!(sent(&mut gap, 1000), [3, 0x10, 0]);
    gap.expire(1001, |_| panic!("the accepted command has a separate response deadline"));
}

/// 2026-11-30. A credit grant renewed the startup dispatch deadline even
/// when the command never reached the controller.
#[test]
fn regress_command_grant_does_not_extend_the_dispatch_deadline() {
    for stall in [CommandStall::TransportBusy, CommandStall::NoCredit] {
        let mut gap = Gap::<u32>::cold();
        assert_eq!(sent(&mut gap, 0), RESET);
        ingest(&mut gap, 1, &[0x0e, 4, 0, 3, 0x0c, 0], None);
        assert!(!gap.send(1, |_| panic!("no command credit")));
        ingest(&mut gap, 990, &[0x0e, 3, 1, 0, 0], None);
        if stall == CommandStall::NoCredit {
            ingest(&mut gap, 990, &[0x0e, 3, 0, 0, 0], None);
        }
        assert!(!gap.send(990, |packet| {
            assert_eq!(stall, CommandStall::TransportBusy);
            assert_eq!(packet, [3, 0x10, 0]);
            false
        }));
        gap.expire(1000, |_| panic!("the original dispatch window is still open"));
        let mut expired = false;
        gap.expire(1001, |event| {
            assert_eq!(event, Event::CommandStalled(stall));
            expired = true;
        });
        assert!(expired);
        assert!(!gap.send(1001, |_| panic!("controller must recover before another send")));
    }
}

#[test]
fn shutdown_waits_for_link_close_and_for_reset_complete() {
    let mut gap = ready();
    connected(&mut gap, 1);
    assert_eq!(gap.shutdown(), Err(Error::Busy));
    gap.disconnect(1, 1, |_| panic!("link closure is asynchronous")).unwrap();
    assert_eq!(sent(&mut gap, 1), [6, 4, 3, 0x23, 1, 0x13]);
    ack(&mut gap, 6);
    assert_eq!(gap.shutdown(), Err(Error::Busy));
    ingest(&mut gap, 2, &[5, 4, 0, 0x23, 1, 0x16], Some(Event::LinkClosed(1)));
    gap.shutdown().unwrap();
    assert_eq!(sent(&mut gap, 2), RESET);
    assert_eq!(gap.buffers(), None);
    assert!(!gap.send(2, |_| panic!("Reset Complete is still pending")));
    complete(&mut gap, 0x0c03, 0, &[], Some(Event::ControllerStopped));
    complete(&mut gap, 0x0c03, 0, &[], None);
    assert_eq!(gap.connect(2, PEER, 2), Err(Error::NoOperation));
    assert!(!gap.send(2, |_| panic!("controller has stopped")));
}

#[test]
fn shutdown_during_initialization_waits_for_command_credit() {
    let mut gap = Gap::cold();
    sent(&mut gap, 0);
    complete(&mut gap, 0x0c03, 0, &[], None);
    assert_eq!(sent(&mut gap, 0), [3, 0x10, 0]);
    gap.shutdown().unwrap();
    assert!(!gap.send(0, |_| panic!("Read Features is in flight")));
    complete(&mut gap, 0x1003, 0, &BASIC_FEATURES.to_le_bytes(), None);
    assert_eq!(sent(&mut gap, 0), RESET);
    complete(&mut gap, 0x0c03, 0, &[], Some(Event::ControllerStopped));
    assert_eq!(gap.local_addr(), None);
}
