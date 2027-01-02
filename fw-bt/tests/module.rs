use ats2851_prototype::avdtp::{Endpoint, Seid};
use ats2851_prototype::classic::gap::CommandStall;
use ats2851_prototype::classic::inbox::{DrainError, Inbox, PACKETS};
use ats2851_prototype::classic::native::bond_store;
use ats2851_prototype::classic::native::{BOND_IMAGE_LEN, BondImageError, Failure, Receive, Transmit};
use ats2851_prototype::classic::security::LinkKey;
use ats2851_prototype::classic::transport::{Radio, RtpSeed};
use ats2851_prototype::module::{Module, Output};
use ats2851_prototype::radio_controller::service::{self, Progress};
use core::num::NonZeroU32;
use orpheus_bt::{Addr, frame};
use orpheus_proto::hash::crc32;

#[path = "support/bond_flash.rs"]
mod bond_flash;

#[derive(Default)]
struct Wire {
    uart: Vec<Vec<u8>>,
    hci: Vec<Vec<u8>>,
    blocked: bool,
    uart_limit: Option<usize>,
}

impl Output for Wire {
    fn uart(&mut self, bytes: &[u8]) -> bool {
        if let Some(limit) = &mut self.uart_limit {
            if *limit == 0 {
                return false;
            }
            *limit -= 1;
        }
        self.uart.push(bytes.to_vec());
        true
    }

    fn hci(&mut self, packet: Transmit<'_>) -> bool {
        let Transmit::Command(bytes) = packet else { panic!("fixture has no ACL link") };
        self.hci.push(bytes.to_vec());
        !self.blocked
    }
}

fn module() -> Module {
    let endpoint = Endpoint {
        seid: Seid::new(1).unwrap(),
        sample_rate: 44_100,
        channels: 2,
        preferred_bitpool: 53,
        media_mtu: 672,
        timeout_ms: 3000,
    };
    Module::new(endpoint, 48, RtpSeed { sequence: 7, timestamp: 100, ssrc: 0x01020304 }).unwrap()
}

const FEATURES: [u8; 14] = [0x0e, 12, 1, 3, 0x10, 0, 4, 0, 0, 0, 0, 0, 8, 0];
const ADDRESS: [u8; 12] = [0x0e, 10, 1, 9, 0x10, 0, 1, 2, 3, 4, 5, 6];
const BUFFERS: [u8; 13] = [0x0e, 11, 1, 5, 0x10, 0, 64, 0, 0, 2, 0, 0, 0];
const RESET_ACK: [u8; 6] = [0x0e, 4, 1, 3, 0x0c, 0];
const MASK_ACK: [u8; 6] = [0x0e, 4, 1, 1, 0x0c, 0];
const SSP_ACK: [u8; 6] = [0x0e, 4, 1, 0x56, 0x0c, 0];

#[test]
fn controller_service_drains_between_steps_and_stops_on_fault() {
    let mut module = module();
    let inbox = Inbox::new();
    let packet = Receive::Acl(&[0x0b, 0x20, 0, 0]);
    for _ in 0..PACKETS {
        inbox.enqueue(packet).unwrap();
    }

    let mut progress = Progress::default();
    let budget = NonZeroU32::new(2).unwrap();
    let worker = || {
        assert!(!inbox.needs_service());
        inbox.enqueue(packet).unwrap();
        1
    };
    assert_eq!(service::poll(&inbox, &mut module, 0, budget, worker, &mut progress), Ok(true));
    assert_eq!(
        progress,
        Progress { worker_steps: 2, inbound_packets: PACKETS as u32 + 2, last_worker_status: 1 }
    );
    assert!(!inbox.needs_service());

    assert_eq!(service::poll(&inbox, &mut module, 1, budget, || 0, &mut progress), Ok(false));
    assert_eq!(progress, Progress { worker_steps: 1, inbound_packets: 0, last_worker_status: 0 });

    assert_eq!(
        service::poll(&inbox, &mut module, 2, budget, || 17, &mut progress),
        Err(service::Error::Worker)
    );
    assert_eq!(progress, Progress { worker_steps: 1, inbound_packets: 0, last_worker_status: 17 });
    assert_eq!(
        service::poll(&inbox, &mut module, 3, budget, || panic!("worker after fault"), &mut progress),
        Err(service::Error::Inbox(DrainError::ControllerReset))
    );
    assert_eq!(progress, Progress::default());
}

