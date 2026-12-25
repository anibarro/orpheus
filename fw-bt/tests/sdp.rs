use ats2851_prototype::classic::sdp::{Client, Error, MAX_RESPONSE, Server, Sink};

fn element(tag: u8, fields: &[&[u8]]) -> Vec<u8> {
    let len = fields.iter().map(|field| field.len()).sum::<usize>();
    let mut bytes = vec![tag, u8::try_from(len).unwrap()];
    for field in fields {
        bytes.extend_from_slice(field);
    }
    bytes
}

fn uuid16(value: u16) -> [u8; 3] {
    let [hi, lo] = value.to_be_bytes();
    [0x19, hi, lo]
}

fn uint16(value: u16) -> [u8; 3] {
    let [hi, lo] = value.to_be_bytes();
    [0x09, hi, lo]
}

fn stack(psm: u16, version: u16) -> Vec<u8> {
    let l2cap = element(0x35, &[&uuid16(0x0100), &uint16(psm)]);
    let avdtp = element(0x35, &[&uuid16(0x0019), &uint16(version)]);
    element(0x35, &[&l2cap, &avdtp])
}

fn record(class: &[u8], protocols: &[u8]) -> Vec<u8> {
    let classes = element(0x35, &[class]);
    element(0x35, &[&uint16(1), &classes, &uint16(4), protocols])
}

fn sink_record() -> Vec<u8> {
    element(0x35, &[&record(&uuid16(0x110b), &stack(0x0019, 0x0103))])
}

fn pdu(kind: u8, transaction: u16, body: &[u8]) -> Vec<u8> {
    let [tid_hi, tid_lo] = transaction.to_be_bytes();
    let [len_hi, len_lo] = (body.len() as u16).to_be_bytes();
    let mut packet = vec![kind, tid_hi, tid_lo, len_hi, len_lo];
    packet.extend_from_slice(body);
    packet
}

fn response(transaction: u16, attributes: &[u8], state: &[u8]) -> Vec<u8> {
    let mut body = (attributes.len() as u16).to_be_bytes().to_vec();
    body.extend_from_slice(attributes);
    body.push(u8::try_from(state.len()).unwrap());
    body.extend_from_slice(state);
    pdu(7, transaction, &body)
}

fn request(client: &mut Client, now: u64) -> Vec<u8> {
    let mut packet = Vec::new();
    assert!(client.send_request(now, |bytes| {
        packet.extend_from_slice(bytes);
        true
    }));
    packet
}

fn lookup(records: &[u8]) -> Result<Option<Sink>, Error> {
    let mut client = Client::new(672, 1, 0).unwrap();
    request(&mut client, 0);
    client.receive(&response(1, records, &[]), 0)
}

#[test]
fn sends_wire_request_only_when_the_transport_accepts_it() {
    assert!(Client::new(47, 1, 0).is_none());
    let mut client = Client::new(48, 0x1234, 0).unwrap();
    let initial = [6, 0x12, 0x34, 0, 16, 0x35, 3, 0x19, 0x11, 0x0b, 0, 24, 0x35, 6, 9, 0, 1, 9, 0, 4, 0];
    assert!(!client.send_request(0, |packet| {
        assert_eq!(packet, initial);
        false
    }));
    assert_eq!(client.receive(&response(0x1234, &sink_record(), &[]), 0), Ok(None));
    assert_eq!(request(&mut client, 0), initial);
    assert!(!client.send_request(0, |_| panic!("already waiting")));
    assert_eq!(client.receive(&[7, 0x12, 0x35], 0), Ok(None));
    assert_eq!(client.receive(&response(0x1234, &[0x35, 0], &[]), 0), Err(Error::NoAudioSink));
    assert!(!client.send_request(0, |_| panic!("finished")));
}

