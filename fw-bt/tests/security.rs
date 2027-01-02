use ats2851_prototype::classic::gap::Gap;
use ats2851_prototype::classic::hci::Handle;
use ats2851_prototype::classic::security::{Error, Event, Failure, LinkKey, Pairing, Security};
use orpheus_bt::Addr;

const PEER: Addr = Addr([1, 2, 3, 4, 5, 6]);
const HANDLE: Handle = Handle::new(0x123).unwrap();
const KEY: [u8; 16] = [0x5a; 16];

fn sent(security: &mut Security) -> Vec<u8> {
    let mut bytes = Vec::new();
    assert!(security.send(|packet| {
        bytes.extend_from_slice(packet);
        true
    }));
    bytes
}

fn event(security: &mut Security, packet: &[u8]) -> Option<Event> {
    security.receive(packet).unwrap()
}

fn status(security: &mut Security, command: u8) {
    assert_eq!(event(security, &[0x0f, 4, 0, 1, command, 4]), None);
}

fn reply(security: &mut Security, command: u8) -> Option<Event> {
    event(security, &[0x0e, 10, 1, command, 4, 0, 1, 2, 3, 4, 5, 6])
}

fn begin(security: &mut Security) {
    assert!(!security.send(|packet| {
        assert_eq!(packet, [0x11, 4, 2, 0x23, 1]);
        false
    }));
    assert_eq!(sent(security), [0x11, 4, 2, 0x23, 1]);
    status(security, 0x11);
}

fn new_pairing(security: &mut Security, requirements: u8) {
    begin(security);
    assert_eq!(event(security, &[0x17, 6, 1, 2, 3, 4, 5, 6]), None);
    assert_eq!(sent(security), [0x0c, 4, 6, 1, 2, 3, 4, 5, 6]);
    assert_eq!(reply(security, 0x0c), None);
    assert_eq!(event(security, &[0x31, 6, 1, 2, 3, 4, 5, 6]), None);
    assert_eq!(sent(security), [0x2b, 4, 9, 1, 2, 3, 4, 5, 6, 3, 0, 4]);
    assert_eq!(event(security, &[0x32, 9, 1, 2, 3, 4, 5, 6, 3, 0, requirements]), None);
    assert_eq!(reply(security, 0x2b), None);
    assert_eq!(event(security, &[0x33, 10, 1, 2, 3, 4, 5, 6, 10, 0, 0, 0]), None);
}

fn paired_key(security: &mut Security, kind: u8) -> Option<Event> {
    let mut packet = [0; 25];
    packet[..8].copy_from_slice(&[0x18, 23, 1, 2, 3, 4, 5, 6]);
    packet[8..24].copy_from_slice(&KEY);
    packet[24] = kind;
    event(security, &packet)
}

fn authenticate_with_bond(security: &mut Security) {
    begin(security);
    assert_eq!(event(security, &[0x17, 6, 99, 2, 3, 4, 5, 6]), None);
    assert!(!security.send(|_| panic!("unrelated address")));
    assert_eq!(event(security, &[0x17, 6, 1, 2, 3, 4, 5, 6]), None);
    let packet = sent(security);
    assert_eq!(packet[..9], [0x0b, 4, 22, 1, 2, 3, 4, 5, 6]);
    assert!(packet[9..] == KEY);
    // Some controllers produce Authentication Complete before the link-key
    // reply's Command Complete. Encryption still needs a command credit.
    assert_eq!(event(security, &[6, 3, 0, 0x23, 1]), None);
    assert!(!security.send(|_| panic!("waiting for link-key reply acknowledgment")));
    assert_eq!(reply(security, 0x0b), None);
    assert_eq!(sent(security), [0x13, 4, 3, 0x23, 1, 1]);
    status(security, 0x13);
}

#[test]
fn gates_profiles_and_new_bond_on_encryption_and_verified_key_size() {
    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 0);
    new_pairing(&mut security, 4);
    assert_eq!(sent(&mut security), [0x2c, 4, 6, 1, 2, 3, 4, 5, 6]);
    assert_eq!(reply(&mut security, 0x2c), None);
    assert_eq!(event(&mut security, &[0x36, 7, 0, 1, 2, 3, 4, 5, 6]), None);
    assert_eq!(paired_key(&mut security, 4), None);
    assert!(security.take_new_key().is_none());
    assert_eq!(event(&mut security, &[6, 3, 0, 0x23, 1]), None);
    assert_eq!(sent(&mut security), [0x13, 4, 3, 0x23, 1, 1]);
    status(&mut security, 0x13);
    assert_eq!(event(&mut security, &[8, 4, 0, 0x24, 1, 1]), None);
    assert!(!security.is_ready());
    assert_eq!(event(&mut security, &[8, 4, 0, 0x23, 1, 1]), None);
    assert_eq!(sent(&mut security), [8, 0x14, 2, 0x23, 1]);
    assert_eq!(security.receive(&[0x0e, 7, 1, 8, 0x14, 0, 0x24, 1, 16]), Err(Error::MalformedEvent));
    assert!(security.take_new_key().is_none());
    assert_eq!(event(&mut security, &[0x0e, 7, 1, 8, 0x14, 0, 0x23, 1, 16]), Some(Event::Ready));
    let key = security.take_new_key().unwrap();
    assert!(key.bytes() == &KEY);
    assert_eq!(key.kind(), 4);
    assert!(security.take_new_key().is_none());

    assert_eq!(event(&mut security, &[0x17, 6, 1, 2, 3, 4, 5, 6]), None);
    assert!(sent(&mut security)[9..] == KEY);
    assert_eq!(reply(&mut security, 0x0b), None);
    assert_eq!(event(&mut security, &[8, 4, 0, 0x23, 1, 0]), Some(Event::Failed(Failure::Encryption)));
    assert!(!security.is_ready());
}

