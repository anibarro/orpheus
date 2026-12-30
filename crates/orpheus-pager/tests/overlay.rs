//! The overlay's order (`orpheus_pager::overlay`) against a model of the
//! machine: after every single thing it does, an interrupt is tried. The
//! model knows what the core would do with it: nothing while the source is
//! off, nothing without a handler, else a fetch at the handler's address,
//! which must be allowed, find the checked code, and find the memory lent.

use std::cell::RefCell;
use std::rc::Rc;

#[path = "../../../tests/keep.rs"]
mod kept;
use kept::keep;

use orpheus_pager::overlay::{FILL, Hw, Overlay, Refused, Stored, Window};
use orpheus_pager::{PagerCore, mpu};

const ADDR: u32 = 0x0011_2400;
const LEN: u32 = 4132;
const HANDLER: u32 = ADDR + 0x40 + 1;
const NOR: u32 = 0x0018_0000;

fn code() -> Vec<u8> {
    (0..LEN).map(|i| (i * 7 + i / 256) as u8 & 0x7F).collect()
}

fn crc(b: &[u8]) -> u32 {
    b.iter().fold(0x811C_9DC5, |h, &x| (h ^ u32::from(x)).wrapping_mul(0x0100_0193))
}

fn stored() -> Stored {
    Stored { nor: NOR, addr: ADDR, len: LEN, crc: crc(&code()) }
}

/// What outlives the overlay: the machine's state and what was seen.
#[derive(Default)]
struct World {
    pager: PagerCore,
    region: Option<(u32, u32)>,
    handler: u32,
    source: bool,
    /// Bytes the interrupt would run from, as the last write left them, and
    /// whether a barrier came since.
    synced: bool,
    /// The memory is with the overlay (its loan).
    lent: bool,
    memory: Vec<u8>,
    ran: u32,
    steps: Vec<&'static str>,
}

impl World {
    /// The interrupt comes now.
    fn interrupt(&mut self) {
        if !self.source || self.handler == 0 {
            return;
        }
        assert!(self.lent, "the handler runs after the loan: {:?}", self.steps);
        let (rbar, rasr) = self.region.expect("a handler without its region");
        let w = Window::new(ADDR, LEN).unwrap();
        assert_eq!((rbar, rasr), (w.rbar(), w.rasr(orpheus_pager::overlay::Access::Live)));
        assert!(w.holds(self.handler));
        assert!(self.synced, "no barrier: {:?}", self.steps);
        assert_eq!(self.memory, code(), "code that was not checked runs");
        self.ran += 1;
    }

