//! The media keys: a HID consumer-control interface (HID 1.11; HID Usage
//! Tables, page 0x0C), one byte per report, one bit per key.

/// HID class code, and its descriptor types.
pub const CLASS: u8 = 0x03;
pub const DESC_HID: u8 = 0x21;
pub const DESC_REPORT: u8 = 0x22;

/// Class requests (HID 1.11 §7.2).
pub const GET_REPORT: u8 = 0x01;
pub const GET_IDLE: u8 = 0x02;
pub const SET_IDLE: u8 = 0x0A;

/// Report bytes.
pub const REPORT_LEN: usize = 1;

/// A key of the player as the computer sees it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Key {
    VolumeUp = 1 << 0,
    VolumeDown = 1 << 1,
    Mute = 1 << 2,
    PlayPause = 1 << 3,
    Next = 1 << 4,
    Previous = 1 << 5,
}

impl Key {
    pub const ALL: [Key; 6] =
        [Key::VolumeUp, Key::VolumeDown, Key::Mute, Key::PlayPause, Key::Next, Key::Previous];
    /// The report while the key is held; released: 0.
    #[must_use]
    pub const fn report(self) -> u8 {
        self as u8
    }
    /// Consumer-page usage.
    #[must_use]
    pub const fn usage(self) -> u8 {
        match self {
            Key::VolumeUp => 0xE9,
            Key::VolumeDown => 0xEA,
            Key::Mute => 0xE2,
            Key::PlayPause => 0xCD,
            Key::Next => 0xB5,
            Key::Previous => 0xB6,
        }
    }
}

/// Report descriptor: six one-bit inputs in [`Key::ALL`]'s order, two bits
/// of padding.
pub const REPORT_DESCRIPTOR: [u8; 33] = [
    0x05, 0x0C, // Usage Page (Consumer)
    0x09, 0x01, // Usage (Consumer Control)
    0xA1, 0x01, // Collection (Application)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x06, //   Report Count (6)
    0x09, 0xE9, //   Usage (Volume Increment)
    0x09, 0xEA, //   Usage (Volume Decrement)
    0x09, 0xE2, //   Usage (Mute)
    0x09, 0xCD, //   Usage (Play/Pause)
    0x09, 0xB5, //   Usage (Scan Next Track)
    0x09, 0xB6, //   Usage (Scan Previous Track)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x01, //   Input (Constant)
    0xC0, // End Collection
];

/// The HID descriptor's body: 1.11, no country, one report descriptor.
pub const HID_DESCRIPTOR: [u8; 7] = [0x11, 0x01, 0, 1, DESC_REPORT, REPORT_DESCRIPTOR.len() as u8, 0];

#[cfg(test)]
mod tests {
    use super::*;

    /// The descriptor's usages are [`Key::ALL`]'s in bit order, its input
    /// items make whole bytes, its collection closes.
    #[test]
    fn the_descriptor_says_what_the_reports_hold() {
        let d = &REPORT_DESCRIPTOR;
        let (mut i, mut depth, mut size, mut count, mut bits) = (0, 0, 0u32, 0u32, 0u32);
        let mut usages = std::vec::Vec::new();
        while i < d.len() {
            let n = usize::from(d[i] & 3);
            assert!(i + n < d.len());
            let v = if n == 0 { 0 } else { u32::from(d[i + 1]) };
            match d[i] & 0xFC {
                0xA0 => {
                    depth += 1;
                    usages.clear();
                }
                0xC0 => depth -= 1,
                0x74 => size = v,
                0x94 => count = v,
                0x08 => usages.push(v as u8),
                0x80 => bits += size * count,
                _ => {}
            }
            i += 1 + n;
        }
        assert_eq!((depth, bits), (0, 8 * REPORT_LEN as u32));
        assert_eq!(usages, Key::ALL.map(Key::usage));
        for (i, k) in Key::ALL.iter().enumerate() {
            assert_eq!(k.report(), 1 << i);
        }
    }
}
