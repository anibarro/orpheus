//! What was drawn as text, for tests (UI-7): the simulator repaints a screen
//! and asks which texts were cut, ran out of their area, lay over another,
//! or stood on a colour they cannot be read on. Host only.

extern crate std;

use core::cell::RefCell;
use std::string::{String, ToString};
use std::vec::Vec;

use crate::color::Color;
use crate::font::FontId;
use crate::geom::Rect;

/// One text as it was drawn.
#[derive(Clone, Debug)]
pub struct Drawn {
    pub text: String,
    pub font: FontId,
    /// What its glyphs covered, on the panel.
    pub rect: Rect,
    /// What it was allowed to cover.
    pub clip: Rect,
    /// Did not fit its width: it ends in an ellipsis.
    pub cut: bool,
    /// Ran out of the clip rectangle (a marquee does so on purpose).
    pub clipped: bool,
    pub fg: Color,
    /// The colours under its first, middle and last glyph.
    pub under: [Color; 3],
}

std::thread_local! {
    static LOG: RefCell<Option<Vec<Drawn>>> = const { RefCell::new(None) };
}

/// Record from now on (on this thread).
pub fn start() {
    LOG.with(|l| *l.borrow_mut() = Some(Vec::new()));
}

/// Stop, and what was drawn since [`start`].
#[must_use]
pub fn take() -> Vec<Drawn> {
    LOG.with(|l| l.borrow_mut().take().unwrap_or_default())
}

pub(crate) fn on() -> bool {
    LOG.with(|l| l.borrow().is_some())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add(
    s: &str,
    font: FontId,
    rect: Rect,
    clip: Rect,
    cut: bool,
    clipped: bool,
    fg: Color,
    under: [Color; 3],
) {
    LOG.with(|l| {
        if let Some(v) = l.borrow_mut().as_mut() {
            v.push(Drawn { text: s.to_string(), font, rect, clip, cut, clipped, fg, under });
        }
    });
}
