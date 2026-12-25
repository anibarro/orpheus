//! A remote: buttons read from a file's text. A [`Button`] keeps places in
//! the text instead of copies, so the text must stay with the [`Remote`].

use crate::proto::Code;
use crate::signal::Signal;
use crate::text::{Out, same_name, trim};
use crate::{csv, lirc, own, pronto};

/// Longest file read, bytes. An air conditioner's raw codes take 1 to 3 KB
/// each, everything else some 30 to 100 bytes a button.
pub const MAX_TEXT: usize = 16 * 1024;

/// Most buttons of a remote; more in a file are counted as left out.
pub const MAX_BUTTONS: usize = 96;

/// Longest button name, bytes.
pub const MAX_NAME: usize = 48;

/// A piece of the file's text.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Span {
    at: u16,
    len: u16,
}

impl Span {
    pub const NONE: Span = Span { at: 0, len: 0 };

    /// `text[start..end]` without white space at its ends (empty if the
    /// place is not in the first [`MAX_TEXT`] bytes).
    #[must_use]
    pub fn trimmed(text: &[u8], start: usize, end: usize) -> Span {
        let Some(s) = text.get(..MAX_TEXT.min(text.len())).and_then(|t| t.get(start..end)) else {
            return Span::NONE;
        };
        let lead = s.len() - s.trim_ascii_start().len();
        Span { at: (start + lead) as u16, len: trim(s).len() as u16 }
    }

    #[must_use]
    pub fn of(self, text: &[u8]) -> &[u8] {
        text.get(self.start()..self.start() + usize::from(self.len)).unwrap_or(&[])
    }

    #[must_use]
    pub fn start(self) -> usize {
        usize::from(self.at)
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// What a button sends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Code(Code),
    /// Times ([`own::encode_raw`]).
    Raw(Span),
    /// Pronto hex.
    Pronto(Span),
    /// A LIRC code: the place of its remote's block, and the bits.
    Lirc {
        block: u16,
        code: u64,
    },
    /// LIRC times: the place of its remote's block, and the times.
    LircRaw {
        block: u16,
        times: Span,
    },
    /// Steps ([`own::steps`]).
    Macro(Span),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Button {
    pub name: Span,
    pub kind: Kind,
}

/// Why a file or a code cannot be used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoadError {
    /// The file is longer than [`MAX_TEXT`].
    TooBig,
    /// No button in it was understood.
    NoButtons,
    /// The code is malformed or out of its protocol's range.
    Code,
    /// More marks and spaces than fit.
    TooLong,
    /// A LIRC remote of a kind this does not send.
    Unsupported,
}

/// The buttons of a file.
#[derive(Clone, Debug)]
pub struct Remote {
    buttons: [Button; MAX_BUTTONS],
    n: u8,
    /// Lines or codes not understood, or without room.
    pub skipped: u16,
    /// The name the file gives, if any.
    pub name: Span,
    /// Columns of the grid it opens as (1: a list).
    pub columns: u8,
    /// The buttons the volume keys press (up, down).
    pub volume: Option<[u8; 2]>,
}

impl Default for Remote {
    fn default() -> Self {
        Self::new()
    }
}

impl Remote {
    #[must_use]
    pub const fn new() -> Remote {
        const NONE: Button = Button { name: Span::NONE, kind: Kind::Macro(Span::NONE) };
        Remote { buttons: [NONE; MAX_BUTTONS], n: 0, skipped: 0, name: Span::NONE, columns: 1, volume: None }
    }

    pub fn clear(&mut self) {
        self.n = 0;
        self.skipped = 0;
        self.name = Span::NONE;
        self.columns = 1;
        self.volume = None;
    }

    #[must_use]
    pub fn buttons(&self) -> &[Button] {
        self.buttons.get(..usize::from(self.n)).unwrap_or(&[])
    }

