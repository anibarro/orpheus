//! `bankjump` — PG-4 bring-up image: what code banks need of the hardware
//! (docs/plan/02-architecture.md §3.7), from RAM only.
//!
//! The pager's own MemManage handler and `PagerCore` run, with a page store
//! of four pages in this image (`store.s`) instead of the NOR's (HAL feature
//! `bank-probe`); nothing is read from or written to the NOR. The banks are
//! linked at `0x400000`, `0x440000` and `0x480000`, where the MPU denies
//! everything, and run in the code window at `0x2E0000`.
//!
//! The default test answers, in this order (result bits: a set bit passed;
//! counter 0):
//!
//!  0 a fetch at a link address raises MemManage with IACCVIOL alone, the
//!    target in the stacked PC, the caller's return address in LR, no IT
//!    state; the rewritten PC runs the bank's function; `BX LR` returns
//!    through the gate
//!  1 the return raises it with the gate in the stacked PC
//!  2 `BL` to a link address (`ram_bl`)
//!  3 return with `POP {pc}`     4 with `POP.W {.., pc}`
//!  5 A -> B -> common paged code -> C and A, a pointer to the current bank,
//!    a near call
//!  6 tail calls A -> B -> C     7 a tail call with the gate from the stack
//!  8 calls and returns that end IT blocks
//!  9 floating-point arguments and results (extended frame)
//! 10 interrupts inside banks: thread in A, level 3 in B, level 2 in C,
//!    level 1 in A and B, each result right, the bank restored each time
//! 11 the RT executor calling through all banks every 200 µs while thread
//!    mode does the same, 3 s, no wrong result
//! 12 calls and returns balance: no bank current at the end, no fatal
//! 13 ROM, SRAM0, SRAM1, SRAM3's RAM half and the peripherals read as
//!    before with region 0 at 8 MiB
//!
//! Times (T0, over [`LOOPS`] calls each, in ns; the loop itself runs in
//! bank A): counter 1 the clock level (`clock::current`), 2 a near call, 3 a call of the current bank through its link
//! address, 4 a call into another bank with its return where both share a
//! physical line (two line copies from RAM each time), 5 the calls the RT
//! task made, 6 bank calls, 7 bank changes, 8 line loads, 9–14 what the
//! probe saw at the first call (PC, LR, xPSR, CFSR) and the first return
//! (PC, LR), 15 the lines loaded while the times without a shared line were
//! taken (the change of bank alone: must stay under 100 for 200,000 calls).
//! From 16 on, for 24, 48, 96, 144 and 288 MHz, four words each: the level,
//! a near call, a call of the current bank through its link address, a
//! call into another bank with its return (no shared line). Bit 14 of
//! counter 0: no line was loaded there and each time is below the one
//! before.
//!
//! Tests that must end in a fault record, then the reboot (`--test`):
//! `bank-data` (a data read at `0x400000`), `bank-gate` (a branch to a gate
//! nobody was given), `bank-none` (a call into a bank that does not exist).

#![no_std]
#![no_main]

use core::arch::global_asm;
use core::hint::black_box;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use atj2157_hal::interrupt::{self, Level};
use atj2157_hal::{self as hal, clock, executor, log, pac, pager, persist, time, wdt};
use embassy_executor::Spawner;
use embassy_time::Timer;
use orpheus_pager::{Banks, GATE, MAX_BANKS, bank_va};
use orpheus_proto::hash::fnv1a;
use orpheus_proto::result::Verdict;
use static_cell::StaticCell;

// (`BANK_A_LEAF`, the target of `ram_bl`, is a linker symbol: build.rs.)
global_asm!(include_str!("store.s"), options(raw));

unsafe extern "C" {
    static bank_store: [u32; 0x2000];
    fn ram_bl(x: u32) -> u32;
    fn ram_leaf(x: u32) -> u32;
}

type F = unsafe extern "C" fn(u32) -> u32;
type Pend = unsafe extern "C" fn(u32, *mut u32, u32) -> u32;

const A: u32 = bank_va(0);
const B: u32 = bank_va(1);
const C: u32 = bank_va(2);
const A_LEAF: u32 = A;
const A_NEST: u32 = A + 0x100;
const A_TAIL: u32 = A + 0x200;
const A_TAIL_FRAME: u32 = A + 0x280;
const A_IT: u32 = A + 0x300;
const A_LOOP: u32 = A + 0x400;
const A_PEND: u32 = A + 0x500;
const B_POP: u32 = B + 0x400;
const B_FP: u32 = B + 0x780;
const B_PEND: u32 = B + 0x7C0;
const C_POPW: u32 = C + 0x800;
const C_PEND: u32 = C + 0xA00;

