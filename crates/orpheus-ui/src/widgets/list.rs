//! `ListView`: a virtual list of 19 px rows over a [`ListSource`] (05 §4
//! "Rows", §5.2). The view holds only focus, scroll position and what it
//! drew last; rows are asked for while drawing and never copied.

use crate::event::{Event, Instant, Key, KeyPhase};
use crate::font::{FontId, TextSize};
use crate::geom::Rect;
use crate::gfx::{Align, Gfx};
use crate::icons::{self, Icon};
use crate::nav::Dirty;
use crate::theme::Role;
use crate::widgets::marquee::{Marquee, text_id};

/// Row pitch (05 §4).
pub const ROW_H: i16 = 19;
/// Baseline of the UI font inside a row: caps are vertically centred and a
/// 16 px fallback glyph still fits.
pub const ROW_BASELINE: i16 = 14;

/// Row pitch and text baseline at a text size (A11Y-2, 05 §7.14 "lists with
/// fewer rows"): 19/14 (five rows in the 96 px content area), 24/18 with
/// the 16 px face (four rows), 32/25 with the UI font at twice the size
/// (three rows). Caps stay centred; a 16 px fallback glyph (twice that at
/// the largest size) still fits.
#[must_use]
pub const fn row_metrics(size: TextSize) -> (i16, i16) {
    match size {
        TextSize::Normal => (ROW_H, ROW_BASELINE),
        TextSize::Large => (24, 18),
        TextSize::ExtraLarge => (32, 25),
    }
}

/// Right-hand decoration of a row.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Accessory {
    #[default]
    None,
    /// Opens a sub-level.
    Chevron,
    Toggle(bool),
    Radio(bool),
    Check(bool),
}

/// A focusable row.
#[derive(Clone, Copy, Debug)]
pub struct Item<'a> {
    pub text: &'a str,
    pub value: Option<&'a str>,
    pub icon: Option<&'static Icon>,
    pub accessory: Accessory,
    /// Drawn in the dim text colour (unavailable entries).
    pub dim: bool,
}

impl<'a> Item<'a> {
    #[must_use]
    pub const fn new(text: &'a str) -> Item<'a> {
        Item { text, value: None, icon: None, accessory: Accessory::None, dim: false }
    }

    #[must_use]
    pub const fn value(mut self, v: &'a str) -> Self {
        self.value = Some(v);
        self
    }

    #[must_use]
    pub const fn icon(mut self, i: &'static Icon) -> Self {
        self.icon = Some(i);
        self
    }

    #[must_use]
    pub const fn accessory(mut self, a: Accessory) -> Self {
        self.accessory = a;
        self
    }

    #[must_use]
    pub const fn dim(mut self) -> Self {
        self.dim = true;
        self
    }
}

/// One row as the source describes it.
#[derive(Clone, Copy, Debug)]
pub enum Row<'a> {
    Item(Item<'a>),
    /// Section header; not focusable.
    Header(&'a str),
    /// Not loaded yet: drawn as a dim placeholder; the screen redraws when
    /// the data arrives (`Event::Data`).
    Pending,
}

/// Where rows come from. Implementations keep their own cache (two pages
/// for directory windows); `row` must not block.
pub trait ListSource {
    fn len(&self) -> u32;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn row(&self, i: u32) -> Row<'_>;
    /// First letter of row `i` for letter jump (hold Prev/Next); `None`
    /// disables letter jump.
    fn letter(&self, _i: u32) -> Option<char> {
        None
    }
    /// The first row after (`forward`) or the first row of the group before
    /// row `from` whose letter differs from `from`'s: letter jump. The
    /// default scans with [`ListSource::letter`]; windowed sources answer
    /// from their index instead (a 5000-entry folder is never scanned).
    fn seek_letter(&self, from: u32, forward: bool) -> Option<(u32, char)> {
        let n = self.len();
        let cur = self.letter(from)?;
        let mut i = from;
        loop {
            if forward {
                i += 1;
                if i >= n {
                    return None;
                }
            } else {
                i = i.checked_sub(1)?;
            }
            if let Some(l) = self.letter(i)
                && l != cur
                && !matches!(self.row(i), Row::Header(_))
            {
                if !forward {
                    while i > 0 && self.letter(i - 1) == Some(l) {
                        i -= 1;
                    }
                }
                return Some((i, l));
            }
        }
    }
}

/// What a list needs from the context to handle a key: the time of the
/// key and the **List roll-around** setting (Settings › Display, 05 §3,
/// §5.2). Screens take it from [`Cx::list`](crate::nav::Cx::list); the shell
/// fills it from [`System::list_roll_around`](crate::shell::System), so
/// every list in the UI follows the one setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ListCx {
    pub now: Instant,
    /// Down on the last row goes to the first, Up on the first to the last
    /// (fresh presses only; an auto-repeat stops at the end).
    pub roll: bool,
}

impl ListCx {
    /// Roll-around on (the setting's default).
    #[must_use]
    pub const fn new(now: Instant) -> ListCx {
        ListCx { now, roll: true }
    }

