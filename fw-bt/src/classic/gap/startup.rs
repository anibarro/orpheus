//! Cold initialization of an outgoing Classic HCI controller.

use orpheus_bt::Addr;

use super::super::hci::Buffers;

const RESET: u16 = 0x0c03;
const READ_FEATURES: u16 = 0x1003;
const READ_ADDRESS: u16 = 0x1009;
const SET_EVENT_MASK: u16 = 0x0c01;
const WRITE_SSP_MODE: u16 = 0x0c56;
const WRITE_INQUIRY_MODE: u16 = 0x0c45;
const READ_BUFFER_SIZE: u16 = 0x1005;

const THREE_SLOT: u64 = 1 << 0;
const FIVE_SLOT: u64 = 1 << 1;
const ENCRYPTION: u64 = 1 << 2;
const EDR_2_MBPS: u64 = 1 << 25;
const EDR_3_MBPS: u64 = 1 << 26;
const INQUIRY_RSSI: u64 = 1 << 30;
const BR_EDR_UNSUPPORTED: u64 = 1 << 37;
const EDR_THREE_SLOT: u64 = 1 << 39;
const EDR_FIVE_SLOT: u64 = 1 << 40;
const EXTENDED_INQUIRY: u64 = 1 << 48;
const PAUSE_ENCRYPTION: u64 = 1 << 42;
const SSP_CONTROLLER: u64 = 1 << 51;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Reset,
    Features,
    Address,
    EventMask,
    SimplePairing,
    InquiryMode,
    Buffers,
    Online,
    Shutdown,
    Off,
}

