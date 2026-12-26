//! Code in lent RAM, device side (02 §3.8): the USB sound card's packet
//! handler. What is done in which order, and why, is
//! `orpheus_pager::overlay`, the same code that the host tests drive against
//! a model of the machine; this is the machine.
//!
//! * **NOR**: [`nor::read`], as every thread-mode read. The pager may read
//!   lines for the card task's executor in between; the arbitration is
//!   `orpheus_pager::bus` (transactions of 256 bytes with interrupts masked,
//!   and a turn of the pager's inside one is an error, not wrong bytes).
//! * **MPU**: [`pager::lend_region`] and its companions (resident).
//! * **Interrupt**: [`usb::shutdown`] (off in the NVIC, the controller in
//!   reset), then [`iso::clear_handler`]. A packet's DMA begins and ends
//!   inside the handler, so none runs in thread mode.
//! * What it cannot do: the MPU does not see DMA. The lent memory's buffers
//!   lie above the overlay, away from what an overlong transfer would hit.

use core::marker::PhantomData;

use atj2157_pac::irq;
use orpheus_pager::overlay::{self, Hw};
pub use orpheus_pager::overlay::{Refused, Stored, Window};

use crate::usb::{self, iso};
use crate::{interrupt, nor, pager, rt};

/// The machine with the overlay's memory. Not `Send`: whoever loads an
/// overlay drops it, in thread mode.
pub struct Machine<'a> {
    mem: &'a mut [u8],
    thread_only: PhantomData<*mut ()>,
}

/// A loaded packet handler; dropping it ends it, then the borrow of the
/// memory.
pub type Overlay<'a> = overlay::Overlay<Machine<'a>>;

/// Load the overlay `stored` (from the slot header), linked at
/// `addr..addr + len`, into `mem`: exactly that place.
pub fn load(mem: &mut [u8], stored: Stored, linked: (u32, u32)) -> Result<Overlay<'_>, Refused> {
    overlay::Overlay::load(Machine { mem, thread_only: PhantomData }, stored, linked)
}

impl Hw for Machine<'_> {
    fn context_ok(&self) -> bool {
        !rt::in_handler_mode() && interrupt::masked_by_cs(irq::USB)
    }

    fn place(&self) -> u32 {
        self.mem.as_ptr() as u32
    }

    fn memory(&mut self) -> &mut [u8] {
        self.mem
    }

    fn crc32(bytes: &[u8]) -> u32 {
        orpheus_proto::hash::crc32(bytes)
    }

    fn read(&mut self, at: u32) -> bool {
        nor::read(at, self.mem).is_ok()
    }

    fn take_region(&mut self, rbar: u32, rasr: u32) -> bool {
        pager::lend_region(rbar, rasr)
    }

    fn set_region(&mut self, rbar: u32, rasr: u32) {
        pager::set_lent_region(rbar, rasr);
    }

    fn give_region(&mut self) {
        pager::return_region();
    }

    fn sync(&mut self) {
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }

    fn stop_source(&mut self) {
        usb::shutdown();
    }

    fn bind(&mut self, handler: u32) {
        if handler == 0 {
            iso::clear_handler();
        } else {
            // (`Overlay::start` found it in the overlay.)
            iso::bind(handler as usize);
        }
    }
}
