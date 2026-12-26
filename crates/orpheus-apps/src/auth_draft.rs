//! What is being typed into the Authenticator (OTP-2b, 05 §7.9): a new
//! account, new names for one, or a passphrase.
//!
//! The authenticator service owns the one [`AuthDraft`] and the screen works
//! on it in place: it outlives the screen being covered (quick panel, Home),
//! and the service, which knows when the vault locks and when the screen goes
//! off, wipes it then. Requests carry no secrets, only "do what the draft is
//! for" ([`AuthRequest::Draft`](crate::services::AuthRequest::Draft)).
//!
//! What is typed goes into a buffer of its own (`work`) and is taken over
//! when the user finishes the field: cancelling loses nothing that was there.

use orpheus_otp::base32::{self, Typed};
use orpheus_otp::entry::{MAX_ACCOUNT, MAX_ISSUER, MAX_SECRET};
use orpheus_otp::service::{Authenticator, Job, MAX_PHRASE, PhraseError, check_phrase};
use orpheus_otp::{Algorithm, Code, Entry, Kind, SecretKind, Storage, VaultError};
use orpheus_ui::widgets::text_entry::{Charset, Edit, EntrySpec, TextBuf};
use zeroize::Zeroize;

use crate::services::AuthOutcome;

/// Room for a secret of 64 bytes in base32 (103 characters) with the spaces
/// sites print between groups of four.
pub const SECRET_TEXT: usize = 128;

/// What the draft is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Purpose {
    #[default]
    None,
    /// A new account.
    Add,
    /// New names for this entry.
    Rename(u8),
    /// The passphrase of the locked vault.
    Unlock,
    /// The present passphrase again, before another secret is chosen: a
    /// PIN, or another passphrase.
    Prove { pin: bool },
    /// The passphrase of a new vault.
    Create,
    /// A new passphrase for the unlocked vault.
    Change,
}

/// The line being typed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Issuer,
    Account,
    Secret,
    /// The passphrase; a new one is typed twice.
    Phrase,
    PhraseAgain,
}

/// Why a field is not accepted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FieldError {
    /// Neither an issuer nor a name.
    NoName,
    NoSecret,
    /// Characters are missing.
    Unfinished,
    TooLong,
    Phrase(PhraseError),
    /// The two passphrases differ: both are to be typed again.
    Differ,
}

/// What follows a finished field.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Next {
    /// The next field, or the form.
    Stay,
    /// The draft is complete: send the request.
    Submit,
}

pub struct AuthDraft {
    purpose: Purpose,
    field: Option<Field>,
    /// The code is shown before saving.
    checking: bool,
    /// First pass: each field leads to the next.
    guided: bool,
    pub issuer: TextBuf<MAX_ISSUER>,
    pub account: TextBuf<MAX_ACCOUNT>,
    /// The secret as typed; the first of the two passphrases.
    secret: TextBuf<SECRET_TEXT>,
    work: TextBuf<SECRET_TEXT>,
    pub hotp: bool,
    pub eight: bool,
    pub minute: bool,
    pub alg: Algorithm,
}

/// Nothing of the content.
impl core::fmt::Debug for AuthDraft {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("AuthDraft")
    }
}

impl Default for AuthDraft {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthDraft {
    #[must_use]
    pub const fn new() -> AuthDraft {
        AuthDraft {
            purpose: Purpose::None,
            field: None,
            checking: false,
            guided: false,
            issuer: TextBuf::new(),
            account: TextBuf::new(),
            secret: TextBuf::new(),
            work: TextBuf::new(),
            hotp: false,
            eight: false,
            minute: false,
            alg: Algorithm::Sha1,
        }
    }

    /// Forget everything (every buffer is wiped).
    pub fn clear(&mut self) {
        // In place: assigning a new value would build it on the stack.
        self.issuer.clear();
        self.account.clear();
        self.secret.clear();
        self.work.clear();
        self.purpose = Purpose::None;
        self.field = None;
        self.checking = false;
        self.guided = false;
        self.hotp = false;
        self.eight = false;
        self.minute = false;
        self.alg = Algorithm::Sha1;
    }

