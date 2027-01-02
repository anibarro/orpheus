//! The two input reports of the presenter remote (BT-4, 06 §4.3.1): a
//! keyboard and a consumer control, told apart by a report id.
//!
//! The format is the Bluetooth module's, as its SDP record gave it on
//! 2026-11-24 (docs/hw/bluetooth.md, "HID service seen from a host"), so
//! what is built here is ready for the command that feeds the module's
//! reports (BT-3, not known yet). The USB remote presents the same
//! descriptor: one report builder, one interrupt endpoint of 8 bytes, as
//! the keyboard of USB-5 has. That one keeps its own boot descriptor.

/// The module's report descriptor, byte for byte.
pub const DESCRIPTOR: [u8; 83] = [
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x06, // Usage (Keyboard)
    0xA1, 0x01, // Collection (Application)
    0x85, 0x01, //   Report Id (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x08, //   Report Count (8)
    0x05, 0x07, //   Usage Page (Keyboard/Keypad)
    0x19, 0xE0, //   Usage Minimum (Left Control)
    0x29, 0xE7, //   Usage Maximum (Right GUI)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x81, 0x02, //   Input (Data, Variable, Absolute): modifiers
    0x75, 0x08, //   Report Size (8)
    0x95, 0x01, //   Report Count (1)
    0x91, 0x03, //   Output (Constant): a byte nothing reads
    0x95, 0x03, //   Report Count (3)
    0x75, 0x08, //   Report Size (8)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, // Logical Maximum (255)
    0x05, 0x07, //   Usage Page (Keyboard/Keypad)
    0x19, 0x00, //   Usage Minimum (0)
    0x29, 0xFF, //   Usage Maximum (255)
    0x81, 0x00, //   Input (Data, Array): three keys
    0xC0, // End Collection
    0x05, 0x0C, // Usage Page (Consumer)
    0x09, 0x01, // Usage (Consumer Control)
    0xA1, 0x01, // Collection (Application)
    0x85, 0x02, //   Report Id (2)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x08, //   Report Count (8)
    0x09, 0xEA, //   Usage (Volume Decrement)
    0x09, 0xE9, //   Usage (Volume Increment)
    0x09, 0xE2, //   Usage (Mute)
    0x09, 0xCD, //   Usage (Play/Pause)
    0x09, 0xB6, //   Usage (Scan Previous Track)
    0x09, 0xB5, //   Usage (Scan Next Track)
    0x09, 0x83, //   Usage (Recall Last)
    0x09, 0xB4, //   Usage (Rewind)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0xC0, // End Collection
];

pub const KEYBOARD_ID: u8 = 1;
pub const MEDIA_ID: u8 = 2;
/// Longest report, id included.
pub const REPORT_MAX: usize = 5;

/// Bits of the consumer report (the descriptor's order).
pub mod media {
    pub const VOLUME_DOWN: u8 = 0x01;
    pub const VOLUME_UP: u8 = 0x02;
    pub const MUTE: u8 = 0x04;
    pub const PLAY_PAUSE: u8 = 0x08;
    pub const PREVIOUS: u8 = 0x10;
    pub const NEXT: u8 = 0x20;
}

/// One input report.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Report {
    /// Report 1: every key and modifier down now.
    Keys { modifiers: u8, keys: [u8; 3] },
    /// Report 2: every consumer key down now ([`media`]).
    Media(u8),
}

impl Report {
    pub const KEYS_RELEASED: Report = Report::Keys { modifiers: 0, keys: [0; 3] };
    pub const MEDIA_RELEASED: Report = Report::Media(0);

    #[must_use]
    pub const fn key(modifiers: u8, usage: u8) -> Report {
        Report::Keys { modifiers, keys: [usage, 0, 0] }
    }

    /// The report as sent, and its length.
    #[must_use]
    pub const fn bytes(&self) -> ([u8; REPORT_MAX], usize) {
        match *self {
            Report::Keys { modifiers, keys: [a, b, c] } => ([KEYBOARD_ID, modifiers, a, b, c], 5),
            Report::Media(m) => ([MEDIA_ID, m, 0, 0, 0], 2),
        }
    }

    /// A report as received; `None`: not one of these two.
    #[must_use]
    pub const fn parse(b: &[u8]) -> Option<Report> {
        match *b {
            [KEYBOARD_ID, modifiers, x, y, z] => Some(Report::Keys { modifiers, keys: [x, y, z] }),
            [MEDIA_ID, m] => Some(Report::Media(m)),
            _ => None,
        }
    }

    /// Nothing of its kind is down.
    #[must_use]
    pub const fn is_released(&self) -> bool {
        matches!(self, Report::Keys { modifiers: 0, keys: [0, 0, 0] } | Report::Media(0))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;

    /// The descriptor is the one read from the module. (The notes on the
    /// hardware are not in the repository: skipped in a clone without them.)
    #[test]
    fn is_the_modules() {
        let doc = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hw/bluetooth.md");
        let Ok(doc) = std::fs::read_to_string(doc) else {
            std::eprintln!("skipped: no {doc}");
            return;
        };
        let hex: String = DESCRIPTOR.iter().map(|b| std::format!("{b:02x}")).collect();
        assert!(doc.contains(&hex), "{hex}");
    }

    #[test]
    fn bytes_and_back() {
        for r in [
            Report::KEYS_RELEASED,
            Report::MEDIA_RELEASED,
            Report::key(0x02, 0x3E),
            Report::Media(media::NEXT),
        ] {
            let (b, n) = r.bytes();
            assert_eq!(Report::parse(&b[..n]), Some(r));
            assert_eq!(r.is_released(), b[1..n].iter().all(|&x| x == 0));
        }
        assert_eq!(Report::parse(&[]), None);
        assert_eq!(Report::parse(&[1, 0]), None);
        assert_eq!(Report::parse(&[3, 0]), None);
    }
}
