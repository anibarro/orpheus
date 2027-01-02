//! Code banks (02 §3.7, PG-4): programs that call each other across banks,
//! interrupted at any point by programs that do the same, run on the
//! simulated MPU. The program model knows where each function is *linked*;
//! at every step the instruction it fetches must be the one linked there.
//! So a call, a return or an interrupt that finds the wrong bank in the
//! window is caught as wrong code, not by the pager's own opinion.

#[path = "../../../tests/adversarial.rs"]
mod adversarial;

use adversarial::config;
use orpheus_pager::sim::{Kind, Machine, SimError};
use orpheus_pager::{
    BANK_DEPTH, BANK_STRIDE, Banks, CODE_WIN, Fatal, GATE, LINE_SIZE, MAX_BANKS, PAGE_SIZE, Page, PagerCore,
    bank_va, code_page_va, ro_page_va,
};
use proptest::prelude::*;

const NCODE: u32 = 20;
const NRO: u32 = 6;
/// Where the resident handler and `main` are called back.
const HANDLER: u32 = 0x0010_0100;
const MAIN: u32 = 0x0010_0200;

fn banks() -> Banks {
    let mut size = [0; MAX_BANKS];
    size[..5].copy_from_slice(&[16, 3, 9, 0, 1]);
    Banks { first: 112, pages: 16, size }
}

fn store() -> Vec<u8> {
    let pages = NCODE + NRO + banks().total();
    let mut s = Vec::with_capacity((pages * PAGE_SIZE) as usize);
    for page in 0..pages {
        for word in 0..PAGE_SIZE / 4 {
            s.extend_from_slice(&((page << 16) | word).wrapping_mul(0x9E37_79B9).to_le_bytes());
        }
    }
    s
}

fn machine(s: &[u8]) -> Box<Machine<'_>> {
    Box::new(Machine::with_banks(s, NCODE, NRO, 2, banks()))
}

/// The CPU's registers that matter here.
struct Cpu<'m, 's> {
    m: &'m mut Machine<'s>,
    pc: u32,
    lr: u32,
}

impl Cpu<'_, '_> {
    /// Fetch at the PC: it must be the code linked at `link`.
    fn at(&mut self, link: u32) -> Result<(), SimError> {
        let got = self.m.fetch(self.pc, 2)?;
        let want: u64 = (0..2).map(|i| u64::from(self.m.linked(link + i).unwrap()) << (8 * i)).sum();
        assert_eq!(got, want, "wrong code at {:#x}, linked at {link:#x}", self.pc);
        assert_eq!(self.m.core.link_map().link(self.pc), link, "wrong name for {:#x}", self.pc);
        self.m.check().unwrap_or_else(|e| panic!("{e} (at {link:#x})"));
        Ok(())
    }

    fn branch(&mut self, to: u32) -> Result<(), SimError> {
        (self.pc, self.lr) = self.m.branch(to, self.lr)?;
        Ok(())
    }
}

/// How a call reaches its function.
#[derive(Clone, Copy, Debug)]
enum How {
    /// `BL`: relative inside a bank, else to the link address.
    Direct,
    /// `BLX` through a pointer: always the link address.
    Pointer,
}

#[derive(Clone, Debug)]
enum Step {
    Run,
    Read(u32),
    Call(How, Func),
    Interrupt(Func),
}

#[derive(Clone, Debug)]
struct Func {
    /// Link address of the entry.
    link: u32,
    body: Vec<Step>,
    /// Ends in a tail call.
    tail: Option<Box<Func>>,
}

fn bank_of(link: u32) -> Option<u8> {
    match Page::of(link) {
        Some(Page::Bank(b, _)) => Some(b),
        _ => None,
    }
}

/// Run `f`, entered at `cpu.pc` with its return address in `cpu.lr`; at the
/// end `cpu.pc` is where it returned to.
fn run(cpu: &mut Cpu<'_, '_>, f: &Func) -> Result<(), SimError> {
    let base = cpu.pc;
    let saved = cpu.lr;
    let mut off = 0;
    cpu.at(f.link)?;
    for s in &f.body {
        off += 2;
        cpu.pc = base + off;
        cpu.at(f.link + off)?;
        match s {
            Step::Run => {}
            Step::Read(a) => {
                cpu.m.access(ro_page_va(a % 4) + (a / 4) % (PAGE_SIZE - 4), 4, Kind::Read, cpu.pc)?;
            }
            Step::Call(how, g) => {
                cpu.lr = (cpu.pc + 2) | 1;
                let near = matches!(how, How::Direct)
                    && bank_of(g.link).is_some()
                    && bank_of(g.link) == bank_of(f.link);
                let to = if near { base.wrapping_add(g.link.wrapping_sub(f.link)) } else { g.link };
                cpu.branch(to | 1)?;
                run(cpu, g)?;
                off += 2;
                assert_eq!(cpu.pc, base + off, "returned elsewhere");
                cpu.at(f.link + off)?;
            }
            Step::Interrupt(g) => {
                // The hardware saves PC and LR; a resident handler calls g.
                let (pc, lr) = (cpu.pc, cpu.lr);
                cpu.lr = HANDLER | 1;
                cpu.branch(g.link | 1)?;
                run(cpu, g)?;
                assert_eq!(cpu.pc, HANDLER);
                (cpu.pc, cpu.lr) = (pc, lr);
                cpu.at(f.link + off)?;
            }
        }
    }
    cpu.lr = saved;
    if let Some(g) = &f.tail {
        cpu.branch(g.link | 1)?;
        run(cpu, g)
    } else {
        cpu.branch(saved)
    }
}