#[test]
fn reassembles_attribute_lists_across_every_byte_boundary() {
    let attrs = sink_record();
    for split in 1..attrs.len() {
        let mut client = Client::new(672, u16::MAX, 0).unwrap();
        let first = request(&mut client, 0);
        assert_eq!(client.receive(&response(u16::MAX, &attrs[..split], b"\0opaque"), 1), Ok(None));
        let second = request(&mut client, 1);
        assert_eq!(second[..5], [6, 0, 0, 0, 23]);
        assert_eq!(second[5..20], first[5..20]);
        assert_eq!(second[20..], *b"\x07\0opaque");
        assert_eq!(client.receive(&pdu(1, u16::MAX, &[0, 5]), 1), Ok(None));
        assert_eq!(
            client.receive(&response(0, &attrs[split..], &[]), 2),
            Ok(Some(Sink { avdtp_version: 0x0103 }))
        );
        assert!(!client.expire(4_000));
    }
}

#[test]
fn selects_compatible_stack_from_matching_class_and_all_uuid_widths() {
    let wide_class = [0x1c, 0, 0, 0x11, 0x0b, 0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb];
    let l2cap = element(0x35, &[&[0x1a, 0, 0, 1, 0], &uint16(0x0019)]);
    let avdtp = element(0x35, &[&[0x1a, 0, 0, 0, 0x19], &uint16(0x0102)]);
    let compatible = element(0x35, &[&l2cap, &avdtp]);
    let alternatives = element(0x3d, &[&stack(0x0017, 0x0103), &compatible, &stack(0x0019, 0x0200)]);
    let other_class = record(&uuid16(0x110a), &stack(0x0019, 0x0103));
    let good = record(&wide_class, &alternatives);
    let all = element(0x35, &[&other_class, &good]);
    let sink = lookup(&all).unwrap().unwrap();
    assert_eq!(sink.avdtp_version, 0x0102);
    assert!(!sink.avdtp_13());

    assert_eq!(lookup(&element(0x35, &[&other_class])), Err(Error::NoAudioSink));
    let wrong_psm = record(&uuid16(0x110b), &stack(0x0017, 0x0103));
    assert_eq!(lookup(&element(0x35, &[&wrong_psm])), Err(Error::NoAudioSink));
    let higher = record(&uuid16(0x110b), &stack(0x0019, 0x0103));
    assert!(lookup(&element(0x35, &[&good, &higher])).unwrap().unwrap().avdtp_13());
}

#[test]
fn rejects_malformed_pdu_sizes_tokens_and_data_elements() {
    for packet in [
        vec![7, 0, 1],
        vec![7, 0, 1, 0, 1, 0, 2, 0x35, 0, 0],
        pdu(7, 1, &[0, 2, 0x35, 0]),
        pdu(7, 1, &[0, 2, 0x35, 0, 2, 1]),
        response(1, &[0x35, 0], &[0; 17]),
        response(1, &[], b"no progress"),
        response(1, &[0x37, 0xff, 0xff, 0xff, 0xff], &[]),
        response(1, &[0x30, 0], &[]),
        response(1, &[0x35, 0, 0], &[]),
        response(1, &[0x35, 5, 0x35, 3, 9, 0, 1], &[]),
    ] {
        let mut client = Client::new(48, 1, 0).unwrap();
        request(&mut client, 0);
        assert_eq!(client.receive(&packet, 0), Err(Error::Malformed), "{packet:02x?}");
        assert!(!client.send_request(0, |_| panic!("terminal error")));
    }
    let mut client = Client::new(48, 1, 0).unwrap();
    request(&mut client, 0);
    assert_eq!(client.receive(&response(1, &[0; 25], &[]), 0), Err(Error::Malformed));
}