    /// Roll-around off: the ends clamp.
    #[must_use]
    pub const fn clamped(now: Instant) -> ListCx {
        ListCx { now, roll: false }
    }
}

/// `n` plain focusable rows: the shape of a list whose screen draws its own
/// rows (Authenticator, laps, the Steps week) but moves focus with the
/// toolkit's rules through [`ListView::step_plain`].
#[derive(Clone, Copy, Debug)]
pub struct Plain(pub u32);

impl ListSource for Plain {
    fn len(&self) -> u32 {
        self.0
    }
    fn row(&self, _i: u32) -> Row<'_> {
        Row::Item(Item::new(""))
    }
}

/// What a key did to the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListAction {
    None,
    Moved,
    /// OK on a focusable row.
    Activated(u32),
}

#[derive(Clone, Copy, Debug, Default)]
struct Drawn {
    valid: bool,
    /// Rows the last draw showed (0: not drawn yet). A key is handled
    /// with at most these, so a screen that counts rows of the normal size
    /// pages and scrolls by what large text shows.
    rows: u8,
    focus: u32,
    top: u32,
    len: u32,
    marquee: i16,
    jump: Option<char>,
}

/// Focus, scroll and marquee state of a list (about 48 bytes).
///
/// Movement (05 §3, §5.2): Up/Down step over rows (section headers are
/// skipped); Prev/Next page by the visible rows; with roll-around
/// ([`ListCx::roll`]) a fresh Down on the last row goes to the first and a
/// fresh Up on the first to the last, and Next on the last row / Prev on
/// the first roll round to the other end the same way. Auto-repeats never
/// roll round: a held key stops at the end. Without roll-around the ends
/// clamp.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListView {
    pub focus: u32,
    pub top: u32,
    /// The focused row's text.
    scroll: Marquee,
    jump: Option<char>,
    /// Auto-repeats since the key went down (scroll acceleration).
    repeats: u16,
    drawn: Drawn,
}

impl ListView {
    #[must_use]
    pub const fn new() -> ListView {
        ListView {
            focus: 0,
            top: 0,
            scroll: Marquee::new(),
            jump: None,
            repeats: 0,
            drawn: Drawn { valid: false, rows: 0, focus: 0, top: 0, len: 0, marquee: 0, jump: None },
        }
    }

    /// Rows that fit in a height.
    #[must_use]
    pub fn rows_for(h: i16) -> u32 {
        u32::try_from((h / ROW_H).max(1)).unwrap_or(1)
    }

    /// Force a full redraw (data arrived, rows changed).
    pub fn invalidate(&mut self) {
        self.drawn.valid = false;
    }

    fn focusable(src: &dyn ListSource, i: u32) -> bool {
        !matches!(src.row(i), Row::Header(_))
    }

    /// Put focus on the first focusable row at or after `i` and scroll it
    /// into view (for screens restoring a resume record).
    pub fn set_focus(&mut self, src: &dyn ListSource, i: u32, rows: u32, now: Instant) {
        let n = src.len();
        if n == 0 {
            self.focus = 0;
            self.top = 0;
            return;
        }
        let mut f = i.min(n - 1);
        while f + 1 < n && !Self::focusable(src, f) {
            f += 1;
        }
        self.focus = f;
        self.scroll.restart(now);
        self.scroll_to_focus(src, rows);
    }

    fn scroll_to_focus(&mut self, src: &dyn ListSource, rows: u32) {
        let n = src.len();
        if self.focus <= self.top {
            self.top = self.focus;
            // Keep a section header above the focused row visible (also
            // when focus lands on the top row, as rolling round from the
            // last row to the first does).
            if self.top > 0 && rows > 1 && !Self::focusable(src, self.top - 1) {
                self.top -= 1;
            }
        } else if self.focus >= self.top + rows {
            self.top = self.focus + 1 - rows;
        }
        if n <= rows {
            self.top = 0;
        } else if self.top + rows > n {
            self.top = n - rows;
        }
    }

    /// Move focus one focusable row; past an end only when `roll`.
    fn step(&mut self, src: &dyn ListSource, forward: bool, roll: bool) -> bool {
        let n = src.len();
        if n == 0 {
            return false;
        }
        let mut i = self.focus;
        for _ in 0..n {
            if forward {
                if i + 1 >= n {
                    if !roll {
                        return false;
                    }
                    i = 0;
                } else {
                    i += 1;
                }
            } else if i == 0 {
                if !roll {
                    return false;
                }
                i = n - 1;
            } else {
                i -= 1;
            }
            if Self::focusable(src, i) {
                let moved = i != self.focus;
                self.focus = i;
                return moved;
            }
        }
        false
    }

    /// No focusable row after (`forward`) or before the focused one.
    fn at_end(&self, src: &dyn ListSource, forward: bool) -> bool {
        let n = src.len();
        if forward {
            !(self.focus.saturating_add(1)..n).any(|i| Self::focusable(src, i))
        } else {
            !(0..self.focus.min(n)).any(|i| Self::focusable(src, i))
        }
    }

