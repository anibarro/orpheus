//! Local, read-only SDP server for the audio source and AVRCP roles.

use super::{
    AVDTP_UUID, ERROR_RESPONSE, Element, L2CAP_UUID, MIN_MTU, SEARCH_ATTRIBUTE_REQUEST,
    SEARCH_ATTRIBUTE_RESPONSE, UINT, UUID,
};
use crate::classic::l2cap::Service;

const SEARCH_REQUEST: u8 = 0x02;
const SEARCH_RESPONSE: u8 = 0x03;
const ATTRIBUTE_REQUEST: u8 = 0x04;
const ATTRIBUTE_RESPONSE: u8 = 0x05;
const HEADER: usize = 5;

const INVALID_HANDLE: u16 = 0x0002;
const INVALID_SYNTAX: u16 = 0x0003;
const INVALID_SIZE: u16 = 0x0004;
const INVALID_CONTINUATION: u16 = 0x0005;
const INSUFFICIENT_RESOURCES: u16 = 0x0006;

const BROWSE_ROOT: u16 = 0x1002;
const AUDIO_SOURCE: u16 = 0x110a;
const AUDIO_DISTRIBUTION: u16 = 0x110d;
const AVRCP_TARGET: u16 = 0x110c;
const AV_REMOTE: u16 = 0x110e;
const AVRCP_CONTROLLER: u16 = 0x110f;
const AVCTP: u16 = 0x0017;
const ATTR_IDS: [u16; 8] = [0x0000, 0x0001, 0x0004, 0x0005, 0x0006, 0x0009, 0x0100, 0x0311];
const RECORD_BYTES: usize = 128;
pub const MAX_RESPONSE: usize = 320;

struct Record {
    handle: u32,
    classes: &'static [u16],
    protocol: u16,
    psm: u16,
    protocol_version: u16,
    profile: u16,
    profile_version: u16,
    features: u16,
    name: &'static [u8],
}

const RECORDS: [Record; 3] = [
    Record {
        handle: 0x0001_0000,
        classes: &[AUDIO_SOURCE],
        protocol: AVDTP_UUID,
        psm: Service::AvdtpSignaling.psm(),
        protocol_version: 0x0103,
        profile: AUDIO_DISTRIBUTION,
        profile_version: 0x0103,
        features: 1, // A2DP Player.
        name: b"Audio Source",
    },
    Record {
        handle: 0x0001_0001,
        classes: &[AVRCP_TARGET],
        protocol: AVCTP,
        psm: Service::Avctp.psm(),
        protocol_version: 0x0103,
        profile: AV_REMOTE,
        profile_version: 0x0103,
        features: 1, // AVRCP Category 1, Player/Recorder.
        name: b"AVRCP Target",
    },
    Record {
        handle: 0x0001_0002,
        classes: &[AV_REMOTE, AVRCP_CONTROLLER],
        protocol: AVCTP,
        psm: Service::Avctp.psm(),
        protocol_version: 0x0104,
        profile: AV_REMOTE,
        profile_version: 0x0104,
        features: 2, // AVRCP Category 2, Monitor/Amplifier.
        name: b"AVRCP Controller",
    },
];

impl Record {
    fn has_uuid(&self, uuid: Element<'_>) -> bool {
        [self.protocol, self.profile, L2CAP_UUID, BROWSE_ROOT]
            .into_iter()
            .chain(self.classes.iter().copied())
            .any(|value| uuid.is_uuid(value))
    }

