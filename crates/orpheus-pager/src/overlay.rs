//! Code that is in RAM only while a mode lasts (M16, 02 §3.8): the USB
//! sound card's packet handler. Its place is memory lent from the mode pool
//! (02 §1.3), its image a page of the slot that the pager never maps.
//!
//! The order is the point here, so it is written once, as the code that
//! runs on the device, over a small trait ([`Hw`]) the tests implement as a
//! model of the machine:
//!
//! ```text
//! load   context, header, place · region: write, no execute · read the NOR ·
//!        CRC over the RAM copy · barrier · region: execute, no write
//! start  the handler lies in the overlay and is not filled over · bind it
//! drop   stop the source of the interrupt · forget the handler · barrier ·
//!        region back to the pager · fill the memory with undefined
//!        instructions
//! ```
//!
//! An [`Overlay`] exists only between a load that found everything right and
//! its drop; it holds the memory ([`Hw`] borrows it), so the loan cannot end
//! first. All of it runs in thread mode: there no handler is active, whatever
//! its priority. A task of the interrupt executor may run while a handler of
//! a lower priority is suspended halfway, and must never remove one.
//!
//! **The MPU.** The overlay takes the pager's last pool region
//! ([`crate::PagerCore::lend_region`]) for as long as it is loaded. On ARMv7-M
//! the highest-numbered region that holds an address decides, and a
//! disabled sub-region does not hold it: the lower regions are asked, then
//! the default map. Region 7, the only higher one, is SRAM3's RAM half
//! ([`mpu::RAM_REGION`], `0x304000–0x307FFF`); an overlay lies in SRAM0
//! ([`Window::new`]), so region 7 never decides about it. Of the lower ones the pool
//! regions map only `0x200000–0x3FFFFF`, and region 0's sub-region over
//! SRAM0 is disabled. So the rest of the 8 KiB stays what it is, plain RAM of
//! the default map.

use crate::{LINE_SIZE, LINES_PER_PAGE, PAGE_SIZE, mpu};

/// SRAM0, where an overlay may lie.
pub const RAM: u32 = 0x0010_0000;
pub const RAM_END: u32 = 0x0013_8000;
/// Region 7 and the pager's windows are elsewhere (the module's text).
const _: () = assert!(RAM_END <= crate::CODE_WIN && RAM_END <= mpu::RAM_RBAR);

/// `UDF #0xDE`, twice: what stays in the memory after an overlay.
pub const FILL: u32 = 0xDEDE_DEDE;

/// Where an overlay lies: one region of 8 KiB of which only the overlay's
/// own 1 KiB sub-regions are enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    addr: u32,
    len: u32,
}

/// What the region allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// While it is filled: read and write, no execution.
    Loading,
    /// While it may run: read and execute, no writing.
    Live,
}

impl Window {
    /// `None`: not aligned to a sub-region, empty, over an 8 KiB boundary
    /// or not in SRAM0.
    #[must_use]
    pub const fn new(addr: u32, len: u32) -> Option<Self> {
        if !addr.is_multiple_of(LINE_SIZE) || !len.is_multiple_of(4) || len == 0 || len > PAGE_SIZE {
            return None;
        }
        if addr < RAM || addr >= RAM_END || len > RAM_END - addr || addr % PAGE_SIZE + len > PAGE_SIZE {
            return None;
        }
        Some(Self { addr, len })
    }

    #[must_use]
    pub const fn addr(self) -> u32 {
        self.addr
    }

    #[must_use]
    pub const fn len(self) -> u32 {
        self.len
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Where it begins in `len` bytes of memory at `base`; `None`: it does
    /// not lie in them.
    #[must_use]
    pub const fn offset_in(self, base: u32, len: u32) -> Option<u32> {
        let off = self.addr.wrapping_sub(base);
        if self.addr >= base && off <= len && self.len <= len - off { Some(off) } else { None }
    }

    /// `RBAR` of the region.
    #[must_use]
    pub const fn rbar(self) -> u32 {
        self.addr & !(PAGE_SIZE - 1)
    }

    /// Sub-region disable mask: all but the overlay's.
    #[must_use]
    #[inline(always)]
    pub const fn srd(self) -> u8 {
        let first = self.addr % PAGE_SIZE / LINE_SIZE;
        let end = (self.addr % PAGE_SIZE + self.len).div_ceil(LINE_SIZE);
        let (mut i, mut off) = (0, 0u8);
        while i < LINES_PER_PAGE {
            if i < first || i >= end {
                off |= 1 << i;
            }
            i += 1;
        }
        off
    }

    /// `RASR` of the region.
    #[must_use]
    #[inline(always)]
    pub const fn rasr(self, a: Access) -> u32 {
        let (ap, xn) = match a {
            Access::Loading => (mpu::AP_RW, true),
            Access::Live => (mpu::AP_RO, false),
        };
        mpu::rasr(PAGE_SIZE.trailing_zeros(), ap, mpu::POOL_ATTR, xn, self.srd())
    }

    /// Whether `f`, a Thumb function's address, begins in the overlay.
    #[must_use]
    pub const fn holds(self, f: u32) -> bool {
        let at = (f & !1).wrapping_sub(self.addr);
        f & 1 == 1 && at <= self.len - 2
    }
}

/// The overlay as the slot header describes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stored {
    /// NOR address of its page.
    pub nor: u32,
    /// Where it runs, its bytes and their CRC-32; all 0: the slot has none.
    pub addr: u32,
    pub len: u32,
    pub crc: u32,
}