fn main_calls(m: &mut Machine<'_>, f: &Func) -> Result<(), SimError> {
    let mut cpu = Cpu { m, pc: MAIN, lr: MAIN | 1 };
    cpu.branch(f.link | 1)?;
    run(&mut cpu, f)?;
    assert_eq!(cpu.pc, MAIN);
    Ok(())
}

fn leaf(link: u32) -> Func {
    Func { link, body: vec![Step::Run], tail: None }
}

fn link_addr() -> impl Strategy<Value = u32> {
    let b = banks();
    let mut all: Vec<u32> = (0..NCODE).map(code_page_va).chain((4..NRO).map(ro_page_va)).collect();
    for (k, &n) in b.size.iter().enumerate() {
        all.extend((0..u32::from(n)).map(|p| bank_va(k as u32) + p * PAGE_SIZE));
    }
    // Few places, so that functions often share a page or a line.
    (prop::sample::select(all), 0..4u32, 0..64u32).prop_map(|(va, l, o)| va + l * 2 * LINE_SIZE + o * 2)
}

fn func() -> impl Strategy<Value = Func> {
    let leaf = (link_addr(), prop::collection::vec(any::<u32>().prop_map(Step::Read), 0..3))
        .prop_map(|(link, body)| Func { link, body, tail: None });
    leaf.prop_recursive(6, 48, 5, |inner| {
        let step = prop_oneof![
            2 => Just(Step::Run),
            1 => any::<u32>().prop_map(Step::Read),
            3 => inner.clone().prop_map(|g| Step::Call(How::Direct, g)),
            2 => inner.clone().prop_map(|g| Step::Call(How::Pointer, g)),
            2 => inner.clone().prop_map(Step::Interrupt),
        ];
        (link_addr(), prop::collection::vec(step, 0..5), prop::option::of(inner))
            .prop_map(|(link, body, tail)| Func { link, body, tail: tail.map(Box::new) })
    })
}

proptest! {
    #![proptest_config(config("pager-banks", 256))]

    /// Any tree of calls, tail calls and interrupts over common code, cold
    /// code and banks fetches exactly the code it was linked to, and leaves
    /// the bank as it found it.
    #[test]
    fn calls_and_interrupts_always_find_their_bank(fs in prop::collection::vec(func(), 1..6)) {
        let s = store();
        let mut m = machine(&s);
        for f in &fs {
            let before = m.core.bank();
            main_calls(&mut m, f).map_err(|e| TestCaseError::fail(format!("{e:?}")))?;
            prop_assert_eq!(m.core.bank(), before);
        }
        prop_assert_eq!(m.core.stats().fatal, 0);
        // Balanced: a gate now is out of turn.
        prop_assert!(m.core.jump(GATE, 1).is_err());
    }
}

#[test]
fn a_call_changes_the_bank_and_its_return_restores_it() {
    let s = store();
    let mut m = machine(&s);
    // Bank 0 calls bank 1, which calls common code, which calls bank 0.
    let deep = Func {
        link: code_page_va(3),
        body: vec![Step::Call(How::Pointer, leaf(bank_va(0) + 0x900))],
        tail: None,
    };
    let b1 = Func { link: bank_va(1), body: vec![Step::Call(How::Direct, deep)], tail: None };
    let b0 = Func { link: bank_va(0), body: vec![Step::Call(How::Direct, b1), Step::Run], tail: None };
    main_calls(&mut m, &b0).unwrap();
    let st = m.core.stats();
    assert_eq!((st.bank_calls, st.bank_switches), (3, 6));
    assert_eq!(m.core.bank(), None);
}

#[test]
fn calls_inside_the_current_bank() {
    let s = store();
    let mut m = machine(&s);
    let f = Func {
        link: bank_va(2),
        body: vec![
            Step::Call(How::Direct, leaf(bank_va(2) + 5 * PAGE_SIZE)),
            Step::Call(How::Pointer, leaf(bank_va(2) + 0x40)),
        ],
        tail: None,
    };
    main_calls(&mut m, &f).unwrap();
    // The direct call costs nothing, the pointer an exception, no change.
    assert_eq!((m.core.stats().bank_calls, m.core.stats().bank_switches), (2, 2));
}

