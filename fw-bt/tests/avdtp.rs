use ats2851_prototype::avdtp::{Control, Endpoint, Event, Fault, Seid, Source, State, Step};

fn player() -> Source {
    Source::new(Endpoint {
        seid: Seid::new(1).unwrap(),
        sample_rate: 44_100,
        channels: 2,
        preferred_bitpool: 53,
        media_mtu: 672,
        timeout_ms: 500,
    })
    .unwrap()
}

#[test]
fn initiator_tries_endpoints_and_starts_only_after_media_open() {
    let mut source = player();
    assert_eq!(source.discover(0, true).unwrap().as_bytes(), [0x00, 1]);
    assert_eq!(source.state(), State::Negotiating);

    // Source SEP 1 and a busy sink are skipped. Then try sinks 2 and 3.
    let step = source.receive(&[0x02, 1, 4, 0, 8, 8, 12, 8, 18, 8], 1);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x10, 0x0c, 8]);
    let step = source.receive(&[0x11, 0x0c], 2);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x20, 2, 8]);
    let step = source.receive(&[0x22, 2, 1, 0, 7, 6, 0, 0, 0x11, 0x15, 2, 51], 3);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x30, 2, 12]);

    // A signaled continuation with a foreign label discards the partial message.
    let first = [0x36, 3, 2, 1, 0];
    let middle = [0x3a, 7, 6, 0, 0];
    let end = [0x3e, 0x21, 0x15, 2, 53];
    assert_eq!(source.receive(&first, 4), Step::default());
    assert_eq!(source.receive(&[0x4a, 7, 6, 0, 0], 5), Step::default());
    assert_eq!(source.receive(&end, 6), Step::default());
    assert_eq!(source.receive(&first, 7), Step::default());
    assert_eq!(source.receive(&middle, 8), Step::default());
    let step = source.receive(&end, 9);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x40, 3, 12, 4, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53]);
    let step = source.receive(&[0x42, 3], 10);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x50, 6, 12]);
    assert_eq!(source.receive(&[0x52, 6], 11).event, Some(Event::OpenMedia));
    assert_eq!(source.control(Control::Start, 12), None);
    let Some(Event::MediaReady(config)) = source.media_opened(400, 13) else { panic!("media not ready") };
    assert_eq!(config.parameters().bitpool, 53);

    assert_eq!(source.control(Control::Start, 14).unwrap().as_bytes(), [0x60, 7, 12]);
    assert_eq!(source.receive(&[0x52, 7], 15), Step::default());
    assert_eq!(source.receive(&[0x62, 7], 16).event, Some(Event::Started));
    assert_eq!(source.control(Control::Suspend, 17).unwrap().as_bytes(), [0x70, 9, 12]);
    assert_eq!(source.receive(&[0x72, 9], 18).event, Some(Event::Suspended));
    assert_eq!(source.control(Control::Close, 19).unwrap().as_bytes(), [0x80, 8, 12]);
    // The separate media channel can report its closure ahead of signaling.
    assert_eq!(source.media_closed(), None);
    assert_eq!(source.state(), State::Closing);
    assert_eq!(source.receive(&[0x82, 8], 20).event, Some(Event::Closed));
    assert_eq!(source.state(), State::Idle);
}

#[test]
fn peer_can_configure_and_control_the_local_source() {
    let mut source = player();
    let step = source.receive(&[0xa0, 1], 0);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xa2, 1, 4, 0]);
    let step = source.receive(&[0xb0, 0x0c, 4], 1);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xb2, 0x0c, 1, 0, 7, 6, 0, 0, 0x27, 0xff, 2, 250, 8, 0]);

    let mut configuration = [0xc0, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x23, 0x15, 2, 53];
    let step = source.receive(&configuration, 2);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xc3, 3, 7, 0x18]);
    configuration[10] = 0x21;
    let step = source.receive(&configuration, 3);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xc2, 3]);
    let step = source.receive(&[0xd0, 4, 4], 4);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xd2, 4, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53]);
    let step = source.receive(&[0xe0, 6, 4], 5);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xe2, 6]);
    assert_eq!(step.event, Some(Event::AwaitMedia));

    let Some(Event::MediaReady(config)) = source.media_opened(131, 6) else { panic!("media not ready") };
    assert_eq!(config.parameters().bitpool, 52);
    let step = source.receive(&[0xf0, 7, 4, 8], 7);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xf3, 7, 8, 0x12]);
    assert_eq!(source.state(), State::Open);
    let step = source.receive(&[0x00, 7, 4], 8);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x02, 7]);
    assert_eq!(step.event, Some(Event::Started));
    let step = source.receive(&[0x10, 9, 4], 9);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x12, 9]);
    assert_eq!(step.event, Some(Event::PeerSuspended));
    let step = source.receive(&[0x20, 8, 4], 10);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x22, 8]);
    assert_eq!(step.event, Some(Event::AwaitMediaClose));
    assert_eq!(source.media_closed(), Some(Event::Closed));
}