    fn step(&mut self, what: &'static str) {
        self.steps.push(what);
        self.interrupt();
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Trouble {
    None,
    Context,
    /// The memory lent is another, or shorter.
    Elsewhere,
    Short,
    RegionLent,
    ReadFails,
    /// One bit differs in RAM.
    BitFlip,
}

struct Model {
    w: Rc<RefCell<World>>,
    mem: Vec<u8>,
    trouble: Trouble,
}

impl Model {
    fn publish(&mut self) {
        let mut w = self.w.borrow_mut();
        if w.memory != self.mem {
            // A write: allowed only while the region says so.
            if let Some((_, rasr)) = w.region {
                assert_eq!((rasr >> 24) & 7, mpu::AP_RW, "a write into live code");
            }
            w.synced = false;
            w.memory.clone_from(&self.mem);
        }
    }
}

/// The end of the loan: the memory goes back when the overlay is gone.
impl Drop for Model {
    fn drop(&mut self) {
        self.publish();
        let mut w = self.w.borrow_mut();
        assert_eq!(w.handler, 0, "the loan ends with the handler set: {:?}", w.steps);
        assert!(w.region.is_none() && !w.pager.region_lent() || self.trouble == Trouble::RegionLent);
        w.lent = false;
        w.step("loan ends");
    }
}

impl Hw for Model {
    fn context_ok(&self) -> bool {
        self.trouble != Trouble::Context
    }
    fn place(&self) -> u32 {
        if self.trouble == Trouble::Elsewhere { ADDR + 0x400 } else { ADDR }
    }
    fn memory(&mut self) -> &mut [u8] {
        self.publish();
        &mut self.mem
    }
    fn crc32(b: &[u8]) -> u32 {
        crc(b)
    }
    fn read(&mut self, nor: u32) -> bool {
        assert_eq!(nor, NOR);
        let half = self.mem.len() / 2;
        self.mem[..half].copy_from_slice(&code()[..half]);
        if self.trouble == Trouble::ReadFails {
            return false;
        }
        self.mem.copy_from_slice(&code());
        if self.trouble == Trouble::BitFlip {
            self.mem[1000] ^= 1;
        }
        self.publish();
        self.w.borrow_mut().step("read");
        true
    }
    fn take_region(&mut self, rbar: u32, rasr: u32) -> bool {
        let mut w = self.w.borrow_mut();
        if !w.pager.lend_region() {
            return false;
        }
        w.region = Some((rbar, rasr));
        w.step("region taken");
        true
    }
    fn set_region(&mut self, rbar: u32, rasr: u32) {
        let mut w = self.w.borrow_mut();
        assert!(w.pager.region_lent());
        w.region = Some((rbar, rasr));
        w.step("region set");
    }
    fn give_region(&mut self) {
        let mut w = self.w.borrow_mut();
        assert_eq!(w.handler, 0);
        w.region = None;
        w.pager.return_region();
        w.step("region back");
    }
    fn sync(&mut self) {
        self.publish();
        let mut w = self.w.borrow_mut();
        w.synced = true;
        w.step("sync");
    }
    fn stop_source(&mut self) {
        let mut w = self.w.borrow_mut();
        w.source = false;
        w.step("source off");
    }
    fn bind(&mut self, handler: u32) {
        let mut w = self.w.borrow_mut();
        w.handler = handler;
        w.step(if handler == 0 { "handler off" } else { "handler on" });
    }
}

fn world() -> Rc<RefCell<World>> {
    Rc::new(RefCell::new(World { lent: true, ..World::default() }))
}

fn load(w: &Rc<RefCell<World>>, trouble: Trouble, s: Stored) -> Result<Overlay<Model>, Refused> {
    let len = if trouble == Trouble::Short { LEN - 4 } else { LEN };
    let hw = Model { w: w.clone(), mem: vec![0x55; len as usize], trouble };
    Overlay::load(hw, s, (ADDR, LEN))
}

/// Everything as it was before the loan.
fn clean(w: &Rc<RefCell<World>>) {
    let w = w.borrow();
    assert!(!w.lent && w.handler == 0 && !w.source && w.region.is_none(), "{:?}", w.steps);
    assert!(!w.pager.region_lent());
}

#[test]
fn the_handler_runs_only_between_start_and_drop() {
    let w = world();
    let mut o = load(&w, Trouble::None, stored()).ok().unwrap();
    // The source on too early finds no handler.
    w.borrow_mut().source = true;
    w.borrow_mut().interrupt();
    assert_eq!(w.borrow().ran, 0);
    o.start(HANDLER).unwrap();
    w.borrow_mut().interrupt();
    let ran = w.borrow().ran;
    assert!(ran >= 1);
    drop(o);
    assert_eq!(w.borrow().ran, ran, "it ran while it was taken apart");
    assert!(w.borrow().memory.iter().all(|&b| b == FILL as u8));
    clean(&w);
    assert_eq!(
        w.borrow().steps,
        [
            "region taken",
            "read",
            "sync",
            "region set",
            "handler on",
            "source off",
            "handler off",
            "sync",
            "region back",
            "sync",
            "loan ends"
        ]
    );
}

#[test]
fn every_failure_gives_everything_back_and_names_itself() {
    for (t, why) in [
        (Trouble::Context, Refused::Context),
        (Trouble::Elsewhere, Refused::Place),
        (Trouble::Short, Refused::Place),
        (Trouble::ReadFails, Refused::Read),
        (Trouble::BitFlip, Refused::Damaged),
    ] {
        let w = world();
        w.borrow_mut().source = true;
        assert_eq!(load(&w, t, stored()).err(), Some(why));
        w.borrow_mut().interrupt();
        w.borrow_mut().source = false;
        assert_eq!(w.borrow().ran, 0, "{t:?}");
        clean(&w);
    }
    let good = stored();
    for (s, why) in [
        (Stored::default(), Refused::Missing),
        (Stored { addr: ADDR + 0x400, ..good }, Refused::Differs),
        (Stored { len: LEN - 4, ..good }, Refused::Differs),
        (Stored { len: LEN + 4, ..good }, Refused::Differs),
        (Stored { crc: good.crc ^ 1, ..good }, Refused::Damaged),
    ] {
        let w = world();
        assert_eq!(load(&w, Trouble::None, s).err(), Some(why));
        clean(&w);
    }
}

#[test]
fn a_second_overlay_gets_no_region_and_leaves_the_first_alone() {
    let w = world();
    w.borrow_mut().pager.lend_region();
    assert_eq!(load(&w, Trouble::RegionLent, stored()).err(), Some(Refused::Region));
    assert!(w.borrow().pager.region_lent(), "the other's region was given back");
}

#[test]
fn a_handler_outside_or_filled_over_is_refused() {
    for h in [0, HANDLER - 1, ADDR - 1, ADDR + LEN + 1, ADDR + LEN - 1 + 4, 0x0020_0001, u32::MAX] {
        let w = world();
        let mut o = load(&w, Trouble::None, stored()).ok().unwrap();
        assert_eq!(o.start(h), Err(Refused::Handler), "{h:#x}");
        assert_eq!(w.borrow().handler, 0);
        drop(o);
        clean(&w);
    }
    // An image whose handler begins with UDF, with the right CRC.
    let mut image = code();
    image[0x40..0x42].copy_from_slice(&[0x01, 0xDE]);
    struct Udf(Model, Vec<u8>);
    impl Hw for Udf {
        fn context_ok(&self) -> bool {
            true
        }
        fn place(&self) -> u32 {
            ADDR
        }
        fn memory(&mut self) -> &mut [u8] {
            &mut self.0.mem
        }
        fn crc32(b: &[u8]) -> u32 {
            crc(b)
        }
        fn read(&mut self, _: u32) -> bool {
            self.0.mem.copy_from_slice(&self.1);
            true
        }
        fn take_region(&mut self, a: u32, b: u32) -> bool {
            self.0.take_region(a, b)
        }
        fn set_region(&mut self, _: u32, _: u32) {}
        fn give_region(&mut self) {
            self.0.give_region();
        }
        fn sync(&mut self) {}
        fn stop_source(&mut self) {}
        fn bind(&mut self, h: u32) {
            assert_eq!(h, 0);
        }
    }
    let w = world();
    let s = Stored { crc: crc(&image), ..stored() };
    let hw = Udf(Model { w: w.clone(), mem: vec![0; LEN as usize], trouble: Trouble::None }, image);
    let mut o = Overlay::load(hw, s, (ADDR, LEN)).ok().unwrap();
    assert_eq!(o.start(HANDLER), Err(Refused::Handler));
}

/// Every way the sound card ends (the firmware's `usbdev::run_uac` and what
/// can happen beside it), at every point of its life: another personality
/// (card reader, keyboard, USB Drive, developer), the computer or the cable
/// gone, a recovery of the controller (the same personality again), an end
/// asked for by the player, and an error on the way up all leave
/// `run_uac`'s scope, which drops the overlay. A restart, power-off, a
/// firmware update and a fault do not come back: interrupts masked, then the
/// reset, which leaves no handler. No way leaves the loan ended and the
/// handler set.
#[test]
fn no_path_ends_the_loan_with_the_handler_set() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum End {
        Scope,
        ScopeAgain,
        Reset,
    }
    for end in [End::Scope, End::ScopeAgain, End::Reset] {
        // How far it got: loaded, started, attached.
        for stage in 0..3 {
            let w = world();
            let mut o = load(&w, Trouble::None, stored()).ok().unwrap();
            if stage >= 1 {
                o.start(HANDLER).unwrap();
            }
            if stage >= 2 {
                w.borrow_mut().source = true;
                w.borrow_mut().interrupt();
            }
            match end {
                End::Reset => {
                    // BASEPRI, then the watchdog's reset (`wdt::reboot`): the
                    // memory was never given back, `.bss` is zero again.
                    assert!(w.borrow().lent);
                    keep(Box::new(o));
                    *w.borrow_mut() = World::default();
                    clean(&w);
                }
                End::Scope | End::ScopeAgain => {
                    drop(o);
                    clean(&w);
                    if end == End::ScopeAgain {
                        w.borrow_mut().lent = true;
                        drop(load(&w, Trouble::None, stored()).ok().unwrap());
                        clean(&w);
                    }
                }
            }
        }
    }
}

#[test]
fn windows() {
    assert!(Window::new(ADDR, LEN).is_some());
    // 5 KiB from the fourth line would cross; 5 from the third do not.
    assert!(Window::new(0x0011_2C00, 5 * 1024).is_some());
    assert!(Window::new(0x0011_3000, 5 * 1024).is_none());
    assert!(Window::new(0x0011_2000, 8 * 1024).is_some());
    for (a, l) in [
        (ADDR + 0x200, LEN),
        (ADDR, 0),
        (ADDR, LEN + 2),
        (0x0011_2000, 8 * 1024 + 4),
        (0x000F_E000, 1024),
        (0x0013_8000, 1024),
        (0x0020_0000, 1024),
        (0x0030_4000, 1024),
        (0xFFFF_FC00, 1024),
    ] {
        assert!(Window::new(a, l).is_none(), "{a:#x} {l}");
    }
    let w = Window::new(ADDR, LEN).unwrap();
    assert_eq!((w.rbar(), w.srd()), (0x0011_2000, 0b1100_0001));
    assert_eq!(w.offset_in(0x0011_2008, 22 * 1024), Some(0x3F8));
    assert_eq!(w.offset_in(ADDR, LEN), Some(0));
    assert_eq!(w.offset_in(ADDR, LEN - 1), None);
    assert_eq!(w.offset_in(ADDR + 4, 22 * 1024), None);
    assert_eq!(w.offset_in(0, 0x1000), None);
    assert!(w.holds(ADDR + 1) && w.holds(ADDR + LEN - 1) && !w.holds(ADDR + LEN + 1) && !w.holds(ADDR));
}
