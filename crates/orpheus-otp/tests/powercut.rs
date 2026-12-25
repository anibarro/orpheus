//! OTP-2b: the vault under power cuts, with the journal sector (vault.rs,
//! "Power cuts"). Every change the Authenticator can make is cut at every
//! NOR operation, each operation left undone, half done or (an erase) as a
//! mixture of old and erased bytes; the recovery at the next start is cut the
//! same way. Whatever happens:
//!
//! * exactly one secret opens the vault: the old one or the new one;
//! * its entries are those before the change or those after it, all of them;
//! * no copy under the other secret is left in either sector;
//! * the wrong-PIN count is not lost by a recovery that changes nothing;
//! * firmware that does not know the journal (the older image in the other
//!   slot) finds the old vault or the new one, or says "damaged" while a
//!   committed journal is there; what it then writes is not undone;
//! * a journal sector that is neither blank nor ours is never written.
//!
//! The journal is in every build; what needs a passphrase or a rename is
//! run with the feature `otp-entry`.

use embassy_futures::block_on;
use orpheus_otp::service::{Authenticator, Event, Job, SCRATCH, State};
use orpheus_otp::vault::SECTOR;
use orpheus_otp::{Entry, SecretKind, Status, Storage, Vault, VaultError, uri};

const DEV: &[u8] = b"cut-device";
const IT: u32 = 1000;
const PIN: &[u8] = b"2580";
const PHRASE: &[u8] = b"correct horse battery";
const JOURNAL: std::ops::Range<usize> = SECTOR..2 * SECTOR;

/// How the operation that the cut hits ends.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Torn {
    /// Not started.
    None,
    /// The first half of the bytes.
    Half,
    /// All but the start: an erase that got to the payload, not the header.
    Tail,
    /// Every other bit pattern: erases and programs that were weak.
    Mixed,
    /// Done, but the player died before it knew.
    Whole,
}
const TORN: [Torn; 5] = [Torn::None, Torn::Half, Torn::Tail, Torn::Mixed, Torn::Whole];

/// Two NOR sectors: the vault and its journal.
#[derive(Clone)]
struct Nor {
    mem: Vec<u8>,
    ops: u32,
    cut: Option<(u32, Torn)>,
    dead: bool,
    journal: bool,
    /// `journal_refused` calls.
    refused: u32,
}

impl Nor {
    fn new() -> Self {
        Nor { mem: vec![0xFF; 2 * SECTOR], ops: 0, cut: None, dead: false, journal: true, refused: 0 }
    }

    fn change(&mut self, at: usize, new: &dyn Fn(usize, u8) -> u8, n: usize) -> Result<(), ()> {
        if self.dead {
            return Err(());
        }
        let torn = match self.cut {
            Some((k, t)) if k == self.ops => {
                self.dead = true;
                t
            }
            _ => Torn::Whole,
        };
        self.ops += 1;
        for i in 0..n {
            let old = self.mem[at + i];
            let v = new(i, old);
            self.mem[at + i] = match torn {
                Torn::None => old,
                Torn::Half => {
                    if i < n / 2 {
                        v
                    } else {
                        old
                    }
                }
                Torn::Tail => {
                    if i < n.min(256) / 2 {
                        old
                    } else {
                        v
                    }
                }
                Torn::Mixed => {
                    let m = (i as u8).wrapping_mul(0x9D) ^ 0x35;
                    (v & m) | (old & !m)
                }
                Torn::Whole => v,
            };
        }
        if self.dead { Err(()) } else { Ok(()) }
    }

    /// The player starts again.
    fn restart(&mut self, cut: Option<(u32, Torn)>) {
        self.dead = false;
        self.ops = 0;
        self.cut = cut;
    }
}