impl Step {
    fn opcode(self) -> Option<u16> {
        Some(match self {
            Self::Reset | Self::Shutdown => RESET,
            Self::Features => READ_FEATURES,
            Self::Address => READ_ADDRESS,
            Self::EventMask => SET_EVENT_MASK,
            Self::SimplePairing => WRITE_SSP_MODE,
            Self::InquiryMode => WRITE_INQUIRY_MODE,
            Self::Buffers => READ_BUFFER_SIZE,
            Self::Online | Self::Off => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reply {
    Other,
    Advanced,
    Stopped,
    Failed,
}

pub(super) struct Startup {
    step: Step,
    warm: bool,
    features: u64,
    pub(super) packet_types: u16,
    pub(super) buffers: Option<Buffers>,
    pub(super) addr: Option<Addr>,
}

impl Startup {
    pub(super) const fn cold() -> Self {
        Self { step: Step::Reset, warm: false, features: 0, packet_types: 0, buffers: None, addr: None }
    }

    pub(super) const fn warm(packet_types: u16) -> Self {
        Self { step: Step::Buffers, warm: true, packet_types, ..Self::cold() }
    }

    pub(super) fn restart(&self) -> Self {
        if self.warm { Self::warm(self.packet_types) } else { Self::cold() }
    }

    pub(super) const fn is_online(&self) -> bool {
        matches!(self.step, Step::Online)
    }

    pub(super) fn is_stopping(&self) -> bool {
        matches!(self.step, Step::Shutdown | Step::Off)
    }

    pub(super) fn shutdown(&mut self) {
        if !self.is_stopping() {
            self.step = Step::Shutdown;
            self.buffers = None;
            self.addr = None;
        }
    }

    pub(super) fn command(&self, payload: &mut [u8]) -> Option<(u16, usize)> {
        let opcode = self.step.opcode()?;
        let len = match self.step {
            Step::EventMask => {
                payload[..8].copy_from_slice(&event_mask(self.features).to_le_bytes());
                8
            }
            Step::SimplePairing => {
                payload[0] = 1;
                1
            }
            Step::InquiryMode => {
                payload[0] = if self.features & EXTENDED_INQUIRY != 0 { 2 } else { 1 };
                1
            }
            _ => 0,
        };
        Some((opcode, len))
    }

    pub(super) fn reply(&mut self, opcode: u16, status: u8, packet: &[u8]) -> Reply {
        if self.step.opcode() != Some(opcode) {
            return Reply::Other;
        }
        if self.step == Step::InquiryMode
            && matches!(status, 0x01 | 0x11)
            && matches!(packet, [0x0e | 0x0f, 4, _, _, _, _])
        {
            // Controllers can report a rejected optional command through either event.
            self.step = Step::Buffers;
            return Reply::Advanced;
        }
        // Successful initialization commands complete synchronously.
        let [0x0e, _, _, _, _, _, returned @ ..] = packet else { return Reply::Failed };
        if status != 0 {
            return Reply::Failed;
        }
        self.step = match (self.step, returned) {
            (Step::Reset, []) => Step::Features,
            (Step::Features, [a, b, c, d, e, f, g, h]) => {
                self.features = u64::from_le_bytes([*a, *b, *c, *d, *e, *f, *g, *h]);
                if self.features & BR_EDR_UNSUPPORTED != 0
                    || self.features & (SSP_CONTROLLER | ENCRYPTION) != (SSP_CONTROLLER | ENCRYPTION)
                {
                    return Reply::Failed;
                }
                self.packet_types = packet_types(self.features);
                Step::Address
            }
            (Step::Address, [a, b, c, d, e, f]) => {
                self.addr = Some(Addr([*a, *b, *c, *d, *e, *f]));
                Step::EventMask
            }
            (Step::EventMask, []) => Step::SimplePairing,
            (Step::SimplePairing, []) if self.features & (INQUIRY_RSSI | EXTENDED_INQUIRY) != 0 => {
                Step::InquiryMode
            }
            (Step::SimplePairing | Step::InquiryMode, []) => Step::Buffers,
            (Step::Buffers, _) => {
                self.buffers = Buffers::from_read_buffer_size(packet);
                if self.buffers.is_none() {
                    return Reply::Failed;
                }
                Step::Online
            }
            (Step::Shutdown, []) => {
                self.step = Step::Off;
                return Reply::Stopped;
            }
            _ => return Reply::Failed,
        };
        Reply::Advanced
    }
}

fn event_mask(features: u64) -> u64 {
    // Inquiry, connection and disconnection, auth, remote name, encryption,
    // hardware failure, PIN and link keys, and the SSP exchanges we consume.
    let codes = [
        0x01, 0x02, 0x03, 0x05, 0x06, 0x07, 0x08, 0x10, 0x16, 0x17, 0x18, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36,
    ];
    let mut mask = codes.into_iter().fold(0, |mask, code| mask | (1 << (code - 1)));
    if features & INQUIRY_RSSI != 0 {
        mask |= 1 << (0x22 - 1);
    }
    if features & EXTENDED_INQUIRY != 0 {
        mask |= 1 << (0x2f - 1);
    }
    if features & PAUSE_ENCRYPTION != 0 {
        mask |= 1 << (0x30 - 1);
    }
    mask
}

fn packet_types(features: u64) -> u16 {
    // Basic-rate bits opt in. EDR bits opt out for each slot count.
    let mut types = 0x3316;
    if features & THREE_SLOT != 0 {
        types |= 0x0c00; // DM3, DH3
    }
    if features & FIVE_SLOT != 0 {
        types |= 0xc000; // DM5, DH5
    }
    if features & EDR_2_MBPS != 0 {
        types &= !0x0002;
        if features & EDR_THREE_SLOT != 0 {
            types &= !0x0100;
        }
        if features & EDR_FIVE_SLOT != 0 {
            types &= !0x1000;
        }
    }
    if features & EDR_3_MBPS != 0 {
        types &= !0x0004;
        if features & EDR_THREE_SLOT != 0 {
            types &= !0x0200;
        }
        if features & EDR_FIVE_SLOT != 0 {
            types &= !0x2000;
        }
    }
    types
}
