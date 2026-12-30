//! `TextEntry`: a line of text typed with the player's ten keys (05 §5.2,
//! OTP-2b): a 4 × 10 on-screen keyboard under the text.
//!
//! The widget knows nothing of what the text is for. The caller owns the
//! text ([`TextBuf`], wiped when dropped), says what may be typed
//! ([`EntrySpec`]) and what to show above and below; the widget keeps only
//! where the cursor is. So a secret exists once, where its owner can wipe it.
//!
//! | Key | Does |
//! |---|---|
//! | Up, Down, Prev, Next | Move over the keyboard, round its edges, also held |
//! | OK | Press the key |
//! | hold OK | Done; on the delete key: delete everything |
//! | Back | Delete the character before the caret; with no text, cancel |
//! | Menu | Letters, numbers, symbols (the screen asks for the key with `Wants::menu_key`; the second key of the bottom row does the same) |
//!
//! Cancelling ([`EntryResult::Cancel`]) changes nothing by itself: the
//! caller typed into a copy and still has the old value.
//!
//! **Masked** text (PINs' longer sisters, secrets) is drawn as dots; the
//! character just typed is shown for [`REVEAL_MS`], or until the next key.
//! The screen reader says how many characters there are, never which, and
//! not the revealed one either. It does say the key under the cursor, as on
//! the PIN pad: without that nobody who needs it could type.

use zeroize::Zeroize;

use crate::event::{Event, Instant, Key, KeyPhase};
use crate::font::{FontId, TextSize};
use crate::geom::Rect;
use crate::gfx::{Align, Gfx};
use crate::theme::Role;

/// How long a masked field shows the character just typed.
pub const REVEAL_MS: u64 = 1000;

const COLS: u8 = 10;
const ROWS: u8 = 4;
const CELLS: u8 = COLS * ROWS;

/// Text of at most `N` bytes (`N` ≤ 255) in place, wiped when dropped,
/// cleared or shortened.
#[derive(Clone, PartialEq, Eq)]
pub struct TextBuf<const N: usize> {
    b: [u8; N],
    n: u8,
}

/// Never the text: it may be a secret.
impl<const N: usize> core::fmt::Debug for TextBuf<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("TextBuf")
    }
}

impl<const N: usize> Default for TextBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Drop for TextBuf<N> {
    fn drop(&mut self) {
        self.b.zeroize();
    }
}

impl<const N: usize> TextBuf<N> {
    #[must_use]
    pub const fn new() -> Self {
        const { assert!(N <= 255) };
        TextBuf { b: [0; N], n: 0 }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.b.get(..usize::from(self.n)).and_then(|b| core::str::from_utf8(b).ok()).unwrap_or("")
    }

    /// Replace the text by `s`, cut at the last character that fits;
    /// `false` if it was cut.
    pub fn set(&mut self, s: &str) -> bool {
        self.clear();
        let mut e = self.edit();
        for c in s.chars() {
            let at = e.len();
            if !e.insert(at, c) {
                return false;
            }
        }
        true
    }

    pub fn clear(&mut self) {
        self.b.zeroize();
        self.n = 0;
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// Length in bytes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.n as usize
    }

    /// The text for [`TextEntry::handle`] to work on.
    pub fn edit(&mut self) -> Edit<'_> {
        self.edit_max(N)
    }

    /// [`edit`](Self::edit) with room for at most `max` bytes (a text that
    /// is longer already keeps its length).
    pub fn edit_max(&mut self, max: usize) -> Edit<'_> {
        let max = max.max(self.len()).min(N);
        Edit { b: self.b.get_mut(..max).unwrap_or_default(), n: &mut self.n }
    }
}

/// A [`TextBuf`] of any size, being edited.
pub struct Edit<'a> {
    b: &'a mut [u8],
    n: &'a mut u8,
}

impl Edit<'_> {
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.b.get(..self.len()).and_then(|b| core::str::from_utf8(b).ok()).unwrap_or("")
    }

    #[must_use]
    pub fn len(&self) -> usize {
        usize::from(*self.n)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self.n == 0
    }

    /// Insert `c` at byte `at` (a character boundary); `false` without room.
    fn insert(&mut self, at: usize, c: char) -> bool {
        let mut u = [0u8; 4];
        let u = c.encode_utf8(&mut u).as_bytes();
        let n = self.len();
        if n + u.len() > self.b.len() || !self.as_str().is_char_boundary(at) {
            return false;
        }
        self.b.copy_within(at..n, at + u.len());
        if let Some(d) = self.b.get_mut(at..at + u.len()) {
            d.copy_from_slice(u);
        }
        *self.n = u8::try_from(n + u.len()).unwrap_or(0);
        true
    }

    /// Delete the character before byte `at`; its length.
    fn delete_before(&mut self, at: usize) -> usize {
        let Some(k) = self.as_str().get(..at).and_then(|s| s.chars().next_back()).map(char::len_utf8) else {
            return 0;
        };
        let n = self.len();
        self.b.copy_within(at..n, at - k);
        if let Some(t) = self.b.get_mut(n - k..n) {
            t.zeroize();
        }
        *self.n = u8::try_from(n - k).unwrap_or(0);
        k
    }

    fn clear(&mut self) {
        self.b.zeroize();
        *self.n = 0;
    }
}