    /// Start over for `p`; [`Purpose::Rename`] with the entry's names.
    pub fn start(&mut self, p: Purpose, issuer: &str, account: &str) {
        self.clear();
        self.purpose = p;
        self.issuer.set(issuer);
        self.account.set(account);
        match p {
            Purpose::None => {}
            Purpose::Add | Purpose::Rename(_) => {
                self.guided = true;
                self.open(Field::Issuer);
            }
            Purpose::Unlock | Purpose::Prove { .. } | Purpose::Create | Purpose::Change => {
                self.open(Field::Phrase);
            }
        }
    }

    #[must_use]
    pub const fn purpose(&self) -> Purpose {
        self.purpose
    }

    #[must_use]
    pub const fn field(&self) -> Option<Field> {
        self.field
    }

    #[must_use]
    pub const fn checking(&self) -> bool {
        self.checking
    }

    /// The code before saving, or back to the form.
    pub fn check(&mut self, on: bool) {
        self.checking = on && self.ready();
    }

    /// Text that was typed and not yet used.
    #[must_use]
    pub const fn has_text(&self) -> bool {
        !(self.issuer.is_empty() && self.account.is_empty() && self.secret.is_empty() && self.work.is_empty())
    }

    /// Edit `f`, starting from what it holds.
    pub fn open(&mut self, f: Field) {
        self.checking = false;
        self.work.clear();
        match f {
            Field::Issuer => self.work.set(self.issuer.as_str()),
            Field::Account => self.work.set(self.account.as_str()),
            Field::Secret => self.work.set(self.secret.as_str()),
            Field::Phrase | Field::PhraseAgain => true,
        };
        self.field = Some(f);
    }

    /// The text being typed.
    #[must_use]
    pub fn text(&self) -> &str {
        self.work.as_str()
    }

    /// The text being typed, for the keyboard, no longer than the field.
    pub fn edit(&mut self) -> Edit<'_> {
        self.work.edit_max(match self.field {
            Some(Field::Issuer) => MAX_ISSUER,
            Some(Field::Account) => MAX_ACCOUNT,
            Some(Field::Phrase | Field::PhraseAgain) => MAX_PHRASE,
            Some(Field::Secret) | None => SECRET_TEXT,
        })
    }

    /// How the field is typed. Secrets and passphrases are masked: the
    /// screen can be read over a shoulder and through the developer
    /// channel's screenshots.
    #[must_use]
    pub fn spec(&self) -> EntrySpec {
        match self.field {
            Some(Field::Secret) => EntrySpec { charset: Charset::Base32, masked: true, min: 0 },
            Some(Field::Phrase | Field::PhraseAgain) => {
                EntrySpec { charset: Charset::Text, masked: true, min: 0 }
            }
            _ => EntrySpec::default(),
        }
    }

    /// How far the secret being typed has come.
    #[must_use]
    pub fn secret_typed(&self) -> Typed {
        base32::check(self.work.as_str().as_bytes(), MAX_SECRET)
    }

    /// Characters of the secret taken over, without spaces.
    #[must_use]
    pub fn secret_chars(&self) -> u32 {
        let n = self.secret.as_str().bytes().filter(|&c| c != b' ').count();
        u32::try_from(n).unwrap_or(0)
    }

    /// The typed text differs from what the field held.
    #[must_use]
    pub fn dirty(&self) -> bool {
        let was = match self.field {
            Some(Field::Issuer) => self.issuer.as_str(),
            Some(Field::Account) => self.account.as_str(),
            Some(Field::Secret) => self.secret.as_str(),
            _ => "",
        };
        self.field.is_some() && self.work.as_str() != was
    }