impl Storage for &mut Nor {
    type Error = ();
    async fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<(), ()> {
        let o = off as usize;
        assert!(self.journal || o + buf.len() <= SECTOR);
        buf.copy_from_slice(&self.mem[o..o + buf.len()]);
        if self.dead { Err(()) } else { Ok(()) }
    }
    async fn program(&mut self, off: u32, data: &[u8]) -> Result<(), ()> {
        assert!(off % 4 == 0 && data.len() % 4 == 0);
        let o = off as usize;
        assert_eq!(o / SECTOR, (o + data.len() - 1) / SECTOR, "a program inside one sector");
        self.change(o, &|i, old| old & data[i], data.len())
    }
    async fn erase(&mut self) -> Result<(), ()> {
        self.change(0, &|_, _| 0xFF, SECTOR)
    }
    fn has_journal(&self) -> bool {
        self.journal
    }
    async fn erase_journal(&mut self) -> Result<(), ()> {
        self.change(SECTOR, &|_, _| 0xFF, SECTOR)
    }
    fn journal_refused(&mut self) {
        self.refused += 1;
    }
}

type Auth<'a> = Authenticator<&'a mut Nor>;

fn finish(a: &mut Auth<'_>, job: Job) -> Event {
    block_on(a.finish(job, 0, &mut vec![0u8; SCRATCH]))
}

/// Load at `now` = 0 and unlock.
fn unlock<'a>(nor: &'a mut Nor, secret: &[u8]) -> Option<Auth<'a>> {
    let mut a = Authenticator::new(nor, DEV, IT);
    block_on(a.load(0)).ok()?;
    let State::Locked { wait_ms, .. } = a.state(0) else { return None };
    let job = block_on(a.unlock(secret, wait_ms)).ok()?;
    (finish(&mut a, job) == Event::Unlocked).then_some(a)
}

fn entries(a: &mut Auth<'_>) -> Vec<Entry> {
    (0..a.count()).map(|i| block_on(a.entry(i)).expect("every entry reads")).collect()
}

const URIS: &str = "otpauth://totp/GitHub:me?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=GitHub\n\
otpauth://hotp/Bank:x?secret=MFRGGZDFMZTWQ2LK&counter=3&digits=8&issuer=Bank\n\
otpauth://totp/Mail:you?secret=JBSWY3DPEHPK3PXP&issuer=Mail\n";

/// A vault with three entries under `secret`.
fn vault(kind: SecretKind, secret: &[u8]) -> Nor {
    let mut nor = Nor::new();
    let mut a = Authenticator::new(&mut nor, DEV, IT);
    block_on(a.load(0)).unwrap();
    let job = a.begin_create(kind, secret, 0).unwrap();
    assert_eq!(finish(&mut a, job), Event::Created);
    assert!(block_on(a.import(URIS.as_bytes(), &mut vec![0u8; SCRATCH], 0)).unwrap().consumed());
    drop(a);
    nor.restart(None);
    nor
}

/// `secret` opens the raw sector `s` of `nor` (a thief's copy of the flash).
fn opens(nor: &Nor, s: usize, secret: &[u8]) -> bool {
    let mut one = Nor::new();
    one.journal = false;
    one.mem[..SECTOR].copy_from_slice(&nor.mem[s * SECTOR..(s + 1) * SECTOR]);
    // A missing commit word does not stop a thief.
    one.mem[..4].copy_from_slice(b"YVLT");
    one.mem[76..80].fill(0);
    let mut v = Vault::new(&mut one);
    matches!(block_on(v.load(0)), Ok(Status::Locked { .. })) && {
        let w = v.wait_ms(0);
        !matches!(
            block_on(v.unlock(secret, DEV, w)),
            Err(VaultError::WrongKey | VaultError::NoVault | VaultError::Storage(()))
        )
    }
}

