//! The rest of Pictures (AU-14b, 05 §7.6): the thumbnail grid, the place of
//! the 100 % view in its picture, the wallpaper behind Home and the lock
//! screen, the order of a shuffled slideshow.
//!
//! Nothing here keeps pixels: thumbnails and the wallpaper go from the card
//! into the frame buffer (`PictureService`), as pictures do. What is not
//! there yet is drawn as a placeholder and asked for again when
//! `data::THUMBS` says that one was made.

use orpheus_ui::color::{Color, blend};
use orpheus_ui::event::{Event, Key, KeyPhase};
use orpheus_ui::font::{FontId, TextSize};
use orpheus_ui::geom::Rect;
use orpheus_ui::gfx::{Align, Gfx};
use orpheus_ui::icons as ui_icons;
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::{Role, Theme};
use orpheus_ui::widgets::list::{ListAction, ListCx};

use crate::browse::EntryKind;
use crate::services::{CardState, PicReq, PicSource, PicState, Services};
use crate::settings::id;

// ------------------------------------------------------------ the grid

pub const COLS: u32 = 3;
/// Cells on the screen.
pub const CELLS: u32 = 9;
/// Size of a thumbnail (`orpheus_img::thumb::THUMBS`).
pub const THUMB_W: i16 = 40;
pub const THUMB_H: i16 = 30;
/// The grid's box: the content area above the strip.
pub const GRID: Rect = Rect::new(0, 0, 128, 96);

/// Cell `i` (0..[`CELLS`]) in [`GRID`]: two pixels lie between two cells,
/// where the frame of the focused one goes.
#[must_use]
pub const fn cell(i: u32) -> Rect {
    let (c, r) = ((i % COLS) as i16, (i / COLS) as i16);
    Rect::new(2 + 42 * c, 1 + 32 * r, THUMB_W, THUMB_H)
}

const fn bit(i: u32) -> u16 {
    1 << i
}

/// What is on the screen of one page of the grid. The focus and the first
/// row are the list's (`ListView`): both views share them.
#[derive(Clone, Copy, Default)]
pub struct Grid {
    /// Auto-repeats since the key went down.
    repeats: u16,
    /// Cells whose thumbnail is drawn, that have none, whose row was loaded
    /// when they were drawn.
    shown: u16,
    none: u16,
    loaded: u16,
    /// Broken-picture signs to draw, thumbnails that arrived.
    signs: u16,
    arrived: u16,
    /// A request is out.
    pending: bool,
    /// Ask at the next draw.
    ask: bool,
    drawn: Option<(u32, u32, u32)>,
}

impl Grid {
    /// Everything is drawn again (the listing changed).
    pub fn invalidate(&mut self) {
        self.drawn = None;
    }

    /// Thumbnails of the page that are neither shown nor known not to exist.
    #[must_use]
    pub fn missing(&self) -> u16 {
        !(self.shown | self.none)
    }

    /// The first row of the page that shows `focus` when `top` was the
    /// first.
    #[must_use]
    pub fn top_for(focus: u32, top: u32) -> u32 {
        let (row, first) = (focus / COLS, top / COLS);
        COLS * if row < first { row } else { first.max(row.saturating_sub(2)) }
    }