    const fn encode_attributes(&self) -> EncodedAttributes {
        let mut encoded = EncodedAttributes::EMPTY;
        let mut index = 0;
        let mut offset = 0;
        while index < ATTR_IDS.len() {
            encoded.word(&mut offset, 0x09, ATTR_IDS[index]);
            match ATTR_IDS[index] {
                0 => {
                    encoded.write(&mut offset, &[0x0a]);
                    encoded.write(&mut offset, &self.handle.to_be_bytes());
                }
                1 => {
                    encoded.write(&mut offset, &[0x35, (self.classes.len() * 3) as u8]);
                    let mut class = 0;
                    while class < self.classes.len() {
                        encoded.word(&mut offset, 0x19, self.classes[class]);
                        class += 1;
                    }
                }
                4 => {
                    encoded.write(&mut offset, &[0x35, 16]);
                    encoded.descriptor(&mut offset, L2CAP_UUID, self.psm);
                    encoded.descriptor(&mut offset, self.protocol, self.protocol_version);
                }
                5 => {
                    encoded.write(&mut offset, &[0x35, 3]);
                    encoded.word(&mut offset, 0x19, BROWSE_ROOT);
                }
                6 => {
                    encoded.write(&mut offset, &[0x35, 9]);
                    encoded.word(&mut offset, 0x09, 0x656e); // English
                    encoded.word(&mut offset, 0x09, 106); // UTF-8
                    encoded.word(&mut offset, 0x09, 0x0100); // Language attribute base
                }
                9 => {
                    encoded.write(&mut offset, &[0x35, 8]);
                    encoded.descriptor(&mut offset, self.profile, self.profile_version);
                }
                0x0100 => {
                    encoded.write(&mut offset, &[0x25, self.name.len() as u8]);
                    encoded.write(&mut offset, self.name);
                }
                0x0311 => encoded.word(&mut offset, 0x09, self.features),
                _ => unreachable!(),
            }
            index += 1;
            encoded.offsets[index] = offset as u8;
        }
        encoded
    }
}

#[derive(Clone, Copy)]
struct EncodedAttributes {
    bytes: [u8; RECORD_BYTES],
    offsets: [u8; ATTR_IDS.len() + 1],
}

impl EncodedAttributes {
    const EMPTY: Self = Self { bytes: [0; RECORD_BYTES], offsets: [0; ATTR_IDS.len() + 1] };

    const fn write(&mut self, offset: &mut usize, bytes: &[u8]) {
        let (_, available) = self.bytes.split_at_mut(*offset);
        let (output, _) = available.split_at_mut(bytes.len());
        output.copy_from_slice(bytes);
        *offset += bytes.len();
    }

    const fn word(&mut self, offset: &mut usize, tag: u8, value: u16) {
        let [hi, lo] = value.to_be_bytes();
        self.write(offset, &[tag, hi, lo]);
    }

    const fn descriptor(&mut self, offset: &mut usize, uuid: u16, value: u16) {
        self.write(offset, &[0x35, 6]);
        self.word(offset, 0x19, uuid);
        self.word(offset, 0x09, value);
    }
}

// The attributes and their bounds are immutable. Only select and copy them
// when serving a request.
static ENCODED_ATTRIBUTES: [EncodedAttributes; RECORDS.len()] = {
    let mut encoded = [EncodedAttributes::EMPTY; RECORDS.len()];
    let mut index = 0;
    while index < RECORDS.len() {
        encoded[index] = RECORDS[index].encode_attributes();
        index += 1;
    }
    encoded
};

struct List {
    bytes: [u8; MAX_RESPONSE],
    len: usize,
}

impl List {
    const fn new() -> Self {
        Self { bytes: [0; MAX_RESPONSE], len: 0 }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), u16> {
        let end = self.len + bytes.len();
        self.bytes.get_mut(self.len..end).ok_or(INSUFFICIENT_RESOURCES)?.copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }

    fn record(&mut self, record: &EncodedAttributes, attrs: u8) -> Result<(), u16> {
        let at = self.len;
        self.write(&[0x35, 0])?;
        for (index, offsets) in record.offsets.windows(2).enumerate() {
            if attrs & (1 << index) != 0 {
                self.write(&record.bytes[usize::from(offsets[0])..usize::from(offsets[1])])?;
            }
        }
        // The selected attributes fit within RECORD_BYTES.
        self.bytes[at + 1] = (self.len - at - 2) as u8;
        Ok(())
    }