/// 2026-11-30. Crossed Start or Suspend commands could reject the peer's
/// transition and disconnect when the peer sent the same rejection back.
#[test]
fn regress_crossed_start_and_suspend_apply_one_transition() {
    let mut source = player();
    let configuration = [0x90, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53];
    assert_eq!(source.receive(&configuration, 0).signal.unwrap().as_bytes(), [0x92, 3]);
    assert_eq!(source.receive(&[0xa0, 6, 4], 1).event, Some(Event::AwaitMedia));
    assert!(matches!(source.media_opened(400, 2), Some(Event::MediaReady(_))));

    assert_eq!(source.control(Control::Start, 3).unwrap().as_bytes(), [0x00, 7, 8]);
    let peer_start = source.receive(&[0x00, 7, 4], 4);
    assert_eq!(peer_start.signal.unwrap().as_bytes(), [0x02, 7]);
    assert_eq!(peer_start.event, Some(Event::Started));
    assert_eq!(source.receive(&[0x02, 7], 5), Step::default());
    assert_eq!(source.state(), State::Streaming);

    assert_eq!(source.control(Control::Suspend, 6).unwrap().as_bytes(), [0x10, 9, 8]);
    let invalid = source.receive(&[0xb0, 9, 8], 7);
    assert_eq!(invalid.signal.unwrap().as_bytes(), [0xb3, 9, 8, 0x12]);
    assert_eq!(source.state(), State::Streaming);
    assert_eq!(source.control(Control::Suspend, 7), None);
    let peer_suspend = source.receive(&[0x10, 9, 4], 8);
    assert_eq!(peer_suspend.signal.unwrap().as_bytes(), [0x12, 9]);
    assert_eq!(peer_suspend.event, Some(Event::PeerSuspended));
    assert_eq!(source.receive(&[0x13, 9, 8, 0x31], 9), Step::default());
    assert_eq!(source.poll(600), None);
    assert_eq!(source.state(), State::Open);
    assert_eq!(source.control(Control::Start, 601).unwrap().as_bytes(), [0x20, 7, 8]);
}

/// 2026-11-30. The initiator announced a single bitpool before learning
/// the media MTU, so a link could fail despite enough room at a lower bitpool.
#[test]
fn regress_initiator_retains_the_sinks_bitpool_floor_for_media_open() {
    for (mtu, bitpool, frame_length) in [(100, 37, 87), (85, 30, 73)] {
        let mut source = player();
        assert!(source.discover(0, false).is_some());
        assert!(source.receive(&[0x02, 1, 8, 8], 1).signal.is_some());
        let caps = [0x12, 2, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 30, 53];
        let offer = source.receive(&caps, 2).signal.unwrap();
        assert_eq!(source.receive(&[0x22, 3], 3).signal.unwrap().as_bytes(), [0x30, 6, 8]);
        assert_eq!(source.receive(&[0x32, 6], 4).event, Some(Event::OpenMedia));

        let opened = source.media_opened(mtu, 5);
        let Some(Event::MediaReady(configuration)) = opened else { panic!("media not ready: {opened:?}") };
        assert_eq!(configuration.parameters().bitpool, bitpool);
        assert_eq!(configuration.parameters().frame_length(), frame_length);
        assert_eq!(&offer.as_bytes()[10..], &[0x21, 0x15, 30, 53]);
        let current = source.receive(&[0x40, 4, 4], 6).signal.unwrap();
        assert_eq!(&current.as_bytes()[2..], &offer.as_bytes()[4..]);
    }
}

