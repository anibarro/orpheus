//! VER-2: a flash access that goes wrong once while the player goes on
//! (`powercut.rs` has the cuts: everything after them fails too, and the
//! player starts again). Every read, erase and program of every change
//! reports an error, or reports one although it was carried out, or gets
//! lost without a word. Then:
//!
//! * with the journal sector nothing is lost: the vault holds the entries
//!   from before the change or from after it, in this session and after the
//!   next start, and exactly one of the two PINs opens it;
//! * a change that reported success is there;
//! * without the journal sector a vault that is gone says so ("damaged",
//!   not "wrong PIN").

use embassy_futures::block_on;
use orpheus_otp::service::{Authenticator, Event, SCRATCH, State};
use orpheus_otp::vault::{SECTOR, Vault};
use orpheus_otp::{Entry, Storage};

const DEV: &[u8] = b"fault-device";
const IT: u32 = 1000;
const PIN: &[u8] = b"2580";
const NEW_PIN: &[u8] = b"13579";
const URIS: &[u8] = b"otpauth://totp/GitHub:me?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=GitHub\n\
otpauth://hotp/Bank:x?secret=MFRGGZDFMZTWQ2LK&counter=3&digits=8&issuer=Bank\n\
otpauth://totp/Mail:you?secret=JBSWY3DPEHPK3PXP&issuer=Mail\n";
const MORE: &[u8] = b"otpauth://totp/Shop:you?secret=JBSWY3DPEHPK3PXQ&issuer=Shop\n";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    /// An error, and nothing was done.
    Refused,
    /// An error, but it was done.
    Late,
    /// No error, and nothing was done (writes only).
    Lost,
}

#[derive(Clone)]
struct Nor {
    mem: Vec<u8>,
    calls: u32,
    fault: Option<(u32, Fault)>,
    journal: bool,
}

impl Nor {
    /// Carry out `f` as the fault wants it.
    fn call(&mut self, write: bool, f: impl FnOnce(&mut [u8])) -> Result<(), ()> {
        let fault = self.fault.filter(|x| x.0 == self.calls).map(|x| x.1);
        self.calls += 1;
        match fault {
            None => f(&mut self.mem),
            Some(Fault::Refused) => return Err(()),
            Some(Fault::Lost) if write => {}
            Some(Fault::Late | Fault::Lost) => {
                f(&mut self.mem);
                if fault == Some(Fault::Late) {
                    return Err(());
                }
            }
        }
        Ok(())
    }

    fn arm(&mut self, fault: Option<(u32, Fault)>) {
        self.calls = 0;
        self.fault = fault;
    }
}

impl Storage for &mut Nor {
    type Error = ();
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<(), ()> {
        let o = off as usize;
        assert!(self.journal || o + buf.len() <= SECTOR);
        self.call(false, |m| buf.copy_from_slice(&m[o..o + buf.len()]))
    }
    fn program(&mut self, off: u32, data: &[u8]) -> Result<(), ()> {
        assert!(off % 4 == 0 && data.len() % 4 == 0);
        let o = off as usize;
        self.call(true, |m| m[o..o + data.len()].iter_mut().zip(data).for_each(|(a, b)| *a &= b))
    }
    fn erase(&mut self) -> Result<(), ()> {
        self.call(true, |m| m[..SECTOR].fill(0xFF))
    }
    fn has_journal(&self) -> bool {
        self.journal
    }
    fn erase_journal(&mut self) -> Result<(), ()> {
        self.call(true, |m| m[SECTOR..].fill(0xFF))
    }
}

type Auth<'a> = Authenticator<&'a mut Nor>;

/// Enter `pin` as soon as the back-off allows it.
fn enter(a: &mut Auth<'_>, pin: &[u8]) -> Option<Event> {
    let State::Locked { wait_ms, .. } = a.state(0) else { return None };
    let job = block_on(a.unlock(pin, wait_ms)).ok()?;
    Some(block_on(a.finish(job, wait_ms, &mut vec![0; SCRATCH])))
}