/// 2026-11-29. After a controller event was rejected, standalone HCI
/// service could still deliver later events and run the controller worker.
#[test]
fn regress_rejected_inbox_packet_latches_controller_reset() {
    let mut module = module();
    let mut inbox = Inbox::new();
    inbox.enqueue(Receive::Event(&[0x0e, 0])).unwrap();
    inbox.enqueue(Receive::Event(&RESET_ACK)).unwrap();
    let mut progress = Progress::default();
    let budget = NonZeroU32::new(2).unwrap();

    assert!(matches!(
        service::poll(&inbox, &mut module, 0, budget, || panic!("worker after rejection"), &mut progress),
        Err(service::Error::Inbox(DrainError::Receive(_)))
    ));
    assert_eq!(progress, Progress::default());
    assert!(module.radio_mut().requires_reset());
    assert_eq!(inbox.drain_one(&mut module, 1), Err(DrainError::ControllerReset));

    inbox.reset();
    assert_eq!(inbox.drain_one(&mut module, 2), Err(DrainError::ControllerReset));
    module.restart_after_controller_reset(3, RtpSeed { sequence: 8, timestamp: 100, ssrc: 1 });
    assert_eq!(inbox.drain_one(&mut module, 3), Ok(false));
}

fn configure_controller(module: &mut Module, wire: &mut Wire) {
    for (ack, opcode) in [
        (&RESET_ACK[..], 0x0c03u16),
        (&FEATURES, 0x1003),
        (&ADDRESS, 0x1009),
        (&MASK_ACK, 0x0c01),
        (&SSP_ACK, 0x0c56),
        (&BUFFERS, 0x1005),
    ] {
        module.poll(0, wire).unwrap();
        assert!(wire.uart.is_empty());
        assert_eq!(wire.hci.last().unwrap()[..2], opcode.to_le_bytes());
        module.receive_hci(0, Receive::Event(ack)).unwrap();
    }
}

fn initialize(module: &mut Module, wire: &mut Wire) {
    configure_controller(module, wire);
    module.poll(0, wire).unwrap();
    assert_eq!(wire.uart, [vec![0xaa, 0, 1, 0x23, 0xdc]]);
}

fn uart(module: &mut Module, wire: &mut Wire, id: u8, parameters: &[u8]) {
    let mut bytes = [0; frame::MAX_TX_FRAME];
    let len = frame::encode(id, parameters, &mut bytes).unwrap();
    assert_eq!(module.receive_uart(0, &bytes[..len], wire), Ok(len));
    module.poll(0, wire).unwrap();
}

#[test]
fn startup_retries_a_refused_command_and_announces_ready_once() {
    let mut module = module();
    let mut wire = Wire { blocked: true, ..Wire::default() };
    module.poll(0, &mut wire).unwrap();
    assert!(!wire.hci.is_empty());
    assert!(wire.hci.iter().all(|attempt| attempt == &[3, 0x0c, 0]));
    assert!(wire.uart.is_empty());
    assert_eq!(module.radio_mut().take_failure(), None);
    wire.blocked = false;
    initialize(&mut module, &mut wire);
    module.poll(1, &mut wire).unwrap();
    assert_eq!(wire.uart.len(), 1);
}

#[test]
fn protocol_deadline_follows_inquiry_from_command_status_through_cancel() {
    let mut module = module();
    let mut wire = Wire::default();
    initialize(&mut module, &mut wire);
    assert_eq!(module.next_protocol_deadline(), None);

    uart(&mut module, &mut wire, 0, &[0x0f, 0x0c, 0x03]);
    assert_eq!(module.next_protocol_deadline(), Some(1_000));
    module.receive_hci(0, Receive::Event(&[0x0f, 4, 0, 1, 1, 4])).unwrap();
    assert_eq!(module.next_protocol_deadline(), Some(12_000));
    module.poll(11_999, &mut wire).unwrap();
    assert_eq!(wire.hci.last().unwrap()[..2], [1, 4]);
    module.poll(module.next_protocol_deadline().unwrap(), &mut wire).unwrap();
    assert_eq!(wire.hci.last().unwrap()[..2], [2, 4]);
    assert_eq!(module.next_protocol_deadline(), Some(13_000));

    module.receive_hci(12_001, Receive::Event(&[0x0e, 4, 1, 2, 4, 0])).unwrap();
    module.poll(12_001, &mut wire).unwrap();
    assert_eq!(wire.uart.last().unwrap()[3], 4);
    assert_eq!(module.next_protocol_deadline(), None);
}

