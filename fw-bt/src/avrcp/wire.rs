//! AVCTP 1.4 framing and the AVRCP 1.6.3 vendor-dependent AV/C envelope.

pub const CONTROL_PSM: u16 = 0x0017;
pub const MIN_MTU: usize = 48;
pub(super) const AVRCP: u16 = 0x110e;
const MAX_AVC: usize = 512;
const VENDOR_HEADER: usize = 10;
pub(super) const COMPANY: [u8; 3] = [0, 0x19, 0x58];
pub(super) const PANEL: u8 = 0x48;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Header {
    pub label: u8,
    pub response: bool,
    pub invalid_pid: bool,
    pub pid: u16,
}

pub(super) struct Message<'a> {
    pub header: Header,
    pub avc: &'a [u8],
}

struct Fragments {
    header: Header,
    sdu_len: usize,
    remaining: u8,
    len: usize,
}

pub(super) struct Decoder {
    bytes: [u8; MAX_AVC],
    partial: Option<Fragments>,
}

impl Decoder {
    pub const fn new() -> Self {
        Self { bytes: [0; MAX_AVC], partial: None }
    }

    pub fn reset(&mut self) {
        self.partial = None;
    }

    pub fn receive<'a>(&'a mut self, sdu: &'a [u8]) -> Option<Message<'a>> {
        let previous = self.partial.take();
        let (&first, body) = sdu.split_first()?;
        let label = first >> 4;
        let response = first & 2 != 0;
        let invalid_pid = first & 1 != 0;
        let header = |pid: &[u8; 2]| Header { label, response, invalid_pid, pid: u16::from_be_bytes(*pid) };
        match (first >> 2) & 3 {
            0 => {
                let (pid, avc) = body.split_first_chunk::<2>()?;
                if avc.len() <= MAX_AVC && (!invalid_pid || (response && avc.is_empty())) {
                    Some(Message { header: header(pid), avc })
                } else {
                    None
                }
            }
            1 if !invalid_pid => {
                let (&count, rest) = body.split_first()?;
                let (pid, avc) = rest.split_first_chunk::<2>()?;
                if count >= 2 && !avc.is_empty() {
                    self.bytes.get_mut(..avc.len())?.copy_from_slice(avc);
                    self.partial = Some(Fragments {
                        header: header(pid),
                        sdu_len: sdu.len(),
                        remaining: count - 1,
                        len: avc.len(),
                    });
                }
                None
            }
            packet_type @ (2 | 3) if !invalid_pid => {
                let mut fragments = previous?;
                let last = packet_type == 3;
                if fragments.header.label != label
                    || fragments.header.response != response
                    || last != (fragments.remaining == 1)
                    || sdu.len() > fragments.sdu_len
                    || (!last && sdu.len() != fragments.sdu_len)
                    || body.is_empty()
                {
                    return None;
                }
                let end = fragments.len + body.len();
                self.bytes.get_mut(fragments.len..end)?.copy_from_slice(body);
                if last {
                    Some(Message { header: fragments.header, avc: &self.bytes[..end] })
                } else {
                    fragments.len = end;
                    fragments.remaining -= 1;
                    self.partial = Some(fragments);
                    None
                }
            }
            _ => None,
        }
    }
}

pub(super) struct Wire<'a, F> {
    pub mtu: usize,
    pub send: &'a mut F,
}

impl<F: FnMut(&[u8])> Wire<'_, F> {
    pub fn avc(&mut self, label: u8, response: bool, avc: &[u8]) {
        self.message(Header { label, response, invalid_pid: false, pid: AVRCP }, avc, &[]);
    }

    pub fn avc_response(&mut self, label: u8, code: u8, operands: &[u8]) {
        self.message(Header { label, response: true, invalid_pid: false, pid: AVRCP }, &[code], operands);
    }

    pub fn invalid_pid(&mut self, command: Header) {
        self.message(Header { response: true, invalid_pid: true, ..command }, &[], &[]);
    }

    pub fn vendor(&mut self, label: u8, response: bool, code: u8, pdu: u8, params: &[u8]) {
        let [a, b, c] = COMPANY;
        let [hi, lo] = (params.len() as u16).to_be_bytes();
        let avc = [code, PANEL, 0, a, b, c, pdu, 0, hi, lo];
        self.message(Header { label, response, invalid_pid: false, pid: AVRCP }, &avc, params);
    }

    fn message(&mut self, header: Header, avc: &[u8], params: &[u8]) {
        let size = avc.len() + params.len();
        let base = header.label << 4 | (u8::from(header.response) << 1) | u8::from(header.invalid_pid);
        let fragmented = size + 3 > self.mtu;
        let header_size = 3 + usize::from(fragmented);
        let end = header_size + size;
        let mut packet = [0; MAX_AVC + 4];
        let (avc_bytes, param_bytes) = packet[header_size..end].split_at_mut(avc.len());
        avc_bytes.copy_from_slice(avc);
        param_bytes.copy_from_slice(params);

        let pid = header.pid.to_be_bytes();
        if !fragmented {
            packet[..3].copy_from_slice(&[base, pid[0], pid[1]]);
            (self.send)(&packet[..end]);
            return;
        }
        let count = 1 + (end - self.mtu).div_ceil(self.mtu - 1);
        packet[..4].copy_from_slice(&[base | 4, count as u8, pid[0], pid[1]]);
        (self.send)(&packet[..self.mtu]);
        // Reuse the previous fragment's last byte for the next header.
        let mut offset = self.mtu - 1;
        while offset + 1 < end {
            let next = (offset + self.mtu).min(end);
            packet[offset] = base | if next == end { 12 } else { 8 };
            (self.send)(&packet[offset..next]);
            offset = next - 1;
        }
    }
}

pub(super) struct Vendor<'a> {
    pub code: u8,
    pub pdu: u8,
    pub params: &'a [u8],
}

impl<'a> Vendor<'a> {
    pub fn parse(avc: &'a [u8]) -> Option<Self> {
        let ([code, PANEL, 0, a, b, c, pdu, packet_type, hi, lo], params) =
            avc.split_first_chunk::<VENDOR_HEADER>()?
        else {
            return None;
        };
        ([*a, *b, *c] == COMPANY
            && packet_type & 3 == 0
            && params.len() == usize::from(u16::from_be_bytes([*hi, *lo])))
        .then_some(Self { code: code & 0xf, pdu: *pdu, params })
    }
}