    /// The user finished the field: take it over and go on.
    pub fn done(&mut self) -> Result<Next, FieldError> {
        let Some(f) = self.field else { return Ok(Next::Stay) };
        match f {
            Field::Issuer => {
                self.issuer.set(self.work.as_str());
            }
            Field::Account => {
                if self.issuer.is_empty() && self.work.is_empty() {
                    return Err(FieldError::NoName);
                }
                self.account.set(self.work.as_str());
                if matches!(self.purpose, Purpose::Rename(_)) {
                    return Ok(Next::Submit);
                }
            }
            Field::Secret => {
                match self.secret_typed() {
                    Typed::Complete(_) => {}
                    Typed::Empty => return Err(FieldError::NoSecret),
                    Typed::TooLong => return Err(FieldError::TooLong),
                    Typed::Partial | Typed::Bad => return Err(FieldError::Unfinished),
                }
                self.secret.set(self.work.as_str());
            }
            Field::Phrase if matches!(self.purpose, Purpose::Unlock | Purpose::Prove { .. }) => {
                return if self.work.is_empty() { Ok(Next::Stay) } else { Ok(Next::Submit) };
            }
            Field::Phrase => {
                check_phrase(self.work.as_str().as_bytes()).map_err(FieldError::Phrase)?;
                self.secret.set(self.work.as_str());
                self.open(Field::PhraseAgain);
                return Ok(Next::Stay);
            }
            Field::PhraseAgain => {
                let same = self.work == self.secret;
                if !same {
                    self.secret.clear();
                    self.open(Field::Phrase);
                    return Err(FieldError::Differ);
                }
                return Ok(Next::Submit);
            }
        }
        self.work.clear();
        self.field = None;
        if self.guided {
            match f {
                Field::Issuer => self.open(Field::Account),
                Field::Account => self.open(Field::Secret),
                _ => self.guided = false,
            }
        }
        Ok(Next::Stay)
    }

    /// Leave the field without its text: the form of a new account (or
    /// nothing, if nothing was entered), the end of anything else.
    pub fn cancel(&mut self) {
        self.work.clear();
        self.guided = false;
        if self.purpose == Purpose::Add && self.has_text() {
            self.field = None;
        } else {
            self.clear();
        }
    }

    /// The form can go on to the code: a name and a secret are there.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.purpose == Purpose::Add
            && !self.secret.is_empty()
            && !(self.issuer.is_empty() && self.account.is_empty())
    }

    /// The account as entered. HOTP counts from 0; `saved` gives the entry
    /// to store, which starts at 1, because the check has shown the code of
    /// 0 (a code is never shown twice, 06 §5; a server that has not seen it
    /// looks ahead).
    #[must_use]
    pub fn entry(&self, saved: bool) -> Option<Entry> {
        if !self.ready() {
            return None;
        }
        let mut raw = [0u8; MAX_SECRET];
        let n = base32::decode(self.secret.as_str().as_bytes(), &mut raw);
        let kind = if self.hotp {
            Kind::Hotp { counter: u64::from(saved) }
        } else {
            Kind::Totp { period: if self.minute { 60 } else { 30 } }
        };
        let digits = if self.eight { 8 } else { 6 };
        let e = n.ok().and_then(|n| {
            let (i, a) = (self.issuer.as_str(), self.account.as_str());
            Entry::new(kind, self.alg, digits, raw.get(..n)?, i, a).ok()
        });
        raw.zeroize();
        e
    }

    /// The code to check: TOTP at `unix`, HOTP the first.
    #[must_use]
    pub fn code(&self, unix: Option<u64>) -> Option<Code> {
        let e = self.entry(false)?;
        match e.kind {
            Kind::Totp { .. } => unix.map(|t| e.code(t)),
            Kind::Hotp { .. } => Some(e.code(0)),
        }
    }

    /// The passphrase to open, make or change the vault with.
    #[must_use]
    pub fn phrase(&self) -> Option<&[u8]> {
        matches!(self.purpose, Purpose::Unlock | Purpose::Prove { .. } | Purpose::Create | Purpose::Change)
            .then(|| self.work.as_str().as_bytes())
    }
}

