//! AVDTP 1.3 sections 8.2–8.4. The signaling channel delivers whole SDUs.

const MAX_RECEIVED_PAYLOAD: usize = 256;
const MAX_SENT_PACKET: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Command = 0,
    GeneralReject = 1,
    Accept = 2,
    Reject = 3,
}

impl Kind {
    fn from_header(head: u8) -> Self {
        match head & 3 {
            0 => Self::Command,
            1 => Self::GeneralReject,
            2 => Self::Accept,
            _ => Self::Reject,
        }
    }
}

/// A complete outgoing AVDTP signaling SDU. Each of the supported messages
/// fits into one SDU at the minimum Classic L2CAP MTU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet {
    bytes: [u8; MAX_SENT_PACKET],
    len: u8,
}

impl Packet {
    // Share construction across accept, reject and command paths in the
    // flat image.
    #[inline(never)]
    pub(crate) fn new(label: u8, kind: Kind, signal: u8, payload: &[u8]) -> Self {
        let mut bytes = [0; MAX_SENT_PACKET];
        let len = 2 + payload.len();
        bytes[0] = (label << 4) | kind as u8;
        bytes[1] = signal;
        bytes[2..len].copy_from_slice(payload);
        Self { bytes, len: len as u8 }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Header {
    pub label: u8,
    pub kind: Kind,
    pub signal: u8,
}

impl Header {
    fn read(first: u8, signal: u8) -> Self {
        Self { label: first >> 4, kind: Kind::from_header(first), signal: signal & 0x3f }
    }

    pub fn reply(self, kind: Kind, payload: &[u8]) -> Packet {
        Packet::new(self.label, kind, self.signal, payload)
    }
}

pub(crate) struct Message<'a> {
    pub header: Header,
    pub payload: &'a [u8],
}

struct Fragments {
    header: Header,
    sdu_len: usize,
    remaining: u8,
    len: usize,
}

pub(crate) struct Decoder {
    pending: Option<Fragments>,
    bytes: [u8; MAX_RECEIVED_PAYLOAD],
}

impl Decoder {
    pub const fn new() -> Self {
        Self { pending: None, bytes: [0; MAX_RECEIVED_PAYLOAD] }
    }

    pub fn reset(&mut self) {
        self.pending = None;
    }

    pub fn receive<'a>(&'a mut self, sdu: &'a [u8]) -> Option<Message<'a>> {
        let previous = self.pending.take();
        let (&first, body) = sdu.split_first()?;
        match (first >> 2) & 3 {
            0 => {
                let (&signal, payload) = body.split_first()?;
                (payload.len() <= MAX_RECEIVED_PAYLOAD)
                    .then_some(Message { header: Header::read(first, signal), payload })
            }
            1 => {
                let ([count, signal], payload) = body.split_first_chunk::<2>()?;
                if *count >= 2 && !payload.is_empty() {
                    self.bytes.get_mut(..payload.len())?.copy_from_slice(payload);
                    self.pending = Some(Fragments {
                        header: Header::read(first, *signal),
                        sdu_len: sdu.len(),
                        remaining: count - 1,
                        len: payload.len(),
                    });
                }
                None
            }
            packet_type => {
                let mut fragments = previous?;
                let last = packet_type == 3;
                if fragments.header.label != first >> 4
                    || fragments.header.kind != Kind::from_header(first)
                    || last != (fragments.remaining == 1)
                    || (last && sdu.len() > fragments.sdu_len)
                    || (!last && sdu.len() != fragments.sdu_len)
                {
                    return None;
                }
                let end = fragments.len + body.len();
                self.bytes.get_mut(fragments.len..end)?.copy_from_slice(body);
                if last {
                    Some(Message { header: fragments.header, payload: &self.bytes[..end] })
                } else {
                    fragments.len = end;
                    fragments.remaining -= 1;
                    self.pending = Some(fragments);
                    None
                }
            }
        }
    }
}