    /// A key over `n` entries: Up and Down by a row, Prev and Next by one;
    /// held, they go faster and stop at the ends; a press at an end rolls
    /// round as in the lists.
    pub fn handle(&mut self, ev: &Event, focus: &mut u32, top: &mut u32, n: u32, lc: ListCx) -> ListAction {
        let Event::Key(k, p) = *ev else { return ListAction::None };
        if n == 0 {
            return ListAction::None;
        }
        let last = n - 1;
        let f = (*focus).min(last);
        let step = if matches!(k, Key::Up | Key::Down) { COLS } else { 1 };
        let forward = matches!(k, Key::Down | Key::Next);
        let to = match (k, p) {
            (Key::Ok, KeyPhase::Up { held: false }) => return ListAction::Activated(f),
            (Key::Up | Key::Down | Key::Prev | Key::Next, KeyPhase::Down) => {
                self.repeats = 0;
                let (row, end) = (f / COLS, last / COLS);
                match (forward, step) {
                    (true, 1) if f == last => {
                        if lc.roll {
                            0
                        } else {
                            f
                        }
                    }
                    (false, 1) if f == 0 => {
                        if lc.roll {
                            last
                        } else {
                            f
                        }
                    }
                    (true, COLS) if row == end => {
                        if lc.roll {
                            f % COLS
                        } else {
                            f
                        }
                    }
                    (false, COLS) if row == 0 => {
                        if lc.roll {
                            (end * COLS + f).min(last)
                        } else {
                            f
                        }
                    }
                    (true, _) => (f + step).min(last),
                    (false, _) => f - step,
                }
            }
            (Key::Up | Key::Down | Key::Prev | Key::Next, KeyPhase::Repeat) => {
                self.repeats = self.repeats.saturating_add(1);
                let d = step
                    * match self.repeats {
                        0..20 => 1,
                        20..40 => 5,
                        _ => 20,
                    };
                if forward { f.saturating_add(d).min(last) } else { f.saturating_sub(d) }
            }
            _ => return ListAction::None,
        };
        if to == *focus {
            return ListAction::None;
        }
        *focus = to;
        *top = Self::top_for(to, *top);
        ListAction::Moved
    }

    /// `Event::Data(THUMBS)`: something was made.
    pub fn more(&mut self) {
        self.ask = true;
    }

    /// `Event::Data(PICTURE)`: the answer to the request that is out. True
    /// if the page must be drawn again (the request was dropped, perhaps in
    /// the middle).
    pub fn answer(&mut self, st: PicState) -> bool {
        if !core::mem::take(&mut self.pending) {
            return false;
        }
        match st {
            PicState::Thumbs { shown, none } => {
                self.arrived |= shown;
                self.take(shown, none);
                false
            }
            PicState::Pending => {
                self.drawn = None;
                true
            }
            _ => false,
        }
    }

    fn take(&mut self, shown: u16, none: u16) {
        self.shown |= shown;
        self.signs |= none & !self.none;
        self.none |= none;
    }

    fn frame(g: &mut Gfx<'_>, i: u32, c: Color) {
        let r = cell(i).inset(-2, -2);
        for e in [
            Rect::new(r.x, r.y, r.w, 2),
            Rect::new(r.x, r.y + r.h - 2, r.w, 2),
            Rect::new(r.x, r.y, 2, r.h),
            Rect::new(r.x + r.w - 2, r.y, 2, r.h),
        ] {
            g.fill(e, c);
        }
    }

    /// A folder with its name, or the place of a thumbnail.
    fn place<S: Services + ?Sized>(svc: &S, g: &mut Gfx<'_>, i: u32, row: u32) -> bool {
        let r = cell(i);
        g.fill_role(r, Role::Surface);
        let Some(e) = svc.entry(row) else { return false };
        let dim = g.c(Role::TextDim);
        if e.kind == EntryKind::Dir {
            g.icon(r.x + 14, r.y + 3, &ui_icons::FOLDER, dim);
            let text = g.c(Role::Text);
            g.with_area(r, |g| g.text_in(1, 26, THUMB_W - 2, e.name, FontId::Ui, text, Align::Center));
        } else {
            g.icon(r.x + 14, r.y + 9, &ui_icons::IMAGE, dim);
        }
        true
    }

    /// The sign of a picture that has no thumbnail: struck through.
    fn sign(g: &mut Gfx<'_>, i: u32) {
        let r = cell(i);
        g.fill_role(r, Role::Surface);
        let dim = g.c(Role::TextDim);
        g.icon(r.x + 14, r.y + 9, &ui_icons::IMAGE, dim);
        let c = g.c(Role::Warning);
        for k in 0..18 {
            g.pixel(r.x + 11 + k, r.y + 6 + k, c);
            g.pixel(r.x + 12 + k, r.y + 6 + k, c);
        }
    }