    // The combined list can exceed 255 bytes. Reserve a wide header then
    // shorten it when the selected records and attributes fit in one byte.
    fn end_combined(&mut self) {
        let count = self.len - 3;
        if let Ok(short) = u8::try_from(count) {
            self.bytes.copy_within(3..self.len, 2);
            self.len -= 1;
            self.bytes[..2].copy_from_slice(&[0x35, short]);
        } else {
            self.bytes[1..3].copy_from_slice(&(count as u16).to_be_bytes());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Query {
    records: u8,
    attributes: u8,
    combined: bool,
}

struct Continuation {
    query: Query,
    offset: usize,
    token: u16,
}

/// One continuation cursor per inbound SDP channel. Reset it when that
/// channel closes. The service record handles stay fixed across links.
#[derive(Default)]
pub struct Server {
    continuation: Option<Continuation>,
    serial: u16,
}

impl Server {
    #[must_use]
    pub const fn new() -> Self {
        Self { continuation: None, serial: 0 }
    }

    /// Encode a response limited by both the peer MTU and the request.
    /// A packet without a transaction ID has no reply.
    pub fn respond<'a>(
        &mut self,
        bytes: &[u8],
        mtu: u16,
        output: &'a mut [u8; MAX_RESPONSE],
    ) -> Option<&'a [u8]> {
        let &[kind, tx_hi, tx_lo, ..] = bytes else { return None };
        if mtu < MIN_MTU {
            return None;
        }
        let len = usize::from(mtu).min(output.len());
        let body = &mut output[HEADER..len];
        let result = match bytes {
            [_, _, _, hi, lo, request @ ..]
                if usize::from(u16::from_be_bytes([*hi, *lo])) == request.len() =>
            {
                self.response(kind, request, body)
            }
            _ => Err(INVALID_SIZE),
        };
        let (response, len) = result.unwrap_or_else(|code| {
            body[..2].copy_from_slice(&code.to_be_bytes());
            (ERROR_RESPONSE, 2)
        });
        let [hi, lo] = (len as u16).to_be_bytes();
        output[..HEADER].copy_from_slice(&[response, tx_hi, tx_lo, hi, lo]);
        Some(&output[..HEADER + len])
    }

    fn response(&mut self, kind: u8, mut bytes: &[u8], body: &mut [u8]) -> Result<(u8, usize), u16> {
        let records = match kind {
            SEARCH_REQUEST | SEARCH_ATTRIBUTE_REQUEST => search_pattern(&mut bytes)?,
            ATTRIBUTE_REQUEST => {
                let handle = take::<4>(&mut bytes).map(u32::from_be_bytes)?;
                let index =
                    RECORDS.iter().position(|record| record.handle == handle).ok_or(INVALID_HANDLE)?;
                1 << index
            }
            _ => return Err(INVALID_SYNTAX),
        };
        let limit = usize::from(u16::from_be_bytes(take(&mut bytes)?));
        if kind == SEARCH_REQUEST {
            if limit == 0 {
                return Err(INVALID_SYNTAX);
            }
            if continuation(bytes)?.is_some() {
                return Err(INVALID_CONTINUATION);
            }
            self.continuation = None;
            return handles(records, limit, body).map(|len| (SEARCH_RESPONSE, len));
        }
        if limit < 7 {
            return Err(INVALID_SYNTAX);
        }
        let attributes = attribute_ids(&mut bytes)?;
        let state = continuation(bytes)?;
        let combined = kind == SEARCH_ATTRIBUTE_REQUEST;
        let query = Query { records, attributes, combined };
        let len = self.attributes(query, state, limit, body)?;
        Ok((if combined { SEARCH_ATTRIBUTE_RESPONSE } else { ATTRIBUTE_RESPONSE }, len))
    }

    fn attributes(
        &mut self,
        query: Query,
        state: Option<u16>,
        limit: usize,
        body: &mut [u8],
    ) -> Result<usize, u16> {
        let offset = if let Some(token) = state {
            self.continuation
                .as_ref()
                .filter(|cursor| cursor.token == token && cursor.query == query)
                .map(|cursor| cursor.offset)
                .ok_or(INVALID_CONTINUATION)?
        } else {
            0
        };

        let mut list = List::new();
        if query.combined {
            list.write(&[0x36, 0, 0])?;
        }
        for (index, record) in ENCODED_ATTRIBUTES.iter().enumerate() {
            if query.records & (1 << index) != 0 {
                list.record(record, query.attributes)?;
            }
        }
        if query.combined {
            list.end_combined();
        }

        let remaining = list.len - offset;
        let complete_capacity = body.len().saturating_sub(3).min(limit);
        let count = if remaining > complete_capacity {
            // A continuation fragment must leave at least two bytes for
            // the final response's minimum AttributeListByteCount.
            body.len().saturating_sub(5).min(limit).min(remaining - 2)
        } else {
            remaining
        };
        if count == 0 {
            return Err(INSUFFICIENT_RESOURCES);
        }
        let end = offset + count;
        body[..2].copy_from_slice(&(count as u16).to_be_bytes());
        body[2..2 + count].copy_from_slice(&list.bytes[offset..end]);
        if end < list.len {
            self.serial = self.serial.wrapping_add(1);
            let token = self.serial;
            body[2 + count] = 2;
            body[3 + count..5 + count].copy_from_slice(&token.to_be_bytes());
            self.continuation = Some(Continuation { query, offset: end, token });
            Ok(5 + count)
        } else {
            body[2 + count] = 0;
            self.continuation = None;
            Ok(3 + count)
        }
    }
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N], u16> {
    let (field, rest) = bytes.split_first_chunk().ok_or(INVALID_SIZE)?;
    *bytes = rest;
    Ok(*field)
}

fn sequence<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], u16> {
    Element::read(bytes).and_then(Element::sequence).map_err(|_| INVALID_SYNTAX)
}