#[test]
fn reconfigure_checks_state_capabilities_and_actual_media_mtu() {
    let mut source = player();
    let mut request = [0xa0, 5, 4, 7, 6, 0, 0, 0x21, 0x15, 35, 35];
    assert_eq!(source.receive(&request, 0).signal.unwrap().as_bytes(), [0xa3, 5, 0, 0x14]);

    let initial = [0xb0, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 45, 45];
    assert_eq!(source.receive(&initial, 1).signal.unwrap().as_bytes(), [0xb2, 3]);
    assert_eq!(source.receive(&[0xc0, 6, 4], 2).event, Some(Event::AwaitMedia));
    assert!(matches!(source.media_opened(116, 3), Some(Event::MediaReady(_))));
    assert_eq!(source.receive(&[0xd0, 7, 4], 4).event, Some(Event::Started));
    assert_eq!(source.receive(&request, 5).signal.unwrap().as_bytes(), [0xa3, 5, 0, 0x31]);
    assert_eq!(source.receive(&[0xe0, 9, 4], 6).event, Some(Event::PeerSuspended));

    let invalid = [
        (&[0x90, 5, 8, 7, 6, 0, 0, 0x21, 0x15, 35, 35][..], 0, 0x12),
        (&[0x90, 5, 4][..], 0, 0x11),
        (&[0x90, 5, 4, 1, 0][..], 1, 0x1a),
        (&[0x90, 5, 4, 7, 6, 0, 0, 0x11, 0x15, 35, 35][..], 7, 0x29),
        (&[0x90, 5, 4, 7, 6, 0, 0, 0x21, 0x15, 54, 53][..], 7, 0x29),
    ];
    for (packet, category, code) in invalid {
        let step = source.receive(packet, 7);
        assert_eq!(step.signal.unwrap().as_bytes(), [0x93, 5, category, code]);
        assert_eq!(step.event, None);
    }
    let current = source.receive(&[0x80, 4, 4], 8).signal.unwrap();
    assert_eq!(&current.as_bytes()[2..], &initial[4..]);

    // The encoder can pick a bitpool inside the new on-wire range.
    request[10] = 47;
    let step = source.receive(&request, 9);
    assert_eq!(step.signal.unwrap().as_bytes(), [0xa2, 5]);
    let Some(Event::Reconfigured(config)) = step.event else { panic!("missing reconfiguration") };
    assert_eq!(config.parameters().bitpool, 45);
    assert_eq!(source.state(), State::Open);
    let current = source.receive(&[0x80, 4, 4], 10).signal.unwrap();
    assert_eq!(current.as_bytes(), [0x82, 4, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 35, 47]);
    assert_eq!(source.receive(&[0xb0, 7, 4], 11).event, Some(Event::Started));
}

#[test]
fn delay_reports_follow_the_negotiated_stream() {
    let mut source = player();
    let mut config = [0x00, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 53, 53, 8, 0];
    let report = [0x10, 0x0d, 4, 0x05, 0x5f];
    assert_eq!(source.sink_delay_tenths_ms(), None);
    assert_eq!(source.receive(&report, 1).signal.unwrap().as_bytes(), [0x13, 0x0d, 0x31]);
    config[15] = 1;
    assert_eq!(source.receive(&config, 2).signal.unwrap().as_bytes(), [0x03, 3, 8, 0x11]);
    config[15] = 0;
    assert_eq!(source.receive(&config, 3).signal.unwrap().as_bytes(), [0x02, 3]);
    assert_eq!(source.receive(&report, 4).signal.unwrap().as_bytes(), [0x12, 0x0d]);
    assert_eq!(source.sink_delay_tenths_ms(), Some(1375));
    assert_eq!(source.receive(&[0x10, 0x0d, 8, 0, 0], 5).signal.unwrap().as_bytes(), [0x13, 0x0d, 0x12]);
    assert_eq!(source.receive(&report[..4], 6).signal.unwrap().as_bytes(), [0x13, 0x0d, 0x11]);
    assert_eq!(source.sink_delay_tenths_ms(), Some(1375));

    assert_eq!(source.receive(&[0x30, 6, 4], 7).event, Some(Event::AwaitMedia));
    assert!(matches!(source.media_opened(400, 8), Some(Event::MediaReady(_))));
    assert_eq!(source.receive(&[0x40, 7, 4], 9).event, Some(Event::Started));
    assert_eq!(source.receive(&[0x50, 0x0d, 4, 0, 0], 10).signal.unwrap().as_bytes(), [0x52, 0x0d]);
    assert_eq!(source.sink_delay_tenths_ms(), Some(0));
    assert_eq!(source.receive(&[0x60, 8, 4], 11).event, Some(Event::AwaitMediaClose));
    assert_eq!(source.sink_delay_tenths_ms(), None);
    assert_eq!(source.media_closed(), Some(Event::Closed));

    let basic = source.receive(&[0x70, 2, 4], 12).signal.unwrap();
    assert_eq!(basic.as_bytes(), [0x72, 2, 1, 0, 7, 6, 0, 0, 0x27, 0xff, 2, 250]);
    assert_eq!(source.receive(&config[..14], 13).signal.unwrap().as_bytes(), [0x02, 3]);
    assert_eq!(source.receive(&report, 14).signal.unwrap().as_bytes(), [0x13, 0x0d, 0x31]);
    assert_eq!(source.sink_delay_tenths_ms(), None);
}