/// 2026-11-29. A cold module acknowledged the player's fallback
/// liveness probe before its controller was ready.
#[test]
fn regress_cold_uart_probe_waits_for_ready() {
    const PROBE: &[u8] = &[0xaa, 0, 2, 6, 0, 0xf8];
    const READY: &[u8] = &[0xaa, 0, 1, 0x23, 0xdc];
    const ACK: &[u8] = &[0xaa, 0, 2, 0, 6, 0xf8];
    let mut module = module();
    let mut wire = Wire::default();
    assert_eq!(module.receive_uart(0, PROBE, &mut wire), Ok(0));
    assert!(wire.uart.is_empty());

    configure_controller(&mut module, &mut wire);
    wire.uart_limit = Some(0);
    module.poll(1, &mut wire).unwrap();
    assert_eq!(module.receive_uart(1, PROBE, &mut wire), Ok(0));
    assert!(wire.uart.is_empty());

    wire.uart_limit = None;
    module.poll(2, &mut wire).unwrap();
    assert_eq!(module.receive_uart(2, PROBE, &mut wire), Ok(PROBE.len()));
    assert_eq!(wire.uart, [READY, ACK]);
}

#[test]
fn inquiry_burst_keeps_distinct_peers_and_updates_a_queued_name() {
    let mut module = module();
    let mut wire = Wire::default();
    initialize(&mut module, &mut wire);
    uart(&mut module, &mut wire, 0, &[0x0f, 0x0c, 0x03]);
    module.receive_hci(0, Receive::Event(&[0x0f, 4, 0, 1, 1, 4])).unwrap();
    let mut burst = vec![0x22, 18 * 14 + 1, 18];
    for _ in 0..17 {
        burst.extend_from_slice(&[1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x14, 0, 0, 0xc4]);
    }
    burst.extend_from_slice(&[7, 8, 9, 10, 11, 12, 1, 0, 0x24, 4, 0x14, 0, 0, 0xc4]);
    module.receive_hci(1, Receive::Event(&burst)).unwrap();
    let mut named = [0; 257];
    named[..17].copy_from_slice(&[0x2f, 255, 1, 1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x14, 0, 0, 0xc4]);
    named[17..23].copy_from_slice(b"\x05\x09Desk");
    module.receive_hci(1, Receive::Event(&named)).unwrap();
    let latest = [0x22, 15, 1, 1, 2, 3, 4, 5, 6, 1, 0, 0x24, 4, 0x15, 0, 0, 0xb0];
    module.receive_hci(1, Receive::Event(&latest)).unwrap();
    module.receive_hci(1, Receive::Event(&[1, 1, 0])).unwrap();
    for _ in 0..3 {
        module.poll(1, &mut wire).unwrap();
    }
    let events: Vec<_> = wire.uart[2..].iter().map(|frame| &frame[3..frame.len() - 1]).collect();
    assert_eq!(
        events,
        [
            &b"\x03\x01\x02\x03\x04\x05\x06\x00\x24\x04\x15Desk"[..],
            &b"\x03\x07\x08\x09\x0a\x0b\x0c\x00\x24\x04\x14"[..],
            &b"\x04"[..],
        ]
    );
    assert_eq!(module.radio_mut().take_failure(), None);
}

