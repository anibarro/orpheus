use ats2851_prototype::classic::hci::Sdu;
use ats2851_prototype::classic::l2cap::{Channels, Closed, DEFAULT_MTU, Error, Event, SIGNAL_CID, Service};

fn signal(link: &mut Channels, now: u64) -> Option<Vec<u8>> {
    let mut packet = None;
    let sent = link.send_signaling(now, |sdu| {
        assert_eq!(sdu.cid, SIGNAL_CID);
        packet = Some(sdu.bytes.to_vec());
        true
    });
    assert_eq!(sent, packet.is_some());
    packet
}

fn receive(link: &mut Channels, mut bytes: &[u8], now: u64) -> Option<Event<'static>> {
    let event = link.receive_signaling(&mut bytes, now).unwrap();
    assert!(bytes.is_empty());
    event
}

fn finish(left: &mut Channels, right: &mut Channels) -> (Event<'static>, Event<'static>) {
    let mut left_event = None;
    let mut right_event = None;
    for _ in 0..8 {
        if let Some(packet) = signal(left, 0)
            && let Some(event) = receive(right, &packet, 0)
        {
            assert_eq!(right_event.replace(event), None);
        }
        if let Some(packet) = signal(right, 0)
            && let Some(event) = receive(left, &packet, 0)
        {
            assert_eq!(left_event.replace(event), None);
        }
    }
    (left_event.unwrap(), right_event.unwrap())
}

#[test]
fn connects_signaling_and_media_on_shared_psm_and_routes_asymmetric_mtus() {
    let mut left = Channels::new();
    let mut right = Channels::new();
    use Service::{AvdtpMedia, AvdtpSignaling};
    left.open(AvdtpSignaling, 100, 0).unwrap();
    right.listen(AvdtpSignaling, 200).unwrap();
    assert_eq!(left.outbound(AvdtpSignaling, b"premature"), Err(Error::NotOpen));

    assert_eq!(
        finish(&mut left, &mut right),
        (
            Event::Opened { service: AvdtpSignaling, peer_mtu: 200 },
            Event::Opened { service: AvdtpSignaling, peer_mtu: 100 }
        )
    );
    // The peer opens the second AVDTP channel after the media listener is armed.
    right.open(AvdtpMedia, DEFAULT_MTU, 0).unwrap();
    left.listen(AvdtpMedia, 300).unwrap();
    assert_eq!(
        finish(&mut left, &mut right),
        (
            Event::Opened { service: AvdtpMedia, peer_mtu: DEFAULT_MTU },
            Event::Opened { service: AvdtpMedia, peer_mtu: 300 }
        )
    );
    let command = left.outbound(AvdtpSignaling, &[0; 200]).unwrap();
    let music = left.outbound(AvdtpMedia, b"media").unwrap();
    assert_ne!(command.cid, music.cid);
    assert_eq!(right.inbound(command), Ok(Some(Event::Data { service: AvdtpSignaling, bytes: &[0; 200] })));
    assert_eq!(right.inbound(music), Ok(Some(Event::Data { service: AvdtpMedia, bytes: b"media" })));
    assert_eq!(left.outbound(AvdtpSignaling, &[0; 201]), Err(Error::TooLong));
    assert_eq!(right.inbound(Sdu { cid: command.cid, bytes: &[0; 201] }), Err(Error::TooLong));

    right.close(AvdtpMedia, 0).unwrap();
    assert_eq!(right.outbound(AvdtpMedia, b"closed"), Err(Error::NotOpen));
    assert_eq!(
        finish(&mut left, &mut right),
        (
            Event::Closed { service: AvdtpMedia, reason: Closed::Peer },
            Event::Closed { service: AvdtpMedia, reason: Closed::Local }
        )
    );
    assert_eq!(right.inbound(music), Ok(None));
    assert!(right.inbound(command).unwrap().is_some());
}

