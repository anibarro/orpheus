use ats2851_prototype::classic::hci::{
    AclLink, Buffers, Error, Event, Handle, MAX_L2CAP_PAYLOAD, READ_BUFFER_SIZE, Sdu, Traffic,
};

const CID: u16 = 0x0040;
const HANDLE: Handle = Handle::new(0x0123).unwrap();

fn link(packet_size: u16, credits: u16) -> AclLink {
    let mut link = AclLink::new(Buffers::new(packet_size, credits).unwrap());
    link.attach(HANDLE).unwrap();
    link
}

fn next(link: &mut AclLink) -> Option<Vec<u8>> {
    let mut result = None;
    let sent = link.send_next(&mut [0; 32], &mut |packet| {
        result = Some(packet.to_vec());
        true
    });
    assert_eq!(sent, Ok(result.is_some()));
    result
}

#[test]
fn reads_controller_buffer_limits() {
    assert_eq!(READ_BUFFER_SIZE, [0x05, 0x10, 0]);
    let mut event = [0x0e, 11, 1, 0x05, 0x10, 0, 0x34, 0x12, 0, 0x78, 0x56, 0, 0];
    assert_eq!(Buffers::from_read_buffer_size(&event), Buffers::new(0x1234, 0x5678));
    assert_eq!(Buffers::from_read_buffer_size(&event[..12]), None);
    event[5] = 1;
    assert_eq!(Buffers::from_read_buffer_size(&event), None);
    assert_eq!(Buffers::new(0, 1), None);
    assert_eq!(Buffers::new(1, 0), None);
    assert!(Handle::new(0x0eff).is_some());
    assert_eq!(Handle::new(0x0f00), None);
}

#[test]
fn queues_control_first_and_preserves_credit_on_send_rejection() {
    let mut link = link(8, 2);
    link.enqueue(Traffic::Media, CID, b"audio").unwrap();
    link.enqueue(Traffic::Control, CID, b"sig").unwrap();
    assert_eq!(link.enqueue(Traffic::Control, CID, b"extra"), Err(Error::Busy));
    assert_eq!(link.send_next(&mut [0; 4], &mut |_| panic!()), Err(Error::OutputTooSmall));
    let expected = [0x23, 0x01, 7, 0, 3, 0, 0x40, 0, b's', b'i', b'g'];
    assert_eq!(
        link.send_next(&mut [0; 12], &mut |packet| {
            assert_eq!(packet, expected);
            false
        }),
        Ok(false)
    );
    assert_eq!(link.available_credits(), 2);
    assert_eq!(next(&mut link).unwrap(), expected);
    assert_eq!(link.available_credits(), 1);
    assert_eq!(next(&mut link), None);

    // Two handle/count pairs, one for a connection outside this link.
    assert_eq!(link.event(&[0x13, 9, 2, 1, 0, 8, 0, 0x23, 1, 1, 0]), Ok(Event::Completed(1)));
    assert_eq!(next(&mut link).unwrap(), [0x23, 0x21, 8, 0, 5, 0, 0x40, 0, b'a', b'u', b'd', b'i']);
    assert!(!link.discard_media()); // The first fragment reserved the sequence.
    link.enqueue(Traffic::Control, CID, b"x").unwrap();
    assert_eq!(next(&mut link).unwrap(), [0x23, 0x11, 1, 0, b'o']);
    assert_eq!(next(&mut link), None);
    assert_eq!(link.event(&[0x13, 5, 1, 0x23, 1, 2, 0]), Ok(Event::Completed(2)));
    assert_eq!(next(&mut link).unwrap(), [0x23, 1, 5, 0, 1, 0, 0x40, 0, b'x']);
    link.enqueue(Traffic::Media, CID, b"old").unwrap();
    assert!(link.discard_media());
    assert!(!link.discard_media());
    assert_eq!(link.event(&[0x13, 5, 1, 0x23, 1, 1, 0]), Ok(Event::Completed(1)));
    assert_eq!(next(&mut link), None);
}

#[test]
fn malformed_events_leave_credits_unchanged() {
    let mut link = link(27, 1);
    link.enqueue(Traffic::Media, CID, b"audio").unwrap();
    assert!(next(&mut link).is_some());
    assert_eq!(link.event(&[0x13, 5, 2, 0x23, 1, 1, 0]), Err(Error::MalformedPacket));
    assert_eq!(link.event(&[0x13, 9, 2, 0x23, 1, 1, 0, 0x23, 1, 0, 0]), Err(Error::InvalidCredits));
    assert_eq!(link.event(&[0x13, 5, 1, 0x23, 1, 2, 0]), Err(Error::InvalidCredits));
    assert_eq!(link.available_credits(), 0);
    assert_eq!(link.event(&[0x13, 5, 1, 0x23, 1, 1, 0]), Ok(Event::Completed(1)));
    assert_eq!(link.available_credits(), 1);
}