const A_APART: u32 = A + 0xC00;
const B_APART: u32 = B + 0xC00;
/// Clock levels timed, from this counter on, four words each.
const LEVELS: [clock::Level; 5] =
    [clock::Level::Low, clock::Level::Base, clock::Level::Mid, clock::Level::High, clock::Level::Max];
const BY_LEVEL: usize = 16;
const LOOPS: u32 = 20_000;
const STRESS_US: u32 = 3_000_000;
const NVIC_ISPR: usize = 0xE000_E200;
/// Lines the datasheet prints "NC": one per level.
const LINES: [(u16, Level); 3] = [
    (pac::irq::UNUSED[4], Level::Normal),
    (pac::irq::UNUSED[5], Level::Rt),
    (pac::irq::UNUSED[6], Level::Deadline),
];

/// The function linked at `link`.
fn at(link: u32) -> F {
    // SAFETY: `store.s` has a function of this type at that link address;
    // the pager maps it when it is called.
    unsafe { core::mem::transmute::<usize, F>((link | 1) as usize) }
}

fn call(link: u32, x: u32) -> u32 {
    // SAFETY: as `at`; the functions touch registers and their frame only.
    unsafe { at(link)(x) }
}

/// Call a function that pends line `n` in its middle.
fn call_pend(link: u32, x: u32, n: u16) -> u32 {
    let reg = (NVIC_ISPR + 4 * usize::from(n / 32)) as *mut u32;
    // SAFETY: as `at`, with the `*_pend` signature; the write pends an
    // unused NVIC line.
    unsafe {
        let f = core::mem::transmute::<usize, Pend>((link | 1) as usize);
        f(x, reg, 1 << (n % 32))
    }
}

/// What the functions of `store.s` with these numbers make of `x`.
fn folded(x: u32, by: &[u32]) -> u32 {
    by.iter().fold(x, |x, &n| x.wrapping_mul(31).wrapping_add(n))
}

/// The numbers `a_nest` folds.
const NEST: [u32; 10] = [4, 6, 8, 3, 1, 9, 7, 5, 1, 1];

fn nest_ok(x: u32) -> bool {
    call(A_NEST, x) == folded(x, &NEST)
}

fn it_ok(x: u32) -> bool {
    call(A_IT, x) == folded(folded(x, &[14, 16, 15]).wrapping_add(3), &[16])
}

/// Wrong results inside the handlers, and which handlers ran (bits).
static WRONG: AtomicU32 = AtomicU32::new(0);
static RAN: AtomicU32 = AtomicU32::new(0);

fn check(ok: bool) {
    if !ok {
        WRONG.fetch_add(1, Ordering::Relaxed);
    }
}

fn on_level3() {
    RAN.fetch_or(1, Ordering::Relaxed);
    let bank = pager::bank();
    check(call_pend(B_PEND, 3, LINES[1].0) == folded(3, &[18]));
    check(pager::bank() == bank);
}

fn on_level2() {
    RAN.fetch_or(2, Ordering::Relaxed);
    let bank = pager::bank();
    check(call_pend(C_PEND, 5, LINES[2].0) == folded(5, &[19]));
    check(nest_ok(7));
    check(pager::bank() == bank);
}

fn on_level1() {
    RAN.fetch_or(4, Ordering::Relaxed);
    let bank = pager::bank();
    check(nest_ok(11));
    check(call(B_POP, 13) == folded(13, &[2]));
    check(pager::bank() == bank);
}

static STOP: AtomicBool = AtomicBool::new(false);
static RT_CALLS: AtomicU32 = AtomicU32::new(0);

#[embassy_executor::task]
async fn rt_calls() {
    let mut x = 1u32;
    while !STOP.load(Ordering::Relaxed) {
        Timer::after_micros(200).await;
        x = x.wrapping_mul(0x9E37_79B9).wrapping_add(1);
        let bank = pager::bank();
        check(nest_ok(x));
        check(call(A_TAIL, x) == folded(x, &[10, 11, 12]));
        check(call(C_POPW, x) == folded(x, &[3]));
        check(pager::bank() == bank);
        RT_CALLS.fetch_add(1, Ordering::Relaxed);
    }
}

fn probe() -> [u32; 6] {
    core::array::from_fn(|i| pager::PROBE.get(i).map_or(0, |p| p.load(Ordering::Relaxed)))
}