#[test]
fn retains_unsent_commands_and_walks_batched_signaling() {
    let mut link = Channels::new();
    link.open(Service::Sdp, DEFAULT_MTU, 0).unwrap();
    assert!(!link.send_signaling(0, |sdu| {
        assert_eq!(sdu.bytes, [2, 1, 4, 0, 1, 0, 0x40, 0]);
        false
    }));
    assert_eq!(signal(&mut link, 0).unwrap(), [2, 1, 4, 0, 1, 0, 0x40, 0]);

    let mut commands = &[8, 7, 2, 0, 0xab, 0xcd, 0x0a, 8, 2, 0, 3, 0][..];
    assert_eq!(link.receive_signaling(&mut commands, 0), Ok(None));
    let second = commands;
    assert_eq!(link.receive_signaling(&mut commands, 0), Err(Error::Busy));
    assert_eq!(commands, second);
    assert!(!link.send_signaling(0, |_| false));
    assert_eq!(signal(&mut link, 0).unwrap(), [9, 7, 2, 0, 0xab, 0xcd]);
    assert_eq!(link.receive_signaling(&mut commands, 0), Ok(None));
    assert!(commands.is_empty());
    assert_eq!(signal(&mut link, 0).unwrap(), [0x0b, 8, 12, 0, 3, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);

    let mut bad = &[8, 7, 5, 0, 0xab, 0xcd][..];
    assert_eq!(link.receive_signaling(&mut bad, 0), Err(Error::Malformed));
    assert!(bad.is_empty());
    assert_eq!(signal(&mut link, 0), None);
}

#[test]
fn waits_for_both_configurations_and_rejects_stale_or_unusable_options() {
    let mut link = Channels::new();
    let service = Service::Avctp;
    link.open(service, 160, 0).unwrap();
    assert_eq!(signal(&mut link, 0).unwrap(), [2, 1, 4, 0, 0x17, 0, 0x40, 0]);
    // Incorrect SCID cannot open a channel even when the identifier matches.
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0x70, 0, 0x41, 0, 0, 0, 0, 0], 0), None);
    assert_eq!(signal(&mut link, 0), None);
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0x70, 0, 0x40, 0, 0, 0, 0, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [4, 2, 8, 0, 0x70, 0, 0, 0, 1, 2, 160, 0]);
    assert_eq!(receive(&mut link, &[5, 2, 6, 0, 0x40, 0, 1, 0, 0, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [4, 3, 4, 0, 0x70, 0, 0, 0]);
    assert_eq!(receive(&mut link, &[5, 3, 6, 0, 0x40, 0, 0, 0, 0, 0], 0), None);

    // A mandatory unknown option in a continuation fails the transaction.
    assert_eq!(receive(&mut link, &[4, 4, 7, 0, 0x40, 0, 1, 0, 0x21, 1, 0xff], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [5, 4, 9, 0, 0x70, 0, 1, 0, 3, 0, 0x21, 1, 0xff]);
    assert_eq!(receive(&mut link, &[4, 5, 4, 0, 0x40, 0, 0, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap()[..10], [5, 5, 10, 0, 0x70, 0, 0, 0, 0, 0]);
    assert_eq!(link.outbound(service, b"still configuring"), Err(Error::NotOpen));

    assert_eq!(receive(&mut link, &[4, 6, 8, 0, 0x40, 0, 0, 0, 1, 2, 47, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [5, 6, 10, 0, 0x70, 0, 0, 0, 1, 0, 1, 2, 48, 0]);
    assert_eq!(receive(&mut link, &[4, 7, 8, 0, 0x40, 0, 1, 0, 1, 2, 193, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [5, 7, 6, 0, 0x70, 0, 1, 0, 0, 0]);
    assert_eq!(
        receive(&mut link, &[4, 8, 7, 0, 0x40, 0, 0, 0, 0xa1, 1, 0xff], 0),
        Some(Event::Opened { service, peer_mtu: 193 })
    );
    assert_eq!(signal(&mut link, 0).unwrap(), [5, 8, 10, 0, 0x70, 0, 0, 0, 0, 0, 1, 2, 193, 0]);

    // The two CIDs are distinct and the peer's rejected disconnect cannot close the channel.
    assert_eq!(receive(&mut link, &[6, 9, 4, 0, 0x40, 0, 0x71, 0], 0), None);
    assert_eq!(signal(&mut link, 0), None);
    assert_eq!(link.outbound(service, b"data").unwrap().cid, 0x70);
}

/// 2026-11-30. A failure in a continued Configuration Response triggered
/// Disconnect before the requester had collected the rest of the responses.
#[test]
fn regress_config_failure_waits_for_the_last_continued_response() {
    let mut link = Channels::new();
    let service = Service::Avctp;
    link.open(service, 160, 0).unwrap();
    assert_eq!(signal(&mut link, 0).unwrap(), [2, 1, 4, 0, 0x17, 0, 0x40, 0]);
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0x70, 0, 0x40, 0, 0, 0, 0, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [4, 2, 8, 0, 0x70, 0, 0, 0, 1, 2, 160, 0]);

    // The peer may finish its direction even though our options were refused.
    assert_eq!(receive(&mut link, &[4, 8, 4, 0, 0x40, 0, 0, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap()[..10], [5, 8, 10, 0, 0x70, 0, 0, 0, 0, 0]);
    assert_eq!(receive(&mut link, &[5, 2, 6, 0, 0x40, 0, 1, 0, 2, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [4, 3, 4, 0, 0x70, 0, 0, 0]);
    assert_eq!(receive(&mut link, &[5, 3, 6, 0, 0x40, 0, 0, 0, 0, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [6, 4, 4, 0, 0x70, 0, 0x40, 0]);
    assert_eq!(
        receive(&mut link, &[7, 4, 4, 0, 0x70, 0, 0x40, 0], 0),
        Some(Event::Closed { service, reason: Closed::Configuration })
    );
}

/// 2026-11-30. Continued Configuration Responses could renew setup
/// indefinitely. A pending response could also extend it beyond 120 seconds.
#[test]
fn regress_config_setup_has_an_absolute_timeout() {
    let service = Service::Avctp;
    let start = u64::from(u32::MAX) - 60_000;
    let limit = start + 120_000;
    for pending in [false, true] {
        let mut link = Channels::new();
        link.open(service, DEFAULT_MTU, start - 100).unwrap();
        assert_eq!(signal(&mut link, start - 100).unwrap()[..2], [2, 1]);
        assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0x70, 0, 0x40, 0, 0, 0, 0, 0], start), None);
        assert_eq!(receive(&mut link, &[4, 90, 4, 0, 0x40, 0, 0, 0], start), None);
        assert_eq!(signal(&mut link, start).unwrap()[..2], [5, 90]);

        for step in 0..30 {
            let now = start + step * 4_000;
            assert_eq!(link.expire(now), None);
            let request = signal(&mut link, now).unwrap();
            let result = if pending && step == 29 { 4 } else { 0 };
            let more = u8::from(result == 0);
            let response = [5, request[1], 6, 0, 0x40, 0, more, 0, result, 0];
            assert_eq!(request[0], 4);
            assert_eq!(receive(&mut link, &response, now + 1), None);
        }

        assert_eq!(link.expire(limit - 1), None);
        if !pending {
            let request = signal(&mut link, limit - 1).unwrap();
            assert_eq!(request[0], 4);
            // A final response at the deadline must not open the channel,
            // even if it is delivered before the caller services the timer.
            assert_eq!(receive(&mut link, &[5, request[1], 6, 0, 0x40, 0, 0, 0, 0, 0], limit), None);
        }
        assert_eq!(receive(&mut link, &[4, 91, 4, 0, 0x40, 0, 0, 0], limit), None);
        assert_eq!(signal(&mut link, limit), None);
        assert_eq!(link.expire(limit), Some(Event::Closed { service, reason: Closed::TimedOut }));
    }
}

#[test]
fn handles_refusal_pending_timeout_and_reopening() {
    let mut link = Channels::new();
    let service = Service::Sdp;
    link.open(service, DEFAULT_MTU, 0).unwrap();
    assert!(signal(&mut link, 0).is_some());
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0, 0, 0, 0, 1, 0, 1, 0], 100), None);
    assert_eq!(link.expire(2_000), None);
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0, 0, 0, 0, 1, 0, 2, 0], 29_000), None);
    assert_eq!(link.expire(60_100), Some(Event::Closed { service, reason: Closed::TimedOut }));
    link.open(service, DEFAULT_MTU, 61_000).unwrap();
    assert_eq!(signal(&mut link, 61_000).unwrap(), [2, 2, 4, 0, 1, 0, 0x41, 0]);
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0x70, 0, 0x40, 0, 0, 0, 0, 0], 61_001), None);
    assert_eq!(
        receive(&mut link, &[3, 2, 8, 0, 0, 0, 0, 0, 3, 0, 0, 0], 61_001),
        Some(Event::Closed { service, reason: Closed::Refused(3) })
    );
    assert_eq!(link.outbound(service, b"data"), Err(Error::NotOpen));
}

/// 2026-11-30. Checking the source CID on a pending or refused Connection
/// Response could ignore a reply to the outstanding request.
#[test]
fn regress_non_success_connection_response_ignores_cids() {
    let service = Service::Sdp;
    let mut link = Channels::new();
    link.open(service, DEFAULT_MTU, 0).unwrap();
    assert_eq!(signal(&mut link, 0).unwrap(), [2, 1, 4, 0, 1, 0, 0x40, 0]);
    assert_eq!(receive(&mut link, &[3, 2, 8, 0, 0, 0, 0x40, 0, 2, 0, 0, 0], 10), None);
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0xff, 0xff, 0x41, 0, 1, 0, 1, 0], 100), None);
    assert_eq!(link.expire(2_000), None);
    assert_eq!(
        receive(&mut link, &[3, 1, 8, 0, 0xff, 0xff, 0x41, 0, 3, 0, 0, 0], 2_010),
        Some(Event::Closed { service, reason: Closed::Refused(3) })
    );
}