/// What can be typed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Charset {
    /// Printable ASCII: letters, digits, symbols.
    #[default]
    Text,
    /// [`Text`](Self::Text) without what FAT and exFAT forbid in a name;
    /// the whole text is checked at the end ([`file_name_ok`]).
    FileName,
    /// `A`–`Z` and `2`–`7` on one layer, and spaces.
    Base32,
}

/// One field.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct EntrySpec {
    pub charset: Charset,
    pub masked: bool,
    /// Fewest characters to finish with (0: the text may be empty).
    pub min: u8,
}

/// Why a key or the text was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// No room for another character.
    Full,
    /// The character is not allowed in a file name.
    Character,
    /// Fewer characters than [`EntrySpec::min`].
    Short,
    /// Not a file name: it ends with a dot or a space, or holds a character
    /// that is not allowed (from the old name).
    Name,
}

/// What a key did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryResult {
    /// Nothing for this widget.
    None,
    /// The cursor, the caret or the keyboard changed.
    Moved,
    /// The text changed.
    Edited,
    Refused(Refusal),
    /// The user is finished and the text is acceptable.
    Done,
    /// The user wants out; what to do with the typed text is the caller's
    /// decision (05 §3: Back never loses input without asking).
    Cancel,
}

/// FAT and exFAT take `s` as a name (the rules of `orpheus-fs`'s
/// `validate_name`, checked against it in `orpheus-apps`' tests), its length
/// aside.
#[must_use]
pub fn file_name_ok(s: &str) -> bool {
    !s.is_empty() && !s.ends_with(['.', ' ']) && s.chars().all(file_char_ok)
}

/// `c` may be in a file name.
#[must_use]
pub fn file_char_ok(c: char) -> bool {
    u32::from(c) >= 0x20 && !"\"*/:<>?\\|".contains(c)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Layer {
    #[default]
    Letters,
    Numbers,
    Symbols,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Shift {
    #[default]
    Off,
    /// The next letter.
    Once,
    Lock,
}

/// A key of the on-screen keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cap {
    Char(char),
    Shift,
    /// The next layer.
    Layer,
    Space,
    Left,
    Right,
    Delete,
    Cancel,
    Done,
}

const LETTERS: &[u8; 30] = b"abcdefghijklmnopqrstuvwxyz.-_@";
const NUMBERS: &[u8; 30] = b"1234567890-_.,:;/\\@#!?'\"()&+=%";
const SYMBOLS: &[u8; 30] = b"*$<>[]{}|~^`!\"#%&'()+,-./:;=?@";
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// The on-screen keyboard's state: small, and without any of the text.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct TextEntry {
    cell: u8,
    layer: Layer,
    shift: Shift,
    /// Byte offset of the caret.
    caret: u8,
    /// The character before the caret is shown until then (masked).
    reveal: Option<Instant>,
}

impl TextEntry {
    /// For a field that holds `text`: the caret after it.
    #[must_use]
    pub fn new(text: &str) -> TextEntry {
        TextEntry { caret: u8::try_from(text.len()).unwrap_or(0), ..TextEntry::default() }
    }

    fn cap(&self, charset: Charset, cell: u8) -> Cap {
        let i = usize::from(cell);
        let ch = |set: &[u8]| set.get(i).map(|&c| char::from(c));
        let c = match (charset, self.layer) {
            (Charset::Base32, _) => ch(BASE32),
            (_, Layer::Letters) => {
                ch(LETTERS).map(|c| if self.shift == Shift::Off { c } else { c.to_ascii_uppercase() })
            }
            (_, Layer::Numbers) => ch(NUMBERS),
            (_, Layer::Symbols) => ch(SYMBOLS),
        };
        match (c, cell % COLS) {
            (Some(c), _) => Cap::Char(c),
            (None, 0) => Cap::Shift,
            (None, 1) => Cap::Layer,
            (None, 2..=4) => Cap::Space,
            (None, 5) => Cap::Left,
            (None, 6) => Cap::Right,
            (None, 7) => Cap::Delete,
            (None, 8) => Cap::Cancel,
            _ => Cap::Done,
        }
    }

    /// The caret, inside `text` whatever happened to it meanwhile.
    fn caret_in(&self, text: &str) -> usize {
        let mut c = usize::from(self.caret).min(text.len());
        while !text.is_char_boundary(c) {
            c -= 1;
        }
        c
    }

    fn step(&mut self, k: Key) {
        let (row, col) = (self.cell / COLS, self.cell % COLS);
        // The space bar is one key three columns wide.
        let space = row == ROWS - 1 && (2..=4).contains(&col);
        self.cell = match k {
            Key::Up => (self.cell + CELLS - COLS) % CELLS,
            Key::Down => (self.cell + COLS) % CELLS,
            Key::Prev if space => row * COLS + 1,
            Key::Next if space => row * COLS + 5,
            Key::Prev => row * COLS + (col + COLS - 1) % COLS,
            Key::Next => row * COLS + (col + 1) % COLS,
            _ => self.cell,
        };
    }