#[test]
fn reserved_events_allow_inquiry_complete_after_a_burst() {
    let mut module = module();
    let mut wire = Wire::default();
    initialize(&mut module, &mut wire);
    uart(&mut module, &mut wire, 0, &[0x0f, 0x0c, 0x03]);
    module.receive_hci(0, Receive::Event(&[0x0f, 4, 0, 1, 1, 4])).unwrap();
    for group in 0..2 {
        let mut event = vec![2, 15 * 14 + 1, 15];
        for id in 1..=15 {
            event.extend_from_slice(&[id, group, 2, 3, 4, 5, 1, 0, 0, 0x24, 4, 0x14, 0, 0]);
        }
        module.receive_hci(1, Receive::Event(&event)).unwrap();
    }
    let mut named = [0; 257];
    named[..17].copy_from_slice(&[0x2f, 255, 1, 1, 0, 2, 3, 4, 5, 1, 0, 0x24, 4, 0x14, 0, 0, 0xc4]);
    named[17..23].copy_from_slice(b"\x05\x09Desk");
    module.receive_hci(1, Receive::Event(&named)).unwrap();
    module.receive_hci(1, Receive::Event(&[1, 1, 0])).unwrap();
    for _ in 0..3 {
        module.poll(1, &mut wire).unwrap();
    }
    assert_eq!(wire.uart.iter().filter(|frame| frame[3] == 3).count(), 16);
    assert_eq!(&wire.uart[2][14..18], b"Desk");
    assert_eq!(wire.uart.iter().filter(|frame| frame[3] == 4).count(), 1);
    assert_eq!(module.radio_mut().take_failure(), None);
    uart(&mut module, &mut wire, 0, &[0x0f, 0x0c, 0x03]);
    assert_eq!(wire.hci.iter().filter(|packet| packet[..2] == [1, 4]).count(), 2);
}

/// 2026-11-29. A busy UART used to require the board to buffer whole response
/// bursts itself. Preserve a refused bond-list frame and each recovered command.
#[test]
fn regress_uart_backpressure_preserves_resynced_bursts_and_input_suffix() {
    const LIST: &[u8] = &[0xaa, 0, 2, 0x2a, 0xff, 0xd5];
    const IDENTITY: &[u8] = &[0xaa, 0, 2, 6, 1, 0xf7];
    let mut module = module();
    let mut wire = Wire::default();
    let key = LinkKey::new([1; 16], 4).unwrap();
    for id in 1..=8 {
        module.radio_mut().load_bond(Addr([id, 2, 3, 4, 5, 6]), &[b'x'; 37], key);
    }
    initialize(&mut module, &mut wire);
    wire.uart.clear();

    let mut corrupt = vec![0xaa, 0, 74, 0xee];
    for _ in 0..12 {
        corrupt.extend_from_slice(LIST);
    }
    corrupt.resize(frame::MAX_TX_FRAME - 1, 0);
    let bad_checksum = frame::checksum(&corrupt[1..]).wrapping_add(1);
    assert_eq!(module.receive_uart(0, &corrupt, &mut wire), Ok(corrupt.len()));
    assert!(wire.uart.is_empty());

    let last_byte_and_next_command = [&[bad_checksum][..], IDENTITY].concat();
    wire.uart_limit = Some(2);
    let accepted = module.receive_uart(0, &last_byte_and_next_command, &mut wire).unwrap();
    assert_eq!(accepted, 1);
    assert_eq!(wire.uart.iter().map(|frame| frame[3]).collect::<Vec<_>>(), [0, 0x2a]);
    module.poll(1, &mut wire).unwrap();
    assert_eq!(wire.uart.len(), 2);

    wire.uart_limit = None;
    module.poll(2, &mut wire).unwrap();
    assert_eq!(wire.uart.len(), 12 * 9);
    for list in wire.uart.as_chunks::<9>().0 {
        assert_eq!(&list[0][3..5], &[0, 0x2a]);
        for (bond, id) in list[1..].iter().zip((1..=8).rev()) {
            assert_eq!(&bond[3..7], &[0x2a, 8, 0, id]);
        }
    }
    assert_eq!(
        module.receive_uart(2, &last_byte_and_next_command[accepted..], &mut wire),
        Ok(IDENTITY.len())
    );
    assert_eq!(&wire.uart[12 * 9][3..5], &[0, 6]);
    assert_eq!(&wire.uart[12 * 9 + 1][3..6], &[6, 1, 0]);
}