    fn page(&mut self, src: &dyn ListSource, forward: bool, rows: u32, roll: bool) -> bool {
        let n = src.len();
        if n == 0 {
            return false;
        }
        let old = self.focus;
        if roll && self.at_end(src, forward) {
            // The last page to the first, the first to the last: land on
            // the end row the way Up/Down roll round.
            self.focus = if forward { 0 } else { n - 1 };
            if !Self::focusable(src, self.focus) {
                self.step(src, forward, false);
            }
            self.top = if forward { 0 } else { n.saturating_sub(rows) };
            return self.focus != old;
        }
        let target = if forward { (self.focus + rows).min(n - 1) } else { self.focus.saturating_sub(rows) };
        self.focus = target;
        if !Self::focusable(src, target) {
            // Move to the nearest focusable row in the paging direction,
            // else the other way.
            if !self.step(src, forward, false) {
                self.step(src, !forward, false);
            }
        }
        if forward {
            self.top = (self.top + rows).min(n.saturating_sub(rows));
        } else {
            self.top = self.top.saturating_sub(rows);
        }
        self.focus != old
    }

    /// The toolkit's list movement for a screen that keeps its own focus
    /// and scroll over `n` plain rows (`rows` visible): Up/Down and
    /// Prev/Next with roll-around and the repeat stop exactly as
    /// [`ListView::handle`] (without repeat acceleration). Returns the new
    /// `(focus, top)` if the key moved the focus.
    #[must_use]
    pub fn step_plain(focus: u32, top: u32, n: u32, rows: u32, ev: &Event, lc: ListCx) -> Option<(u32, u32)> {
        let mut l = ListView::new();
        l.focus = focus.min(n.saturating_sub(1));
        l.top = top;
        match l.handle(&Plain(n), ev, rows.max(1), lc) {
            ListAction::Moved => Some((l.focus, l.top)),
            _ => None,
        }
    }

    fn jump_letter(&mut self, src: &dyn ListSource, forward: bool) -> bool {
        match src.seek_letter(self.focus, forward) {
            Some((i, l)) => {
                self.focus = i;
                self.jump = Some(l);
                true
            }
            None => false,
        }
    }

    /// Rows moved per auto-repeat while Up/Down is held: 1, then 5, then 20
    /// (with the mapper's 8 → 30 repeats/s that is up to 600 rows/s, so a
    /// 5000-entry folder is crossed in about 10 s; letter jump is faster).
    fn repeat_rows(&self) -> u32 {
        match self.repeats {
            0..20 => 1,
            20..40 => 5,
            _ => 20,
        }
    }

    /// Handle a key. `rows` is the number of visible rows; `lc` carries the
    /// time and the roll-around setting ([`Cx::list`](crate::nav::Cx::list)).
    pub fn handle(&mut self, src: &dyn ListSource, ev: &Event, rows: u32, lc: ListCx) -> ListAction {
        let Event::Key(k, p) = *ev else { return ListAction::None };
        let rows = if self.drawn.rows == 0 { rows } else { rows.min(u32::from(self.drawn.rows)) };
        let now = lc.now;
        let moved = match (k, p) {
            (Key::Up | Key::Down, KeyPhase::Down) => {
                self.repeats = 0;
                self.step(src, k == Key::Down, lc.roll)
            }
            (Key::Up | Key::Down, KeyPhase::Repeat) => {
                // A held key stops at the end (05 §3): never roll round.
                self.repeats = self.repeats.saturating_add(1);
                let mut moved = false;
                for _ in 0..self.repeat_rows() {
                    moved |= self.step(src, k == Key::Down, false);
                }
                moved
            }
            (Key::Prev | Key::Next, KeyPhase::Up { held: false }) => {
                self.page(src, k == Key::Next, rows, lc.roll)
            }
            (Key::Prev | Key::Next, KeyPhase::Hold) => {
                if src.letter(self.focus).is_some() {
                    self.jump = src.letter(self.focus);
                }
                false
            }
            (Key::Prev | Key::Next, KeyPhase::Repeat) if self.jump.is_some() => {
                self.jump_letter(src, k == Key::Next)
            }
            (Key::Prev | Key::Next, KeyPhase::Up { held: true }) => {
                let had = self.jump.take().is_some();
                if had {
                    self.drawn.valid = false;
                }
                false
            }
            (Key::Ok, KeyPhase::Up { held: false }) => {
                if !src.is_empty()
                    && Self::focusable(src, self.focus)
                    && !matches!(src.row(self.focus), Row::Pending)
                {
                    return ListAction::Activated(self.focus);
                }
                false
            }
            _ => false,
        };
        if moved {
            self.scroll.restart(now);
            self.scroll_to_focus(src, rows);
            ListAction::Moved
        } else {
            ListAction::None
        }
    }

    /// True while the focused row needs ticks (marquee).
    #[must_use]
    pub fn wants_ticks(&self) -> bool {
        self.scroll.runs()
    }