/// What came of a [`Draft`](crate::services::AuthRequest::Draft) request.
#[allow(clippy::large_enum_variant)] // returned by value, not stored; no `alloc` to box the job
pub enum Ran {
    /// The derivation to run on (unlock, set-up, change).
    Job(Job),
    /// Too early after wrong passphrases.
    Refused,
    /// The entries changed.
    Saved(AuthOutcome),
    /// Nothing changed; the draft is kept so that nothing is typed twice.
    Kept(AuthOutcome),
}

/// Do what the draft `d` is for with the vault: the one implementation for
/// the firmware's service and the simulator's. The draft is wiped as soon as
/// it is not needed any more. ([`start`] and [`save`] apart, for a caller
/// that cannot have both futures on its stack.)
pub async fn run<S: Storage>(
    core: &mut Authenticator<S>,
    d: &mut AuthDraft,
    scratch: &mut [u8],
    now_ms: u64,
) -> Ran {
    if d.phrase().is_some() { start(core, d, now_ms).await } else { save(core, d, scratch, now_ms).await }
}

/// Start the passphrase's derivation; the draft is wiped.
pub async fn start<S: Storage>(core: &mut Authenticator<S>, d: &mut AuthDraft, now_ms: u64) -> Ran {
    let kind = SecretKind::Passphrase;
    let Some(p) = d.phrase() else { return Ran::Refused };
    let job = match d.purpose() {
        Purpose::Unlock | Purpose::Prove { .. } => core.unlock(p, now_ms).await,
        // The rule is checked here too: the vault takes what it is given.
        _ if check_phrase(p).is_err() => return Ran::Kept(AuthOutcome::Failed),
        Purpose::Create => core.begin_create(kind, p, now_ms),
        _ => core.begin_change(kind, p, now_ms),
    };
    d.clear();
    match job {
        Ok(j) => Ran::Job(j),
        Err(VaultError::Backoff { .. }) => Ran::Refused,
        Err(_) => Ran::Saved(AuthOutcome::Failed),
    }
}

/// Save the typed account or names. The draft is wiped once they are saved.
pub async fn save<S: Storage>(
    core: &mut Authenticator<S>,
    d: &mut AuthDraft,
    scratch: &mut [u8],
    now_ms: u64,
) -> Ran {
    match d.purpose() {
        Purpose::Add => {
            let Some(e) = d.entry(true) else { return Ran::Kept(AuthOutcome::Failed) };
            let r = core.add(&e, scratch, now_ms).await;
            saved(d, r, AuthOutcome::Added)
        }
        Purpose::Rename(i) => {
            let (issuer, account) = (d.issuer.as_str(), d.account.as_str());
            let r = core.rename(usize::from(i), issuer, account, scratch, now_ms).await;
            saved(d, r, AuthOutcome::Renamed)
        }
        _ => Ran::Refused,
    }
}