    /// The name line: the focused entry and its place.
    fn name<S: Services + ?Sized>(svc: &S, g: &mut Gfx<'_>, focus: u32, n: u32) {
        let (w, h) = g.size();
        let r = Rect::new(0, GRID.h, w, h - GRID.h);
        g.fill_role(r, Role::Surface);
        let mut at = StrBuf::<16>::new();
        at.push_u32(focus + 1);
        at.push('/');
        at.push_u32(n);
        let (text, dim) = (g.c(Role::Text), g.c(Role::TextDim));
        // As the strip's (A11Y-2).
        let f = if g.text == TextSize::Normal { FontId::Ui } else { FontId::Large };
        let aw = g.measure(at.as_str(), f);
        g.text_in(w - 3 - aw, r.y + 13, aw, at.as_str(), f, dim, Align::Right);
        if let Some(e) = svc.entry(focus) {
            g.text_in(3, r.y + 13, w - aw - 10, e.name, f, text, Align::Left);
        }
    }

    /// Draw the page from `top` of `n` entries into the content and strip
    /// area; asks for the thumbnails that are missing.
    pub fn draw<S: Services + ?Sized>(
        &mut self,
        svc: &S,
        g: &mut Gfx<'_>,
        all: bool,
        focus: u32,
        top: u32,
        n: u32,
    ) {
        let on = |i: u32| top + i < n;
        let loaded = (0..CELLS).filter(|&i| on(i) && svc.entry(top + i).is_some()).fold(0, |m, i| m | bit(i));
        let same = !all && matches!(self.drawn, Some((t, _, c)) if t == top && c == n);
        if same {
            for i in (0..CELLS).filter(|&i| loaded & !self.loaded & bit(i) != 0) {
                Self::place(svc, g, i, top + i);
            }
            for i in (0..CELLS).filter(|&i| self.arrived & bit(i) != 0) {
                g.mark(cell(i));
            }
            if let Some((_, old, _)) = self.drawn
                && old != focus
            {
                let bg = g.c(Role::Bg);
                Self::frame(g, old.saturating_sub(top).min(CELLS - 1), bg);
            }
        } else {
            g.clear(Role::Bg);
            (self.shown, self.none, self.signs) = (0, 0, 0);
            // (No request is out while a frame is drawn: one asked for under
            // an overlay never went.)
            self.pending = false;
            self.ask = true;
            for i in (0..CELLS).filter(|&i| on(i)) {
                Self::place(svc, g, i, top + i);
            }
        }
        let focus_loaded = |m: u16| m & bit(focus.saturating_sub(top).min(CELLS - 1)) != 0;
        if self.drawn != Some((top, focus, n)) || !same || focus_loaded(loaded) != focus_loaded(self.loaded) {
            let c = g.c(Role::Accent);
            Self::frame(g, focus.saturating_sub(top).min(CELLS - 1), c);
            Self::name(svc, g, focus, n);
        }
        self.ask |= loaded & !self.loaded != 0;
        self.arrived = 0;
        self.loaded = loaded;
        self.drawn = Some((top, focus, n));
        let need = (0..CELLS)
            .filter(|&i| on(i) && svc.entry(top + i).is_some_and(|e| e.kind == EntryKind::Image))
            .fold(0, |m, i| m | bit(i))
            & self.missing();
        if need != 0 && !self.pending && core::mem::take(&mut self.ask) {
            match svc.show_picture(g, GRID, PicReq::of(PicSource::Thumbs { first: top, need }, true, 0)) {
                PicState::Pending => self.pending = true,
                PicState::Thumbs { shown, none } => self.take(shown, none),
                _ => {}
            }
        }
        for i in (0..CELLS).filter(|&i| self.signs & bit(i) != 0) {
            Self::sign(g, i);
        }
        self.signs = 0;
    }
}

// ------------------------------------------------------------ 100 %

/// The side of the screen.
const VIEW: u32 = 128;