/// Run `op` on a copy of `start`, cut everywhere, the recovery cut too.
fn sweep(name: &str, start: &Nor, old: &[u8], new: &[u8], op: &dyn Fn(&mut Auth<'_>) -> bool) {
    // Without a cut: what the change leads to.
    let mut done = start.clone();
    let total = count_ops(&mut done, old, op);
    done.restart(None);
    let before = entries(&mut unlock(&mut start.clone(), old).unwrap());
    let after =
        entries(&mut unlock(&mut done.clone(), new).unwrap_or_else(|| panic!("{name}: the new secret")));
    assert!(total >= 8, "{name}: {total} operations with a journal");
    let mut news = 0;
    for k in 0..total {
        for t in TORN {
            let mut n = start.clone();
            cut_in(&mut n, old, op, (k, t));
            assert!(n.dead, "{name}: the cut at {k} hit");
            // The next start, itself cut at each of its operations.
            for k2 in 0..=24u32 {
                for t2 in [Torn::Half, Torn::Tail, Torn::Mixed, Torn::Whole] {
                    let mut m = n.clone();
                    m.restart(Some((k2, t2)));
                    let mut a = Authenticator::new(&mut m, DEV, IT);
                    let _ = block_on(a.load(0));
                    drop(a);
                    let hit = m.dead;
                    if !hit && t2 != Torn::Half {
                        break;
                    }
                    m.restart(None);
                    let at = format!("{name}: cut {k} {t:?}, then {k2} {t2:?}");
                    let is_new = check(&m, old, new, &before, &after, &at);
                    news += u32::from(is_new);
                }
            }
        }
    }
    assert!(news > 0, "{name}: some cuts end in the new vault");
    older(name, start, old, new, op, total, (&before, &after));
}

/// Load, unlock and read as firmware from before the journal does.
fn older_reads(n: &mut Nor, secret: &[u8]) -> Option<Vec<Entry>> {
    n.journal = false;
    let got = unlock(n, secret).map(|mut a| entries(&mut a));
    n.journal = true;
    got
}

/// The same cuts, and then the older image starts instead of this one.
fn older(
    name: &str,
    start: &Nor,
    old: &[u8],
    new: &[u8],
    op: &dyn Fn(&mut Auth<'_>) -> bool,
    total: u32,
    (before, after): (&[Entry], &[Entry]),
) {
    let extra = uri::parse("otpauth://totp/Older:o?secret=NBSWY3DPO5XXE3DE&issuer=Older").unwrap();
    let mut damaged = 0;
    for k in 0..total {
        for t in TORN {
            let at = format!("{name}: cut {k} {t:?}, then an older image");
            let mut n = start.clone();
            cut_in(&mut n, old, op, (k, t));
            n.restart(None);
            let is_new = older_reads(&mut n.clone(), new).as_deref() == Some(after);
            let is_old = older_reads(&mut n.clone(), old).as_deref() == Some(before);
            if is_new || is_old {
                // It changes the vault: that is newer than any journal.
                let secret = if is_new { new } else { old };
                n.journal = false;
                let mut a = unlock(&mut n, secret).unwrap();
                assert_eq!(block_on(a.add(&extra, &mut vec![0u8; SCRATCH], 0)), Ok(true), "{at}");
                let theirs = entries(&mut a);
                drop(a);
                n.journal = true;
                let mut a = unlock(&mut n, secret).unwrap_or_else(|| panic!("{at}: opens afterwards"));
                assert_eq!(entries(&mut a), theirs, "{at}: its change was undone");
                continue;
            }
            // Between the vault's erase and its commit word: it says so, and
            // the journal is whole.
            damaged += 1;
            n.journal = false;
            let mut a = Authenticator::new(&mut n, DEV, IT);
            let st = block_on(a.load(0)).map(|()| a.state(0));
            drop(a);
            n.journal = true;
            assert!(matches!(st, Ok(State::Damaged | State::Absent)), "{at}: says {st:?}");
            let mut back = n.clone();
            let mut a = unlock(&mut back, new).unwrap_or_else(|| panic!("{at}: this image finishes"));
            assert_eq!(entries(&mut a), after, "{at}");
            drop(a);
            // The user makes a new vault there: it stays.
            n.journal = false;
            let mut a = Authenticator::new(&mut n, DEV, IT);
            block_on(a.load(0)).unwrap();
            block_on(a.wipe()).unwrap();
            let job = a.create(b"8642", 0).unwrap();
            assert_eq!(finish(&mut a, job), Event::Created, "{at}");
            drop(a);
            n.journal = true;
            assert_eq!(unlock(&mut n, b"8642").expect("its vault stays").count(), 0, "{at}");
        }
    }
    assert!(damaged > 0, "{name}: some cuts hit the vault sector's rewrite");
}

/// Operations `op` makes on an unlocked vault.
fn count_ops(n: &mut Nor, old: &[u8], op: &dyn Fn(&mut Auth<'_>) -> bool) -> u32 {
    let base = {
        let mut c = n.clone();
        drop(unlock(&mut c, old).unwrap());
        c.ops
    };
    let mut a = unlock(n, old).unwrap();
    assert!(op(&mut a));
    drop(a);
    n.ops - base
}

/// `op` with a cut at its operation `cut.0`.
fn cut_in(n: &mut Nor, old: &[u8], op: &dyn Fn(&mut Auth<'_>) -> bool, cut: (u32, Torn)) {
    let base = {
        let mut c = n.clone();
        drop(unlock(&mut c, old).unwrap());
        c.ops
    };
    n.cut = Some((base + cut.0, cut.1));
    let mut a = unlock(n, old).unwrap();
    let ok = op(&mut a);
    // A cut in the last step (the journal's retirement) is not an error.
    let _ = ok;
}

/// After the restart: the vault is the old one or the new one. True: new.
fn check(m: &Nor, old: &[u8], new: &[u8], before: &[Entry], after: &[Entry], at: &str) -> bool {
    let mut n = m.clone();
    let got = {
        let a = unlock(&mut n, new);
        a.map(|mut a| entries(&mut a))
    };
    let is_new = got.as_deref() == Some(after);
    if is_new {
        if old != new {
            let mut n = m.clone();
            assert!(unlock(&mut n, old).is_none(), "{at}: the old secret still opens it");
        }
    } else {
        let mut n = m.clone();
        let mut a = unlock(&mut n, old).unwrap_or_else(|| panic!("{at}: no secret opens the vault"));
        assert_eq!(entries(&mut a), before, "{at}: the old entries");
        assert!(old == new || got.is_none(), "{at}: the new secret opens other entries");
    }
    // After a start that was not cut no other copy is there.
    let mut n = m.clone();
    let mut a = Authenticator::new(&mut n, DEV, IT);
    block_on(a.load(0)).unwrap_or_else(|_| panic!("{at}: loads"));
    drop(a);
    // The journal is blank, or (its own erase, or the first word of it, was
    // cut) nothing that is known for ours, and then left as it is.
    if !n.mem[JOURNAL].iter().all(|&b| b == 0xFF) {
        assert_ne!(&n.mem[JOURNAL][..4], b"YVLT", "{at}: the journal is retired");
        assert_eq!(n.mem[JOURNAL], m.mem[JOURNAL], "{at}: somebody else's sector was written");
        assert!(n.refused > 0, "{at}: said so");
    }
    if old != new {
        let other = if is_new { old } else { new };
        assert!(!opens(&n, 0, other) && !opens(&n, 1, other), "{at}: a copy under the other secret");
    }
    is_new
}

/// The change as the app makes it: the present secret again, then the new.
fn change(old: &'static [u8], kind: SecretKind, secret: &'static [u8]) -> impl Fn(&mut Auth<'_>) -> bool {
    move |a| {
        let Ok(job) = block_on(a.unlock(old, 0)) else { return false };
        if finish(a, job) != Event::Unlocked {
            return false;
        }
        let Ok(job) = a.begin_change(kind, secret, 0) else { return false };
        finish(a, job) == Event::PinChanged
    }
}

fn with(f: impl Fn(&mut Auth<'_>, &mut [u8]) -> bool) -> impl Fn(&mut Auth<'_>) -> bool {
    move |a| f(a, &mut vec![0u8; SCRATCH])
}

#[cfg(feature = "otp-entry")]
#[test]
fn pin_to_passphrase_and_back() {
    let start = vault(SecretKind::Pin, PIN);
    sweep("PIN to passphrase", &start, PIN, PHRASE, &change(PIN, SecretKind::Passphrase, PHRASE));
    let start = vault(SecretKind::Passphrase, PHRASE);
    sweep("passphrase to PIN", &start, PHRASE, PIN, &change(PHRASE, SecretKind::Pin, PIN));
}

/// Every change of the shipped firmware: import, "Next code", another PIN,
/// provisioning, delete, move.
#[test]
fn every_change_under_a_pin() {
    let start = vault(SecretKind::Pin, PIN);
    let e = uri::parse("otpauth://totp/New:n?secret=KRUGKIDROVUWG2ZA&issuer=New").unwrap();
    let more =
        b"otpauth://totp/A:a?secret=KRUGKIDROVUWG2ZA\notpauth://hotp/B:b?secret=MFRGGZDFMZTWQ2LK&counter=1\n";
    let p = PIN;
    sweep("PIN", &start, PIN, b"13579", &change(PIN, SecretKind::Pin, b"13579"));
    sweep("import", &start, p, p, &with(|a, s| block_on(a.import(more, s, 0)).is_ok_and(|r| r.added == 2)));
    sweep("next code", &start, p, p, &with(|a, s| block_on(a.next_code(1, s, 0)).is_ok()));
    sweep("add", &start, p, p, &with(|a, s| block_on(a.add(&e, s, 0)) == Ok(true)));
    sweep("delete", &start, p, p, &with(|a, s| block_on(a.delete(1, s, 0)).is_ok()));
    sweep("move", &start, p, p, &with(|a, s| block_on(a.swap_next(0, s, 0)).is_ok()));
}

#[cfg(feature = "otp-entry")]
#[test]
fn changes_under_a_passphrase() {
    let start = vault(SecretKind::Passphrase, PHRASE);
    let p = PHRASE;
    sweep(
        "passphrase",
        &start,
        PHRASE,
        b"another long one!",
        &change(PHRASE, SecretKind::Passphrase, b"another long one!"),
    );
    sweep("rename", &start, p, p, &with(|a, s| block_on(a.rename(0, "GitLab", "x", s, 0)) == Ok(true)));
    sweep("next code", &start, p, p, &with(|a, s| block_on(a.next_code(1, s, 0)).is_ok()));
}

/// The journal stayed (its retirement failed): the next change is cut the
/// same way, starting with a journal of ours in the sector.
#[test]
fn a_journal_that_stayed_is_replaced() {
    let mut start = vault(SecretKind::Pin, PIN);
    let (v, j) = start.mem.split_at_mut(SECTOR);
    j.copy_from_slice(v);
    // Its load retires it; put it back afterwards, as a failed erase would.
    let left = j.to_vec();
    let op = with(|a, s| block_on(a.next_code(1, s, 0)).is_ok());
    sweep("with a journal", &start, PIN, PIN, &op);
    let mut n = start.clone();
    n.mem[JOURNAL].copy_from_slice(&left);
    drop(unlock(&mut n, PIN).unwrap());
    assert!(n.mem[JOURNAL].iter().all(|&b| b == 0xFF));
}

/// Somebody else's bytes in the journal sector, first or last byte: every
/// change works as before the journal, nothing there is written, erased or
/// wiped, and it is reported. PIN to passphrase is not offered then.
#[test]
fn a_foreign_journal_sector_is_never_written() {
    for at in [SECTOR, SECTOR + 3, SECTOR + 77, 2 * SECTOR - 1] {
        let mut nor = vault(SecretKind::Pin, PIN);
        nor.mem[at] = 0x5A;
        let was = nor.mem[JOURNAL].to_vec();
        let mut a = unlock(&mut nor, PIN).unwrap();
        assert!(!a.can_switch());
        assert_eq!(a.begin_change(SecretKind::Passphrase, PHRASE, 0).err(), Some(VaultError::BadIndex));
        let mut s = vec![0u8; SCRATCH];
        assert!(block_on(a.next_code(1, &mut s, 0)).is_ok());
        assert!(block_on(a.delete(0, &mut s, 0)).is_ok());
        assert!(change(PIN, SecretKind::Pin, b"13579")(&mut a));
        drop(a);
        assert_eq!(nor.mem[JOURNAL], was, "byte {at}");
        assert!(nor.refused >= 4);
        let mut a = unlock(&mut nor, b"13579").unwrap();
        assert_eq!(a.count(), 2);
        block_on(a.wipe()).unwrap();
        drop(a);
        assert_eq!(nor.mem[JOURNAL], was, "byte {at}: wiped");
        assert!(nor.mem[..SECTOR].iter().all(|&b| b == 0xFF));
    }
}

/// Only a change writes the journal, only a cut makes a start write.
#[test]
fn a_start_and_an_unlock_leave_the_journal_alone() {
    let mut nor = vault(SecretKind::Pin, PIN);
    let mut a = Authenticator::new(&mut nor, DEV, IT);
    block_on(a.load(0)).unwrap();
    drop(a);
    assert_eq!(nor.ops, 0, "a start writes nothing");
    drop(unlock(&mut nor, PIN).unwrap());
    assert_eq!(nor.ops, 2, "an unlock: its attempt and its success");
    assert!(nor.mem[JOURNAL].iter().all(|&b| b == 0xFF));
}

/// The rewrite with fresh bitmaps after 384 unlocks lost the vault in a cut
/// before the journal.
#[test]
fn compaction() {
    let mut nor = vault(SecretKind::Pin, PIN);
    let mut unlocks = 0;
    // Up to the unlock that compacts.
    let ready = loop {
        let was = nor.clone();
        let ops = nor.ops;
        drop(unlock(&mut nor, PIN).unwrap());
        if nor.ops - ops > 2 {
            break was;
        }
        unlocks += 1;
        assert!(unlocks < 600);
    };
    let before = entries(&mut unlock(&mut ready.clone(), PIN).unwrap());
    for k in 0..12 {
        for t in TORN {
            let mut n = ready.clone();
            n.restart(Some((k, t)));
            drop(unlock(&mut n, PIN));
            n.restart(None);
            let mut a = unlock(&mut n, PIN).unwrap_or_else(|| panic!("cut {k} {t:?}"));
            assert_eq!(entries(&mut a), before, "cut {k} {t:?}");
        }
    }
}

/// A set-up cut anywhere leaves no vault, or an empty one the new secret
/// opens; a wipe cut anywhere leaves the vault or nothing.
#[test]
fn set_up_and_wipe() {
    // What opens it does not matter here; the shipped firmware has only PINs.
    let (kind, secret) =
        if cfg!(feature = "otp-entry") { (SecretKind::Passphrase, PHRASE) } else { (SecretKind::Pin, PIN) };
    let make = |n: &mut Nor| {
        let mut a = Authenticator::new(n, DEV, IT);
        block_on(a.load(0)).unwrap();
        let job = a.begin_create(kind, secret, 0).unwrap();
        finish(&mut a, job)
    };
    let mut whole = Nor::new();
    assert_eq!(make(&mut whole), Event::Created);
    for k in 0..whole.ops {
        for t in TORN {
            let mut n = Nor::new();
            n.restart(Some((k, t)));
            make(&mut n);
            n.restart(None);
            let mut a = Authenticator::new(&mut n, DEV, IT);
            block_on(a.load(0)).unwrap();
            let st = a.state(0);
            drop(a);
            match st {
                State::Absent | State::Damaged => {}
                State::Locked { .. } => assert_eq!(unlock(&mut n, secret).expect("opens").count(), 0),
                s => panic!("cut {k} {t:?}: {s:?}"),
            }
        }
    }
    let start = vault(SecretKind::Pin, PIN);
    for k in 0..3 {
        for t in TORN {
            let mut n = start.clone();
            n.cut = Some((k, t));
            {
                let mut a = Authenticator::new(&mut n, DEV, IT);
                block_on(a.load(0)).unwrap();
                let _ = block_on(a.wipe());
            }
            n.restart(None);
            let mut a = Authenticator::new(&mut n, DEV, IT);
            block_on(a.load(0)).unwrap();
            let st = a.state(0);
            drop(a);
            match st {
                State::Locked { .. } => {
                    // Untouched, or torn beyond opening: wiping again helps.
                    if let Some(a) = unlock(&mut n, PIN) {
                        assert_eq!(a.count(), 3);
                    }
                }
                State::Absent | State::Damaged => {}
                s => panic!("wipe cut {k} {t:?}: {s:?}"),
            }
        }
    }
}

/// A storage that fails without a cut after the journal is committed: the
/// app must not go on with a key that is no longer the vault's.
#[test]
fn a_failure_past_the_point_of_no_return_locks_and_reads_again() {
    let start = vault(SecretKind::Pin, PIN);
    let op = change(PIN, SecretKind::Pin, b"13579");
    let total = count_ops(&mut start.clone(), PIN, &op);
    let mut locked = 0;
    for k in 0..total {
        let mut n = start.clone();
        cut_in(&mut n, PIN, &op, (k, Torn::None));
        // The same object, the storage working again: in the tool above the
        // object is gone; here only its end state counts.
        n.restart(None);
        if unlock(&mut n.clone(), b"13579").is_some() {
            locked += 1;
            assert!(unlock(&mut n, PIN).is_none(), "operation {k}");
        }
    }
    assert!(locked >= 3, "{locked}");
}

/// The wrong-PIN count survives starts with a journal sector there.
#[cfg(feature = "otp-entry")]
#[test]
fn wrong_pin_count_survives_a_start() {
    let mut nor = vault(SecretKind::Passphrase, PHRASE);
    for f in 0..4 {
        let mut a = Authenticator::new(&mut nor, DEV, IT);
        block_on(a.load(0)).unwrap();
        let State::Locked { failures, wait_ms } = a.state(0) else { panic!() };
        assert_eq!(failures, f);
        assert_eq!(a.kind(), SecretKind::Passphrase);
        let job = block_on(a.unlock(b"wrong passphrase", wait_ms)).unwrap();
        assert_eq!(finish(&mut a, job), Event::WrongPin);
    }
}

/// A vault written by the firmware of 2026-11-24 (three entries, two failed
/// attempts) opens unchanged, stays byte for byte as it is, and can then go
/// to a passphrase.
#[test]
fn an_old_vault_opens_unchanged() {
    let img = include_bytes!("data/vault-v1-2026-11-24.bin");
    let mut nor = Nor::new();
    nor.mem[..img.len()].copy_from_slice(img);
    let was = nor.mem.clone();
    let mut a = Authenticator::new(&mut nor, b"fuzz-device-id-0", IT);
    block_on(a.load(0)).unwrap();
    assert_eq!(a.state(0), State::Locked { failures: 2, wait_ms: 2000 });
    assert_eq!(a.kind(), SecretKind::Pin);
    let job = block_on(a.unlock(b"1234", 2000)).unwrap();
    assert_eq!(finish(&mut a, job), Event::Unlocked);
    let list = entries(&mut a);
    assert_eq!(list.len(), 3);
    drop(a);
    // Only the attempt and success bitmaps have changed.
    let diff: Vec<usize> = (0..2 * SECTOR).filter(|&i| nor.mem[i] != was[i]).collect();
    assert!(diff.iter().all(|i| (0x80..0x100).contains(i)), "{diff:?}");
    let mut a = Authenticator::new(&mut nor, b"fuzz-device-id-0", IT);
    block_on(a.load(0)).unwrap();
    let job = block_on(a.unlock(b"1234", 0)).unwrap();
    assert_eq!(finish(&mut a, job), Event::Unlocked);
    assert!(change(b"1234", SecretKind::Passphrase, PHRASE)(&mut a));
    assert_eq!(entries(&mut a), list);
}

/// Without the journal sector (the dual-boot layout) a change of kind is
/// refused; a PIN change works as it always did.
#[test]
fn no_change_of_kind_without_a_journal() {
    let mut nor = vault(SecretKind::Pin, PIN);
    nor.journal = false;
    let mut a = unlock(&mut nor, PIN).unwrap();
    assert!(!a.can_switch());
    assert_eq!(a.begin_change(SecretKind::Passphrase, PHRASE, 0).err(), Some(VaultError::BadIndex));
    assert!(change(PIN, SecretKind::Pin, b"99999")(&mut a));
}

/// A journal left by a newer firmware is not touched.
#[test]
fn a_newer_journal_is_left_alone() {
    let mut nor = vault(SecretKind::Pin, PIN);
    let (v, j) = nor.mem.split_at_mut(SECTOR);
    j.copy_from_slice(v);
    j[4] = 2;
    let was = nor.mem.clone();
    let mut a = Authenticator::new(&mut nor, DEV, IT);
    block_on(a.load(0)).unwrap();
    assert_eq!(a.state(0), State::Unsupported);
    drop(a);
    assert_eq!(nor.mem, was);
}
