//! OTP-2b in the simulator: accounts typed with the on-screen keyboard and
//! checked before they are saved, new names, passphrases in place of the
//! PIN, and that what is typed neither stays nor is spoken.

use orpheus_apps::auth_draft::Purpose;
use orpheus_apps::services::{AuthOutcome, AuthService, SecretKind, VaultState};
use orpheus_sim::AppSim;
use orpheus_sim::keyboard::{type_base32, type_text};
use orpheus_ui::a11y::Desc;

const APP: &str = "set:otpentry=on goto:Authenticator wait:100";
const PHRASE: &str = "correct horse battery";
/// The demo PIN on the pad, from its first key.
const PIN_1234: &str = "ok next ok next ok down next ok hold:ok";
/// RFC 6238's SHA-1 seed.
const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

fn run(s: &mut AppSim, script: &str) {
    s.run_script(script).unwrap_or_else(|e| panic!("{script}: {e:#}"));
}

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    run(&mut s, script);
    s
}

fn describe(s: &mut AppSim) -> Desc {
    let mut d = Desc::new();
    s.shell.describe(&mut s.sys, &mut d);
    d
}

/// Menu, then the item called `label`.
fn menu(s: &mut AppSim, label: &str) {
    run(s, "menu");
    for _ in 0..12 {
        if describe(s).focus.is_some_and(|f| f.label.as_str() == label) {
            return run(s, "ok wait:50");
        }
        run(s, "down");
    }
    panic!("no menu item {label}");
}

/// Type and finish the field.
fn field(s: &mut AppSim, text: &str) {
    run(s, &format!("{} hold:ok wait:50", type_text(text)));
}

fn draft(s: &AppSim) -> Purpose {
    s.sys.draft().purpose()
}

#[test]
fn an_account_by_hand() {
    let mut s = sim(&format!("set:vault=unlocked {APP}"));
    menu(&mut s, "Add by hand…");
    field(&mut s, "Example");
    field(&mut s, "alice@example.org");
    run(&mut s, &format!("{} hold:ok wait:50", type_base32(SECRET)));
    // The form; its last row leads to the code.
    run(&mut s, "up ok wait:50");
    let d = describe(&mut s);
    assert!(d.summary.as_str().contains("Not saved yet"), "{}", d.summary.as_str());
    let f = d.focus.unwrap();
    assert_eq!(f.label.as_str(), "Example");
    // GitHub's demo account has the same secret: the same code.
    let code = s.sys.auth_code(0).unwrap();
    assert_eq!(f.value.as_str().replace(' ', ""), code.as_str());
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 7 }, "not saved yet");
    run(&mut s, "ok wait:100");
    assert_eq!(s.sys.auth_outcome(), AuthOutcome::Added);
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 8 });
    let e = s.sys.auth_entry(7).unwrap();
    assert_eq!(
        (e.issuer.as_str(), e.account.as_str(), e.period, e.digits),
        ("Example", "alice@example.org", 30, 6)
    );
    assert_eq!(s.sys.auth_code(7).unwrap(), code);
    assert_eq!(draft(&s), Purpose::None);
    assert!(!s.sys.draft().has_text());
    assert_eq!(describe(&mut s).focus.unwrap().label.as_str(), "Example", "the list shows it");
}

#[test]
fn counter_codes_start_after_the_one_shown() {
    let mut s = sim(&format!("set:vault=empty set:clockvalid=0 {APP}"));
    menu(&mut s, "Add by hand…");
    field(&mut s, "Bank");
    field(&mut s, "");
    run(&mut s, &format!("{} hold:ok wait:50", type_base32(SECRET)));
    // "Type: by counter", then the check (last row).
    run(&mut s, "down*3 ok up*4 ok wait:50");
    let d = describe(&mut s);
    // RFC 4226, counter 0, without any clock.
    assert_eq!(d.focus.unwrap().value.as_str(), "755 224");
    run(&mut s, "ok wait:100");
    assert_eq!(s.sys.auth_outcome(), AuthOutcome::Added);
    menu(&mut s, "Next code");
    assert_eq!(s.sys.auth_code(0).unwrap().as_str(), "287082", "counter 1 follows");
}

