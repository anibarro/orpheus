//! The Authenticator's typed parts (OTP-2b, 05 §7.9): an account by hand
//! with the check of its code, new names, the passphrase.
//!
//! What is typed lives in the service's
//! [`AuthDraft`](crate::auth_draft::AuthDraft); this half of the screen
//! holds only the keyboard's cursor and the form's focus, so covering the
//! screen (quick panel, Home) loses nothing and leaves nothing behind.

use orpheus_otp::Algorithm;
use orpheus_otp::base32::Typed;
use orpheus_otp::service::PhraseError;
use orpheus_ui::event::{Event, Instant, Key, KeyPhase};
use orpheus_ui::gfx::Gfx;
use orpheus_ui::nav::{Cx, Dirty, Nav};
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::Role;
use orpheus_ui::widgets::dialog::DialogSpec;
use orpheus_ui::widgets::list::{Accessory, Item, ListAction, ListSource, ListView, Row};
use orpheus_ui::widgets::text_entry::{EntryResult, Refusal, TextEntry};

use super::{AuthScreen, DLG_DISCARD, DLG_SETUP, Mode, ROWS, RowCache, View};
use crate::auth_draft::{AuthDraft, Field, FieldError, Next, Purpose};
use crate::services::{AuthRequest, SecretKind, Services, VaultState};
use crate::strings::{Lang, Str};

/// The state of the typed parts (no text).
#[derive(Default)]
pub(super) struct Typing {
    te: TextEntry,
    /// The field `te` is for.
    field: Option<Field>,
    form: ListView,
    /// The derivation that runs is a passphrase's.
    pub(super) phrase_job: bool,
    /// An account was sent off to be saved.
    pub(super) adding: bool,
    /// What follows the present PIN or passphrase.
    pub(super) then: Then,
}

/// The new secret that is wanted, while the present one is asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Then {
    #[default]
    No,
    Pin,
    Phrase,
    /// The present one was sent; the vault stays open if it was right.
    PhraseNow,
}

/// The form's rows: what each sets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FormRow {
    Site,
    Account,
    Secret,
    Kind,
    Digits,
    Period,
    Alg,
    Check,
}

struct Form<'a> {
    l: Lang,
    d: &'a AuthDraft,
    secret: StrBuf<32>,
}

impl<'a> Form<'a> {
    fn new(l: Lang, d: &'a AuthDraft) -> Form<'a> {
        let mut secret = StrBuf::new();
        if d.secret_chars() > 0 {
            secret.push_u32(d.secret_chars());
            secret.push(' ');
            secret.push_str(l.get(Str::AuthCharsShort));
        }
        Form { l, d, secret }
    }

    fn kind(&self, i: u32) -> FormRow {
        const TOTP: [FormRow; 8] = [
            FormRow::Site,
            FormRow::Account,
            FormRow::Secret,
            FormRow::Kind,
            FormRow::Digits,
            FormRow::Period,
            FormRow::Alg,
            FormRow::Check,
        ];
        // No period where the codes come on request.
        let i = if self.d.hotp && i >= 5 { i + 1 } else { i };
        usize::try_from(i).ok().and_then(|i| TOTP.get(i)).copied().unwrap_or(FormRow::Check)
    }
}

impl ListSource for Form<'_> {
    fn len(&self) -> u32 {
        if self.d.hotp { 7 } else { 8 }
    }

    fn row(&self, i: u32) -> Row<'_> {
        let l = self.l;
        let d = self.d;
        let (label, value) = match self.kind(i) {
            FormRow::Site => (Str::AuthFormSite, d.issuer.as_str()),
            FormRow::Account => (Str::AuthFormAccount, d.account.as_str()),
            FormRow::Secret => (Str::AuthFormSecret, self.secret.as_str()),
            FormRow::Kind => {
                (Str::AuthFormType, l.get(if d.hotp { Str::AuthByCounter } else { Str::AuthByTime }))
            }
            FormRow::Digits => (Str::AuthFormDigits, if d.eight { "8" } else { "6" }),
            FormRow::Period => (Str::AuthFormPeriod, if d.minute { "60 s" } else { "30 s" }),
            FormRow::Alg => (
                Str::AuthFormAlg,
                match d.alg {
                    Algorithm::Sha1 => "SHA-1",
                    Algorithm::Sha256 => "SHA-256",
                    Algorithm::Sha512 => "SHA-512",
                },
            ),
            FormRow::Check => {
                let it = Item::new(l.get(Str::AuthFormCheck)).accessory(Accessory::Chevron);
                return Row::Item(if d.ready() { it } else { it.dim() });
            }
        };
        Row::Item(Item::new(l.get(label)).value(value))
    }
}

