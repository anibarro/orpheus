//! orpheus-meas (MEAS-2, 07 §5.11): measurement runs with the USB cable
//! out: a plan from the card is worked off step by step while the
//! workstation records the jack and the card takes a log.
//!
//! `no_std`, no allocator, no `core::fmt`. The parts:
//!
//! * [`plan`]: the plan file, checked as a whole before anything of it is
//!   used (and written here too, for the host and the tests);
//! * [`engine`]: what happens when. It acts through [`Player`], which has
//!   no way to switch the player off and none to the charger or a
//!   regulator: what a run may not do cannot be written down in it;
//! * [`log`]: a row every ten seconds and the run's events;
//! * [`card`]: the files under `/.orpheus/meas/`.
//!
//! The firmware's part (`fw/firmware/src/meas.rs`) feeds the engine once a
//! second and carries out what it asks for; the tests do the same with a
//! simulated player.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(any(test, feature = "sim"))]
extern crate std;

pub mod card;
pub mod engine;
pub mod log;
pub mod plan;
#[cfg(feature = "sim")]
pub mod sim;

pub use engine::{Engine, Now, Player, Sound, Work};
pub use plan::{Header, Kind, Plan, Step};