/// The part of a picture shown at full size: its top left corner in the
/// picture as shown (turned), and that picture's size.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Pan {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Pan {
    /// The middle of a `w` × `h` picture.
    #[must_use]
    pub const fn middle(w: u32, h: u32) -> Pan {
        Pan { x: w.saturating_sub(VIEW) / 2, y: h.saturating_sub(VIEW) / 2, w, h }
    }

    /// Larger than the screen in one direction at least.
    #[must_use]
    pub const fn moves(&self) -> bool {
        self.w > VIEW || self.h > VIEW
    }

    /// Move by `d` pixels to the key's side; false at the edge.
    pub fn step(&mut self, k: Key, d: u32) -> bool {
        let old = (self.x, self.y);
        match k {
            Key::Prev => self.x = self.x.saturating_sub(d),
            Key::Next => self.x = self.x.saturating_add(d).min(self.w.saturating_sub(VIEW)),
            Key::Up => self.y = self.y.saturating_sub(d),
            Key::Down => self.y = self.y.saturating_add(d).min(self.h.saturating_sub(VIEW)),
            _ => {}
        }
        old != (self.x, self.y)
    }

    /// The hint's box and the shown part in it, in the bottom right corner:
    /// the picture at most 30 pixels long, the part at least 3.
    #[must_use]
    pub fn hint(&self) -> (Rect, Rect) {
        let long = self.w.max(self.h).max(1);
        let s = |v: u32| (u64::from(v) * 30 / u64::from(long)) as i16;
        let (bw, bh) = (s(self.w).max(5), s(self.h).max(5));
        let b = Rect::new(128 - 4 - bw, 128 - 4 - bh, bw, bh);
        let part = |at: u32, full: u32, side: i16| {
            let n = s(VIEW.min(full)).clamp(3, side);
            let free = full.saturating_sub(VIEW);
            let at = if free == 0 { 0 } else { (u64::from(at) * (side - n) as u64 / u64::from(free)) as i16 };
            (at, n)
        };
        let ((x, w), (y, h)) = (part(self.x, self.w, bw), part(self.y, self.h, bh));
        (b, Rect::new(b.x + x, b.y + y, w, h))
    }

    /// Where in the picture the screen is: a small map in the corner.
    pub fn draw_hint(&self, g: &mut Gfx<'_>) {
        if self.moves() {
            let (b, p) = self.hint();
            g.fill(b.inset(-2, -2), 0);
            g.stroke(b.inset(-1, -1), 0xAD55);
            g.fill(p, 0xFFFF);
        }
    }
}

// ------------------------------------------------------------ slideshow

/// Place `i` of a shuffled order of `0..n`: every number once, another
/// order for every `seed`, nothing kept. (A four-round Feistel network over
/// the next power of four, walked until it lands below `n`.)
#[must_use]
pub fn shuffled(i: u32, n: u32, seed: u32) -> u32 {
    if n < 2 || i >= n {
        return i;
    }
    let half = (32 - (n - 1).leading_zeros()).div_ceil(2);
    let mask = (1u32 << half) - 1;
    let mut v = i;
    loop {
        let (mut l, mut r) = (v >> half, v & mask);
        for round in 0..4u32 {
            let k = seed.rotate_left(round * 8) ^ round.wrapping_mul(0x9E37_79B9);
            let mut f = (r ^ k).wrapping_mul(0x85EB_CA6B);
            f ^= f >> 15;
            f = f.wrapping_mul(0xC2B2_AE35);
            (l, r) = (r, l ^ ((f >> 13) & mask));
        }
        v = l << half | r;
        if v < n {
            return v;
        }
    }
}

// ------------------------------------------------------------ wallpaper

/// How much of the wallpaper shows in each theme (of 255, in the order of
/// `Theme::ALL`), the rest is the theme's background: so much that text in
/// the theme's text colour keeps 4.5:1 on the worst pixel a picture can
/// have (`text_over_any_wallpaper`). 0: none (high contrast).
const ALPHA: [u8; Theme::ALL.len()] = alphas();

const fn alphas() -> [u8; Theme::ALL.len()] {
    let mut a = [0; Theme::ALL.len()];
    let mut i = 0;
    while i < a.len() {
        a[i] = match Theme::ALL[i] {
            Theme::ContrastDark | Theme::ContrastLight => 0,
            Theme::Amber => 72,
            _ => 100,
        };
        i += 1;
    }
    a
}