fn saved<E>(d: &mut AuthDraft, r: Result<bool, VaultError<E>>, done: AuthOutcome) -> Ran {
    match r {
        Ok(true) => {
            d.clear();
            Ran::Saved(done)
        }
        Ok(false) => Ran::Kept(AuthOutcome::AlreadyThere),
        Err(VaultError::Full | VaultError::TooManyEntries) => Ran::Kept(AuthOutcome::NoRoom),
        Err(_) => Ran::Kept(AuthOutcome::Failed),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn typ(d: &mut AuthDraft, s: &str) {
        d.work.set(s);
    }

    #[test]
    fn a_new_account_step_by_step() {
        let mut d = AuthDraft::new();
        d.start(Purpose::Add, "", "");
        assert_eq!(d.field(), Some(Field::Issuer));
        assert_eq!(d.done(), Ok(Next::Stay), "an issuer is not required");
        assert_eq!(d.field(), Some(Field::Account));
        assert_eq!(d.done(), Err(FieldError::NoName));
        typ(&mut d, "me");
        assert_eq!(d.done(), Ok(Next::Stay));
        assert_eq!(d.field(), Some(Field::Secret));
        assert!(d.spec().masked);
        assert_eq!(d.done(), Err(FieldError::NoSecret));
        typ(&mut d, "GEZD GNBV GY3");
        assert_eq!(d.done(), Err(FieldError::Unfinished));
        assert!(!d.ready());
        // Case and spaces do not matter.
        typ(&mut d, "gezd gnbv GY3T QOJQ GEZD GNBV GY3T QOJQ");
        assert_eq!(d.done(), Ok(Next::Stay));
        assert_eq!((d.field(), d.secret_chars()), (None, 32));
        // RFC 6238's SHA-1 seed.
        assert_eq!(d.entry(true).unwrap().code(59).as_str(), "287082");
        d.eight = true;
        assert_eq!(d.entry(true).unwrap().code(59).as_str(), "94287082");
        d.eight = false;
        // RFC 4226: the check shows counter 0, the vault starts at 1.
        d.hotp = true;
        assert_eq!(d.entry(false).unwrap().code(0).as_str(), "755224");
        assert_eq!(d.entry(true).unwrap().code(0).as_str(), "287082");
        d.check(true);
        assert!(d.checking());
        // A field opened again keeps its text until it is finished.
        d.open(Field::Secret);
        typ(&mut d, "AAAA");
        assert!(d.dirty());
        d.cancel();
        assert_eq!((d.field(), d.secret_chars()), (None, 32));
        d.clear();
        assert!(!d.has_text() && d.entry(true).is_none());
    }

    #[test]
    fn a_secret_too_long_is_refused() {
        let mut d = AuthDraft::new();
        d.start(Purpose::Add, "", "x");
        d.open(Field::Secret);
        typ(&mut d, &"A".repeat(104));
        assert_eq!(d.done(), Err(FieldError::TooLong));
        typ(&mut d, &"A".repeat(103));
        assert_eq!(d.done(), Ok(Next::Stay));
        assert_eq!(d.entry(true).unwrap().secret().len(), 64);
    }

    #[test]
    fn renaming() {
        let mut d = AuthDraft::new();
        d.start(Purpose::Rename(3), "GitHub", "me");
        assert_eq!(d.text(), "GitHub");
        assert!(!d.dirty());
        typ(&mut d, "");
        assert_eq!(d.done(), Ok(Next::Stay));
        assert_eq!(d.text(), "me");
        assert_eq!(d.done(), Ok(Next::Submit));
        assert_eq!((d.issuer.as_str(), d.account.as_str()), ("", "me"));
        d.start(Purpose::Rename(3), "GitHub", "me");
        d.cancel();
        assert_eq!(d.purpose(), Purpose::None);
    }

    #[test]
    fn passphrases_are_typed_twice() {
        let mut d = AuthDraft::new();
        d.start(Purpose::Create, "", "");
        typ(&mut d, "too short");
        assert_eq!(d.done(), Err(FieldError::Phrase(PhraseError::Short)));
        assert_eq!(d.text(), "too short", "it can be continued");
        typ(&mut d, "correct horse battery");
        assert_eq!(d.done(), Ok(Next::Stay));
        assert_eq!((d.field(), d.text()), (Some(Field::PhraseAgain), ""));
        typ(&mut d, "correct horse batterz");
        assert_eq!(d.done(), Err(FieldError::Differ));
        assert_eq!((d.field(), d.text()), (Some(Field::Phrase), ""));
        for f in [Field::Phrase, Field::PhraseAgain] {
            assert_eq!(d.field(), Some(f));
            typ(&mut d, "correct horse battery");
            assert!(d.done().is_ok());
        }
        assert_eq!(d.phrase(), Some(&b"correct horse battery"[..]));
        // To unlock, any passphrase is tried, once.
        d.start(Purpose::Unlock, "", "");
        assert_eq!(d.done(), Ok(Next::Stay), "nothing typed");
        typ(&mut d, "old");
        assert_eq!(d.done(), Ok(Next::Submit));
        assert!(!extern_format(&d).contains("old"));
    }

    fn extern_format(d: &AuthDraft) -> std::string::String {
        std::format!("{d:?}")
    }
}
