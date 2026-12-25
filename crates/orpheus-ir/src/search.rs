//! Codes to try on a device whose remote is unknown: "power" of each
//! device number of a protocol, one after the other, until it reacts.
//!
//! First come the power codes of the built-in remotes ([`Set::Known`]).
//! The other sets go through every device number with the function numbers
//! that are power on the devices these protocols are known from
//! (`layouts`) and, for NEC, where every maker chose its own, a list of
//! numbers that is no more than a guess at good ones.

use crate::layouts::LAYOUTS;
use crate::proto::{Code, Protocol};
use crate::remote::{Kind, Remote};
use crate::signal::Signal;

/// What a search goes through.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Set {
    /// The power codes of the built-in remotes.
    Known,
    /// Every device of a protocol, with the likely functions.
    All(Protocol),
}

impl Set {
    pub const ALL: [Set; 10] = [
        Set::Known,
        Set::All(Protocol::Nec),
        Set::All(Protocol::Samsung),
        Set::All(Protocol::Sirc12),
        Set::All(Protocol::Sirc15),
        Set::All(Protocol::Rc5),
        Set::All(Protocol::Rc6),
        Set::All(Protocol::Panasonic),
        Set::All(Protocol::Jvc),
        Set::All(Protocol::Sharp),
    ];

    /// Device numbers and functions, the likeliest function first.
    const fn ranges(self) -> (u16, &'static [u8]) {
        match self {
            Set::Known => (0, &[]),
            Set::All(p) => match p {
                Protocol::Rc5 => (32, &[12]),
                Protocol::Rc6 => (256, &[12]),
                Protocol::Sirc12 => (32, &[21, 46, 47]),
                Protocol::Sirc15 | Protocol::Sirc20 => (256, &[21]),
                Protocol::Samsung => (256, &[2]),
                Protocol::Panasonic | Protocol::Kaseikyo => (256, &[61]),
                Protocol::Jvc => (256, &[23]),
                Protocol::Sharp => (32, &[22]),
                Protocol::Nec | Protocol::Nec2 => (256, &[8, 0x12, 2, 0, 0x45, 0x0A, 0x10, 0x40]),
            },
        }
    }

    /// How many codes it has.
    #[must_use]
    pub fn count(self) -> u16 {
        match self {
            Set::Known => KNOWN.len() as u16,
            Set::All(_) => {
                let (devices, functions) = self.ranges();
                devices * functions.len() as u16
            }
        }
    }

    /// Code number `i`.
    #[must_use]
    pub fn code(self, i: u16) -> Option<Code> {
        if i >= self.count() {
            return None;
        }
        match self {
            Set::Known => KNOWN.get(usize::from(i)).copied(),
            Set::All(p) => {
                let (devices, functions) = self.ranges();
                let f = functions.get(usize::from(i / devices))?;
                Some(Code::new(p, i % devices, None, u16::from(*f)))
            }
        }
    }
}

/// The power codes of `layouts` (a test compares them).
const KNOWN: [Code; 9] = [
    Code::new(Protocol::Samsung, 7, None, 2),
    Code::new(Protocol::Nec, 4, None, 8),
    Code::new(Protocol::Sirc12, 1, None, 21),
    Code::new(Protocol::Panasonic, 128, None, 61),
    Code::new(Protocol::Rc5, 0, None, 12),
    Code::new(Protocol::Rc5, 16, None, 12),
    Code::new(Protocol::Rc5, 20, None, 12),
    Code::new(Protocol::Nec, 0x4E87, None, 0x3A),
    Code::new(Protocol::Nec, 0x4E87, None, 0x39),
];

/// The power codes of the built-in remotes, read from their texts.
pub fn known(r: &mut Remote, s: &mut Signal, mut f: impl FnMut(Code)) {
    for l in &LAYOUTS {
        let text = l.text.as_bytes();
        if r.parse(text, false, s).is_ok() {
            for b in r.buttons() {
                if let Kind::Code(c) = b.kind
                    && matches!(b.name.of(text), b"Power" | b"On" | b"Off")
                {
                    f(c);
                }
            }
        }
    }
}
