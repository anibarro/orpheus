use ats2851_prototype::classic::h4::{FramingError, MAX_FRAME, Receiver, SendError, Sender, WriteError};
use ats2851_prototype::classic::native::{Receive, Transmit};

#[test]
fn receives_maximum_acl_at_every_split_and_leaves_the_next_frame() {
    let mut acl = [0x04; MAX_FRAME];
    acl[..3].copy_from_slice(&[0x02, 0x01, 0x20]);
    acl[3..5].copy_from_slice(&((MAX_FRAME - 5) as u16).to_le_bytes());
    let event = [0x04, 0xff, 0];
    let mut tail = [0; MAX_FRAME + 3];

    for split in 0..acl.len() {
        let mut receiver = Receiver::new();
        assert_eq!(receiver.feed(&acl[..split]), Ok(split));
        assert_eq!(receiver.packet(), None);
        receiver.consume(); // A premature release must preserve the prefix.

        let remaining = acl.len() - split;
        tail[..remaining].copy_from_slice(&acl[split..]);
        tail[remaining..remaining + event.len()].copy_from_slice(&event);
        let input = &tail[..remaining + event.len()];
        assert_eq!(receiver.feed(input), Ok(remaining));
        assert_eq!(receiver.packet(), Some(Receive::Acl(&acl[1..])));
        assert_eq!(receiver.feed(&input[remaining..]), Ok(0));

        receiver.consume();
        assert_eq!(receiver.feed(&input[remaining..]), Ok(event.len()));
        assert_eq!(receiver.packet(), Some(Receive::Event(&event[1..])));
    }
}

#[test]
fn framing_error_requires_a_fresh_transport_boundary() {
    let event = [0x04, 0x10, 1, 0x04];
    let mut receiver = Receiver::new();
    let size = (MAX_FRAME - 4) as u16;
    let [lo, hi] = size.to_le_bytes();
    for (input, error) in [
        (&[0x01][..], FramingError::UnexpectedIndicator(0x01)),
        (&[0x02, 1, 0x20, lo, hi][..], FramingError::AclTooLong(size)),
    ] {
        assert_eq!(receiver.feed(input), Err(error));
        receiver.consume();
        assert_eq!(receiver.feed(&event), Err(error));
        assert_eq!(receiver.packet(), None);
        receiver.reset();
        for byte in &event {
            assert_eq!(receiver.feed(core::slice::from_ref(byte)), Ok(1));
        }
        assert_eq!(receiver.packet(), Some(Receive::Event(&event[1..])));
        receiver.consume();
    }
}

#[test]
fn retains_outbound_frame_across_short_and_refused_writes() {
    let mut sender = Sender::new();
    let reset = Transmit::Command(&[0x03, 0x0c, 0]);
    let acl = Transmit::Acl(&[0x01, 0x20, 0x02, 0, 0x04, 0x02]);
    assert_eq!(sender.write_pending::<()>(|_| panic!("empty sender called the sink")), Ok(0));
    assert_eq!(sender.enqueue(reset), Ok(()));
    assert_eq!(
        sender.write_pending::<()>(|bytes| {
            assert_eq!(bytes, &[0x01, 0x03, 0x0c, 0]);
            Ok(1)
        }),
        Ok(1)
    );
    assert_eq!(sender.write_pending::<()>(|_| Ok(0)), Ok(0));
    assert_eq!(sender.write_pending::<()>(|_| Ok(4)), Err(WriteError::InvalidCount));
    assert_eq!(sender.write_pending(|_| Err("sink failed")), Err(WriteError::Sink("sink failed")));
    assert_eq!(sender.enqueue(acl), Err(SendError::Busy));
    assert_eq!(sender.pending(), &[0x03, 0x0c, 0]);
    assert!(sender.advance(3));
    assert_eq!(sender.enqueue(Transmit::Command(&[0x03, 0x0c, 1])), Err(SendError::InvalidPacket));
    assert!(sender.pending().is_empty());
    assert_eq!(sender.enqueue(acl), Ok(()));
    assert_eq!(sender.pending(), &[0x02, 0x01, 0x20, 0x02, 0, 0x04, 0x02]);
    sender.reset();
    assert!(sender.pending().is_empty());
}
