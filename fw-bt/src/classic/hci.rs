//! Packet-based HCI ACL for one BR/EDR connection. HCI packets begin at the
//! header defined by Core Vol 4 Part E, after any transport packet indicator.

pub(crate) const ACL_HEADER: usize = 4;
const L2CAP_HEADER: usize = 4;
pub const MAX_L2CAP_PAYLOAD: usize = 672;
const MAX_PDU: usize = L2CAP_HEADER + MAX_L2CAP_PAYLOAD;
pub(crate) const MAX_ACL_PACKET: usize = ACL_HEADER + MAX_PDU;
pub(super) const DISCONNECTION_COMPLETE: u8 = 0x05;
pub(super) const HARDWARE_ERROR: u8 = 0x10;
pub(super) const NUMBER_OF_COMPLETED_PACKETS: u8 = 0x13;
const FIRST_RELIABLE: u16 = 0b00 << 12;
const CONTINUATION: u16 = 0b01 << 12;
const FIRST_FLUSHABLE: u16 = 0b10 << 12;

/// HCI Read Buffer Size, including its parameter length.
pub const READ_BUFFER_SIZE: [u8; 3] = [0x05, 0x10, 0];

pub(crate) fn command_bytes(header: &[u8]) -> Option<usize> {
    header.get(2).map(|&len| 3 + usize::from(len))
}

pub(crate) fn event_bytes(header: &[u8]) -> Option<usize> {
    header.get(1).map(|&len| 2 + usize::from(len))
}