#[test]
fn reassembles_basic_pdu_and_ignores_other_handles() {
    let mut link = link(27, 1);
    assert_eq!(link.receive(&[0x23, 0x21, 0, 0]), Ok(None));
    assert_eq!(link.receive(&[0x23, 0x11, 2, 0, 4, 0]), Ok(None));
    assert_eq!(link.receive(&[0x24, 0x21, 9, 0]), Ok(None));
    assert_eq!(link.receive(&[0x23, 0x11, 4, 0, 0x40, 0, b'a', b'b']), Ok(None));
    assert_eq!(link.receive(&[0x23, 0x11, 2, 0, b'c', b'd']), Ok(Some(Sdu { cid: CID, bytes: b"abcd" })));
    assert_eq!(link.receive(&[0x23, 0x11, 1, 0, b'e']), Err(Error::UnexpectedFragment));
    assert_eq!(link.receive(&[0x23, 0x21, 4, 0, 0, 0, 0x40, 0]), Ok(Some(Sdu { cid: CID, bytes: b"" })));
}

#[test]
fn rejects_corrupt_pdus_and_recovers_on_a_new_start() {
    let mut link = link(27, 1);
    assert_eq!(link.receive(&[0x23, 0x21, 5, 0, 2, 0, 0x40, 0, b'a']), Ok(None));
    assert_eq!(link.receive(&[0x23, 0x11, 2, 0, b'b']), Err(Error::MalformedPacket));
    assert_eq!(link.receive(&[0x23, 0x11, 1, 0, b'b']), Err(Error::UnexpectedFragment));
    assert_eq!(link.receive(&[0x23, 0x21, 4, 0, 0xa1, 2, 0x40, 0]), Err(Error::TooLong));
    assert_eq!(link.receive(&[0x23, 0x21, 5, 0, 0, 0, 0x40, 0, b'a']), Err(Error::MalformedPacket));
    assert_eq!(link.receive(&[0x23, 0x21, 4, 0, 0, 0, 0, 0]), Err(Error::InvalidCid));
    assert_eq!(link.receive(&[0x23, 0x61, 0, 0]), Err(Error::MalformedPacket));
    assert_eq!(link.receive(&[0x23, 0x21, 4, 0, 1, 0, 0x40, 0]), Ok(None));
    assert_eq!(
        link.receive(&[0x23, 0x21, 5, 0, 1, 0, 0x40, 0, b'n']),
        Ok(Some(Sdu { cid: CID, bytes: b"n" }))
    );
    assert_eq!(link.enqueue(Traffic::Control, CID, &[0; MAX_L2CAP_PAYLOAD + 1]), Err(Error::TooLong));
    assert_eq!(link.enqueue(Traffic::Control, 0, b"bad"), Err(Error::InvalidCid));
}

#[test]
fn disconnect_clears_the_link_and_recovers_outstanding_credits() {
    let mut link = link(8, 1);
    let replacement = Handle::new(0x0124).unwrap();
    link.enqueue(Traffic::Media, CID, b"fragmented").unwrap();
    assert!(next(&mut link).is_some());
    link.enqueue(Traffic::Control, CID, b"pending").unwrap();
    assert_eq!(link.receive(&[0x23, 0x21, 4, 0, 1, 0, 0x40, 0]), Ok(None));
    assert_eq!(link.attach(replacement), Err(Error::Busy));
    assert_eq!(link.event(&[5, 4, 0, 0x24, 1, 0x13]), Ok(Event::Other));
    assert_eq!(link.event(&[5, 4, 1, 0x23, 1, 0x13]), Ok(Event::Other));
    assert_eq!(link.available_credits(), 0);
    assert_eq!(
        link.event(&[5, 4, 0, 0x23, 1, 0x13]),
        Ok(Event::Disconnected { handle: HANDLE, reason: 0x13 })
    );
    assert_eq!(link.available_credits(), 1);
    assert_eq!(link.enqueue(Traffic::Control, CID, b"pending"), Err(Error::NoLink));
    link.attach(replacement).unwrap();
    assert_eq!(next(&mut link), None);
    assert_eq!(link.receive(&[0x24, 0x11, 1, 0, b'a']), Err(Error::UnexpectedFragment));
    assert_eq!(link.event(&[0x13, 5, 1, 0x23, 1, 1, 0]), Ok(Event::Other));
}