fn start(nor: &mut Nor) -> Auth<'_> {
    let mut a = Authenticator::new(nor, DEV, IT);
    let _ = block_on(a.load(0));
    a
}

fn entries(a: &mut Auth<'_>) -> Vec<Entry> {
    (0..a.count()).map(|i| block_on(a.entry(i)).expect("every entry reads")).collect()
}

/// The entries, and whether the new PIN opened it; `None`: neither does.
fn open(a: &mut Auth<'_>) -> Option<(Vec<Entry>, bool)> {
    let old = enter(a, PIN)? == Event::Unlocked;
    let e = if old { entries(a) } else { Vec::new() };
    a.lock();
    let new = enter(a, NEW_PIN)? == Event::Unlocked;
    assert!(!(old && new), "both PINs open it");
    let e = if new { entries(a) } else { e };
    a.lock();
    (old || new).then_some((e, new))
}

fn vault(journal: bool) -> Nor {
    let mut nor = Nor { mem: vec![0xFF; 2 * SECTOR], calls: 0, fault: None, journal };
    let mut a = start(&mut nor);
    let job = a.create(PIN, 0).unwrap();
    assert_eq!(block_on(a.finish(job, 0, &mut vec![0; SCRATCH])), Event::Created);
    assert!(block_on(a.import(URIS, &mut vec![0; SCRATCH], 0)).unwrap().consumed());
    nor
}