/// Why there is no overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not called from thread mode, or the interrupt it is for is one that
    /// the critical section does not mask.
    Context,
    /// The slot has none.
    Missing,
    /// The slot's is not the one this firmware was linked with.
    Differs,
    /// It does not lie in the lent memory, or no MPU region can hold it.
    Place,
    /// The pager's region is lent already.
    Region,
    /// The NOR could not be read.
    Read,
    /// The RAM copy's CRC is wrong.
    Damaged,
    /// The handler does not begin in the overlay, or the overlay's memory
    /// has been filled over.
    Handler,
}

/// The machine, as [`Overlay`] uses it.
pub trait Hw {
    /// Thread mode, and the critical section masks the interrupt.
    fn context_ok(&self) -> bool;
    /// The lent memory's address, and the memory: exactly the overlay's.
    fn place(&self) -> u32;
    fn memory(&mut self) -> &mut [u8];
    fn crc32(bytes: &[u8]) -> u32;
    /// Read the NOR at `nor` into the whole of [`memory`](Self::memory),
    /// as every thread-mode read does ([`crate::bus::read`]: the pager may
    /// read lines in between).
    fn read(&mut self, nor: u32) -> bool;
    /// Take the region from the pager and set it, in one piece. False: it is
    /// lent already.
    fn take_region(&mut self, rbar: u32, rasr: u32) -> bool;
    fn set_region(&mut self, rbar: u32, rasr: u32);
    /// Disable the region and give it back to the pager, in one piece.
    fn give_region(&mut self);
    /// Everything written before is seen by every fetch after.
    fn sync(&mut self);
    /// The interrupt's source off, and the interrupt with it. Harmless when
    /// it is off already.
    fn stop_source(&mut self);
    /// The function the interrupt calls (0: none).
    fn bind(&mut self, handler: u32);
}

/// A loaded and checked overlay (see the module's text). Dropping it is the
/// only way to end it. Leaking one (`mem::forget`) leaks its memory with
/// it: the loan never ends either.
pub struct Overlay<H: Hw> {
    hw: H,
    w: Window,
}

impl<H: Hw> Overlay<H> {
    /// Load the overlay `stored`, linked at `addr..addr + len`.
    pub fn load(mut hw: H, stored: Stored, (addr, len): (u32, u32)) -> Result<Self, Refused> {
        if !hw.context_ok() {
            return Err(Refused::Context);
        }
        if stored.len == 0 || len == 0 {
            return Err(Refused::Missing);
        }
        if (stored.addr, stored.len) != (addr, len) {
            return Err(Refused::Differs);
        }
        let w = Window::new(addr, len).ok_or(Refused::Place)?;
        if hw.place() != addr || hw.memory().len() != len as usize {
            return Err(Refused::Place);
        }
        if !hw.take_region(w.rbar(), w.rasr(Access::Loading)) {
            return Err(Refused::Region);
        }
        // From here on the drop gives everything back.
        let mut o = Self { hw, w };
        if !o.hw.read(stored.nor) {
            return Err(Refused::Read);
        }
        // (Over the RAM copy: what will run, not what the NOR said.)
        if H::crc32(o.hw.memory()) != stored.crc {
            return Err(Refused::Damaged);
        }
        o.hw.sync();
        o.hw.set_region(w.rbar(), w.rasr(Access::Live));
        Ok(o)
    }

    /// Bind `handler` (a Thumb function's address) to the interrupt. The
    /// source of the interrupt starts only after this.
    pub fn start(&mut self, handler: u32) -> Result<(), Refused> {
        let at = (handler & !1).wrapping_sub(self.w.addr) as usize;
        let first = match self.hw.memory().get(at..) {
            Some([lo, hi, ..]) if self.w.holds(handler) => u16::from_le_bytes([*lo, *hi]),
            _ => return Err(Refused::Handler),
        };
        // `UDF` (0xDExx), whatever its number.
        if u32::from(first >> 8) == FILL >> 24 {
            return Err(Refused::Handler);
        }
        self.hw.bind(handler);
        Ok(())
    }
}

impl<H: Hw> Drop for Overlay<H> {
    // (Inlined, as `Window::rasr`: this crate's functions are resident in the
    // firmware, for the fault handler; these run in thread mode only.)
    #[inline(always)]
    fn drop(&mut self) {
        self.hw.stop_source();
        self.hw.bind(0);
        self.hw.sync();
        self.hw.give_region();
        for w in self.hw.memory().chunks_mut(4) {
            for (b, f) in w.iter_mut().zip(FILL.to_le_bytes()) {
                *b = f;
            }
        }
        self.hw.sync();
    }
}