/// 2026-11-29. GPIO host-busy must defer legacy frames while HCI procedures
/// still send and receive packets. A deferred ACK must lead its completion.
#[test]
fn regress_hci_inquiry_progresses_during_uart_backpressure() {
    let mut module = module();
    let mut wire = Wire::default();
    initialize(&mut module, &mut wire);
    wire.uart_limit = Some(0);
    uart(&mut module, &mut wire, 0, &[0x0f, 0x0c, 0x03]);
    assert_eq!(&wire.hci.last().unwrap()[..2], &[1, 4]);
    module.receive_hci(0, Receive::Event(&[0x0f, 4, 0, 1, 1, 4])).unwrap();
    module.receive_hci(1, Receive::Event(&[1, 1, 0])).unwrap();
    module.poll(1, &mut wire).unwrap();
    assert_eq!(wire.uart.len(), 1);

    wire.uart_limit = None;
    module.poll(2, &mut wire).unwrap();
    assert_eq!(&wire.uart[1][3..5], &[0, 0]);
    assert_eq!(wire.uart[2][3], 4);
    module.poll(3, &mut wire).unwrap();
    assert_eq!(wire.uart.len(), 3);
}

#[test]
fn preloaded_bonds_are_bounded_freshest_first_and_removable_by_uart() {
    let mut module = module();
    let mut wire = Wire::default();
    let key = LinkKey::new([1; 16], 4).unwrap();
    for id in 1..=9 {
        module.radio_mut().load_bond(Addr([id, 2, 3, 4, 5, 6]), &[b'a' + id], key);
    }
    let latest = Addr([9, 2, 3, 4, 5, 6]);
    let oldest = Addr([1, 2, 3, 4, 5, 6]);
    assert!(module.radio_mut().bond_key(oldest).is_none());
    assert_eq!(module.radio_mut().bond(0).unwrap().addr, latest);
    initialize(&mut module, &mut wire);
    uart(&mut module, &mut wire, 0x2b, &latest.0);
    assert!(module.radio_mut().bond_key(latest).is_none());
    assert_eq!(module.radio_mut().bond(0).unwrap().addr, Addr([8, 2, 3, 4, 5, 6]));
    assert!(module.radio_mut().bond(7).is_none());
}

#[test]
fn bond_image_restores_names_keys_order_and_deletions() {
    let mut original = module();
    let first = Addr([1, 2, 3, 4, 5, 6]);
    let second = Addr([2, 2, 3, 4, 5, 6]);
    let first_key = LinkKey::new([1; 16], 4).unwrap();
    let second_key = LinkKey::new([2; 16], 8).unwrap();
    original.radio_mut().load_bond(first, b"Older", first_key);
    original.radio_mut().load_bond(second, b"Recent", second_key);

    let mut snapshot = [0; BOND_IMAGE_LEN];
    original.radio_mut().save_bonds(&mut snapshot);
    let mut restarted = module();
    let radio = restarted.radio_mut();
    radio.restore_bonds(&snapshot).unwrap();
    let recent = radio.bond(0).unwrap();
    assert_eq!((recent.addr, recent.name), (second, &b"Recent"[..]));
    let older = radio.bond(1).unwrap();
    assert_eq!((older.addr, older.name), (first, &b"Older"[..]));
    assert!(radio.bond_key(first) == Some(first_key));
    assert!(radio.bond_key(second) == Some(second_key));

    let mut wire = Wire::default();
    initialize(&mut restarted, &mut wire);
    uart(&mut restarted, &mut wire, 0x2b, &second.0);
    restarted.radio_mut().save_bonds(&mut snapshot);
    let radio = original.radio_mut();
    radio.restore_bonds(&snapshot).unwrap();
    assert_eq!(radio.bond(0).unwrap().addr, first);
    assert!(radio.bond(1).is_none());
    assert!(radio.bond_key(second).is_none());

    uart(&mut restarted, &mut wire, 3, &first.0);
    assert_eq!(restarted.radio_mut().restore_bonds(&snapshot), Err(BondImageError::Busy));
}