    fn next_layer(&mut self, charset: Charset) -> EntryResult {
        if charset == Charset::Base32 {
            return EntryResult::None;
        }
        self.layer = match self.layer {
            Layer::Letters => Layer::Numbers,
            Layer::Numbers => Layer::Symbols,
            Layer::Symbols => Layer::Letters,
        };
        EntryResult::Moved
    }

    fn insert(&mut self, spec: &EntrySpec, text: &mut Edit<'_>, c: char, now: Instant) -> EntryResult {
        if spec.charset == Charset::FileName && !file_char_ok(c) {
            return EntryResult::Refused(Refusal::Character);
        }
        let at = self.caret_in(text.as_str());
        if !text.insert(at, c) {
            return EntryResult::Refused(Refusal::Full);
        }
        self.caret = u8::try_from(at + c.len_utf8()).unwrap_or(0);
        if spec.masked {
            self.reveal = Some(now.add_ms(REVEAL_MS));
        }
        if self.shift == Shift::Once && c.is_ascii_alphabetic() {
            self.shift = Shift::Off;
        }
        EntryResult::Edited
    }

    fn delete(&mut self, text: &mut Edit<'_>) -> EntryResult {
        let at = self.caret_in(text.as_str());
        let k = text.delete_before(at);
        self.caret = u8::try_from(at - k).unwrap_or(0);
        if k > 0 { EntryResult::Edited } else { EntryResult::None }
    }

    fn finish(spec: &EntrySpec, text: &str) -> EntryResult {
        if text.chars().count() < usize::from(spec.min) {
            return EntryResult::Refused(Refusal::Short);
        }
        if spec.charset == Charset::FileName && !text.is_empty() && !file_name_ok(text) {
            return EntryResult::Refused(Refusal::Name);
        }
        EntryResult::Done
    }

    /// A key event, or anything else (ignored).
    pub fn handle(&mut self, spec: &EntrySpec, text: &mut Edit<'_>, ev: &Event, now: Instant) -> EntryResult {
        let Event::Key(k, p) = *ev else { return EntryResult::None };
        // Any new press ends the reveal.
        if p == KeyPhase::Down {
            self.reveal = None;
        }
        match (k, p) {
            (Key::Up | Key::Down | Key::Prev | Key::Next, KeyPhase::Down | KeyPhase::Repeat) => {
                self.step(k);
                EntryResult::Moved
            }
            (Key::Menu, KeyPhase::Up { held: false }) => self.next_layer(spec.charset),
            (Key::Back, KeyPhase::Up { held: false }) => {
                if text.is_empty() {
                    EntryResult::Cancel
                } else {
                    self.delete(text)
                }
            }
            (Key::Ok, KeyPhase::Hold) => {
                if self.cap(spec.charset, self.cell) == Cap::Delete {
                    if text.is_empty() {
                        return EntryResult::None;
                    }
                    text.clear();
                    self.caret = 0;
                    EntryResult::Edited
                } else {
                    Self::finish(spec, text.as_str())
                }
            }
            (Key::Ok, KeyPhase::Up { held: false }) => self.press(spec, text, now),
            _ => EntryResult::None,
        }
    }

    fn press(&mut self, spec: &EntrySpec, text: &mut Edit<'_>, now: Instant) -> EntryResult {
        match self.cap(spec.charset, self.cell) {
            Cap::Char(c) => self.insert(spec, text, c, now),
            Cap::Space => self.insert(spec, text, ' ', now),
            // Off the letters the key goes back to them.
            Cap::Shift if self.layer != Layer::Letters => {
                self.layer = Layer::Letters;
                EntryResult::Moved
            }
            Cap::Shift => {
                self.shift = match self.shift {
                    Shift::Off => Shift::Once,
                    Shift::Once => Shift::Lock,
                    Shift::Lock => Shift::Off,
                };
                EntryResult::Moved
            }
            // Off the letters there is a key for them already: symbols and
            // numbers take turns.
            Cap::Layer if self.layer == Layer::Symbols => {
                self.layer = Layer::Numbers;
                EntryResult::Moved
            }
            Cap::Layer => self.next_layer(spec.charset),
            Cap::Left => {
                let at = self.caret_in(text.as_str());
                let k = text.as_str().get(..at).and_then(|s| s.chars().next_back()).map_or(0, char::len_utf8);
                self.caret = u8::try_from(at - k).unwrap_or(0);
                EntryResult::Moved
            }
            Cap::Right => {
                let at = self.caret_in(text.as_str());
                let k = text.as_str().get(at..).and_then(|s| s.chars().next()).map_or(0, char::len_utf8);
                self.caret = u8::try_from(at + k).unwrap_or(0);
                EntryResult::Moved
            }
            Cap::Delete => self.delete(text),
            Cap::Cancel => EntryResult::Cancel,
            Cap::Done => Self::finish(spec, text.as_str()),
        }
    }

    /// Time passes ([`Event::Tick`]): `true` if the revealed character is
    /// to be drawn as a dot now.
    pub fn tick(&mut self, now: Instant) -> bool {
        let over = self.reveal.is_some_and(|t| now >= t);
        if over {
            self.reveal = None;
        }
        over
    }

    // ------------------------------------------------------------ drawing