const fn field_title(f: Option<Field>, p: Purpose) -> Str {
    match f {
        Some(Field::Issuer) => Str::AuthIssuer,
        Some(Field::Account) => Str::AuthAccount,
        Some(Field::Secret) => Str::AuthSecret,
        Some(Field::PhraseAgain) => Str::AuthPhraseAgain,
        Some(Field::Phrase) | None => match p {
            Purpose::Create | Purpose::Change => Str::AuthNewPhrase,
            Purpose::Prove { .. } => Str::AuthCurrentPhrase,
            _ => Str::AuthEnterPhrase,
        },
    }
}

const fn problem(e: FieldError) -> Str {
    match e {
        FieldError::NoName => Str::AuthNoName,
        FieldError::NoSecret => Str::AuthNoSecret,
        FieldError::Unfinished => Str::AuthUnfinished,
        FieldError::TooLong => Str::AuthTooLong,
        FieldError::Phrase(PhraseError::Short) => Str::AuthPhraseShort,
        FieldError::Phrase(_) => Str::AuthPhraseSimple,
        FieldError::Differ => Str::AuthPhrasesDiffer,
    }
}

impl AuthScreen {
    /// The typed view for the vault's state, if one is due.
    pub(super) fn typed_view<S: Services + ?Sized>(svc: &S) -> Option<View> {
        let d = svc.draft();
        match (svc.vault(), d.purpose()) {
            (VaultState::Locked { .. }, _) if svc.auth_kind() == SecretKind::Passphrase => Some(View::Entry),
            (VaultState::Absent, Purpose::Create) => Some(View::Entry),
            (
                VaultState::Unlocked { .. },
                Purpose::Add | Purpose::Rename(_) | Purpose::Change | Purpose::Prove { .. },
            ) => Some(if d.field().is_some() {
                View::Entry
            } else if d.checking() {
                View::Check
            } else {
                View::Form
            }),
            _ => None,
        }
    }

    /// Before anything is handled: a vault locked with a passphrase has a
    /// draft to type it into, and the keyboard belongs to the open field.
    pub(super) fn typing_ready<S: Services + ?Sized>(&mut self, svc: &mut S) {
        if matches!(svc.vault(), VaultState::Locked { .. })
            && svc.auth_kind() == SecretKind::Passphrase
            && svc.draft().purpose() != Purpose::Unlock
        {
            svc.draft_mut().start(Purpose::Unlock, "", "");
            self.typing.field = None;
        }
        // The present secret was right (wrong: locked).
        match svc.vault() {
            VaultState::Working { .. } => {}
            VaultState::Unlocked { .. } if self.typing.then == Then::PhraseNow => {
                self.typing.then = Then::No;
                self.open_draft(svc, Purpose::Change);
            }
            VaultState::Unlocked { .. } => {}
            _ => self.typing.then = Then::No,
        }
        let d = svc.draft();
        if d.field() != self.typing.field {
            self.typing.field = d.field();
            self.typing.te = TextEntry::new(d.text());
            self.touched();
        }
    }

    fn touched(&mut self) {
        self.serial = self.serial.wrapping_add(1);
    }

    /// Ask for what opens the vault now, before another secret.
    pub(super) fn ask_current<S: Services + ?Sized>(&mut self, svc: &mut S, then: Then) {
        if svc.auth_kind() == SecretKind::Passphrase {
            self.begin(svc, Purpose::Prove { pin: then == Then::Pin });
        } else {
            self.mode = Mode::CurrentPin;
        }
        self.error = None;
        self.typing.then = then;
    }

    /// The present secret was sent to the service.
    pub(super) fn proof_sent(&mut self) {
        self.mode = Mode::List;
        match core::mem::take(&mut self.typing.then) {
            Then::Phrase => self.typing.then = Then::PhraseNow,
            _ => self.mode = Mode::ChangePin,
        }
    }

    /// Start typing for `p`.
    pub(super) fn begin<S: Services + ?Sized>(&mut self, svc: &mut S, p: Purpose) {
        self.open_draft(svc, p);
        self.typing_ready(svc);
    }

    /// [`begin`](Self::begin) before the keyboard has the field: what
    /// [`typing_ready`](Self::typing_ready) itself may call.
    fn open_draft<S: Services + ?Sized>(&mut self, svc: &mut S, p: Purpose) {
        let names = match p {
            Purpose::Rename(i) => svc.auth_entry(usize::from(i)),
            _ => None,
        }
        .unwrap_or_default();
        svc.draft_mut().start(p, names.issuer.as_str(), names.account.as_str());
        self.mode = Mode::List;
        self.error = None;
        self.typing.field = None;
        self.typing.form = ListView::new();
    }