/// 2026-11-30. A Configuration Request with an allocated local CID got no
/// Invalid CID reply while the outgoing connection was still pending.
#[test]
fn regress_configure_request_before_connect_success() {
    let mut link = Channels::new();
    let service = Service::Sdp;
    link.open(service, DEFAULT_MTU, 0).unwrap();
    let configure = [4, 9, 4, 0, 0x40, 0, 0, 0];
    let invalid_cid = [1, 9, 6, 0, 2, 0, 0x40, 0, 0, 0];

    assert_eq!(receive(&mut link, &configure, 1), None);
    assert_eq!(signal(&mut link, 1).unwrap(), invalid_cid);
    assert_eq!(signal(&mut link, 2).unwrap(), [2, 1, 4, 0, 1, 0, 0x40, 0]);
    assert_eq!(receive(&mut link, &configure, 3), None);
    assert_eq!(signal(&mut link, 3).unwrap(), invalid_cid);
    assert_eq!(receive(&mut link, &[3, 1, 8, 0, 0x70, 0, 0x40, 0, 0, 0, 0, 0], 4), None);
    assert_eq!(signal(&mut link, 4).unwrap(), [4, 2, 4, 0, 0x70, 0, 0, 0]);
    assert_eq!(receive(&mut link, &configure, 5), None);
    assert_eq!(signal(&mut link, 5).unwrap()[..10], [5, 9, 10, 0, 0x70, 0, 0, 0, 0, 0]);
    assert_eq!(
        receive(&mut link, &[5, 2, 6, 0, 0x40, 0, 0, 0, 0, 0], 6),
        Some(Event::Opened { service, peer_mtu: DEFAULT_MTU })
    );
}