#[test]
fn bounds_total_response_and_applies_overall_timeout() {
    let mut client = Client::new(672, 1, 0).unwrap();
    for id in 1..=2 {
        request(&mut client, 0);
        assert_eq!(client.receive(&response(id, &[0; 400], b"same token"), 1), Ok(None));
    }
    request(&mut client, 2);
    assert_eq!(client.receive(&response(3, &[0; 400], &[]), 2), Err(Error::ResponseTooLarge));

    let mut client = Client::new(672, 1, 100).unwrap();
    request(&mut client, 100);
    assert_eq!(client.receive(&response(1, &[0x35], &[0; 16]), 3_099), Ok(None));
    assert!(!client.send_request(3_100, |_| panic!("deadline reached")));
    assert!(client.expire(3_100));
    assert!(!client.expire(3_101));

    let mut client = Client::new(672, 1, 0).unwrap();
    request(&mut client, 0);
    assert_eq!(client.receive(&pdu(1, 1, &[0, 5]), 1), Err(Error::Peer(5)));
}

fn reply(server: &mut Server, request: &[u8], mtu: u16) -> Vec<u8> {
    server.respond(request, mtu, &mut [0; MAX_RESPONSE]).unwrap().to_vec()
}

fn search_attributes(tx: u16, pattern: &[u8], attrs: &[u8], limit: u16, state: &[u8]) -> Vec<u8> {
    let params = [pattern, &limit.to_be_bytes(), attrs, state].concat();
    pdu(6, tx, &params)
}

const BROWSE: [u8; 5] = [0x35, 3, 0x19, 0x10, 0x02];
const ALL_ATTRIBUTES: [u8; 7] = [0x35, 5, 0x0a, 0x00, 0x00, 0xff, 0xff];

#[test]
fn local_sdp_record_handles_and_protocol_attributes() {
    let mut server = Server::new();
    assert_eq!(
        reply(&mut server, &pdu(2, 0x1234, &[&BROWSE[..], &[0, 2, 0]].concat()), 48),
        pdu(3, 0x1234, &[0, 2, 0, 2, 0, 1, 0, 0, 0, 1, 0, 1, 0])
    );
    let pattern = element(0x35, &[&[0x1a, 0, 0, 0x11, 0x0a], &uuid16(0x0019)]);
    assert_eq!(
        reply(&mut server, &pdu(2, 8, &[&pattern, &[0, 2, 0][..]].concat()), 48),
        pdu(3, 8, &[0, 1, 0, 1, 0, 1, 0, 0, 0])
    );

    let attrs = element(0x35, &[&uint16(1), &uint16(4)]);
    let req = pdu(4, 9, &[&[0, 1, 0, 1, 0, 48][..], &attrs, &[0]].concat());
    let target = record(
        &uuid16(0x110c),
        &element(
            0x35,
            &[
                &element(0x35, &[&uuid16(0x0100), &uint16(0x0017)]),
                &element(0x35, &[&uuid16(0x0017), &uint16(0x0103)]),
            ],
        ),
    );
    assert_eq!(
        reply(&mut server, &req, 48),
        pdu(5, 9, &[&[0, target.len() as u8][..], &target, &[0]].concat())
    );

    let unknown = element(0x35, &[&uuid16(0x110b)]);
    let req = search_attributes(11, &unknown, &ALL_ATTRIBUTES, 256, &[0]);
    assert_eq!(reply(&mut server, &req, 672), response(11, &[0x35, 0], &[]));
}

