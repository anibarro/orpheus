//! Transient overlays that never take focus: `Toast` (05 §5.2, 2 s over the
//! strip) and `VolumeOverlay` (1.2 s, over anything).

use crate::event::Instant;
use crate::font::FontId;
use crate::geom::Rect;
use crate::gfx::{Align, Gfx, SCREEN_H, SCREEN_W, STRIP};
use crate::icons;
use crate::text::StrBuf;
use crate::theme::Role;

pub const TOAST_MS: u64 = 2000;
pub const VOLUME_MS: u64 = 1200;

/// A message over the strip: one line, or two when it is too long for one
/// (the second reaches into the content).
#[derive(Clone, Copy, Debug)]
pub struct Toast {
    pub text: StrBuf<48>,
    pub until: Instant,
    /// Two lines; known once it is drawn.
    pub two: bool,
}

/// What a second line adds to the toast's height (the glyphs of Chinese,
/// Japanese and Korean are 13 pixels high).
const TOAST_LINE: i16 = 16;
/// Width of its text.
const TOAST_TEXT: i16 = SCREEN_W - 4 - 14;

impl Toast {
    #[must_use]
    pub fn new(text: StrBuf<48>, now: Instant) -> Toast {
        Toast { text, until: now.add_ms(TOAST_MS), two: false }
    }

    /// Area the toast covers (panel coordinates).
    #[must_use]
    pub const fn rect(&self) -> Rect {
        let up = if self.two { TOAST_LINE } else { 0 };
        Rect::new(2, STRIP.y + 1 - up, SCREEN_W - 4, 16 + up)
    }

    /// The first line as it breaks, and the rest.
    fn lines(&self, g: &mut Gfx<'_>) -> (&str, &str) {
        let s = self.text.as_str().trim_start();
        let mut first = 0;
        g.wrap(s, FontId::Ui, TOAST_TEXT, |_, line| {
            if first == 0 {
                first = line.len();
            }
        });
        let (a, z) = s.split_at(first);
        (a, z.trim_start())
    }

    /// All of the text is shown.
    #[must_use]
    pub fn fits(&self, g: &mut Gfx<'_>) -> bool {
        let z = self.lines(g).1;
        g.measure(z, FontId::Ui) <= TOAST_TEXT
    }

    /// Draw (panel coordinates): an inverted pill so it reads as transient.
    pub fn draw(&mut self, g: &mut Gfx<'_>) {
        self.two = g.measure(self.text.as_str(), FontId::Ui) > TOAST_TEXT;
        let r = self.rect();
        let bg = g.c(Role::Bg);
        g.fill(Rect::new(r.x - 2, r.y - 1, r.w + 4, r.h + 2), bg);
        let pill = g.c(Role::Text);
        g.fill_round(r, 8, pill);
        if !self.two {
            g.text_in(r.x + 7, r.y + 12, TOAST_TEXT, self.text.as_str(), FontId::Ui, bg, Align::Center);
            return;
        }
        // The second line is cut if it must be.
        let (a, z) = self.lines(g);
        g.text_in(r.x + 7, r.y + 13, TOAST_TEXT, a, FontId::Ui, bg, Align::Center);
        g.text_in(r.x + 7, r.y + 28, TOAST_TEXT, z, FontId::Ui, bg, Align::Center);
    }
}

/// Large volume number and bar.
#[derive(Clone, Copy, Debug)]
pub struct VolumeOverlay {
    pub level: u8,
    pub max: u8,
    pub until: Instant,
}

impl VolumeOverlay {
    #[must_use]
    pub const fn rect() -> Rect {
        Rect::new((SCREEN_W - 80) / 2, (SCREEN_H - 62) / 2 + 4, 80, 62)
    }

    pub fn draw(&self, g: &mut Gfx<'_>) {
        let r = VolumeOverlay::rect();
        let surf = g.c(Role::Surface);
        // Drawn again over itself at each volume step and over whatever the
        // screen drew under it: blended corners grew darker with each
        // drawing (F-UI-1).
        g.fill_round_whole(r, 10, surf);
        let mut b = StrBuf::<4>::new();
        b.push_u32(u32::from(self.level));
        let text = g.c(Role::Text);
        let dim = g.c(Role::TextDim);
        // Speaker and number centred as one group.
        let nw = g.measure(b.as_str(), FontId::Num28);
        let gw = i16::from(icons::SPEAKER.w) + 5 + nw;
        let x = r.x + (r.w - gw) / 2;
        g.icon(x, r.y + 18, &icons::SPEAKER, dim);
        g.text(x + i16::from(icons::SPEAKER.w) + 5, r.y + 38, b.as_str(), FontId::Num28, text);
        let bar = Rect::new(r.x + 10, r.y + 48, r.w - 20, 5);
        let track = g.pal.mix(Role::Surface, Role::TextDim, 80);
        g.fill_round(bar, 2, track);
        let max = i32::from(self.max.max(1));
        let fw = i16::try_from(i32::from(bar.w) * i32::from(self.level.min(self.max)) / max).unwrap_or(0);
        if fw > 0 {
            let acc = if self.level >= self.max { g.c(Role::Warning) } else { g.c(Role::Accent) };
            g.fill_round(Rect::new(bar.x, bar.y, fw.max(5), bar.h), 2, acc);
        }
    }
}