type Change = fn(&mut Auth<'_>) -> bool;

/// The changes; `true` when the app would say it worked.
const CHANGES: [(&str, Change); 5] = [
    ("import", |a| block_on(a.import(MORE, &mut vec![0; SCRATCH], 0)).is_ok()),
    ("delete", |a| block_on(a.delete(0, &mut vec![0; SCRATCH], 0)).is_ok()),
    ("move", |a| block_on(a.swap_next(1, &mut vec![0; SCRATCH], 0)).is_ok()),
    ("next code", |a| block_on(a.next_code(1, &mut vec![0; SCRATCH], 0)).is_ok()),
    ("PIN", |a| {
        let mut s = vec![0; SCRATCH];
        let Ok(job) = block_on(a.unlock(PIN, 0)) else { return false };
        if block_on(a.finish(job, 0, &mut s)) != Event::Unlocked {
            return false;
        }
        let Ok(job) = a.change_pin(NEW_PIN, 0) else { return false };
        block_on(a.finish(job, 0, &mut s)) == Event::PinChanged
    }),
];

fn sweep(journal: bool) {
    let begin = vault(journal);
    for (name, change) in CHANGES {
        let before = {
            let mut n = begin.clone();
            let mut a = start(&mut n);
            enter(&mut a, PIN);
            (entries(&mut a), false)
        };
        let mut done = begin.clone();
        done.arm(None);
        let mut a = start(&mut done);
        assert_eq!(enter(&mut a, PIN), Some(Event::Unlocked));
        assert!(change(&mut a), "{name}");
        drop(a);
        // The calls after the first unlock are the change's.
        let calls = {
            let mut n = begin.clone();
            n.arm(None);
            enter(&mut start(&mut n), PIN);
            n.calls..done.calls
        };
        done.arm(None);
        let after = open(&mut start(&mut done)).unwrap();
        assert_ne!(before, after, "{name}");
        for k in calls {
            for fault in [Fault::Refused, Fault::Late, Fault::Lost] {
                let at = format!("journal {journal}, {name}, call {k}, {fault:?}");
                let mut n = begin.clone();
                n.arm(Some((k, fault)));
                let mut a = start(&mut n);
                assert_eq!(enter(&mut a, PIN), Some(Event::Unlocked), "{at}");
                let ok = change(&mut a);
                // This session goes on.
                match a.state(0) {
                    State::Unlocked { .. } => {
                        let e = entries(&mut a);
                        assert!(e == before.0 || e == after.0, "{at}");
                        assert!(!ok || e == after.0, "{at}: reported as done");
                    }
                    State::Locked { .. } => {
                        assert!(!ok, "{at}");
                        let r = open(&mut a).unwrap_or_else(|| panic!("{at}: locked, and no PIN opens it"));
                        assert!(r == before || r == after, "{at}");
                    }
                    State::Damaged | State::Absent => assert!(!ok && !journal, "{at}: lost"),
                    // The reading again failed: the next start does it.
                    State::Unknown => assert!(!ok, "{at}"),
                    s => panic!("{at}: {s:?}"),
                }
                // The next start.
                let n = a.into_storage();
                n.arm(None);
                let mut a = start(n);
                match a.state(0) {
                    State::Locked { .. } => {
                        let r = open(&mut a).unwrap_or_else(|| panic!("{at}: no PIN opens it"));
                        assert!(r == before || r == after, "{at}, next start");
                        assert!(!ok || r == after, "{at}, next start: reported as done");
                    }
                    State::Damaged | State::Absent if !journal && !ok => {
                        // Set up again.
                        assert!(a.create(PIN, 0).is_ok(), "{at}");
                    }
                    s => panic!("{at}, next start: {s:?}"),
                }
            }
        }
    }
}

#[test]
fn one_fault_in_a_change_with_the_journal() {
    sweep(true);
}

#[test]
fn one_fault_in_a_change_without_the_journal() {
    sweep(false);
}

/// VER-2, 2026-12-26: without the journal sector a write that failed left
/// half a vault and a service that still took it for whole: it went on as
/// unlocked, then answered every PIN with "wrong PIN".
#[test]
fn regress_failed_write_without_a_journal_says_damaged() {
    let begin = vault(false);
    let mut n = begin.clone();
    n.arm(None);
    enter(&mut start(&mut n), PIN);
    let from = n.calls;
    let mut hit = false;
    for k in from..from + 12 {
        let mut m = begin.clone();
        m.arm(Some((k, Fault::Refused)));
        let mut a = start(&mut m);
        enter(&mut a, PIN);
        if block_on(a.import(MORE, &mut vec![0; SCRATCH], 0)).is_ok() {
            continue;
        }
        match a.state(0) {
            State::Absent => {}
            State::Damaged => hit = true,
            State::Unlocked { .. } => assert_eq!(entries(&mut a).len(), 3, "call {k}"),
            // Read again, and nothing had changed.
            _ => assert_eq!(enter(&mut a, PIN), Some(Event::Unlocked), "call {k}"),
        }
    }
    assert!(hit);
}

/// The attempt bitmap at three quarters: the next unlock rewrites the
/// sector.
fn nearly_full(mut n: Nor) -> Nor {
    for map in [128, 192] {
        n.mem[map..map + 47].fill(0);
        n.mem[map + 47] = 0x80;
    }
    n
}

/// VER-2, 2026-12-26: the rewrite of the attempt bitmap failed after its
/// point of no return: the app said "unlocked" over a vault that was not
/// there (every code failed), and after the lock no PIN was taken until the
/// player was started again.
#[test]
fn regress_failed_compaction_reads_the_vault_again() {
    let begin = nearly_full(vault(true));
    let mut done = begin.clone();
    done.arm(None);
    let mut a = start(&mut done);
    assert_eq!(enter(&mut a, PIN), Some(Event::Unlocked));
    drop(a);
    let calls = done.calls;
    assert_eq!(done.mem[128..136], [0xFF; 8], "compacted");
    let mut a = start(&mut done);
    enter(&mut a, PIN);
    let before = entries(&mut a);
    drop(a);
    let mut failed = 0;
    for k in 0..calls {
        for fault in [Fault::Refused, Fault::Late, Fault::Lost] {
            let at = format!("call {k}, {fault:?}");
            let mut n = begin.clone();
            n.arm(Some((k, fault)));
            let mut a = start(&mut n);
            if a.state(0) == State::Unknown {
                block_on(a.load(0)).unwrap();
            }
            let e = enter(&mut a, PIN);
            match a.state(0) {
                State::Unlocked { count: 3 } => {
                    assert_eq!((e, entries(&mut a)), (Some(Event::Unlocked), before.clone()), "{at}");
                }
                State::Locked { .. } => {
                    assert_ne!(e, Some(Event::Unlocked), "{at}");
                    failed += 1;
                    let e = enter(&mut a, PIN);
                    assert_eq!((e, entries(&mut a)), (Some(Event::Unlocked), before.clone()), "{at}");
                }
                s => panic!("{at}: {s:?}"),
            }
        }
    }
    assert!(failed > 0);
}

/// VER-2, 2026-12-26: a start that finishes a cut write copied the journal,
/// set the commit word and compared only then. A program that got lost made
/// a wrong vault that counted as newer than the journal, and the next start
/// erased the journal, the only good copy.
#[test]
fn regress_fault_while_the_journal_is_copied() {
    let whole = vault(true);
    let before = {
        let mut n = whole.clone();
        let mut a = start(&mut n);
        enter(&mut a, PIN);
        entries(&mut a)
    };
    // Cut after the vault sector was erased, the journal being committed.
    let mut torn = whole.clone();
    let (v, j) = torn.mem.split_at_mut(SECTOR);
    j.copy_from_slice(v);
    j[0x50..0x60].fill(0x11);
    v.fill(0xFF);
    torn.arm(None);
    let calls = {
        let mut n = torn.clone();
        drop(start(&mut n));
        n.calls
    };
    for k in 0..calls {
        for fault in [Fault::Refused, Fault::Late, Fault::Lost] {
            let mut n = torn.clone();
            n.arm(Some((k, fault)));
            drop(start(&mut n));
            n.arm(None);
            let r = open(&mut start(&mut n));
            assert_eq!(r, Some((before.clone(), false)), "call {k}, {fault:?}");
        }
    }
}

/// A fault can leave the journal of a finished write behind. Wiping takes
/// it along, or the next start would bring the accounts back; the next
/// write takes its place, or the next start would undo it.
#[test]
fn a_journal_left_behind_does_not_come_back() {
    let begin = vault(true);
    let mut n = begin.clone();
    n.arm(None);
    let mut a = start(&mut n);
    enter(&mut a, PIN);
    assert!((CHANGES[0].1)(&mut a));
    drop(a);
    let calls = n.calls;
    let mut left = 0;
    for k in 0..calls {
        for fault in [Fault::Refused, Fault::Late, Fault::Lost] {
            let at = format!("call {k}, {fault:?}");
            let mut n = begin.clone();
            n.arm(Some((k, fault)));
            let mut a = start(&mut n);
            enter(&mut a, PIN);
            (CHANGES[0].1)(&mut a);
            drop(a);
            n.arm(None);
            left += u32::from(n.mem[SECTOR..].iter().any(|&b| b != 0xFF));
            // What the app has in its hands goes on with it; here without
            // the start that would tidy up.
            let mut wiped = n.clone();
            let mut v = Vault::new(&mut wiped);
            block_on(v.wipe()).unwrap();
            assert!(wiped.mem[..SECTOR].iter().all(|&b| b == 0xFF), "{at}");
            let a = start(&mut wiped);
            assert_eq!(a.state(0), State::Absent, "{at}");
            drop(a);

            // The same fault, and the session goes on with a deletion.
            let mut n = begin.clone();
            n.arm(Some((k, fault)));
            let mut a = start(&mut n);
            enter(&mut a, PIN);
            (CHANGES[0].1)(&mut a);
            if !matches!(a.state(0), State::Unlocked { .. }) {
                let _ = block_on(a.load(0));
                enter(&mut a, PIN);
            }
            let before = entries(&mut a);
            assert!((CHANGES[1].1)(&mut a), "{at}");
            assert_eq!(entries(&mut a), before[1..], "{at}");
            drop(a);
            n.arm(None);
            assert_eq!(open(&mut start(&mut n)), Some((before[1..].to_vec(), false)), "{at}");
        }
    }
    assert!(left > 0, "no fault leaves a journal");
}