#[test]
fn a_bad_secret_does_not_pass() {
    let mut s = sim(&format!("set:vault=empty {APP}"));
    menu(&mut s, "Add by hand…");
    field(&mut s, "X");
    field(&mut s, "");
    run(&mut s, "hold:ok wait:50");
    assert!(describe(&mut s).summary.as_str().contains("Type the secret key"));
    run(&mut s, &format!("{} hold:ok wait:50", type_base32("GEZ")));
    assert!(describe(&mut s).summary.as_str().contains("A character is missing"));
    assert!(s.sys.draft().field().is_some());
    // Out of the field: the text is asked about, the form keeps the rest.
    run(&mut s, "next*8 back*3 back wait:50");
    assert!(s.sys.draft().field().is_none());
    assert_eq!(s.sys.draft().issuer.as_str(), "X");
    // The check is refused without a secret; Back asks, then forgets.
    run(&mut s, "up ok wait:50");
    assert!(!s.sys.draft().checking());
    run(&mut s, "back wait:50 ok wait:50");
    assert_eq!(s.sys.draft().issuer.as_str(), "X", "Cancel keeps it");
    run(&mut s, "back wait:50 next ok wait:50");
    assert_eq!(draft(&s), Purpose::None);
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 0 });
}

#[test]
fn twins_and_a_full_vault_are_refused_and_nothing_is_lost() {
    for (vault, issuer, account, want) in [
        ("unlocked", "GitHub", "alice@example.org", AuthOutcome::AlreadyThere),
        ("full", "New", "", AuthOutcome::NoRoom),
    ] {
        let mut s = sim(&format!("set:vault={vault} {APP}"));
        let before = s.sys.vault();
        menu(&mut s, "Add by hand…");
        field(&mut s, issuer);
        field(&mut s, account);
        run(&mut s, &format!("{} hold:ok wait:50 up ok wait:50 ok wait:100", type_base32(SECRET)));
        assert_eq!(s.sys.auth_outcome(), want);
        assert_eq!(s.sys.vault(), before);
        assert_eq!(s.sys.draft().issuer.as_str(), issuer, "kept to be corrected");
    }
}

#[test]
fn rename_and_cancel() {
    let mut s = sim(&format!("set:vault=unlocked {APP} down"));
    menu(&mut s, "Rename…");
    assert_eq!(s.sys.draft().text(), "Proton");
    field(&mut s, " 2");
    field(&mut s, "");
    assert_eq!(s.sys.auth_outcome(), AuthOutcome::Renamed);
    let e = s.sys.auth_entry(1).unwrap();
    assert_eq!((e.issuer.as_str(), e.account.as_str()), ("Proton 2", "alice@proton.me"));
    // Cancelled half-way: the old names stay.
    menu(&mut s, "Rename…");
    field(&mut s, "x");
    run(&mut s, &format!("{} up*4 wait:50", type_text("y")));
    s.sys.draft_mut().cancel();
    run(&mut s, "wait:50");
    assert_eq!(s.sys.auth_entry(1).unwrap(), e);
}

#[test]
fn a_passphrase_from_the_start() {
    let mut s = sim(APP);
    // The question focuses the PIN; the passphrase is one step on.
    run(&mut s, "next ok wait:50");
    assert_eq!(draft(&s), Purpose::Create);
    field(&mut s, "too short");
    assert!(describe(&mut s).summary.as_str().contains("At least 12 characters"));
    field(&mut s, " but now it is not");
    field(&mut s, "something else entirely");
    assert!(describe(&mut s).summary.as_str().contains("They differ"));
    field(&mut s, PHRASE);
    field(&mut s, PHRASE);
    run(&mut s, "wait:200");
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 0 });
    assert_eq!(s.sys.auth_kind(), SecretKind::Passphrase);
    // Leave, come back, a wrong one, the right one.
    run(&mut s, &format!("back wait:100 expect-screen:Home {APP}"));
    field(&mut s, "correct horse batterz");
    run(&mut s, "wait:200");
    assert!(matches!(s.sys.vault(), VaultState::Locked { failures: 1, .. }));
    assert!(describe(&mut s).summary.as_str().contains("Wrong phrase"));
    run(&mut s, "wait:1100");
    field(&mut s, PHRASE);
    run(&mut s, "wait:200");
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 0 });
}