#[test]
fn invalid_bond_images_preserve_the_live_table() {
    let mut module = module();
    let radio = module.radio_mut();
    let addr = Addr([1, 2, 3, 4, 5, 6]);
    let key = LinkKey::new([1; 16], 4).unwrap();
    radio.load_bond(addr, b"Keep", key);
    let mut good = [0; BOND_IMAGE_LEN];
    radio.save_bonds(&mut good);
    for prefix in 0..good.len() {
        assert_eq!(radio.restore_bonds(&good[..prefix]), Err(BondImageError::Length));
    }
    let mut invalid = good;
    invalid[3] = b'2';
    assert_eq!(radio.restore_bonds(&invalid), Err(BondImageError::Version));
    invalid = good;
    invalid[12] ^= 1;
    assert_eq!(radio.restore_bonds(&invalid), Err(BondImageError::Checksum));
    // A valid checksum still requires a supported key type and a bounded name.
    for (offset, bad) in [(4, 9), (11, 3), (28, 255)] {
        invalid = good;
        invalid[offset] = bad;
        let (body, checksum) = invalid.split_last_chunk_mut::<4>().unwrap();
        *checksum = crc32(body).to_le_bytes();
        assert_eq!(radio.restore_bonds(&invalid), Err(BondImageError::Record));
    }
    let record_len = (BOND_IMAGE_LEN - 9) / 8;
    invalid = good;
    invalid[4] = 2;
    invalid.copy_within(5..5 + record_len, 5 + record_len);
    let (body, checksum) = invalid.split_last_chunk_mut::<4>().unwrap();
    *checksum = crc32(body).to_le_bytes();
    assert_eq!(radio.restore_bonds(&invalid), Err(BondImageError::Record));
    assert_eq!(radio.bond(0).unwrap().name, b"Keep");
    assert!(radio.bond_key(addr) == Some(key));
}

#[test]
fn controller_timeout_surfaces_without_announcing_ready() {
    let mut module = module();
    let mut wire = Wire::default();
    module.poll(0, &mut wire).unwrap();
    assert_eq!(wire.hci.len(), 1);
    module.poll(1_000, &mut wire).unwrap();
    assert_eq!(module.radio_mut().take_failure(), Some(Failure::Controller));
    assert!(wire.uart.is_empty());
    assert_eq!(wire.hci.len(), 1);
}

#[test]
fn controller_restart_discards_stale_uart_and_preserves_bonds() {
    let mut module = module();
    let mut wire = Wire::default();
    initialize(&mut module, &mut wire);
    let addr = Addr([1, 2, 3, 4, 5, 6]);
    let key = LinkKey::new([1; 16], 4).unwrap();
    module.radio_mut().load_bond(addr, b"Speaker", key);

    wire.uart.clear();
    wire.uart_limit = Some(0);
    uart(&mut module, &mut wire, 6, &[2]);
    let fault = Receive::Event(&[0x10, 1, 0x01]);
    module.receive_hci(1, fault).unwrap();
    assert_eq!(module.radio_mut().take_failure(), Some(Failure::Controller));
    assert!(module.radio_mut().requires_reset());

    let seed = RtpSeed { sequence: 10, timestamp: 1000, ssrc: 42 };
    module.restart_after_controller_reset(2, seed);
    assert!(!module.radio_mut().requires_reset());
    configure_controller(&mut module, &mut wire);
    module.poll(3, &mut wire).unwrap();
    uart(&mut module, &mut wire, 0x2b, &addr.0);
    assert!(module.radio_mut().bond_key(addr) == Some(key));

    // This startup also failed before the board could accept Ready.
    module.receive_hci(4, fault).unwrap();
    wire.uart_limit = None;
    module.poll(4, &mut wire).unwrap();
    assert!(wire.uart.is_empty());
    assert!(module.radio_mut().requires_reset());

    module.restart_after_controller_reset(5, seed);
    initialize(&mut module, &mut wire);
    assert_eq!(module.radio_mut().take_failure(), None);
    uart(&mut module, &mut wire, 0x2a, &[0xff]);
    assert_eq!(wire.uart.len(), 3);
    assert_eq!(&wire.uart[1][3..5], &[0, 0x2a]);
    assert_eq!(&wire.uart[2][3..12], &[0x2a, 1, 0, 1, 2, 3, 4, 5, 6]);
    assert!(module.radio_mut().bond_key(addr) == Some(key));
}