#[test]
fn reconnects_with_stored_key_and_checks_v2_encryption_mode() {
    let key = LinkKey::new(KEY, 7).unwrap();
    let mut security = Security::new(HANDLE, PEER, Some(key), Pairing::BondedOnly, 0);
    authenticate_with_bond(&mut security);
    assert_eq!(event(&mut security, &[0x59, 5, 0, 0x23, 1, 2, 16]), Some(Event::Ready));
    assert!(security.take_new_key().is_none());
    assert_eq!(event(&mut security, &[0x30, 3, 0x06, 0x23, 1]), Some(Event::Failed(Failure::Controller(6))));

    for (mode, size) in [(1, 6), (2, 15)] {
        let mut security = Security::new(HANDLE, PEER, Some(key), Pairing::BondedOnly, 0);
        authenticate_with_bond(&mut security);
        assert_eq!(
            event(&mut security, &[0x59, 5, 0, 0x23, 1, mode, size]),
            Some(Event::Failed(Failure::KeySize(size)))
        );
        assert!(security.take_new_key().is_none());
    }
}

#[test]
fn denies_automatic_replacement_and_mitm_requests() {
    for (key, pairing) in [(LinkKey::new(KEY, 4), Pairing::AllowNewJustWorks), (None, Pairing::BondedOnly)] {
        let mut security = Security::new(HANDLE, PEER, key, pairing, 0);
        begin(&mut security);
        assert_eq!(event(&mut security, &[0x31, 6, 1, 2, 3, 4, 5, 6]), None);
        assert_eq!(sent(&mut security), [0x34, 4, 7, 1, 2, 3, 4, 5, 6, 0x18]);
        assert_eq!(reply(&mut security, 0x34), Some(Event::Failed(Failure::PairingDenied)));
    }

    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 0);
    new_pairing(&mut security, 5);
    assert_eq!(sent(&mut security), [0x2d, 4, 6, 1, 2, 3, 4, 5, 6]);
    assert_eq!(reply(&mut security, 0x2d), Some(Event::Failed(Failure::PairingDenied)));
}

#[test]
fn rejects_legacy_debug_and_unconfirmed_keys() {
    assert!(LinkKey::new(KEY, 0).is_none());
    assert!(LinkKey::new(KEY, 3).is_none());
    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 0);
    begin(&mut security);
    assert_eq!(event(&mut security, &[0x16, 6, 1, 2, 3, 4, 5, 6]), None);
    assert_eq!(sent(&mut security), [0x0e, 4, 6, 1, 2, 3, 4, 5, 6]);
    assert_eq!(reply(&mut security, 0x0e), Some(Event::Failed(Failure::PairingDenied)));

    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 0);
    begin(&mut security);
    assert_eq!(paired_key(&mut security, 4), Some(Event::Failed(Failure::PairingDenied)));

    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 0);
    new_pairing(&mut security, 4);
    sent(&mut security);
    assert_eq!(reply(&mut security, 0x2c), None);
    assert_eq!(paired_key(&mut security, 3), Some(Event::Failed(Failure::UnsupportedKey)));
}

#[test]
fn fails_on_timeout_or_authentication_without_key_material() {
    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 10);
    begin(&mut security);
    assert_eq!(security.expire(8_009), None);
    assert_eq!(security.expire(8_010), Some(Event::Failed(Failure::Timeout)));
    assert_eq!(security.expire(8_011), None);
    assert!(!security.send(|_| panic!("expired session")));
    assert_eq!(event(&mut security, &[6, 3, 0, 0x23, 1]), None);

    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 0);
    begin(&mut security);
    assert_eq!(event(&mut security, &[6, 3, 0, 0x23, 1]), Some(Event::Failed(Failure::MissingKey)));
}

#[test]
fn pairing_uses_the_same_controller_command_window_as_gap() {
    let mut gap = Gap::<u8>::new(0xcc18, 1);
    let mut security = Security::new(HANDLE, PEER, None, Pairing::AllowNewJustWorks, 0);
    assert!(gap.send(0, |_| true));
    assert!(!security.send(|packet| gap.send_command(0, packet, |_| panic!("read buffer size in flight"))));
    gap.receive(&[0x0e, 11, 1, 5, 16, 0, 64, 0, 0, 2, 0, 0, 0], 0, |_| panic!()).unwrap();
    assert!(security.send(|packet| gap.send_command(0, packet, |_| true)));
    gap.inquiry(1, 0).unwrap();
    assert!(!gap.send(0, |_| panic!("authentication command in flight")));
    let ack = [0x0f, 4, 0, 1, 0x11, 4];
    gap.receive(&ack, 0, |_| panic!()).unwrap();
    assert_eq!(event(&mut security, &ack), None);
    assert!(gap.send(0, |packet| packet[..2] == [1, 4]));
}