#[test]
fn from_a_pin_to_a_passphrase_and_back() {
    let mut s = sim(&format!("set:vault=unlocked {APP}"));
    menu(&mut s, "Use passphrase…");
    // The present PIN first: 1234.
    assert!(describe(&mut s).summary.as_str().contains("Current PIN"));
    run(&mut s, &format!("{PIN_1234} wait:200"));
    assert_eq!(draft(&s), Purpose::Change);
    field(&mut s, PHRASE);
    field(&mut s, PHRASE);
    run(&mut s, "wait:200");
    assert_eq!((s.sys.auth_outcome(), s.sys.auth_kind()), (AuthOutcome::PinChanged, SecretKind::Passphrase));
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 7 });
    menu(&mut s, "Use a PIN…");
    // The warning; the present passphrase; then the pad, twice: 1111.
    run(&mut s, "next ok wait:50");
    assert!(describe(&mut s).summary.as_str().contains("Current passphrase"));
    field(&mut s, PHRASE);
    run(&mut s, "wait:200 ok*4 hold:ok wait:50 ok*4 hold:ok wait:200");
    assert_eq!(s.sys.auth_kind(), SecretKind::Pin);
    run(&mut s, &format!("back wait:100 {APP} ok*4 hold:ok wait:200"));
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 7 });
}

/// The present passphrase before another secret (lead's decision, 2026-12-25): wrong,
/// the vault locks and nothing goes on; and covering the screen while it is
/// asked for does not turn a new passphrase into a PIN.
#[test]
fn another_passphrase_needs_the_present_one() {
    let mut s = sim(&format!("set:vault=phrase {APP}"));
    menu(&mut s, "New passphrase…");
    assert_eq!(draft(&s), Purpose::Prove { pin: false });
    field(&mut s, "not the passphrase");
    run(&mut s, "wait:200");
    assert!(matches!(s.sys.vault(), VaultState::Locked { failures: 1, .. }));
    assert_eq!(draft(&s), Purpose::Unlock);
    run(&mut s, "wait:1100");
    field(&mut s, PHRASE);
    run(&mut s, "wait:200");
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 7 });
    assert_eq!(draft(&s), Purpose::None, "nothing left of the change");
    menu(&mut s, "New passphrase…");
    run(&mut s, &format!("hold:back wait:100 expect-screen:Home {APP}"));
    assert!(describe(&mut s).summary.as_str().contains("Current passphrase"));
    field(&mut s, PHRASE);
    run(&mut s, "wait:200");
    assert_eq!(draft(&s), Purpose::Change);
    field(&mut s, "another long phrase");
    field(&mut s, "another long phrase");
    run(&mut s, "wait:200");
    assert_eq!((s.sys.auth_outcome(), s.sys.auth_kind()), (AuthOutcome::PinChanged, SecretKind::Passphrase));
    // A wrong PIN on the way to a passphrase locks too.
    let mut s = sim(&format!("set:vault=unlocked {APP}"));
    menu(&mut s, "Use passphrase…");
    run(&mut s, "ok*4 hold:ok wait:200");
    assert!(matches!(s.sys.vault(), VaultState::Locked { failures: 1, .. }));
    assert_eq!((draft(&s), s.sys.auth_kind()), (Purpose::None, SecretKind::Pin));
}