#[test]
fn a_delay_configuration_rejection_retries_the_same_sink_without_delay() {
    let mut source = player();
    assert!(source.discover(0, true).is_some());
    let caps = source.receive(&[0x02, 1, 8, 8], 1).signal.unwrap();
    assert_eq!(caps.as_bytes(), [0x10, 0x0c, 8]);
    let step = source.receive(&[0x12, 0x0c, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53, 8, 0], 2);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x20, 3, 8, 4, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53, 8, 0]);
    let step = source.receive(&[0x23, 3, 8, 0x29], 3);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x30, 3, 8, 4, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53]);
    let step = source.receive(&[0x32, 3], 4);
    assert_eq!(step.signal.unwrap().as_bytes(), [0x40, 6, 8]);
}

#[test]
fn timeouts_and_media_loss_clear_streams() {
    let mut source = player();
    assert!(source.discover(1, false).is_some());
    assert_eq!(source.poll(500), None);
    assert_eq!(source.receive(&[0x02, 1, 4, 8], 501).event, Some(Event::ResetTransport(Fault::Timeout)));
    assert_eq!(source.state(), State::Idle);
    assert_eq!(source.receive(&[0x02, 1, 4, 8], 502), Step::default());

    let config = [0x00, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 53, 53];
    assert_eq!(source.receive(&config, 700).signal.unwrap().as_bytes(), [0x02, 3]);
    assert_eq!(source.receive(&[0x10, 6, 4], 701).event, Some(Event::AwaitMedia));
    assert_eq!(source.media_opened(17, 702), Some(Event::ResetTransport(Fault::InadequateMediaMtu)));
    assert_eq!(source.state(), State::Idle);

    assert!(source.receive(&config, 800).signal.is_some());
    assert_eq!(source.receive(&[0x10, 6, 4], 801).event, Some(Event::AwaitMedia));
    assert!(matches!(source.media_opened(400, 802), Some(Event::MediaReady(_))));
    assert_eq!(source.media_closed(), Some(Event::ResetTransport(Fault::MediaLost)));
    assert_eq!(source.state(), State::Idle);
}

#[test]
fn abort_releases_a_reserved_endpoint_and_acknowledges_its_retry() {
    let mut source = player();
    let config = [0x00, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 53, 53];
    assert!(source.receive(&config, 0).signal.is_some());
    assert_eq!(source.state(), State::Configured);
    let abort = source.receive(&[0x10, 0x0a, 4], 1);
    assert_eq!(abort.signal.unwrap().as_bytes(), [0x12, 0x0a]);
    assert_eq!(abort.event, Some(Event::Closed));
    assert_eq!(source.state(), State::Idle);
    let retry = source.receive(&[0x10, 0x0a, 4], 2);
    assert_eq!(retry.signal.unwrap().as_bytes(), [0x12, 0x0a]);
    assert_eq!(retry.event, None);
    assert_eq!(source.receive(&[0x10, 0x0a, 8], 3), Step::default());

    assert!(source.receive(&config, 4).signal.is_some());
    assert_eq!(source.receive(&[0x20, 6, 4], 5).event, Some(Event::AwaitMedia));
    assert!(matches!(source.media_opened(400, 6), Some(Event::MediaReady(_))));
    assert_eq!(source.control(Control::Abort, 7).unwrap().as_bytes(), [0x00, 0x0a, 8]);
    assert_eq!(source.receive(&[0x02, 0x0a], 8).event, Some(Event::CloseMedia));
    assert_eq!(source.media_closed(), Some(Event::Closed));
}

/// 2026-11-30. A peer Abort incorrectly asked the local transport to
/// disconnect media before the peer could receive the Accept.
#[test]
fn regress_peer_abort_waits_for_peer_media_close() {
    for peer_disconnects in [true, false] {
        let mut source = player();
        let configuration = [0x00, 3, 4, 8, 1, 0, 7, 6, 0, 0, 0x21, 0x15, 2, 53];
        assert!(source.receive(&configuration, 0).signal.is_some());
        assert_eq!(source.receive(&[0x10, 6, 4], 1).event, Some(Event::AwaitMedia));
        assert!(matches!(source.media_opened(400, 2), Some(Event::MediaReady(_))));
        assert_eq!(source.receive(&[0x20, 7, 4], 3).event, Some(Event::Started));

        let abort = [0x30, 0x0a, 4];
        let step = source.receive(&abort, 4);
        assert_eq!(step.signal.unwrap().as_bytes(), [0x32, 0x0a]);
        assert_eq!(step.event, Some(Event::AwaitMediaClose));
        assert_eq!(source.state(), State::Closing);
        assert_eq!(source.receive(&abort, 7).signal.unwrap().as_bytes(), [0x32, 0x0a]);
        if peer_disconnects {
            assert_eq!(source.media_closed(), Some(Event::Closed));
        } else {
            assert_eq!(source.poll(503), None);
            assert_eq!(source.poll(504), Some(Event::ResetTransport(Fault::Timeout)));
        }
        assert_eq!(source.state(), State::Idle);
    }
}