/// ns per call of `f` from the loop in bank A.
fn time_loop(f: u32) -> u32 {
    // SAFETY: `a_loop(n, f)`; `f` is a function of `store.s` or `ram_leaf`.
    let l = unsafe {
        core::mem::transmute::<usize, unsafe extern "C" fn(u32, u32) -> u32>((A_LOOP | 1) as usize)
    };
    // SAFETY: as above. Once to load the lines, then timed.
    unsafe { l(4, f | 1) };
    let t0 = time::now_us_raw();
    // SAFETY: as above.
    unsafe { l(LOOPS, f | 1) };
    time::now_us_raw().wrapping_sub(t0) * 1000 / LOOPS
}

/// Memory that region 0 must leave alone still reads, without a fault.
fn elsewhere() -> bool {
    // SAFETY: reads of ROM, SRAM0, SRAM1, SRAM3's RAM half (all plain
    // memory) and the RTC (a counter).
    unsafe {
        let rd = |a: usize| core::ptr::read_volatile(a as *const u32);
        let rom = (0..64).any(|i| rd(0x400 * i) != 0);
        let ram3 = 0x0030_4000 as *mut u32;
        ram3.write_volatile(0x5A5A_1234);
        let sram1 = 0x0015_8000 as *mut u32;
        sram1.write_volatile(0x1234_5A5A);
        rom && ram3.read_volatile() == 0x5A5A_1234
            && sram1.read_volatile() == 0x1234_5A5A
            && rd(0x0010_0000) != 0
            && pac::rtc::DHMS.read() == pac::rtc::DHMS.read()
    }
}