/// The back-off holds for passphrases: finishing the field too early does
/// nothing, and the text stays.
#[test]
fn the_back_off_holds() {
    let mut s = sim(&format!("set:vault=phrase-locked {APP}"));
    for _ in 0..3 {
        field(&mut s, "wrong");
        run(&mut s, "wait:9000");
    }
    field(&mut s, "wrong");
    run(&mut s, "wait:100");
    let VaultState::Locked { failures: 4, wait_ms } = s.sys.vault() else { panic!() };
    assert!(wait_ms > 1000);
    run(&mut s, "ok hold:ok wait:50");
    assert!(matches!(s.sys.vault(), VaultState::Locked { failures: 4, wait_ms: 1.. }), "no attempt");
    assert_eq!(s.sys.draft().text(), "a");
    // Typing goes on meanwhile; the right one opens it after the wait.
    run(&mut s, "back wait:9000");
    field(&mut s, PHRASE);
    run(&mut s, "wait:200");
    assert_eq!(s.sys.vault(), VaultState::Unlocked { count: 7 });
}

#[test]
fn what_is_typed_does_not_stay() {
    // The screen off, a minute without a key, and Back out of the app.
    for (end, kept) in [("power wait:100", false), ("wait:61000", false), ("wait:30000", true)] {
        for vault in ["phrase-locked", "unlocked"] {
            let mut s = sim(&format!("set:vault={vault} {APP}"));
            if vault == "unlocked" {
                menu(&mut s, "Add by hand…");
            }
            run(&mut s, &type_text("secret"));
            assert_eq!(s.sys.draft().text(), "secret");
            run(&mut s, end);
            assert_eq!(s.sys.draft().has_text(), kept, "{vault} {end}");
        }
    }
}

/// Covering the screen keeps what was typed (05 §3).
#[test]
fn home_and_back_keeps_the_text() {
    let mut s = sim(&format!("set:vault=unlocked {APP}"));
    menu(&mut s, "Add by hand…");
    run(&mut s, &format!("{} hold:back wait:100 expect-screen:Home {APP}", type_text("Exa")));
    field(&mut s, "mple");
    assert_eq!(s.sys.draft().issuer.as_str(), "Example");
}

/// No text of a masked field in what the screen reader is given, at any
/// moment of typing it, the revealed character included.
#[test]
fn a_masked_field_is_never_described() {
    let mut s = sim(&format!("set:vault=phrase-locked {APP}"));
    for (i, c) in PHRASE.chars().enumerate() {
        run(&mut s, &type_text(&c.to_string()));
        let d = describe(&mut s);
        let n = i + 1;
        let count = if n == 1 { "1 character".into() } else { format!("{n} characters") };
        assert_eq!(d.summary.as_str(), format!("Enter passphrase. {count}"));
        assert_eq!(d.focus.unwrap().value.as_str(), count);
    }
}

/// With the display turned by 180° the arrows follow it.
#[test]
fn turned_round_it_types_the_same() {
    let typed = type_text("Az 9~");
    let upright = sim(&format!("set:vault=unlocked {APP} menu down ok wait:50 {typed} wait:50"));
    let swap = |s: &str| {
        s.split(' ')
            .map(|w| match w.split_once('*').map_or((w, ""), |(k, n)| (k, n)) {
                ("up", n) => format!("down*{n}"),
                ("down", n) => format!("up*{n}"),
                ("prev", n) => format!("next*{n}"),
                ("next", n) => format!("prev*{n}"),
                _ => w.to_string(),
            })
            .map(|w| w.trim_end_matches('*').to_string())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let script = format!("set:vault=unlocked {APP} menu down ok wait:50 {typed} wait:50");
    let turned = sim(&format!("set:0x0309=1 {}", swap(&script)));
    assert_eq!(turned.sys.draft().text(), "Az 9~");
    let mut p = turned.panel();
    p.reverse();
    assert!(p == upright.panel(), "the same picture, turned");
}
