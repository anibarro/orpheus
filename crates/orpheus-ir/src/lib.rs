//! orpheus-ir (JACK-2, 05 §7.18): infrared remote-control codes for an LED
//! pair in the headphone jack.
//!
//! `no_std`, no allocator, no `core::fmt`. The parts:
//!
//! * [`proto`]: codes (protocol, device, function) and their encoders;
//! * [`signal`]: a code as mark and space times: a part sent once and a
//!   part repeated while the key is held;
//! * [`carrier`]: a signal handed to the jack output engine
//!   (`orpheus_jack::keyed`), which makes the carrier;
//! * [`remote`]: a remote's buttons read from a file: this project's own
//!   text format ([`own`]), Pronto hex ([`pronto`]), LIRC `.conf`
//!   ([`lirc`]) and CSV of protocol, device and function ([`csv`]);
//! * [`layouts`]: the built-in remotes; [`search`]: power codes to try on
//!   an unknown device; [`deck`]: everything the IR app holds (the open
//!   remote, what is being sent, macros, the search);
//! * `receiver` (feature `receiver`, host only): a demodulator and a
//!   decoder to check all of it.
//!
//! # Sources
//!
//! Everything here is written from published descriptions; no code and no
//! code database of another project was used.
//!
//! * Encoder timings: San Bergmans, *IR Remote Control Theory*
//!   (sbprojects.net: NEC, SIRC, RC-5, RC-6, JVC, Sharp); Samsung and
//!   Panasonic/Kaseikyo, which it does not cover, from the IRP notations
//!   of the JP1 Remotes wiki (hifi-remote.com: NECx2, Panasonic,
//!   Kaseikyo). Frame periods it does not give (NEC 108 ms, RC-5 114 ms,
//!   RC-6 107 ms) are the IRP notations' too.
//! * The decoder's timings (`receiver`): the JP1 IRP notations throughout.
//! * RC-5 systems and commands: Philips' tables as given by Wikipedia,
//!   "RC-5". (The command table on sbprojects.net has standby, mute and
//!   volume at other numbers; it was not used.)
//! * Pronto hex: "Pronto IR Formats" on the JP1 Remotes wiki.
//! * LIRC: the documented file format (`lircd.conf(5)`), not LIRC's source.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(any(test, feature = "receiver"))]
extern crate std;

pub mod carrier;
pub mod csv;
pub mod deck;
pub mod layouts;
pub mod lirc;
pub mod own;
pub mod pronto;
pub mod proto;
#[cfg(any(test, feature = "receiver"))]
pub mod receiver;
pub mod remote;
pub mod search;
pub mod signal;
pub mod text;

pub use deck::Deck;
pub use proto::{Code, CodeError, Protocol};
pub use remote::{Button, Kind, Remote, Span};
pub use signal::Signal;