#[test]
fn local_sdp_continuations_respect_mtu_byte_limit_and_query() {
    let mut server = Server::new();
    let request = search_attributes(1, &BROWSE, &ALL_ATTRIBUTES, 512, &[0]);
    let whole = reply(&mut server, &request, 672);
    assert_eq!(whole[0], 7);
    assert_eq!(whole.last(), Some(&0));
    let expected = &whole[7..whole.len() - 1];
    assert_eq!(expected[0], 0x36);
    assert_eq!(usize::from(u16::from_be_bytes([expected[1], expected[2]])), expected.len() - 3);

    for limit in [7, 31, 512] {
        let mut bytes = Vec::new();
        let mut state = vec![0];
        for tx in 2..60 {
            let request = search_attributes(tx, &BROWSE, &ALL_ATTRIBUTES, limit, &state);
            let fragment = reply(&mut server, &request, 48);
            assert_eq!(&fragment[..3], &[7, 0, tx as u8]);
            assert!(fragment.len() <= 48);
            let count = u16::from_be_bytes([fragment[5], fragment[6]]);
            assert!((2..=limit).contains(&count));
            let end = 7 + usize::from(count);
            bytes.extend_from_slice(&fragment[7..end]);
            if fragment[end..] == [0] {
                assert_ne!(state, [0]);
                let replay = search_attributes(tx + 1, &BROWSE, &ALL_ATTRIBUTES, limit, &state);
                assert_eq!(reply(&mut server, &replay, 48), pdu(1, tx + 1, &[0, 5]));
                state.clear();
                break;
            }
            state = fragment[end..].to_vec();
            assert_eq!(state.len(), 3);
            let changed = search_attributes(tx, &BROWSE, &[0x35, 3, 9, 0, 1], limit, &state);
            assert_eq!(reply(&mut server, &changed, 48), pdu(1, tx, &[0, 5]));
        }
        assert!(state.is_empty());
        assert_eq!(bytes, expected);
    }
}

#[test]
fn local_sdp_rejects_invalid_fields_and_preserves_current_query() {
    let mut server = Server::new();
    let request = search_attributes(4, &BROWSE, &ALL_ATTRIBUTES, 256, &[0]);
    let fragment = reply(&mut server, &request, 48);
    let state = &fragment[fragment.len() - 3..];
    assert_eq!(state[0], 2);
    assert!(server.respond(&[6, 0], 48, &mut [0; MAX_RESPONSE]).is_none());
    assert_eq!(reply(&mut server, &[6, 0, 5, 0, 1], 48), pdu(1, 5, &[0, 4]));
    let missing_handle = pdu(4, 6, &[&[0, 1, 0, 3, 0, 48][..], &ALL_ATTRIBUTES, &[0]].concat());
    assert_eq!(reply(&mut server, &missing_handle, 48), pdu(1, 6, &[0, 2]));
    let descending = search_attributes(7, &BROWSE, &[0x35, 5, 0x0a, 0, 9, 0, 4], 256, &[0]);
    assert_eq!(reply(&mut server, &descending, 48), pdu(1, 7, &[0, 3]));
    let damaged = search_attributes(8, &BROWSE, &ALL_ATTRIBUTES, 256, &[2, 1]);
    assert_eq!(reply(&mut server, &damaged, 48), pdu(1, 8, &[0, 4]));
    let resume = search_attributes(9, &BROWSE, &ALL_ATTRIBUTES, 256, state);
    assert_eq!(reply(&mut server, &resume, 48)[0], 7);
}

#[test]
fn local_sdp_avrcp_controller_advertises_absolute_volume_role() {
    let mut server = Server::new();
    let controller = element(0x35, &[&uuid16(0x110f), &uuid16(0x110e)]);
    let request = pdu(2, 42, &[&controller, &[0, 1, 0][..]].concat());
    assert_eq!(reply(&mut server, &request, 48), pdu(3, 42, &[0, 1, 0, 1, 0, 1, 0, 2, 0]));

    let ids = element(0x35, &[&uint16(1), &uint16(9), &uint16(0x0311)]);
    let request = pdu(4, 43, &[&[0, 1, 0, 2, 0, 128][..], &ids, &[0]].concat());
    let classes = element(0x35, &[&uuid16(0x110e), &uuid16(0x110f)]);
    let profile = element(0x35, &[&element(0x35, &[&uuid16(0x110e), &uint16(0x0104)])]);
    let attrs = element(0x35, &[&uint16(1), &classes, &uint16(9), &profile, &uint16(0x0311), &uint16(2)]);
    let body = [&[0, attrs.len() as u8][..], &attrs, &[0]].concat();
    assert_eq!(reply(&mut server, &request, 48), pdu(5, 43, &body));
}