    /// Draw into the whole current area of `g` on background `bg`.
    pub fn draw(&mut self, src: &dyn ListSource, g: &mut Gfx<'_>, dirty: Dirty, now: Instant, bg: Role) {
        #[cfg(feature = "text-trace")]
        let _in_list = crate::trace::InList::new();
        let (w, h) = g.size();
        let (row_h, _) = row_metrics(g.text);
        let rows = u32::try_from((h / row_h).max(1)).unwrap_or(1);
        let n = src.len();
        // Fewer rows than the screen counted (large text): keep the focus
        // in view.
        if self.focus >= self.top + rows {
            self.top = self.focus + 1 - rows;
        }
        if n == 0 {
            self.scroll.rest();
        }
        let scroll = n > rows;
        let row_w = if scroll { w - 4 } else { w };
        let marquee = self.scroll.step(g, now);
        let all = dirty == Dirty::All
            || !self.drawn.valid
            || self.drawn.top != self.top
            || self.drawn.len != n
            || self.drawn.jump != self.jump;
        if all {
            g.clear(bg);
            for r in 0..rows {
                self.draw_row(src, g, self.top + r, r, row_w, now, bg);
            }
            if scroll {
                draw_scrollbar(g, Rect::new(w - 3, 1, 2, h - 2), self.top, rows, n);
            }
        } else {
            let top = self.top;
            let vis = |i: u32| i >= top && i < top + rows;
            if self.drawn.focus != self.focus && vis(self.drawn.focus) {
                self.draw_row(src, g, self.drawn.focus, self.drawn.focus - self.top, row_w, now, bg);
            }
            if (self.drawn.focus != self.focus || self.drawn.marquee != marquee) && vis(self.focus) {
                self.draw_row(src, g, self.focus, self.focus - self.top, row_w, now, bg);
            }
        }
        if let Some(l) = self.jump {
            draw_letter_box(g, l);
        }
        self.drawn = Drawn {
            valid: true,
            rows: u8::try_from(rows).unwrap_or(u8::MAX),
            focus: self.focus,
            top: self.top,
            len: n,
            // Another text in the row began its own rounds.
            marquee: self.scroll.step(g, now),
            jump: self.jump,
        };
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(
        &mut self,
        src: &dyn ListSource,
        g: &mut Gfx<'_>,
        i: u32,
        slot: u32,
        w: i16,
        now: Instant,
        bg: Role,
    ) {
        let (row_h, base) = row_metrics(g.text);
        let (mut font, bold) = (g.ui(false), g.ui(true));
        let y = i16::try_from(slot).unwrap_or(0) * row_h;
        let rect = Rect::new(0, y, w, row_h);
        g.fill_role(rect, bg);
        if i >= src.len() {
            return;
        }
        let focused = i == self.focus;
        match src.row(i) {
            Row::Header(t) => {
                let c = g.c(Role::Accent);
                let c = if g.pal.is_dark() || bg != Role::Bg { blend_text(g, c) } else { c };
                g.text_in(7, y + base, w - 14, t, bold, c, Align::Left);
            }
            Row::Pending => {
                let pw = 36 + i16::try_from((i * 37) % 48).unwrap_or(0);
                let c = if focused {
                    g.fill_round(Rect::new(2, y + 1, w - 4, row_h - 2), 4, g.c(Role::Accent));
                    g.pal.mix(Role::Accent, Role::OnAccent, 90)
                } else {
                    g.pal.mix(bg, Role::TextDim, 70)
                };
                g.fill_round(Rect::new(7, y + (row_h - 7) / 2, pw.min(w - 20), 7), 3, c);
            }
            Row::Item(it) => {
                let (fg, dim) = if focused {
                    g.fill_round(Rect::new(2, y + 1, w - 4, row_h - 2), 4, g.c(Role::Accent));
                    (g.c(Role::OnAccent), g.c(Role::OnAccent))
                } else if it.dim {
                    (g.c(Role::TextDim), g.c(Role::TextDim))
                } else {
                    (g.c(Role::Text), g.c(Role::TextDim))
                };
                let mut x = 7;
                if let Some(ic) = it.icon {
                    let iy = y + (row_h - i16::from(ic.h)) / 2;
                    g.icon(6, iy, ic, if focused { fg } else { dim });
                    x = 22;
                }
                let mut right = w - 7;
                // Accessories keep their size, centred in a taller row.
                right = draw_accessory(g, it.accessory, right, y + (row_h - ROW_H) / 2, focused);
                let mut vover = 0;
                if let Some(v) = it.value {
                    // The value takes what the label leaves, and at least
                    // half the row when both are long: a label up to half
                    // the row is never cut, the value is (in the focused row
                    // it moves). With large text (A11Y-2) the label comes
                    // first: the value gets at least a third, and at the
                    // extra large size it is drawn in the 16 px face.
                    let vf = if g.text == TextSize::ExtraLarge { FontId::Large } else { font };
                    let avail = right - x - 6;
                    let (mut tw, vfull) = (g.measure(it.text, font), g.measure(v, vf));
                    if g.text == TextSize::ExtraLarge && tw + vfull > avail {
                        // Label and value do not fit at twice the size:
                        // the label in the 16 px face as well.
                        font = FontId::Large;
                        tw = g.measure(it.text, font);
                    }
                    let vw = if tw + vfull <= avail {
                        vfull
                    } else if g.text != TextSize::Normal {
                        vfull.min((avail - tw).max(avail / 3))
                    } else {
                        vfull.min((avail - tw).max((right - x) / 2))
                    };
                    // (One clock for both texts of the focused row: each
                    // goes as far as it is too long.)
                    vover = vfull - vw;
                    let lover = tw - (avail - vw);
                    let off = if focused && vover > 0 {
                        // (A counter in it does not begin the rounds anew.)
                        let id = text_id(it.text) ^ (v.len() as u32) << 1;
                        self.scroll.show(g, id, vover.max(lover), now)
                    } else {
                        0
                    };
                    if off > 0 {
                        let clip = Rect::new(right - vw, y, vw, row_h);
                        let off = snap_marquee_offset(off, vover, vf.style().scale);
                        g.with_clip(clip, |g| g.text(clip.x - off, y + base, v, vf, dim));
                    } else {
                        g.text_in(right - vw, y + base, vw, v, vf, dim, Align::Right);
                    }
                    right -= vw + 6;
                }
                let avail = right - x;
                if focused {
                    let tw = g.measure(it.text, font);
                    let over = (tw - avail).max(0);
                    let off = if vover > 0 {
                        #[cfg(feature = "text-trace")]
                        if over > 0 {
                            crate::trace::moves();
                        }
                        self.scroll.step(g, now).min(over)
                    } else {
                        self.scroll.show(g, text_id(it.text), over, now)
                    };
                    let off = snap_marquee_offset(off, over, font.style().scale);
                    if off > 0 {
                        let clip = Rect::new(x, y, avail, row_h);
                        g.with_clip(clip, |g| g.text(x - off, y + base, it.text, font, fg));
                    } else {
                        // At rest (before and after its rounds) long text
                        // ends in an ellipsis like unfocused rows.
                        g.text_in(x, y + base, avail, it.text, font, fg, Align::Left);
                    }
                } else {
                    g.text_in(x, y + base, avail, it.text, font, fg, Align::Left);
                }
            }
        }
        if focused && !matches!(src.row(i), Row::Item(_)) {
            self.scroll.rest();
        }
    }
}

/// Where a text that goes by is drawn: whole pixels of a font drawn at
/// `scale` times its size, so that every step looks the same.
#[inline]
fn snap_marquee_offset(marquee: i16, overflow: i16, scale: u8) -> i16 {
    let step = i16::from(scale).max(1);
    (marquee.min(overflow) / step) * step
}

fn blend_text(g: &Gfx<'_>, accent: u16) -> u16 {
    // On dark backgrounds the accent is lifted towards the text colour so a
    // header stays readable (accents are tuned for white text on them).
    crate::color::blend(accent, g.c(Role::Text), 110)
}

/// Draw a row accessory right-aligned at `right`; returns the new right edge.
fn draw_accessory(g: &mut Gfx<'_>, a: Accessory, right: i16, y: i16, focused: bool) -> i16 {
    let on_acc = g.c(Role::OnAccent);
    match a {
        Accessory::None => right,
        Accessory::Chevron => {
            let c = if focused { on_acc } else { g.c(Role::TextDim) };
            g.icon(right - 4, y + 6, &icons::CHEVRON, c);
            right - 4 - 6
        }
        Accessory::Toggle(on) => {
            let tr = Rect::new(right - 20, y + 4, 20, 11);
            let (track, knob) = match (focused, on) {
                (false, true) => (g.c(Role::Accent), on_acc),
                (false, false) => (g.pal.mix(Role::Bg, Role::TextDim, 150), on_acc),
                (true, true) => (on_acc, g.c(Role::Accent)),
                (true, false) => (g.pal.mix(Role::Accent, Role::OnAccent, 90), on_acc),
            };
            g.fill_round(tr, 5, track);
            let kx = if on { tr.right() - 10 } else { tr.x + 1 };
            g.fill_disc(Rect::new(kx, tr.y + 1, 9, 9), knob);
            tr.x - 6
        }
        Accessory::Radio(sel) => {
            let r = Rect::new(right - 12, y + 3, 12, 12);
            let ring = if focused {
                on_acc
            } else if sel {
                g.c(Role::Accent)
            } else {
                g.c(Role::TextDim)
            };
            g.stroke_round(r, 6, ring);
            if sel {
                g.fill_disc(Rect::new(r.x + 3, r.y + 3, 6, 6), ring);
            }
            r.x - 6
        }
        Accessory::Check(on) => {
            if on {
                let c = if focused { on_acc } else { g.c(Role::Accent) };
                g.icon(right - 10, y + 6, &icons::CHECK, c);
            }
            right - 10 - 6
        }
    }
}

/// 2 px scroll indicator (05 §4).
pub fn draw_scrollbar(g: &mut Gfx<'_>, track: Rect, top: u32, rows: u32, n: u32) {
    if n == 0 {
        return;
    }
    let tc = g.pal.mix(Role::Bg, Role::TextDim, 60);
    g.fill_round(track, 1, tc);
    let th = i64::from(track.h);
    let hh = (th * i64::from(rows) / i64::from(n)).max(6);
    let span = th - hh;
    let max_top = i64::from(n.saturating_sub(rows)).max(1);
    let y = span * i64::from(top) / max_top;
    let thumb =
        Rect::new(track.x, track.y + i16::try_from(y).unwrap_or(0), track.w, i16::try_from(hh).unwrap_or(6));
    let c = g.c(Role::TextDim);
    g.fill_round(thumb, 1, c);
}

fn draw_letter_box(g: &mut Gfx<'_>, l: char) {
    let (w, h) = g.size();
    let r = Rect::new((w - 30) / 2, (h - 30) / 2, 30, 30);
    // Drawn again over itself while it stays: no blended corners.
    g.fill_round_whole(r, 7, g.c(Role::Accent));
    let mut buf = [0u8; 4];
    let s = l.encode_utf8(&mut buf);
    let c = g.c(Role::OnAccent);
    g.text_in(r.x, r.y + 20, r.w, s, FontId::UiBold, c, Align::Center);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Src;
    impl ListSource for Src {
        fn len(&self) -> u32 {
            20
        }
        fn row(&self, i: u32) -> Row<'_> {
            if i.is_multiple_of(7) { Row::Header("H") } else { Row::Item(Item::new("x")) }
        }
        fn letter(&self, i: u32) -> Option<char> {
            Some(char::from(b'A' + u8::try_from(i / 4).unwrap()))
        }
    }