    /// Draw into the current area, 128 × 114 (`StripUse::Content`): `title`
    /// over the text, `hint` under the keyboard, in the warning colour with
    /// `warn`. The large text sizes use the 16 px face.
    pub fn draw(&self, g: &mut Gfx<'_>, spec: &EntrySpec, text: &str, title: &str, hint: &str, warn: bool) {
        let (w, h) = g.size();
        let large = g.text != TextSize::Normal;
        let (face, bold) =
            if large { (FontId::Large, FontId::LargeBold) } else { (FontId::Ui, FontId::UiBold) };
        let dim = g.c(Role::TextDim);
        // A line too long for the larger face is worth more whole.
        let fit = |g: &mut Gfx<'_>, s: &str, w: i16| if g.measure(s, face) <= w { face } else { FontId::Ui };
        let f = fit(g, title, w - 8);
        g.text_in(4, 13, w - 8, title, f, dim, Align::Left);
        self.draw_text(g, spec, text, Rect::new(3, 17, w - 6, 18), face);
        let (cw, ch, y0) = (12i16, 15i16, 37i16);
        let x0 = (w - cw * i16::from(COLS)) / 2;
        let mut cell = 0;
        while cell < CELLS {
            let cap = self.cap(spec.charset, cell);
            let (col, row) = (i16::from(cell % COLS), i16::from(cell / COLS));
            let n: u8 = if cap == Cap::Space { 3 } else { 1 };
            let r = Rect::new(x0 + col * cw, y0 + row * ch, cw * i16::from(n), ch);
            let focused = (cell..cell + n).contains(&self.cell);
            self.draw_cap(g, spec, cap, r, focused, face, bold);
            cell += n;
        }
        let c = if warn { g.c(Role::Warning) } else { dim };
        let f = fit(g, hint, w - 4);
        g.text_in(2, h - 4, w - 4, hint, f, c, Align::Center);
    }