#[embassy_executor::task]
async fn run(test_id: u32) {
    let mut r = persist::Results::begin(test_id);
    for (name, link) in [(&b"bank-gate"[..], GATE), (&b"bank-none"[..], bank_va(9))] {
        if test_id == fnv1a(name) {
            log::line(b"bankjump: deliberate fault");
            Timer::after_millis(100).await;
            call(link, 0);
        }
    }
    if test_id == fnv1a(b"bank-data") {
        log::line(b"bankjump: deliberate fault");
        Timer::after_millis(100).await;
        // SAFETY: denied by the MPU: must fault (the point of the test).
        black_box(unsafe { core::ptr::read_volatile(A as *const u32) });
    }

    let mut passed = Passed(0);

    // What the handler saw: at the return, after a call; at the call
    // itself, by the handler of a line that the function pends (the return
    // has not overwritten the probe yet).
    let x = call(A_LEAF, 7);
    let back = probe();
    interrupt::install(LINES[0].0, Level::Normal, on_probe);
    call_pend(B_PEND, 1, LINES[0].0);
    let into: [u32; 4] = core::array::from_fn(|i| INTO.get(i).map_or(0, |p| p.load(Ordering::Relaxed)));
    let it = |xpsr: u32| xpsr & 0x0600_FC00;
    passed.set(
        0,
        x == folded(7, &[1])
            && into[0] == B_PEND
            && into[1] & 1 == 1
            && (0x0010_0000..0x0011_8000).contains(&into[1])
            && it(into[2]) == 0
            && into[2] & (1 << 24) != 0
            && into[3] & 0xFF == 1,
    );
    passed.set(1, back[0] == GATE && back[3] & 0xFF == 1 && it(back[2]) == 0);
    // SAFETY: `ram_bl` calls `a_leaf` by its link address.
    passed.set(2, unsafe { ram_bl(9) } == folded(9, &[1]));
    passed.set(3, call(B_POP, 9) == folded(9, &[2]));
    passed.set(4, call(C_POPW, 9) == folded(9, &[3]));
    passed.set(5, nest_ok(9));
    passed.set(6, call(A_TAIL, 9) == folded(9, &[10, 11, 12]));
    passed.set(7, call(A_TAIL_FRAME, 9) == folded(9, &[13, 2, 11, 12]));
    passed.set(8, it_ok(9));
    // SAFETY: `b_fp`, with floating-point arguments in s0–s2.
    let fp = unsafe {
        core::mem::transmute::<usize, unsafe extern "C" fn(f32, f32, f32) -> f32>((B_FP | 1) as usize)(
            black_box(1.5),
            black_box(2.25),
            black_box(4.0),
        )
    };
    passed.set(9, (fp - 15.0).abs() < f32::EPSILON);

    interrupt::install(LINES[0].0, Level::Normal, on_level3);
    interrupt::install(LINES[1].0, Level::Rt, on_level2);
    interrupt::install(LINES[2].0, Level::Deadline, on_level1);
    let x = call_pend(A_PEND, 21, LINES[0].0);
    passed.set(
        10,
        x == folded(21, &[17]) && RAN.load(Ordering::Relaxed) == 7 && WRONG.load(Ordering::Relaxed) == 0,
    );
    r.set(0, passed.0);

    let near = orpheus_pager::code_page_va(u32::from(WINDOW)) + (A_LEAF - A);
    r.set(1, hal::clock::current() as u32);
    r.set(2, time_loop(near));
    r.set(3, time_loop(A_LEAF));
    r.set(4, time_loop(B_POP));
    // The same from RAM code only, as a cross-check that calls out of a
    // bank cost nothing.
    // SAFETY: the address of a function in this image.
    let ram = time_loop(ram_leaf as *const () as usize as u32);

    // The change of bank alone, at the levels the firmware runs at.
    let before = pager::stats().loads;
    let mut faster = true;
    let mut last = [u32::MAX; 3];
    let was = clock::current();
    for (i, l) in LEVELS.into_iter().enumerate() {
        clock::set_level(l);
        wdt::feed();
        let t = [near + (A_APART - A_LEAF), A_APART, B_APART].map(time_loop);
        r.set(BY_LEVEL + 4 * i, l as u32);
        for (k, (t, last)) in t.into_iter().zip(&mut last).enumerate() {
            r.set(BY_LEVEL + 4 * i + 1 + k, t);
            faster &= t < *last;
            *last = t;
        }
    }
    clock::set_level(was);
    wdt::feed();
    let loaded = pager::stats().loads.wrapping_sub(before);
    r.set(15, loaded);
    passed.set(14, faster && loaded < 100);

    let rt = executor::start_rt();
    if let Ok(t) = rt_calls() {
        rt.spawn(t);
    }
    let t0 = time::now_us_raw();
    let mut x = 5u32;
    let mut n = 0u32;
    while time::now_us_raw().wrapping_sub(t0) < STRESS_US {
        x = x.wrapping_mul(0x0101_6B65).wrapping_add(7);
        check(nest_ok(x));
        check(it_ok(x));
        check(call(A_TAIL_FRAME, x) == folded(x, &[13, 2, 11, 12]));
        n += 1;
        if n.is_multiple_of(256) {
            wdt::feed();
        }
    }
    STOP.store(true, Ordering::Relaxed);
    Timer::after_millis(5).await;
    let rt_n = RT_CALLS.load(Ordering::Relaxed);
    let wrong = WRONG.load(Ordering::Relaxed);
    let st = pager::stats();
    passed.set(11, wrong == 0 && n > 100 && rt_n > 1000);
    passed.set(12, pager::bank().is_none() && st.fatal == 0);
    passed.set(13, elsewhere());
    r.set(0, passed.0);
    r.set(5, rt_n);
    r.set(6, st.bank_calls);
    r.set(7, st.bank_switches);
    r.set(8, st.loads);
    for (i, v) in into.iter().chain(back.iter().take(2)).enumerate() {
        r.set(9 + i, *v);
    }
    let ok = passed.0 == 0x7FFF;
    let mut msg = log::LineBuf::new();
    msg.push_str("passed=")
        .push_u32(passed.0)
        .push_str(" wrong=")
        .push_u32(wrong)
        .push_str(" thread=")
        .push_u32(n)
        .push_str(" ram_ns=")
        .push_u32(ram);
    msg.emit();
    r.flush(if ok { Verdict::Pass } else { Verdict::Fail }, msg.as_bytes());
    log::line(b"bankjump: done, rebooting");
    wdt::reboot(wdt::Target::Adfu);
}

/// Counter 0: one bit per check.
struct Passed(u32);

impl Passed {
    fn set(&mut self, bit: u32, ok: bool) {
        self.0 |= u32::from(ok) << bit;
    }
}

/// The probe's words at the call into the function that pended this.
static INTO: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

fn on_probe() {
    for (to, v) in INTO.iter().zip(probe()) {
        to.store(v, Ordering::Relaxed);
    }
}

const WINDOW: u8 = 112;

static MAIN: StaticCell<executor::MainExecutor> = StaticCell::new();

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    wdt::start(pac::rtc::wd::PERIOD_5S6);
    log::init();
    log::line(b"bankjump: start");
    let mut size = [0; MAX_BANKS];
    size[..3].copy_from_slice(&[1, 1, 1]);
    pager::init((&raw const bank_store) as u32, 1, 0, 0, Banks { first: WINDOW, pages: 4, size });
    hal::init();
    let test_id = persist::test_request().map_or(0, |(id, _)| id);
    MAIN.init(executor::MainExecutor::new()).run(|s: Spawner| {
        s.spawn(run(test_id).unwrap());
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    hal::panic(info)
}