    /// A windowed source: only rows `[lo, hi)` are loaded.
    struct Window {
        n: u32,
        lo: u32,
        hi: u32,
    }
    impl ListSource for Window {
        fn len(&self) -> u32 {
            self.n
        }
        fn row(&self, i: u32) -> Row<'_> {
            if (self.lo..self.hi).contains(&i) { Row::Item(Item::new("x")) } else { Row::Pending }
        }
    }

    const ON: ListCx = ListCx::new(Instant(0));
    const OFF: ListCx = ListCx::clamped(Instant(0));

    fn key(k: Key) -> Event {
        Event::Key(k, KeyPhase::Down)
    }

    fn rep(k: Key) -> Event {
        Event::Key(k, KeyPhase::Repeat)
    }

    fn tap(k: Key) -> Event {
        Event::Key(k, KeyPhase::Up { held: false })
    }

    #[test]
    fn navigation_skips_headers() {
        let mut l = ListView::new();
        l.set_focus(&Src, 0, 5, Instant(0));
        assert_eq!(l.focus, 1);
        assert_eq!(l.top, 0);
        for _ in 0..5 {
            l.handle(&Src, &key(Key::Down), 5, OFF);
        }
        assert_eq!(l.focus, 6);
        l.handle(&Src, &key(Key::Down), 5, OFF);
        assert_eq!(l.focus, 8, "skips header at 7");
        assert_eq!(l.top, 4);
        // Back up across the header: the header stays in view.
        l.handle(&Src, &key(Key::Up), 5, OFF);
        assert_eq!(l.focus, 6);
        // Bottom, roll-around off: clamps.
        for _ in 0..40 {
            l.handle(&Src, &key(Key::Down), 5, OFF);
        }
        assert_eq!(l.focus, 19);
        assert_eq!(l.top, 15);
        assert_eq!(l.handle(&Src, &key(Key::Down), 5, OFF), ListAction::None);
        assert_eq!(l.focus, 19);
    }

    #[test]
    fn roll_around_at_both_ends() {
        let mut l = ListView::new();
        l.set_focus(&Src, 0, 5, Instant(0));
        // Up on the first focusable row (row 0 is a header): the last row.
        assert_eq!(l.handle(&Src, &key(Key::Up), 5, ON), ListAction::Moved);
        assert_eq!((l.focus, l.top), (19, 15));
        // Down on the last row: the first focusable row, header in view.
        assert_eq!(l.handle(&Src, &key(Key::Down), 5, ON), ListAction::Moved);
        assert_eq!((l.focus, l.top), (1, 0));
        // Off: both ends clamp.
        assert_eq!(l.handle(&Src, &key(Key::Up), 5, OFF), ListAction::None);
        assert_eq!(l.focus, 1);
    }

    /// Regression: rolling round in a six-row settings group hid the group
    /// title (found on the way in UI-8, 2026-11-24).
    #[test]
    fn rolling_to_the_top_shows_the_header_above() {
        // A settings group: a title header and five rows, five visible.
        struct Group;
        impl ListSource for Group {
            fn len(&self) -> u32 {
                6
            }
            fn row(&self, i: u32) -> Row<'_> {
                if i == 0 { Row::Header("Power") } else { Row::Item(Item::new("x")) }
            }
        }
        let mut l = ListView::new();
        l.set_focus(&Group, 0, 5, Instant(0));
        assert_eq!((l.focus, l.top), (1, 0));
        l.handle(&Group, &key(Key::Up), 5, ON);
        assert_eq!((l.focus, l.top), (5, 1));
        l.handle(&Group, &key(Key::Down), 5, ON);
        assert_eq!((l.focus, l.top), (1, 0), "the title is back in view");
    }

    #[test]
    fn repeat_stops_at_the_end() {
        let mut l = ListView::new();
        l.set_focus(&Src, 0, 5, Instant(0));
        // A held Down runs to the end and stays there with roll-around on.
        l.handle(&Src, &key(Key::Down), 5, ON);
        for _ in 0..60 {
            l.handle(&Src, &rep(Key::Down), 5, ON);
        }
        assert_eq!(l.focus, 19);
        assert_eq!(l.handle(&Src, &rep(Key::Down), 5, ON), ListAction::None);
        assert_eq!(l.focus, 19);
        // A fresh press rolls round.
        l.handle(&Src, &key(Key::Down), 5, ON);
        assert_eq!(l.focus, 1);
        // Held Up from the first row stays.
        assert_eq!(l.handle(&Src, &rep(Key::Up), 5, ON), ListAction::None);
        assert_eq!(l.focus, 1);
        // Accelerated repeats (5 and 20 rows) stop on the last row, not
        // past it.
        let mut l = ListView::new();
        l.set_focus(&Window { n: 1000, lo: 0, hi: 1000 }, 0, 5, Instant(0));
        let w = Window { n: 1000, lo: 0, hi: 1000 };
        for _ in 0..200 {
            l.handle(&w, &rep(Key::Down), 5, ON);
        }
        assert_eq!((l.focus, l.top), (999, 995));
    }

    #[test]
    fn paging_rolls_round() {
        let mut l = ListView::new();
        l.set_focus(&Src, 0, 5, Instant(0));
        let next = tap(Key::Next);
        let prev = tap(Key::Prev);
        // Prev on the first page goes to the last row.
        assert_eq!(l.handle(&Src, &prev, 5, ON), ListAction::Moved);
        assert_eq!((l.focus, l.top), (19, 15));
        // Next on the last row goes to the first.
        assert_eq!(l.handle(&Src, &next, 5, ON), ListAction::Moved);
        assert_eq!((l.focus, l.top), (1, 0));
        // Pages forward to the end (clamped to the last row), then round.
        let mut seen = [0u32; 6];
        for s in &mut seen {
            l.handle(&Src, &next, 5, ON);
            *s = l.focus;
        }
        assert_eq!(seen, [6, 11, 16, 19, 1, 6]);
        // Off: the last page stays.
        l.set_focus(&Src, 19, 5, Instant(0));
        assert_eq!(l.handle(&Src, &next, 5, OFF), ListAction::None);
        assert_eq!(l.focus, 19);
        l.set_focus(&Src, 1, 5, Instant(0));
        assert_eq!(l.handle(&Src, &prev, 5, OFF), ListAction::None);
        assert_eq!(l.focus, 1);
    }

    #[test]
    fn windowed_lists_roll_to_unloaded_rows() {
        // Only the first window is loaded: Up rolls to the last row, which
        // is a placeholder until the screen loads its window.
        let w = Window { n: 5000, lo: 0, hi: 6 };
        let mut l = ListView::new();
        l.set_focus(&w, 0, 5, Instant(0));
        assert_eq!(l.handle(&w, &key(Key::Up), 5, ON), ListAction::Moved);
        assert_eq!((l.focus, l.top), (4999, 4995));
        assert!(matches!(w.row(l.focus), Row::Pending));
        let a = l.handle(&w, &tap(Key::Ok), 5, ON);
        assert_eq!(a, ListAction::None, "a placeholder is not activated");
        let w = Window { n: 5000, lo: 4994, hi: 5000 };
        assert_eq!(l.handle(&w, &key(Key::Down), 5, ON), ListAction::Moved);
        assert_eq!((l.focus, l.top), (0, 0));
    }

    #[test]
    fn single_row_and_empty() {
        let one = Plain(1);
        let mut l = ListView::new();
        l.set_focus(&one, 0, 5, Instant(0));
        assert_eq!(l.handle(&one, &key(Key::Down), 5, ON), ListAction::None);
        assert_eq!(l.handle(&one, &tap(Key::Next), 5, ON), ListAction::None);
        assert_eq!(l.focus, 0);
        let none = Plain(0);
        assert_eq!(l.handle(&none, &key(Key::Up), 5, ON), ListAction::None);
        assert_eq!(l.handle(&none, &tap(Key::Prev), 5, ON), ListAction::None);
    }

    #[test]
    fn plain_lists_share_the_rules() {
        let up = key(Key::Up);
        assert_eq!(ListView::step_plain(0, 0, 7, 5, &up, ON), Some((6, 2)));
        assert_eq!(ListView::step_plain(0, 0, 7, 5, &up, OFF), None);
        assert_eq!(ListView::step_plain(0, 0, 7, 5, &rep(Key::Up), ON), None);
        assert_eq!(ListView::step_plain(6, 2, 7, 5, &key(Key::Down), ON), Some((0, 0)));
        assert_eq!(ListView::step_plain(3, 0, 7, 5, &key(Key::Down), OFF), Some((4, 0)));
        assert_eq!(ListView::step_plain(6, 2, 7, 5, &tap(Key::Next), ON), Some((0, 0)));
        assert_eq!(ListView::step_plain(0, 0, 0, 5, &up, ON), None);
        assert_eq!(ListView::step_plain(0, 0, 7, 5, &tap(Key::Ok), ON), None);
    }

    #[test]
    fn paging_and_letters() {
        let mut l = ListView::new();
        l.set_focus(&Src, 0, 5, Instant(0));
        l.handle(&Src, &tap(Key::Next), 5, ON);
        assert_eq!(l.focus, 6);
        l.handle(&Src, &Event::Key(Key::Next, KeyPhase::Hold), 5, ON);
        assert_eq!(l.jump, Some('B'));
        l.handle(&Src, &Event::Key(Key::Next, KeyPhase::Repeat), 5, ON);
        assert_eq!((l.focus, l.jump), (8, Some('C')));
        l.handle(&Src, &Event::Key(Key::Next, KeyPhase::Up { held: true }), 5, ON);
        assert_eq!(l.jump, None);
    }

    #[test]
    fn activation() {
        let mut l = ListView::new();
        l.set_focus(&Src, 3, 5, Instant(0));
        let a = l.handle(&Src, &tap(Key::Ok), 5, ON);
        assert_eq!(a, ListAction::Activated(3));
    }

    #[test]
    fn marquee_snap_scale_one_is_noop_and_scaled_snaps_to_multiples() {
        for overflow in [0i16, 1, 15, 30, 61] {
            for raw in 0..=70i16 {
                // scale == 1 (and defensive scale == 0) is an exact no-op.
                assert_eq!(snap_marquee_offset(raw, overflow, 1), raw.min(overflow));
                assert_eq!(snap_marquee_offset(raw, overflow, 0), raw.min(overflow));
                // scale >= 2 snaps down to an integer multiple of scale.
                for scale in [2u8, 3, 4] {
                    let s = i16::from(scale);
                    let got = snap_marquee_offset(raw, overflow, scale);
                    assert_eq!(got % s, 0, "raw={raw} overflow={overflow} scale={scale}");
                    assert!(got <= raw.min(overflow));
                    assert!(raw.min(overflow) - got < s);
                }
            }
        }
    }

    /// Regression (2026-12-27): with a pixel-scaled font (`scale >= 2`, such as
    /// `TextSize::ExtraLarge` / `FontId::XLarge`), scrolling a focused list row
    /// by raw 1 px increments stepped across sub-texel boundaries instead of
    /// integer scaled pixels.
    #[test]
    fn regress_marquee_snaps_to_font_scale() {
        extern crate std;
        use crate::gfx::{DirtySet, FB_PIXELS};
        use crate::theme::{Accent, Theme};
        use crate::widgets::marquee::marquee_offset;

        struct LongRow;
        impl ListSource for LongRow {
            fn len(&self) -> u32 {
                1
            }
            fn row(&self, _i: u32) -> Row<'_> {
                Row::Item(Item::new("A very long track title that overflows the list row width"))
            }
        }

        let render_at = |text: TextSize, ms: u64| -> std::vec::Vec<u16> {
            let mut fb = std::vec![0u16; FB_PIXELS];
            let mut dirty = DirtySet::new();
            let mut g = Gfx::new(&mut fb, &mut dirty, Theme::Dark.palette(Accent::Blue), None);
            g.text = text;
            let mut l = ListView::new();
            l.set_focus(&LongRow, 0, 5, Instant(0));
            // The first draw measures the row.
            l.draw(&LongRow, &mut g, Dirty::All, Instant(0), Role::Bg);
            assert!(l.wants_ticks(), "expected overflowing row for {text:?}");
            // Second draw renders at the requested marquee timestamp.
            l.draw(&LongRow, &mut g, Dirty::All, Instant(ms), Role::Bg);
            fb
        };

        // At 30 px/s after an 800 ms hold:
        // 800 + 34 ms -> 1 px, 800 + 67 ms -> 2 px, 800 + 100 ms -> 3 px, 800 + 134 ms -> 4 px.
        assert_eq!(marquee_offset(834, 40), Some(1));
        assert_eq!(marquee_offset(867, 40), Some(2));
        assert_eq!(marquee_offset(900, 40), Some(3));
        assert_eq!(marquee_offset(934, 40), Some(4));

        // Normal text (scale == 1): 1 px increments render distinct frames.
        let n2 = render_at(TextSize::Normal, 867);
        let n3 = render_at(TextSize::Normal, 900);
        assert_ne!(n2, n3, "scale=1 marquee must keep 1 px stepping");

        // ExtraLarge text (FontId::XLarge, scale == 2): odd offsets snap to the
        // preceding multiple of 2, and advance on the next multiple of 2.
        let xl0 = render_at(TextSize::ExtraLarge, 0);
        let xl1 = render_at(TextSize::ExtraLarge, 834);
        let xl2 = render_at(TextSize::ExtraLarge, 867);
        let xl3 = render_at(TextSize::ExtraLarge, 900);
        let xl4 = render_at(TextSize::ExtraLarge, 934);
        assert_eq!(xl0, xl1, "scale=2 off=1 snaps to 0");
        assert_eq!(xl2, xl3, "scale=2 off=3 snaps to 2");
        assert_ne!(xl0, xl2, "scale=2 advances from 0 to 2");
        assert_ne!(xl2, xl4, "scale=2 advances from 2 to 4");
    }
}