pub(crate) fn acl_bytes(header: &[u8]) -> Option<usize> {
    let len = header.get(2..ACL_HEADER)?;
    Some(ACL_HEADER + usize::from(u16::from_le_bytes([len[0], len[1]])))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle(u16);

impl Handle {
    #[must_use]
    pub const fn value(self) -> u16 {
        self.0
    }

    #[must_use]
    pub const fn new(value: u16) -> Option<Self> {
        if value <= 0x0eff { Some(Self(value)) } else { None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buffers {
    packet_size: u16,
    packet_count: u16,
}

impl Buffers {
    #[must_use]
    pub const fn new(packet_size: u16, packet_count: u16) -> Option<Self> {
        if packet_size != 0 && packet_count != 0 { Some(Self { packet_size, packet_count }) } else { None }
    }

    /// Parse the successful Command Complete for Read Buffer Size.
    #[must_use]
    pub fn from_read_buffer_size(event: &[u8]) -> Option<Self> {
        let [0x0e, 11, _, 0x05, 0x10, 0, lo, hi, _, count_lo, count_hi, _, _] = *event else {
            return None;
        };
        Self::new(u16::from_le_bytes([lo, hi]), u16::from_le_bytes([count_lo, count_hi]))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    NoLink,
    InvalidCid,
    TooLong,
    OutputTooSmall,
    MalformedPacket,
    UnexpectedFragment,
    InvalidCredits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Traffic {
    /// Reliable traffic, including signaling, SDP and AVRCP.
    Control,
    /// Time-sensitive A2DP media, eligible for automatic controller flushing.
    Media,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Other,
    Completed(u16),
    Disconnected { handle: Handle, reason: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sdu<'a> {
    pub cid: u16,
    pub bytes: &'a [u8],
}

struct TxPdu {
    bytes: [u8; MAX_PDU],
    len: usize,
    offset: usize,
}

impl TxPdu {
    const fn new() -> Self {
        Self { bytes: [0; MAX_PDU], len: 0, offset: 0 }
    }

    fn clear(&mut self) {
        self.len = 0;
        self.offset = 0;
    }

    fn enqueue(&mut self, cid: u16, payload: &[u8]) -> Result<(), Error> {
        if self.len != 0 {
            return Err(Error::Busy);
        }
        if cid == 0 {
            return Err(Error::InvalidCid);
        }
        if payload.len() > MAX_L2CAP_PAYLOAD {
            return Err(Error::TooLong);
        }
        self.len = L2CAP_HEADER + payload.len();
        self.bytes[..2].copy_from_slice(&(payload.len() as u16).to_le_bytes());
        self.bytes[2..4].copy_from_slice(&cid.to_le_bytes());
        self.bytes[L2CAP_HEADER..self.len].copy_from_slice(payload);
        Ok(())
    }
}

struct RxPdu {
    bytes: [u8; MAX_PDU],
    len: usize,
    started: bool,
}

impl RxPdu {
    const fn new() -> Self {
        Self { bytes: [0; MAX_PDU], len: 0, started: false }
    }

    fn clear(&mut self) {
        self.len = 0;
        self.started = false;
    }

    fn receive(&mut self, first: bool, fragment: &[u8]) -> Result<Option<Sdu<'_>>, Error> {
        if first {
            self.len = 0;
        } else if !self.started {
            return Err(Error::UnexpectedFragment);
        }
        // Only a valid incomplete PDU can retain reassembly state.
        self.started = false;
        let end = self.len + fragment.len();
        self.bytes.get_mut(self.len..end).ok_or(Error::TooLong)?.copy_from_slice(fragment);
        self.len = end;
        if end < L2CAP_HEADER {
            self.started = true;
            return Ok(None);
        }
        let [lo, hi, cid_lo, cid_hi] = *self.bytes.first_chunk::<4>().unwrap();
        let cid = u16::from_le_bytes([cid_lo, cid_hi]);
        let size = usize::from(u16::from_le_bytes([lo, hi]));
        if cid == 0 {
            return Err(Error::InvalidCid);
        }
        if size > MAX_L2CAP_PAYLOAD {
            return Err(Error::TooLong);
        }
        let expected = L2CAP_HEADER + size;
        if end > expected {
            return Err(Error::MalformedPacket);
        }
        if end == expected {
            Ok(Some(Sdu { cid, bytes: &self.bytes[L2CAP_HEADER..end] }))
        } else {
            self.started = true;
            Ok(None)
        }
    }
}

/// Single-link packet-based ACL flow control. The caller attaches an
/// established BR/EDR ACL handle and supplies the controller's buffer limits.
pub struct AclLink {
    buffers: Buffers,
    handle: Option<Handle>,
    outstanding: u16,
    control: TxPdu,
    media: TxPdu,
    rx: RxPdu,
}

impl AclLink {
    #[must_use]
    pub const fn new(buffers: Buffers) -> Self {
        Self {
            buffers,
            handle: None,
            outstanding: 0,
            control: TxPdu::new(),
            media: TxPdu::new(),
            rx: RxPdu::new(),
        }
    }

    /// Reserve the packet buffers before the controller reports its ACL limits.
    pub(super) const fn dormant() -> Self {
        Self::new(Buffers { packet_size: 0, packet_count: 0 })
    }

    pub(super) fn reset_for_connection(&mut self, buffers: Buffers, handle: Handle) {
        self.reset();
        self.buffers = buffers;
        self.handle = Some(handle);
    }

    pub fn attach(&mut self, handle: Handle) -> Result<(), Error> {
        if self.handle.is_some() {
            return Err(Error::Busy);
        }
        self.handle = Some(handle);
        Ok(())
    }

    /// Reset local ownership after a controller reset or successful HCI
    /// disconnection. Keep the handle attached while Disconnect is pending.
    pub fn reset(&mut self) {
        self.handle = None;
        self.outstanding = 0;
        self.control.clear();
        self.media.clear();
        self.rx.clear();
    }

    #[must_use]
    pub const fn available_credits(&self) -> u16 {
        self.buffers.packet_count - self.outstanding
    }

    #[must_use]
    pub(crate) const fn tx_idle(&self) -> bool {
        self.tx_idle_with_media(true)
    }

    pub(crate) const fn tx_idle_with_media(&self, allow_new_media: bool) -> bool {
        self.outstanding == 0 && self.control.len == 0 && !self.media_pending(allow_new_media)
    }

    pub(crate) const fn media_pending(&self, allow_new_media: bool) -> bool {
        self.media.offset != 0 || (allow_new_media && self.media.len != 0)
    }

    pub fn enqueue(&mut self, traffic: Traffic, cid: u16, payload: &[u8]) -> Result<(), Error> {
        if self.handle.is_none() {
            return Err(Error::NoLink);
        }
        match traffic {
            Traffic::Control => &mut self.control,
            Traffic::Media => &mut self.media,
        }
        .enqueue(cid, payload)
    }

    /// Discard an unstarted media PDU. A partial PDU must finish or be
    /// flushed by the controller on link teardown. Return true only if an
    /// entire buffered PDU was discarded before the first fragment.
    pub fn discard_media(&mut self) -> bool {
        if self.media.len == 0 || self.media.offset != 0 {
            return false;
        }
        self.media.clear();
        true
    }

    pub(super) fn oversized_unstarted_control(&self, cid: u16, mtu: usize) -> bool {
        let control = &self.control;
        control.offset == 0 && control.len > L2CAP_HEADER + mtu && control.bytes[2..4] == cid.to_le_bytes()
    }

    /// Drop a staged control PDU identified by its destination CID before
    /// the first ACL fragment is accepted.
    pub(super) fn discard_unstarted_control(&mut self, stale: impl FnOnce(u16) -> bool) {
        let control = &mut self.control;
        if control.len != 0
            && control.offset == 0
            && stale(u16::from_le_bytes([control.bytes[2], control.bytes[3]]))
        {
            control.clear();
        }
    }

    /// Offer one ACL packet. Only a successful send consumes a credit and
    /// moves the PDU offset. The send callback copies or accepts the packet
    /// before returning true. An unstarted media PDU leaves one credit for
    /// control when the controller has multiple buffers.
    pub fn send_next(
        &mut self,
        packet: &mut [u8],
        send: &mut impl FnMut(&[u8]) -> bool,
    ) -> Result<bool, Error> {
        self.send_next_with_media(packet, true, send).map(|sent| sent.is_some())
    }

    /// Prioritize signaling without interrupting an ACL PDU in flight.
    pub(crate) fn send_next_with_media(
        &mut self,
        packet: &mut [u8],
        allow_new_media: bool,
        send: &mut impl FnMut(&[u8]) -> bool,
    ) -> Result<Option<Traffic>, Error> {
        let Some(handle) = self.handle else { return Ok(None) };
        let credits = self.available_credits();
        if credits == 0 {
            return Ok(None);
        }
        let (pdu, traffic, first_flag) = if self.media.offset != 0 {
            (&mut self.media, Traffic::Media, FIRST_FLUSHABLE)
        } else if self.control.len != 0 {
            (&mut self.control, Traffic::Control, FIRST_RELIABLE)
        } else if allow_new_media && self.media.len != 0 && (credits > 1 || self.buffers.packet_count == 1) {
            (&mut self.media, Traffic::Media, FIRST_FLUSHABLE)
        } else {
            return Ok(None);
        };
        let capacity = packet.len().saturating_sub(ACL_HEADER).min(usize::from(self.buffers.packet_size));
        if capacity == 0 {
            return Err(Error::OutputTooSmall);
        }
        let len = capacity.min(pdu.len - pdu.offset);
        let flags = if pdu.offset == 0 { first_flag } else { CONTINUATION };
        packet[..2].copy_from_slice(&(handle.0 | flags).to_le_bytes());
        packet[2..4].copy_from_slice(&(len as u16).to_le_bytes());
        packet[ACL_HEADER..ACL_HEADER + len].copy_from_slice(&pdu.bytes[pdu.offset..pdu.offset + len]);
        if !send(&packet[..ACL_HEADER + len]) {
            return Ok(None);
        }
        self.outstanding += 1;
        pdu.offset += len;
        if pdu.offset == pdu.len {
            pdu.clear();
        }
        Ok(Some(traffic))
    }

    pub fn receive(&mut self, packet: &[u8]) -> Result<Option<Sdu<'_>>, Error> {
        let ([lo, hi, len_lo, len_hi], fragment) =
            packet.split_first_chunk::<ACL_HEADER>().ok_or(Error::MalformedPacket)?;
        let flags = u16::from_le_bytes([*lo, *hi]);
        let handle = Handle::new(flags & 0x0fff);
        if handle.is_none() || handle != self.handle {
            return Ok(None);
        }
        if fragment.len() != usize::from(u16::from_le_bytes([*len_lo, *len_hi])) {
            self.rx.clear();
            return Err(Error::MalformedPacket);
        }
        match flags & 0xf000 {
            FIRST_FLUSHABLE => self.rx.receive(true, fragment),
            CONTINUATION => self.rx.receive(false, fragment),
            _ => {
                self.rx.clear();
                Err(Error::MalformedPacket)
            }
        }
    }

    pub fn event(&mut self, packet: &[u8]) -> Result<Event, Error> {
        let ([code, len], body) = packet.split_first_chunk::<2>().ok_or(Error::MalformedPacket)?;
        if usize::from(*len) != body.len() {
            return Err(Error::MalformedPacket);
        }
        match (*code, body) {
            (NUMBER_OF_COMPLETED_PACKETS, [count, entries @ ..])
                if entries.len() == usize::from(*count) * 4 =>
            {
                let mut completed = None;
                for &[lo, hi, count_lo, count_hi] in entries.as_chunks::<4>().0 {
                    let handle = Handle::new(u16::from_le_bytes([lo, hi]));
                    if handle.is_some() && handle == self.handle {
                        if completed.is_some() {
                            return Err(Error::InvalidCredits);
                        }
                        completed = Some(u16::from_le_bytes([count_lo, count_hi]));
                    }
                }
                if let Some(completed) = completed {
                    self.outstanding =
                        self.outstanding.checked_sub(completed).ok_or(Error::InvalidCredits)?;
                    return Ok(Event::Completed(completed));
                }
            }
            (0x05, [status, lo, hi, reason]) => {
                if *status == 0
                    && let Some(handle) = self.handle
                    && handle.0 == u16::from_le_bytes([*lo, *hi])
                {
                    self.reset();
                    return Ok(Event::Disconnected { handle, reason: *reason });
                }
            }
            (NUMBER_OF_COMPLETED_PACKETS | 0x05, _) => return Err(Error::MalformedPacket),
            _ => {}
        }
        Ok(Event::Other)
    }
}