#[test]
fn tail_calls_between_banks_do_not_pile_up() {
    let s = store();
    let mut m = machine(&s);
    let mut f = leaf(bank_va(0));
    for i in 0..4 * BANK_DEPTH as u32 {
        f = Func { link: bank_va(i % 3), body: vec![], tail: Some(Box::new(f)) };
    }
    main_calls(&mut m, &f).unwrap();
    assert_eq!(m.core.stats().fatal, 0);
}

#[test]
fn a_bank_that_comes_back_finds_its_lines() {
    let s = store();
    let mut m = machine(&s);
    let a = leaf(bank_va(0) + 0x10);
    // Another line of the cache: bank 1 takes nothing from bank 0.
    let b = leaf(bank_va(1) + 3 * LINE_SIZE);
    main_calls(&mut m, &a).unwrap();
    main_calls(&mut m, &b).unwrap();
    let loads = m.core.stats().loads;
    for _ in 0..10 {
        main_calls(&mut m, &a).unwrap();
        main_calls(&mut m, &b).unwrap();
    }
    assert_eq!(m.core.stats().loads, loads);
}

fn core() -> PagerCore {
    let mut c = PagerCore::new();
    c.init_with(NCODE, NRO, 2);
    assert!(c.set_banks(banks()));
    c
}

#[test]
fn what_is_not_a_call_or_its_return_is_fatal() {
    use orpheus_pager::Action;
    // A gate nobody was given.
    assert_eq!(core().jump(GATE, 0x10_0001), Err(Fatal::BankReturn));
    // Not the last gate.
    let mut c = core();
    let first = c.jump(bank_va(0), 0x10_0001).unwrap();
    let second = c.jump(bank_va(1), 0x10_0003).unwrap();
    assert_ne!(first.lr, second.lr);
    assert_eq!(c.jump(first.lr & !1, 0), Err(Fatal::BankReturn));
    // A tail call with a gate that is not the last.
    let mut c = core();
    let first = c.jump(bank_va(0), 0x10_0001).unwrap();
    c.jump(bank_va(1), 0x10_0003).unwrap();
    assert_eq!(c.jump(bank_va(2), first.lr), Err(Fatal::BankReturn));
    // A bank, or a page of one, that the store does not have.
    assert_eq!(core().jump(bank_va(3), 0x10_0001), Err(Fatal::NoSuchBank));
    assert_eq!(core().jump(bank_va(1) + 3 * PAGE_SIZE, 0x10_0001), Err(Fatal::NoSuchBank));
    assert_eq!(core().jump(bank_va(0) + BANK_STRIDE - 2, 0x10_0001), Err(Fatal::NoSuchBank));
    // An exception handler in a bank (LR is EXC_RETURN): it could not
    // return through a gate.
    assert_eq!(core().jump(bank_va(0), 0xFFFF_FFF9), Err(Fatal::BankReturn));
    assert_eq!(core().jump(bank_va(0), 0x10_0000), Err(Fatal::BankReturn));
    // Data at a link address, the window with no bank in it, and the end of
    // a bank shorter than the window.
    let mut c = core();
    assert_eq!(c.fault(bank_va(0), CODE_WIN), Action::Fatal(Fatal::NotPaged));
    assert_eq!(c.fault(code_page_va(112), CODE_WIN), Action::Fatal(Fatal::NoSuchPage));
    c.jump(bank_va(1), 0x10_0001).unwrap();
    assert!(matches!(c.fault(code_page_va(112), CODE_WIN), Action::Load { .. }));
    assert_eq!(c.fault(code_page_va(115), CODE_WIN), Action::Fatal(Fatal::NoSuchPage));
}

#[test]
fn nesting_beyond_the_table_is_fatal() {
    let mut c = core();
    for i in 0..BANK_DEPTH as u32 {
        c.jump(bank_va(i % 2), 0x10_0001).unwrap();
    }
    assert_eq!(c.jump(bank_va(2), 0x10_0001), Err(Fatal::BankDepth));
}

#[test]
fn maps_the_pager_cannot_use() {
    let b = banks();
    let ok = |b: Banks, ncode| {
        let mut c = PagerCore::new();
        c.init_with(ncode, NRO, 0);
        c.set_banks(b)
    };
    assert!(ok(b, 112));
    assert!(ok(Banks::default(), 128));
    assert!(!ok(b, 113), "common code in the window");
    assert!(!ok(Banks { first: 110, ..b }, 20), "slots differ from the link address's");
    assert!(!ok(Banks { first: 116, ..b }, 20), "past the code window");
    assert!(!ok(Banks { pages: 12, ..b }, 20), "a bank larger than the window");
    assert!(!ok(Banks { first: 0, pages: 36, size: [0; MAX_BANKS] }, 0), "larger than a stride");
}