#[test]
fn accepts_duplicate_connect_with_same_cid_and_clears_listeners_on_reset() {
    let mut link = Channels::new();
    link.listen(Service::AvdtpMedia, DEFAULT_MTU).unwrap();
    let request = [2, 1, 4, 0, 0x19, 0, 0x77, 0];
    let accepted = [3, 1, 8, 0, 0x40, 0, 0x77, 0, 0, 0, 0, 0];
    assert_eq!(receive(&mut link, &request, 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), accepted);
    assert_eq!(receive(&mut link, &request, 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), accepted);
    assert_eq!(receive(&mut link, &[2, 2, 4, 0, 0x19, 0, 0x77, 0], 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [3, 2, 8, 0, 0, 0, 0x77, 0, 7, 0, 0, 0]);

    link.listen(Service::AvdtpSignaling, DEFAULT_MTU).unwrap();
    link.reset();
    assert_eq!(signal(&mut link, 0), None);
    assert_eq!(receive(&mut link, &request, 0), None);
    assert_eq!(signal(&mut link, 0).unwrap(), [3, 1, 8, 0, 0, 0, 0x77, 0, 2, 0, 0, 0]);
}

/// 2026-11-30. Crossed AVRCP requests were refused at both ends and
/// left the ACL link with audio but no way to establish control.
#[test]
fn regress_crossed_control_connections_wait_and_reopen_one_channel() {
    let service = Service::Avctp;
    let mut left = Channels::new();
    let mut right = Channels::new();
    left.seed_control_retry(2);
    right.seed_control_retry(1);
    left.open(service, 128, 0).unwrap();
    right.open(service, 256, 0).unwrap();
    let left_request = signal(&mut left, 0).unwrap();
    let right_request = signal(&mut right, 0).unwrap();
    assert_eq!(receive(&mut left, &right_request, 0), None);
    assert_eq!(receive(&mut right, &left_request, 0), None);
    let left_reply = signal(&mut left, 0).unwrap();
    let right_reply = signal(&mut right, 0).unwrap();
    assert_eq!(left_reply[8..10], [4, 0]);
    assert_eq!(right_reply[8..10], [4, 0]);
    assert_eq!(receive(&mut left, &right_reply, 0), None);
    assert_eq!(receive(&mut right, &left_reply, 0), None);
    for side in [&mut left, &mut right] {
        assert_eq!(side.expire(99), None);
        assert_eq!(signal(side, 99), None);
    }

    let (now, retry) = (100..=1_000)
        .find_map(|now| {
            assert_eq!(left.expire(now), None);
            assert_eq!(right.expire(now), None);
            assert_eq!(signal(&mut right, now), None);
            signal(&mut left, now).map(|retry| (now, retry))
        })
        .expect("a crossed open should retry within one second");
    assert_eq!(retry[0], 2);
    assert_ne!(retry[1], left_request[1]);
    assert_ne!(retry[6..], left_request[6..]);
    assert_eq!(receive(&mut right, &retry, now), None);
    for _ in 0..8 {
        if let Some(packet) = signal(&mut right, now) {
            receive(&mut left, &packet, now);
        }
        if let Some(packet) = signal(&mut left, now) {
            receive(&mut right, &packet, now);
        }
    }
    assert_eq!(left.peer_mtu(service), Some(256));
    assert_eq!(right.peer_mtu(service), Some(128));
    assert_eq!(signal(&mut left, now + 1_000), None);
    assert_eq!(signal(&mut right, now + 1_000), None);
}

/// 2026-11-30. A crossed request can arrive on either side of a successful
/// outgoing Connect Response. That candidate must close before accepting a retry.
#[test]
fn regress_avrcp_collision_unwinds_a_successful_outgoing_connect() {
    for outgoing_accepted_first in [false, true] {
        let mut link = Channels::new();
        let service = Service::Avctp;
        link.open(service, 128, 0).unwrap();
        let outgoing = signal(&mut link, 0).unwrap();
        let accepted = [3, outgoing[1], 8, 0, 0x70, 0, 0x40, 0, 0, 0, 0, 0];
        if outgoing_accepted_first {
            assert_eq!(receive(&mut link, &accepted, 0), None);
        }
        assert_eq!(receive(&mut link, &[2, 10, 4, 0, 0x17, 0, 0x71, 0], 0), None);
        assert_eq!(signal(&mut link, 0).unwrap(), [3, 10, 8, 0, 0, 0, 0x71, 0, 4, 0, 0, 0]);
        if !outgoing_accepted_first {
            assert_eq!(receive(&mut link, &accepted, 0), None);
        }
        let disconnect = signal(&mut link, 0).unwrap();
        assert_eq!(disconnect[0], 6);
        assert_eq!(disconnect[4..], [0x70, 0, 0x40, 0]);
        assert_eq!(link.peer_mtu(service), None);
        let ack = [7, disconnect[1], 4, 0, 0x70, 0, 0x40, 0];
        assert_eq!(receive(&mut link, &ack, 50), None);
        assert_eq!(signal(&mut link, 100), None);
        assert_eq!(receive(&mut link, &[2, 11, 4, 0, 0x17, 0, 0x72, 0], 100), None);
        assert_eq!(signal(&mut link, 100).unwrap(), [3, 11, 8, 0, 0x41, 0, 0x72, 0, 0, 0, 0, 0]);
    }
}