    /// The text box, scrolled so that the caret is in it.
    fn draw_text(&self, g: &mut Gfx<'_>, spec: &EntrySpec, text: &str, r: Rect, face: FontId) {
        let surface = g.c(Role::Surface);
        g.fill_round(r, 4, surface);
        let (ink, accent) = (g.c(Role::Text), g.c(Role::Accent));
        let inner = Rect::new(r.x + 4, r.y, r.w - 8, r.h);
        let caret = self.caret_in(text);
        // The character shown in a masked field: the one before the caret.
        let shown = text
            .get(..caret)
            .filter(|_| self.reveal.is_some())
            .and_then(|s| s.char_indices().next_back())
            .map(|(i, _)| i);
        let dot = 8;
        let mut u = [0u8; 4];
        let mut width = |g: &mut Gfx<'_>, i: usize, c: char| {
            if spec.masked && shown != Some(i) { dot } else { g.measure(c.encode_utf8(&mut u), face) }
        };
        // Back from the caret as far as fits, a little of what follows kept
        // in view.
        let mut left = inner.w - if caret < text.len() { 16 } else { 2 };
        let mut start = caret;
        for (i, c) in text.get(..caret).unwrap_or("").char_indices().rev() {
            let a = width(g, i, c);
            if a > left {
                break;
            }
            left -= a;
            start = i;
        }
        let base = r.y + 14;
        g.with_clip(inner, |g| {
            let mut x = inner.x;
            if !spec.masked {
                g.text(x, base, text.get(start..).unwrap_or(""), face, ink);
            }
            for (i, c) in text.char_indices().skip_while(|&(i, _)| i < start) {
                if i == caret {
                    g.fill(Rect::new(x, r.y + 3, 1, r.h - 6), accent);
                }
                if x >= inner.right() {
                    break;
                }
                let a = width(g, i, c);
                if spec.masked {
                    if shown == Some(i) {
                        let mut u = [0u8; 4];
                        g.text(x, base, c.encode_utf8(&mut u), face, ink);
                    } else {
                        g.fill_disc(Rect::new(x + 1, r.y + r.h / 2 - 3, 6, 6), ink);
                    }
                }
                x += a;
            }
            if caret == text.len() {
                g.fill(Rect::new(x, r.y + 3, 1, r.h - 6), accent);
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cap(
        &self,
        g: &mut Gfx<'_>,
        spec: &EntrySpec,
        cap: Cap,
        r: Rect,
        focused: bool,
        face: FontId,
        bold: FontId,
    ) {
        let key = Rect::new(r.x + 1, r.y + 1, r.w - 1, r.h - 1);
        let bg = if focused {
            g.c(Role::Accent)
        } else {
            // Keys that type nothing stand on a face of their own.
            g.pal.mix(Role::Bg, Role::TextDim, if matches!(cap, Cap::Char(_)) { 24 } else { 70 })
        };
        g.fill_round(key, 3, bg);
        let refused = matches!(cap, Cap::Char(c) if spec.charset == Charset::FileName && !file_char_ok(c));
        let fg = if focused {
            g.c(Role::OnAccent)
        } else if refused {
            g.pal.mix(Role::Bg, Role::TextDim, 120)
        } else {
            g.c(Role::Text)
        };
        let (cx, cy) = (key.x + key.w / 2, key.y + key.h / 2);
        let mut u = [0u8; 4];
        let label = match cap {
            Cap::Char(c) => c,
            Cap::Shift if self.layer != Layer::Letters => 'a',
            Cap::Layer => match self.layer {
                Layer::Letters | Layer::Symbols => '1',
                Layer::Numbers => '#',
            },
            Cap::Shift => {
                // An arrow up; on for one letter: filled; locked: a bar too.
                for i in 0..4 {
                    g.hline(cx - i, cy - 4 + i, 2 * i + 1, fg);
                }
                if self.shift == Shift::Off {
                    g.vline(cx, cy, 4, fg);
                } else {
                    g.fill(Rect::new(cx - 1, cy, 3, 3), fg);
                }
                if self.shift == Shift::Lock {
                    g.hline(cx - 3, cy + 4, 7, fg);
                }
                return;
            }
            Cap::Space => {
                g.hline(cx - 9, cy + 3, 19, fg);
                g.vline(cx - 9, cy, 3, fg);
                g.vline(cx + 9, cy, 3, fg);
                return;
            }
            Cap::Left | Cap::Right => {
                for i in 0..4 {
                    let x = if cap == Cap::Left { cx - 2 + i } else { cx + 2 - i };
                    g.vline(x, cy - i, 2 * i + 1, fg);
                }
                return;
            }
            Cap::Delete => {
                // A tag pointing left with a cross in it.
                for i in 0..4 {
                    g.vline(cx - 5 + i, cy - i, 2 * i + 1, fg);
                }
                g.fill(Rect::new(cx - 1, cy - 3, 6, 7), fg);
                for i in 0..3 {
                    g.pixel(cx + i, cy - 1 + i, bg);
                    g.pixel(cx + 2 - i, cy - 1 + i, bg);
                }
                return;
            }
            Cap::Cancel => {
                for i in 0..7 {
                    g.fill(Rect::new(cx - 4 + i, cy - 3 + i, 2, 1), fg);
                    g.fill(Rect::new(cx + 2 - i, cy - 3 + i, 2, 1), fg);
                }
                return;
            }
            Cap::Done => {
                for i in 0..3 {
                    g.fill(Rect::new(cx - 4 + i, cy + i - 1, 2, 2), fg);
                }
                for i in 0..5 {
                    g.fill(Rect::new(cx - 1 + i, cy + 1 - i, 2, 2), fg);
                }
                return;
            }
        };
        let s = &*label.encode_utf8(&mut u);
        // The widest characters of the larger face do not fit a key.
        let font = [if focused { bold } else { face }, face, FontId::Ui]
            .into_iter()
            .find(|&f| g.measure(s, f) <= key.w)
            .unwrap_or(FontId::Ui);
        let x = key.x + (key.w - g.measure(s, font)) / 2;
        g.text(x, key.y + if face == FontId::Ui { 11 } else { 12 }, s, font, fg);
    }

    // ------------------------------------------------------ screen reader

    /// What the reader says (module documentation): the prompt, the text
    /// (masked: the number of its characters) and the key under the cursor.
    #[cfg(feature = "screen-reader")]
    pub fn describe(&self, spec: &EntrySpec, text: &str, title: &str, d: &mut crate::a11y::Desc) {
        use crate::text::StrBuf;
        d.say(title);
        let n = u32::try_from(text.chars().count()).unwrap_or(0);
        let mut v = StrBuf::<64>::new();
        if n == 0 {
            v.push_str("empty");
        } else if spec.masked {
            v.push_u32(n);
            v.push_str(if n == 1 { " character" } else { " characters" });
        } else {
            v.push_str_or_ellipsis(text);
        }
        d.say(v.as_str());
        let cap = self.cap(spec.charset, self.cell);
        let mut name = StrBuf::<16>::new();
        match cap {
            Cap::Char(c) => match symbol_name(c) {
                Some(s) => {
                    name.push_str(s);
                }
                None => {
                    if c.is_ascii_uppercase() && spec.charset != Charset::Base32 {
                        name.push_str("capital");
                        name.push(' ');
                    }
                    name.push(c);
                }
            },
            _ => {
                name.push_str(match cap {
                    Cap::Shift if self.layer != Layer::Letters => "Letters",
                    Cap::Shift => "Shift",
                    Cap::Layer => match self.layer {
                        Layer::Letters | Layer::Symbols => "Numbers",
                        Layer::Numbers => "Symbols",
                    },
                    Cap::Space => "Space",
                    Cap::Left => "Caret left",
                    Cap::Right => "Caret right",
                    Cap::Delete => "Delete",
                    Cap::Cancel => "Cancel",
                    _ => "Done",
                });
            }
        }
        let refused = matches!(cap, Cap::Char(c) if spec.charset == Charset::FileName && !file_char_ok(c));
        let f = d.focus(crate::a11y::Role::Key, name.as_str());
        f.value(v.as_str()).dim(refused);
        if cap == Cap::Shift && self.layer == Layer::Letters {
            f.state(if self.shift == Shift::Off { crate::a11y::State::Off } else { crate::a11y::State::On });
        }
    }
}

/// How the reader calls a symbol (the speech voice skips most of them).
#[cfg(feature = "screen-reader")]
fn symbol_name(c: char) -> Option<&'static str> {
    Some(match c {
        '!' => "exclamation",
        '"' => "quote",
        '#' => "hash",
        '$' => "dollar",
        '%' => "percent",
        '&' => "ampersand",
        '\'' => "apostrophe",
        '(' => "left paren",
        ')' => "right paren",
        // (Exactly 8 bytes would stay resident: 02 §3.4.)
        '*' => "asterisk\0".split_at(8).0,
        '+' => "plus",
        ',' => "comma",
        '-' => "hyphen",
        '.' => "full stop",
        '/' => "slash",
        ':' => "colon",
        ';' => "semicolon",
        '<' => "less than",
        '=' => "equals",
        '>' => "greater than",
        '?' => "question mark",
        '@' => "at sign",
        '[' => "left bracket",
        '\\' => "backslash",
        ']' => "right bracket",
        '^' => "caret",
        '_' => "underscore",
        '`' => "backtick",
        '{' => "left brace",
        '|' => "vertical bar",
        '}' => "right brace",
        '~' => "tilde",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::{String, ToString};
    use std::vec::Vec;

    const TEXT: EntrySpec = EntrySpec { charset: Charset::Text, masked: false, min: 0 };
    const FILE: EntrySpec = EntrySpec { charset: Charset::FileName, masked: false, min: 1 };
    const B32: EntrySpec = EntrySpec { charset: Charset::Base32, masked: true, min: 1 };

    struct T<const N: usize> {
        e: TextEntry,
        b: TextBuf<N>,
        spec: EntrySpec,
        now: u64,
    }

    impl<const N: usize> T<N> {
        fn new(spec: EntrySpec, text: &str) -> Self {
            let mut b = TextBuf::new();
            b.set(text);
            T { e: TextEntry::new(b.as_str()), b, spec, now: 0 }
        }

        fn ev(&mut self, k: Key, p: KeyPhase) -> EntryResult {
            self.e.handle(&self.spec, &mut self.b.edit(), &Event::Key(k, p), Instant(self.now))
        }

        fn tap(&mut self, k: Key) -> EntryResult {
            let a = self.ev(k, KeyPhase::Down);
            let b = self.ev(k, KeyPhase::Up { held: false });
            if b == EntryResult::None { a } else { b }
        }

        fn hold(&mut self, k: Key) -> EntryResult {
            self.ev(k, KeyPhase::Down);
            let r = self.ev(k, KeyPhase::Hold);
            self.ev(k, KeyPhase::Up { held: true });
            r
        }

        /// Steps to `want` by the shortest way and press OK.
        fn press(&mut self, want: Cap) -> EntryResult {
            for _ in 0..3 {
                if let Some(cell) = (0..CELLS).find(|&c| self.e.cap(self.spec.charset, c) == want) {
                    while self.e.cell / COLS != cell / COLS {
                        self.tap(Key::Down);
                    }
                    while self.e.cap(self.spec.charset, self.e.cell) != want {
                        self.tap(Key::Next);
                    }
                    return self.tap(Key::Ok);
                }
                self.tap(Key::Menu);
            }
            panic!("no key for {want:?}");
        }

        fn typ(&mut self, s: &str) {
            for c in s.chars() {
                if c.is_ascii_uppercase() && self.spec.charset != Charset::Base32 {
                    while self.e.layer != Layer::Letters {
                        self.tap(Key::Menu);
                    }
                    assert_eq!(self.press(Cap::Shift), EntryResult::Moved);
                }
                let want = if c == ' ' { Cap::Space } else { Cap::Char(c) };
                assert_eq!(self.press(want), EntryResult::Edited, "{c:?}");
            }
        }
    }

    #[test]
    fn every_printable_character_can_be_typed() {
        let all: String = (0x20u8..0x7F).map(char::from).collect();
        let mut t = T::<128>::new(TEXT, "");
        t.typ(&all);
        assert_eq!(t.b.as_str(), all);
        let mut t = T::<128>::new(B32, "");
        t.typ("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567 ");
        assert_eq!(t.b.as_str(), "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567 ");
        // No other layer in base32.
        assert_eq!(t.tap(Key::Menu), EntryResult::None);
    }

    #[test]
    fn moving_goes_round_and_the_space_bar_is_one_key() {
        let mut t = T::<8>::new(TEXT, "");
        t.tap(Key::Prev);
        assert_eq!(t.e.cell, 9);
        t.tap(Key::Next);
        t.tap(Key::Up);
        assert_eq!(t.e.cell, 30);
        t.tap(Key::Next);
        t.tap(Key::Next);
        assert_eq!(t.e.cap(Charset::Text, t.e.cell), Cap::Space);
        t.tap(Key::Next);
        assert_eq!(t.e.cap(Charset::Text, t.e.cell), Cap::Left);
        t.tap(Key::Prev);
        t.tap(Key::Prev);
        assert_eq!(t.e.cap(Charset::Text, t.e.cell), Cap::Layer, "one step over the space bar");
        // Down through the space bar keeps the column.
        t.e.cell = 24;
        t.tap(Key::Down);
        t.tap(Key::Down);
        assert_eq!(t.e.cell, 4);
        // A held key goes on.
        t.e.cell = 0;
        for _ in 0..12 {
            assert_eq!(t.ev(Key::Next, KeyPhase::Repeat), EntryResult::Moved);
        }
        assert_eq!(t.e.cell, 2);
    }

    #[test]
    fn shift_once_and_lock() {
        let mut t = T::<16>::new(TEXT, "");
        t.press(Cap::Shift);
        assert_eq!(t.press(Cap::Char('A')), EntryResult::Edited);
        assert_eq!(t.press(Cap::Char('b')), EntryResult::Edited);
        t.press(Cap::Shift);
        t.press(Cap::Shift);
        t.press(Cap::Char('C'));
        t.press(Cap::Char('D'));
        t.press(Cap::Shift);
        t.press(Cap::Char('e'));
        assert_eq!(t.b.as_str(), "AbCDe");
        // In the other layers the key leads back to the letters.
        t.press(Cap::Layer);
        t.press(Cap::Layer);
        assert_eq!(t.e.layer, Layer::Symbols);
        t.press(Cap::Layer);
        assert_eq!(t.e.layer, Layer::Numbers);
        t.press(Cap::Shift);
        assert_eq!(t.e.layer, Layer::Letters);
        assert_eq!(t.e.shift, Shift::Off);
    }

    #[test]
    fn caret_insert_delete_utf8() {
        let mut t = T::<32>::new(TEXT, "Köln €");
        assert_eq!(t.tap(Key::Back), EntryResult::Edited);
        assert_eq!(t.b.as_str(), "Köln ");
        for _ in 0..3 {
            t.press(Cap::Left);
        }
        t.press(Cap::Char('x'));
        assert_eq!(t.b.as_str(), "Köxln ");
        t.tap(Key::Back);
        t.tap(Key::Back);
        assert_eq!(t.b.as_str(), "Kln ");
        for _ in 0..9 {
            t.press(Cap::Left);
        }
        assert_eq!(t.press(Cap::Delete), EntryResult::None, "nothing before the caret");
        assert_eq!(t.tap(Key::Back), EntryResult::None, "text after the caret: no cancel");
        for _ in 0..9 {
            t.press(Cap::Right);
        }
        t.press(Cap::Char('z'));
        assert_eq!(t.b.as_str(), "Kln z");
        // Hold OK on delete clears all; Back on nothing cancels.
        t.press(Cap::Delete);
        assert_eq!(t.hold(Key::Ok), EntryResult::Edited);
        assert!(t.b.is_empty());
        assert_eq!(t.tap(Key::Back), EntryResult::Cancel);
    }

    #[test]
    fn limits_and_finishing() {
        let mut t = T::<4>::new(TEXT, "");
        t.typ("abcd");
        assert_eq!(t.press(Cap::Char('e')), EntryResult::Refused(Refusal::Full));
        assert_eq!(t.b.as_str(), "abcd");
        assert_eq!(t.hold(Key::Ok), EntryResult::Done);
        assert_eq!(t.press(Cap::Done), EntryResult::Done);
        assert_eq!(t.press(Cap::Cancel), EntryResult::Cancel);
        assert_eq!(t.b.as_str(), "abcd", "cancelling changes nothing");
        // Two bytes do not fit in one.
        let mut b = TextBuf::<4>::new();
        assert!(!b.set("abcé"));
        assert_eq!(b.as_str(), "abc");
        let spec = EntrySpec { min: 3, ..TEXT };
        let mut t = T::<8>::new(spec, "é");
        assert_eq!(t.hold(Key::Ok), EntryResult::Refused(Refusal::Short), "characters, not bytes");
        t.typ("ab");
        t.press(Cap::Char('c'));
        assert_eq!(t.hold(Key::Ok), EntryResult::Done);
    }

    #[test]
    fn file_names() {
        let mut t = T::<32>::new(FILE, "");
        assert_eq!(t.hold(Key::Ok), EntryResult::Refused(Refusal::Short));
        for c in "\"*/:<>?\\|".chars() {
            assert_eq!(t.press(Cap::Char(c)), EntryResult::Refused(Refusal::Character), "{c}");
        }
        assert!(t.b.is_empty());
        t.typ("Mix 1.");
        assert_eq!(t.hold(Key::Ok), EntryResult::Refused(Refusal::Name), "a dot at the end");
        t.tap(Key::Back);
        assert_eq!(t.hold(Key::Ok), EntryResult::Done);
        // An old name with a forbidden character can be edited, not kept.
        let mut t = T::<32>::new(FILE, "a:b");
        assert_eq!(t.hold(Key::Ok), EntryResult::Refused(Refusal::Name));
        assert!(file_name_ok("..a") && !file_name_ok("..") && !file_name_ok("") && !file_name_ok("a\u{1}"));
    }

    #[test]
    fn reveal_ends_by_time_and_by_the_next_key() {
        let mut t = T::<16>::new(B32, "");
        t.typ("A");
        assert!(t.e.reveal.is_some());
        assert!(!t.e.tick(Instant(REVEAL_MS - 1)));
        assert!(t.e.tick(Instant(REVEAL_MS)));
        assert!(!t.e.tick(Instant(REVEAL_MS + 1)));
        t.typ("B");
        t.ev(Key::VolUp, KeyPhase::Down);
        assert!(t.e.reveal.is_none());
        // Never in a field that is not masked.
        let mut t = T::<16>::new(TEXT, "");
        t.typ("a");
        assert!(t.e.reveal.is_none());
    }

    /// 2026-12-25, found by `any_keys`: holding OK on the delete key said
    /// `Edited` on an empty field, where nothing had changed.
    #[test]
    fn regress_text_entry_clear_of_nothing_is_no_edit() {
        let mut t = T::<16>::new(TEXT, "");
        while t.e.cap(Charset::Text, t.e.cell) != Cap::Delete {
            t.e.cell += 1;
        }
        assert_eq!(t.hold(Key::Ok), EntryResult::None);
        t.b.set("ab");
        assert_eq!(t.hold(Key::Ok), EntryResult::Edited);
        assert!(t.b.is_empty());
        assert_eq!(t.hold(Key::Ok), EntryResult::None);
    }

    #[test]
    fn buffers_leave_nothing_behind() {
        let mut b = TextBuf::<16>::new();
        b.set("SECRET");
        b.edit().delete_before(6);
        assert_eq!(&b.b[..7], b"SECRE\0\0");
        b.set("AB");
        assert_eq!(&b.b[..6], b"AB\0\0\0\0");
        b.clear();
        assert_eq!(b.b, [0; 16]);
        assert_eq!(std::format!("{b:?}"), "TextBuf");
    }

    proptest::proptest! {
        /// Any keys on any text: the text stays valid, within its size and
        /// its alphabet; what is cut off is wiped; drawing never panics.
        #[test]
        fn any_keys(
            set in 0u8..3, masked: bool, start in "\\PC{0,12}",
            keys in proptest::collection::vec((0usize..10, 0u8..6), 0..200),
        ) {
            let charset = [Charset::Text, Charset::FileName, Charset::Base32][usize::from(set)];
            let mut t = T::<24>::new(EntrySpec { charset, masked, min: 2 }, &start);
            let old: Vec<char> = t.b.as_str().chars().collect();
            let mut fb = std::vec![0u16; crate::gfx::FB_PIXELS];
            for (k, p) in keys {
                let k = Key::ALL[k];
                let p = match p {
                    0 | 1 => KeyPhase::Down,
                    2 => KeyPhase::Repeat,
                    3 => KeyPhase::Hold,
                    4 => KeyPhase::Up { held: true },
                    _ => KeyPhase::Up { held: false },
                };
                let before = t.b.as_str().to_string();
                t.now += 90;
                let r = t.ev(k, p);
                t.e.tick(Instant(t.now));
                let s = t.b.as_str().to_string();
                proptest::prop_assert_eq!(s.len(), t.b.len());
                proptest::prop_assert!(s.is_char_boundary(usize::from(t.e.caret)));
                proptest::prop_assert!(t.b.b[t.b.len()..].iter().all(|&x| x == 0));
                proptest::prop_assert_eq!(r == EntryResult::Edited, s != before);
                for c in s.chars().filter(|c| !old.contains(c)) {
                    let ok = match charset {
                        Charset::Text => (' '..='~').contains(&c),
                        Charset::FileName => file_char_ok(c) && c.is_ascii(),
                        Charset::Base32 => matches!(c, 'A'..='Z' | '2'..='7' | ' '),
                    };
                    proptest::prop_assert!(ok, "{:?}", c);
                }
                if r == EntryResult::Done {
                    proptest::prop_assert!(s.chars().count() >= 2);
                    proptest::prop_assert!(charset != Charset::FileName || file_name_ok(&s));
                }
                let mut dirty = crate::gfx::DirtySet::new();
                let pal = crate::theme::Theme::Dark.palette(crate::theme::Accent::Blue);
                let mut g = Gfx::new(&mut fb, &mut dirty, pal, None);
                t.e.draw(&mut g, &t.spec, t.b.as_str(), "T", "h", false);
            }
        }
    }

    #[cfg(feature = "screen-reader")]
    #[test]
    fn the_reader_says_the_key_and_never_a_masked_text() {
        use crate::a11y::Desc;
        let say = |t: &T<32>| {
            let mut d = Desc::new();
            d.title("Entry");
            t.e.describe(&t.spec, t.b.as_str(), "Passphrase", &mut d);
            assert_eq!(d.problem(), None);
            d
        };
        let spec = EntrySpec { masked: true, ..TEXT };
        let mut t = T::<32>::new(spec, "");
        assert!(say(&t).summary.as_str().contains("empty"));
        t.typ("kiwi");
        t.tap(Key::Next);
        let d = say(&t);
        assert_eq!(d.focus.unwrap().label.as_str(), "j", "the key under the cursor");
        assert_eq!(d.focus.unwrap().value.as_str(), "4 characters");
        assert_eq!(d.summary.as_str(), "Passphrase. 4 characters");
        // The same description for any other text of that length.
        let e = t.e;
        t.b.set("wxyz");
        t.e = e;
        assert_eq!(say(&t), d);
        // Every key of every layer has a name to speak.
        for charset in [Charset::Text, Charset::FileName, Charset::Base32] {
            for layer in [Layer::Letters, Layer::Numbers, Layer::Symbols] {
                for shift in [Shift::Off, Shift::Once, Shift::Lock] {
                    for cell in 0..CELLS {
                        let mut t = T::<32>::new(EntrySpec { charset, ..TEXT }, "x");
                        t.e = TextEntry { cell, layer, shift, ..t.e };
                        say(&t);
                    }
                }
            }
        }
    }
}