fn search_pattern(bytes: &mut &[u8]) -> Result<u8, u16> {
    let mut pattern = sequence(bytes)?;
    if pattern.is_empty() {
        return Err(INVALID_SYNTAX);
    }
    let mut matches = (1 << RECORDS.len()) - 1;
    for _ in 0..12 {
        let uuid = Element::read(&mut pattern).map_err(|_| INVALID_SYNTAX)?;
        if uuid.kind != UUID {
            return Err(INVALID_SYNTAX);
        }
        for (index, record) in RECORDS.iter().enumerate() {
            if !record.has_uuid(uuid) {
                matches &= !(1 << index);
            }
        }
        if pattern.is_empty() {
            return Ok(matches);
        }
    }
    Err(INVALID_SYNTAX)
}

fn attribute_ids(bytes: &mut &[u8]) -> Result<u8, u16> {
    let mut ids = sequence(bytes)?;
    let mut mask = 0;
    while !ids.is_empty() {
        let element = Element::read(&mut ids).map_err(|_| INVALID_SYNTAX)?;
        let (low, high) = match (element.kind, element.value) {
            (UINT, [a, b]) => {
                let id = u16::from_be_bytes([*a, *b]);
                (id, id)
            }
            (UINT, [a, b, c, d]) => (u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d])),
            _ => return Err(INVALID_SYNTAX),
        };
        if high < low {
            return Err(INVALID_SYNTAX);
        }
        for (index, id) in ATTR_IDS.into_iter().enumerate() {
            if (low..=high).contains(&id) {
                mask |= 1 << index;
            }
        }
    }
    Ok(mask)
}

fn continuation(bytes: &[u8]) -> Result<Option<u16>, u16> {
    match bytes {
        [0] => Ok(None),
        [2, hi, lo] => Ok(Some(u16::from_be_bytes([*hi, *lo]))),
        [n, rest @ ..] if rest.len() == usize::from(*n) => Err(INVALID_CONTINUATION),
        _ => Err(INVALID_SIZE),
    }
}

fn handles(records: u8, limit: usize, body: &mut [u8]) -> Result<usize, u16> {
    let count = (records.count_ones() as usize).min(limit);
    let len = 4 + count * 4 + 1;
    let body = body.get_mut(..len).ok_or(INSUFFICIENT_RESOURCES)?;
    body[..2].copy_from_slice(&(count as u16).to_be_bytes());
    body[2..4].copy_from_slice(&(count as u16).to_be_bytes());
    let mut offset = 4;
    for (index, record) in RECORDS.iter().enumerate() {
        if records & (1 << index) != 0 && offset < len - 1 {
            body[offset..offset + 4].copy_from_slice(&record.handle.to_be_bytes());
            offset += 4;
        }
    }
    body[offset] = 0;
    Ok(len)
}