/// 2026-11-29. Forget during paging left the old connection attempt
/// running, which could pair again and restore the deleted bond.
#[test]
fn regress_forget_cancels_a_pending_controller_connection() {
    const TARGET: Addr = Addr([1, 2, 3, 4, 5, 6]);
    const OTHER: Addr = Addr([6, 5, 4, 3, 2, 1]);
    let mut module = module();
    let mut wire = Wire::default();
    let key = LinkKey::new([1; 16], 4).unwrap();
    module.radio_mut().load_bond(TARGET, b"Target", key);
    module.radio_mut().load_bond(OTHER, b"Other", key);
    initialize(&mut module, &mut wire);
    uart(&mut module, &mut wire, 3, &TARGET.0);
    assert_eq!(wire.hci.last().unwrap()[..2], [5, 4]);
    module.receive_hci(0, Receive::Event(&[0x0f, 4, 0, 1, 5, 4])).unwrap();

    let prior_hci = wire.hci.len();
    uart(&mut module, &mut wire, 0x2b, &OTHER.0);
    assert!(module.radio_mut().bond_key(OTHER).is_none());
    assert!(module.radio_mut().bond_key(TARGET) == Some(key));
    assert_eq!(wire.hci.len(), prior_hci);

    uart(&mut module, &mut wire, 0x2b, &TARGET.0);
    assert!(module.radio_mut().bond_key(TARGET).is_none());
    assert_eq!(&wire.hci[prior_hci..], [[&[8, 4, 6], TARGET.0.as_slice()].concat()]);

    // The controller connects just after receiving Create Connection Cancel.
    module.receive_hci(1, Receive::Event(&[0x0e, 10, 1, 8, 4, 0, 1, 2, 3, 4, 5, 6])).unwrap();
    module.receive_hci(1, Receive::Event(&[3, 11, 0, 1, 0, 1, 2, 3, 4, 5, 6, 1, 0])).unwrap();
    module.poll(1, &mut wire).unwrap();
    assert_eq!(&wire.hci[prior_hci + 1..], [vec![6, 4, 3, 1, 0, 0x13]]);
    assert!(module.radio_mut().bond_key(TARGET).is_none());
}

/// 2026-11-29. A transport that refused Reset forever used to leave startup
/// pending without a failure because no command was in flight.
#[test]
fn regress_refused_startup_command_has_a_deadline() {
    let mut module = module();
    let mut wire = Wire { blocked: true, ..Wire::default() };
    module.poll(2000, &mut wire).unwrap();
    module.poll(2999, &mut wire).unwrap();
    assert_eq!(module.radio_mut().take_failure(), None);
    let attempts = wire.hci.len();
    module.poll(3000, &mut wire).unwrap();
    assert_eq!(module.radio_mut().take_failure(), Some(Failure::CommandStalled(CommandStall::TransportBusy)));
    assert!(wire.uart.is_empty());
    wire.blocked = false;
    module.poll(3001, &mut wire).unwrap();
    assert_eq!(module.radio_mut().take_failure(), None);
    assert_eq!(wire.hci.len(), attempts);
}

/// 2026-11-29. A completed startup command with zero command credits could
/// leave the following command pending forever.
#[test]
fn regress_cold_start_bounds_the_wait_for_command_credit() {
    let mut module = module();
    let mut wire = Wire::default();
    module.poll(0, &mut wire).unwrap();
    let mut ack = RESET_ACK;
    ack[2] = 0;
    module.receive_hci(1, Receive::Event(&ack)).unwrap();
    module.poll(1, &mut wire).unwrap();
    module.poll(1000, &mut wire).unwrap();
    assert_eq!(wire.hci, [[3, 0x0c, 0]]);
    assert_eq!(module.radio_mut().take_failure(), None);
    module.poll(1001, &mut wire).unwrap();
    assert_eq!(module.radio_mut().take_failure(), Some(Failure::CommandStalled(CommandStall::NoCredit)));
    assert!(wire.uart.is_empty());
}