/// [`ALPHA`] of `t`.
#[must_use]
pub fn alpha(t: Theme) -> u8 {
    Theme::ALL.iter().position(|&x| x == t).map_or(0, |i| ALPHA[i])
}

/// A pixel of the wallpaper as it is drawn.
#[must_use]
pub fn tint(px: Color, bg: Color, alpha: u8) -> Color {
    blend(bg, px, alpha)
}

/// How much of the wallpaper is to be drawn now; 0: the plain background
/// (none set, no card, a high-contrast theme).
#[must_use]
pub fn wallpaper<S: Services + ?Sized>(svc: &S) -> u8 {
    if svc.setting(id::WALLPAPER) == 0 || svc.card() != CardState::Ready {
        return 0;
    }
    alpha(Theme::from_setting(svc.setting(id::THEME)))
}

/// Ask for the wallpaper in `r`.
pub fn show_wallpaper<S: Services + ?Sized>(svc: &S, g: &mut Gfx<'_>, r: Rect, alpha: u8) -> PicState {
    let bg = g.c(Role::Bg);
    svc.show_picture(g, r, PicReq::of(PicSource::Wallpaper { bg, alpha }, true, 0))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use orpheus_ui::Instant;
    use orpheus_ui::color::to_rgb888;
    use orpheus_ui::theme::Accent;
    use std::vec::Vec;

    fn lum(c: Color) -> f32 {
        let f = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        let [r, g, b] = to_rgb888(c);
        0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (a, b) = (lum(a) + 0.05, lum(b) + 0.05);
        if a > b { a / b } else { b / a }
    }

    /// 05 §2.7 over a picture: text on whatever the wallpaper has there.
    #[test]
    fn text_over_any_wallpaper() {
        for t in Theme::ALL {
            let a = alpha(t);
            assert_eq!(a == 0, t.high_contrast(), "{t:?}");
            let p = t.palette(Accent::Blue);
            let worst = (0..=u16::MAX)
                .step_by(if a == 0 { 65535 } else { 1 })
                .map(|px| contrast(p.get(Role::Text), tint(px, p.get(Role::Bg), a)))
                .fold(f32::MAX, f32::min);
            std::println!("{t:?}: {a}/255, worst {worst:.2}:1");
            assert!(worst >= 4.5, "{t:?}: {worst:.2}:1");
            // Not so little that there is no picture (dark and light).
            assert!(a == 0 || worst < 7.5, "{t:?}: {worst:.2}:1 leaves room");
        }
    }

    #[test]
    fn cells_do_not_touch() {
        for i in 0..CELLS {
            let r = cell(i);
            assert!(r.x >= 0 && r.y >= 0 && r.x + r.w <= GRID.w && r.y + r.h <= GRID.h);
            for j in 0..i {
                let q = cell(j);
                assert!((r.x - q.x).abs() >= THUMB_W + 2 || (r.y - q.y).abs() >= THUMB_H + 2);
            }
        }
    }

    fn key(g: &mut Grid, at: &mut (u32, u32), n: u32, k: Key, p: KeyPhase, roll: bool) -> ListAction {
        let lc = ListCx { now: Instant(0), roll };
        let r = g.handle(&Event::Key(k, p), &mut at.0, &mut at.1, n, lc);
        if n > 0 {
            assert!(at.0 < n && at.1 <= at.0 && at.0 < at.1 + CELLS, "{at:?} of {n}");
            assert_eq!(at.1 % COLS, 0);
        }
        r
    }

    #[test]
    fn keys_walk_the_grid() {
        use KeyPhase::{Down, Repeat};
        let (mut g, mut at) = (Grid::default(), (0, 0));
        let n = 11;
        let mut go = |k, p, roll| {
            key(&mut g, &mut at, n, k, p, roll);
            at
        };
        assert_eq!(go(Key::Next, Down, true), (1, 0));
        assert_eq!(go(Key::Down, Down, true), (4, 0));
        assert_eq!(go(Key::Down, Down, true), (7, 0));
        assert_eq!(go(Key::Down, Down, true), (10, 3));
        assert_eq!(go(Key::Next, Down, false), (10, 3), "the end, no roll-around");
        assert_eq!(go(Key::Next, Repeat, true), (10, 3), "a held key stops");
        assert_eq!(go(Key::Next, Down, true), (0, 0));
        assert_eq!(go(Key::Prev, Down, true), (10, 3));
        assert_eq!(go(Key::Down, Down, true), (1, 0), "down from the last row: the same column");
        assert_eq!(go(Key::Up, Down, true), (10, 3));
        assert_eq!(go(Key::Up, Down, true), (7, 3));
        // From the third column of the last full row down: the last entry.
        assert_eq!(go(Key::Next, Down, true), (8, 3));
        assert_eq!(go(Key::Down, Down, true), (10, 3));
    }

    /// Any key sequence over any listing keeps the focus on an entry of the
    /// page; a held key crosses a large folder.
    #[test]
    fn keys_never_leave_the_listing() {
        let mut x = 7u32;
        for n in [0, 1, 2, 3, 4, 9, 10, 28, 5000] {
            let (mut g, mut at) = (Grid::default(), (0, 0));
            for _ in 0..4000 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let k = [Key::Up, Key::Down, Key::Prev, Key::Next, Key::Ok, Key::Menu][(x >> 8) as usize % 6];
                let p =
                    [KeyPhase::Down, KeyPhase::Repeat, KeyPhase::Up { held: false }][(x >> 16) as usize % 3];
                key(&mut g, &mut at, n, k, p, x >> 30 == 0);
            }
        }
        let (mut g, mut at) = (Grid::default(), (0, 0));
        key(&mut g, &mut at, 5000, Key::Down, KeyPhase::Down, true);
        let mut n = 0;
        while at.0 < 4999 {
            key(&mut g, &mut at, 5000, Key::Down, KeyPhase::Repeat, true);
            n += 1;
        }
        assert!(n < 140, "{n} repeats");
    }

    #[test]
    fn the_shuffled_order_has_everything_once() {
        for n in [1, 2, 3, 5, 9, 64, 100, 5000] {
            for seed in [0, 1, 0xDEAD_BEEF] {
                let mut v: Vec<u32> = (0..n).map(|i| shuffled(i, n, seed)).collect();
                if n >= 64 {
                    let stay = v.iter().enumerate().filter(|&(i, &x)| i as u32 == x).count();
                    assert!(stay < 8, "{n}/{seed}: {stay} in place");
                    assert_ne!(v, (0..n).map(|i| shuffled(i, n, seed + 1)).collect::<Vec<_>>());
                }
                v.sort_unstable();
                assert!(v.into_iter().eq(0..n), "{n}/{seed}");
            }
        }
    }

    #[test]
    fn panning_stays_in_the_picture() {
        let mut p = Pan::middle(4000, 3000);
        assert_eq!((p.x, p.y), (1936, 1436));
        for k in [Key::Next, Key::Down, Key::Prev, Key::Up] {
            let mut n = 0;
            while p.step(k, 64) {
                n += 1;
                assert!(p.x + VIEW <= 4000 && p.y + VIEW <= 3000);
                let (b, q) = p.hint();
                assert!(q.x >= b.x && q.y >= b.y && q.x + q.w <= b.x + b.w && q.y + q.h <= b.y + b.h);
            }
            assert!(n > 10);
        }
        assert_eq!((p.x, p.y), (0, 0));
        // Smaller than the screen, and one that is only wide.
        let mut s = Pan::middle(100, 50);
        assert!(!s.moves() && !s.step(Key::Next, 9) && !s.step(Key::Down, 9));
        let mut w = Pan::middle(65500, 40);
        assert!(w.moves() && w.step(Key::Next, 9) && !w.step(Key::Down, 9));
        let _ = Pan::default().hint();
        let _ = Pan { x: 9, y: 9, w: u32::MAX, h: u32::MAX }.hint();
    }
}