    /// PIN or passphrase, with the honest limit of each (06 §5.2).
    pub(super) fn ask_setup<S: Services + ?Sized>(&self, cx: &mut Cx<'_, S>) {
        let l = self.lang;
        let mut spec = DialogSpec::confirm(
            DLG_SETUP,
            l.get(Str::AuthSetupTitle),
            l.get(Str::AuthSetupText),
            l.get(Str::AuthPin),
            l.get(Str::AuthPhrase),
        );
        spec.focus = 0;
        cx.ui.dialog(spec);
    }

    fn ask_discard<S: Services + ?Sized>(&self, cx: &mut Cx<'_, S>) {
        let l = self.lang;
        cx.ui.dialog(DialogSpec::destructive(
            DLG_DISCARD,
            l.get(Str::DiscardQ),
            l.get(Str::DiscardText),
            l.get(Str::Cancel),
            l.get(Str::DiscardBtn),
        ));
    }

    /// Leave the field, or the form, without what was typed there.
    pub(super) fn leave<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>) -> Nav {
        self.error = None;
        self.typing.then = Then::No;
        let view = Self::typed_view(cx.svc);
        let d = cx.svc.draft_mut();
        let unlocking = d.purpose() == Purpose::Unlock;
        if view == Some(View::Entry) {
            d.cancel();
        } else {
            d.clear();
        }
        self.typing_ready(cx.svc);
        self.reload(cx.svc);
        if unlocking { Nav::Pop } else { Nav::Stay }
    }

    pub(super) fn typed_key<S: Services + ?Sized>(
        &mut self,
        cx: &mut Cx<'_, S>,
        view: View,
        ev: &Event,
    ) -> Nav {
        let now = cx.now;
        match view {
            View::Entry => self.entry_key(cx, ev, now),
            View::Form => self.form_key(cx, ev),
            _ => {
                match *ev {
                    Event::Key(Key::Ok, KeyPhase::Up { held: false }) => {
                        self.typing.adding = true;
                        cx.svc.auth_request(AuthRequest::Draft);
                    }
                    Event::Key(Key::Back, KeyPhase::Up { held: false }) => {
                        cx.svc.draft_mut().check(false);
                        self.reload(cx.svc);
                    }
                    _ => {}
                }
                Nav::Stay
            }
        }
    }

    fn entry_key<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, ev: &Event, now: Instant) -> Nav {
        let spec = cx.svc.draft().spec();
        let r = self.typing.te.handle(&spec, &mut cx.svc.draft_mut().edit(), ev, now);
        if r != EntryResult::None {
            self.touched();
        }
        match r {
            EntryResult::None | EntryResult::Moved => {}
            EntryResult::Edited => self.error = None,
            EntryResult::Refused(r) => {
                self.error = Some(match r {
                    Refusal::Full => Str::TypeFull,
                    Refusal::Character => Str::TypeBadChar,
                    Refusal::Short => Str::TypeShort,
                    Refusal::Name => Str::TypeBadName,
                });
            }
            EntryResult::Cancel => {
                if cx.svc.draft().dirty() {
                    self.ask_discard(cx);
                } else {
                    return self.leave(cx);
                }
            }
            EntryResult::Done => {
                if Self::wait_s(cx.svc) > 0 {
                    return Nav::Stay;
                }
                self.error = None;
                match cx.svc.draft_mut().done() {
                    Ok(Next::Stay) => {}
                    Ok(Next::Submit) => {
                        self.typing.phrase_job = cx.svc.draft().phrase().is_some();
                        if let Purpose::Prove { pin } = cx.svc.draft().purpose() {
                            // From the draft: it outlives a covered screen.
                            self.typing.then = if pin { Then::Pin } else { Then::Phrase };
                            // Another PIN is not typed here.
                            self.typing.phrase_job = !pin;
                            self.proof_sent();
                        }
                        cx.svc.auth_request(AuthRequest::Draft);
                    }
                    Err(e) => self.error = Some(problem(e)),
                }
                self.typing_ready(cx.svc);
            }
        }
        Nav::Stay
    }

    fn form_key<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        if let Event::Key(Key::Back, KeyPhase::Up { held: false }) = ev {
            if cx.svc.draft().has_text() {
                self.ask_discard(cx);
                return Nav::Stay;
            }
            return self.leave(cx);
        }
        let form = Form::new(self.lang, cx.svc.draft());
        let row = match self.typing.form.handle(&form, ev, ROWS as u32 + 1, cx.list()) {
            ListAction::None => return Nav::Stay,
            ListAction::Moved => {
                self.touched();
                return Nav::Stay;
            }
            ListAction::Activated(i) => form.kind(i),
        };
        let d = cx.svc.draft_mut();
        match row {
            FormRow::Site => d.open(Field::Issuer),
            FormRow::Account => d.open(Field::Account),
            FormRow::Secret => d.open(Field::Secret),
            FormRow::Kind => d.hotp = !d.hotp,
            FormRow::Digits => d.eight = !d.eight,
            FormRow::Period => d.minute = !d.minute,
            FormRow::Alg => {
                d.alg = match d.alg {
                    Algorithm::Sha1 => Algorithm::Sha256,
                    Algorithm::Sha256 => Algorithm::Sha512,
                    Algorithm::Sha512 => Algorithm::Sha1,
                }
            }
            FormRow::Check if d.ready() => {
                d.check(true);
                self.reload(cx.svc);
            }
            FormRow::Check => {
                let s = if d.secret_chars() == 0 { Str::AuthNoSecret } else { Str::AuthNoName };
                cx.ui.toast(self.lang.get(s));
            }
        }
        self.typing_ready(cx.svc);
        self.typing.form.invalidate();
        self.touched();
        Nav::Stay
    }

    pub(super) fn typing_tick(&mut self, now: Instant) {
        if self.typing.te.tick(now) {
            self.touched();
        }
    }

    /// The account being checked as a row of the list.
    pub(super) fn draft_row<S: Services + ?Sized>(&mut self, svc: &mut S) {
        let t = svc.unix_time();
        let code = svc.draft_code();
        let d = svc.draft();
        let mut r = RowCache {
            code,
            period: if d.hotp {
                0
            } else if d.minute {
                60
            } else {
                30
            },
            digits: if d.eight { 8 } else { 6 },
            has_issuer: !d.issuer.is_empty(),
            ..RowCache::default()
        };
        if let (Some(t), false) = (t, d.hotp) {
            r.step = t / u64::from(r.period);
        }
        r.name.push_str(if r.has_issuer { d.issuer.as_str() } else { d.account.as_str() });
        self.acct = StrBuf::from(d.account.as_str());
        self.rows[0] = r;
    }

    /// The line under the keyboard, and whether it is a warning.
    fn entry_hint<S: Services + ?Sized>(&self, svc: &S, out: &mut StrBuf<64>) -> bool {
        let l = self.lang;
        let d = svc.draft();
        let wait = Self::wait_s(svc);
        if wait > 0 {
            out.push_str(l.get(Str::AuthWrongPhrase));
            out.push_str(" · ");
            out.push_u32(wait);
            out.push(' ');
            out.push_str(l.get(Str::Seconds));
            return true;
        }
        if let Some(e) = self.error {
            out.push_str(l.get(e));
            return true;
        }
        if d.text().is_empty() && matches!(svc.vault(), VaultState::Locked { failures: 1.., .. }) {
            out.push_str(l.get(Str::AuthWrongPhrase));
            return true;
        }
        match d.secret_typed() {
            _ if d.field() != Some(Field::Secret) => {}
            Typed::Empty => {}
            Typed::TooLong => {
                out.push_str(l.get(Str::AuthTooLong));
                return true;
            }
            // How many there are, to compare with the site's.
            _ => {
                let n = d.text().bytes().filter(|&c| c != b' ').count();
                out.push_u32(u32::try_from(n).unwrap_or(0));
                out.push(' ');
                out.push_str(l.get(Str::AuthChars));
                return false;
            }
        }
        out.push_str(l.get(Str::HintTyping));
        false
    }

    pub(super) fn draw_typed<S: Services + ?Sized>(&mut self, cx: &Cx<'_, S>, view: View, g: &mut Gfx<'_>) {
        let d = cx.svc.draft();
        let l = self.lang;
        if view == View::Form {
            self.typing.form.draw(&Form::new(l, d), g, Dirty::All, cx.now, Role::Bg);
            return;
        }
        let mut hint = StrBuf::<64>::new();
        let warn = self.entry_hint(cx.svc, &mut hint);
        let title = l.get(field_title(d.field(), d.purpose()));
        self.typing.te.draw(g, &d.spec(), d.text(), title, hint.as_str(), warn);
    }

    #[cfg(feature = "screen-reader")]
    pub(super) fn describe_typed<S: Services + ?Sized>(
        &self,
        svc: &S,
        view: View,
        out: &mut orpheus_ui::a11y::Desc,
    ) {
        let d = svc.draft();
        let l = self.lang;
        if view == View::Form {
            out.list(&Form::new(l, d), &self.typing.form, "");
            return;
        }
        let mut hint = StrBuf::<64>::new();
        if self.entry_hint(svc, &mut hint) {
            out.say(hint.as_str());
        }
        self.typing.te.describe(&d.spec(), d.text(), l.get(field_title(d.field(), d.purpose())), out);
    }
}