/// 2026-11-30. Starting after diagnostics implicitly granted one command
/// credit even when the controller had reported zero.
#[test]
fn regress_probe_handoff_waits_for_credit_before_reset() {
    let mut state = module();
    let mut wire = Wire::default();
    assert!(state.adopt_startup_command_credits(0));
    assert!(!state.adopt_startup_command_credits(1));
    state.poll(0, &mut wire).unwrap();
    assert!(wire.hci.is_empty());
    assert!(wire.uart.is_empty());
    assert_eq!(state.next_protocol_deadline(), Some(1000));
    state.receive_hci(1, Receive::Event(&[0x0e, 3, 1, 0, 0])).unwrap();
    state.poll(1, &mut wire).unwrap();
    assert_eq!(wire.hci, [[3, 0x0c, 0]]);

    let mut state = module();
    state.receive_hci(0, Receive::Event(&[0x0e, 3, 0, 0, 0])).unwrap();
    assert!(!state.adopt_startup_command_credits(1));
    state.poll(0, &mut wire).unwrap();
    state.poll(1000, &mut wire).unwrap();
    assert_eq!(state.radio_mut().take_failure(), Some(Failure::CommandStalled(CommandStall::NoCredit)));
    assert_eq!(wire.hci, [[3, 0x0c, 0]]);

    let mut state = module();
    state.poll(0, &mut wire).unwrap();
    assert!(!state.adopt_startup_command_credits(0));
    assert_eq!(wire.hci, [[3, 0x0c, 0], [3, 0x0c, 0]]);
}

/// 2026-11-29. Shutdown could leave a refused final Reset silently queued
/// after the UART timeout. Report the transport fault without claiming shutdown.
#[test]
fn regress_refused_shutdown_reset_does_not_report_completion() {
    let mut module = module();
    let mut wire = Wire::default();
    initialize(&mut module, &mut wire);
    let shutdown = [0xaa, 0, 1, 0x24, 0xdb];
    wire.blocked = true;
    assert_eq!(module.receive_uart(10, &shutdown, &mut wire), Ok(shutdown.len()));
    module.poll(10, &mut wire).unwrap();
    assert_eq!(wire.hci.last().unwrap(), &[3, 0x0c, 0]);
    module.poll(1010, &mut wire).unwrap();
    assert_eq!(module.radio_mut().take_failure(), Some(Failure::CommandStalled(CommandStall::TransportBusy)));
    assert_eq!(wire.uart, [vec![0xaa, 0, 1, 0x23, 0xdc], vec![0xaa, 0, 2, 0, 0x24, 0xda]]);
}

/// 2026-11-30. The module used to acknowledge shutdown while a dirty bond
/// could still be lost when the player dropped the enable line.
#[test]
fn regress_shutdown_waits_for_a_commit_within_the_original_deadline() {
    const SHUTDOWN: [u8; 5] = [0xaa, 0, 1, 0x24, 0xdb];
    for saved in [true, false] {
        let mut module = module();
        let mut wire = Wire::default();
        module.set_shutdown_bond_flush(true);
        initialize(&mut module, &mut wire);
        module.radio_mut().load_bond(Addr([1, 2, 3, 4, 5, 6]), b"Headset", LinkKey::new([1; 16], 4).unwrap());
        wire.hci.clear();

        assert_eq!(module.receive_uart(10, &SHUTDOWN, &mut wire), Ok(SHUTDOWN.len()));
        module.poll(10, &mut wire).unwrap();
        assert_eq!(wire.hci, [[3, 0x0c, 0]]);
        module.receive_hci(30, Receive::Event(&RESET_ACK)).unwrap();
        module.poll(30, &mut wire).unwrap();
        assert_eq!(wire.uart.len(), 2);
        assert_eq!(module.next_protocol_deadline(), Some(910));

        let resume = if saved {
            assert_eq!(bond_store::save(&mut bond_flash::Model::new(), module.radio_mut()), Ok(true));
            35
        } else {
            module.poll(909, &mut wire).unwrap();
            assert_eq!(wire.uart.len(), 2);
            assert!(module.radio_mut().bonds_pending());
            910
        };
        module.poll(resume, &mut wire).unwrap();
        assert_eq!(&wire.uart[2..], &[vec![0xaa, 0, 2, 0x29, 1, 0xd4], SHUTDOWN.to_vec()]);
        assert_eq!(module.next_protocol_deadline(), None);
        module.poll(resume + 1, &mut wire).unwrap();
        assert_eq!(wire.uart.len(), 4);
    }
}