    /// Read `text`; `csv` when the file's name says so. Every button kept
    /// was encoded once into `scratch`, so it can be sent.
    ///
    /// # Errors
    /// [`LoadError`]; the remote is then empty.
    pub fn parse(&mut self, text: &[u8], csv: bool, scratch: &mut Signal) -> Result<(), LoadError> {
        self.clear();
        if text.len() > MAX_TEXT {
            return Err(LoadError::TooBig);
        }
        let mut unsupported = false;
        // Our own format before the others: a button's name may look like a
        // line of theirs.
        if csv {
            csv::parse(text, self, scratch);
        } else if own::found(text) {
            own::parse(text, self, scratch);
        } else if lirc::found(text) {
            unsupported = lirc::parse(text, self, scratch);
        } else if csv::found(text) {
            csv::parse(text, self, scratch);
        } else if pronto::found(text) {
            pronto::parse(text, self, scratch);
        }
        if self.volume.is_none() {
            self.find_volume(text);
        }
        if self.n > 0 {
            Ok(())
        } else if unsupported {
            Err(LoadError::Unsupported)
        } else {
            Err(LoadError::NoButtons)
        }
    }

    /// Count something left out.
    pub(crate) fn skip(&mut self) {
        self.skipped = self.skipped.saturating_add(1);
    }

    /// Add a button if its name can be shown and its code sent.
    pub(crate) fn add(&mut self, text: &[u8], name: Span, kind: Kind, scratch: &mut Signal) {
        let n = name.of(text);
        let named = !n.is_empty()
            && n.len() <= MAX_NAME
            && core::str::from_utf8(n).is_ok_and(|s| !s.contains(char::is_control));
        let good = named && (matches!(kind, Kind::Macro(_)) || encode(text, kind, false, scratch).is_ok());
        match self.buttons.get_mut(usize::from(self.n)) {
            Some(b) if good => {
                *b = Button { name, kind };
                self.n += 1;
            }
            _ => self.skip(),
        }
    }

    /// Keep only the buttons `f` wants, counting the others.
    pub(crate) fn retain(&mut self, mut f: impl FnMut(&Remote, &Button) -> bool) {
        let mut k = 0;
        for i in 0..self.n {
            let b = self.buttons[usize::from(i)];
            if f(self, &b) {
                self.buttons[k] = b;
                k += 1;
            } else {
                self.skip();
            }
        }
        self.n = k as u8;
    }

    /// The button called `name` (compared loosely).
    #[must_use]
    pub fn find(&self, text: &[u8], name: &[u8]) -> Option<u8> {
        self.buttons()
            .iter()
            .position(|b| b.name.of(text) == name)
            .or_else(|| self.buttons().iter().position(|b| same_name(b.name.of(text), name)))
            .map(|i| i as u8)
    }

    /// Find the volume buttons by the usual names.
    fn find_volume(&mut self, text: &[u8]) {
        const UP: [&[u8]; 5] = [b"vol+", b"volume+", b"volup", b"volumeup", b"keyvolumeup"];
        const DOWN: [&[u8]; 5] = [b"vol-", b"volume-", b"voldown", b"volumedown", b"keyvolumedown"];
        let find = |names: &[&[u8]]| names.iter().find_map(|n| self.find(text, n));
        self.volume = find(&UP).zip(find(&DOWN)).map(|(u, d)| [u, d]);
    }
}

/// The times of what a button sends (not a macro).
///
/// # Errors
/// [`LoadError`].
pub fn encode(text: &[u8], kind: Kind, toggle: bool, out: &mut Signal) -> Result<(), LoadError> {
    match kind {
        Kind::Code(c) => c.encode(toggle, out).map_err(|_| LoadError::Code),
        Kind::Raw(s) => own::encode_raw(s.of(text), out),
        Kind::Pronto(s) => pronto::encode(s.of(text), toggle, out),
        Kind::Lirc { block, code } => lirc::encode(text, usize::from(block), code, toggle, out),
        Kind::LircRaw { block, times } => lirc::encode_raw(text, usize::from(block), times.of(text), out),
        Kind::Macro(_) => Err(LoadError::Code),
    }
}

/// What a code is, for the screen: "NEC 4 8", "Raw", "0x10EF".
pub fn describe(text: &[u8], kind: Kind, o: &mut Out<'_>) {
    match kind {
        Kind::Code(c) => c.show(o),
        Kind::Pronto(s) => match pronto::predefined(s.of(text)) {
            Some(c) => c.show(o),
            None => o.str("Pronto"),
        },
        Kind::Raw(_) | Kind::LircRaw { .. } => o.str("Raw"),
        Kind::Lirc { code, .. } => {
            o.str("0x");
            o.hex(code);
        }
        Kind::Macro(_) => o.str("Macro"),
    }
}
