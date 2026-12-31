//! Settings › System › Diagnostics, the parts one looks at (05 §7.11,
//! GAPS-1): the keys, the panel, the two sides of the headphones, the motion
//! sensor. The numbers and the card's speed are on the Diagnostics page.
//!
//! Every key is the screen's in the key check, so there a held Back leaves
//! (the shell goes Home); in the others Back does.

use orpheus_ui::color::rgb;
use orpheus_ui::event::{Event, Key, KeyPhase, Source};
use orpheus_ui::font::FontId;
use orpheus_ui::geom::Rect;
use orpheus_ui::gfx::{Align, Gfx};
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Screen, StripUse, Wants};
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::Role;

use crate::services::{PlayerCmd, RadioRequest, Services};
use crate::strings::{Lang, Str};

/// The screen's argument.
pub const KEYS: u8 = 1;
pub const DISPLAY: u8 = 2;
pub const SOUND: u8 = 3;
pub const MOTION: u8 = 4;

/// The key names as they are placed on the screen.
const NAMES: [(Key, &str); 9] = [
    (Key::Back, "Back"),
    (Key::VolUp, "Vol+"),
    (Key::Menu, "Menu"),
    (Key::Prev, "Prev"),
    (Key::Ok, "OK"),
    (Key::Next, "Next"),
    (Key::Up, "Up"),
    (Key::VolDown, "Vol-"),
    (Key::Down, "Down"),
];

/// Pictures of the display check.
const PICTURES: u8 = 8;

#[derive(Default)]
pub struct CheckScreen {
    lang: Lang,
    kind: u8,
    /// Keys that are down, and those that were (bits of [`NAMES`]).
    down: u16,
    seen: u16,
    /// Display: the picture. Sound: 0 left, 1 both, 2 right.
    at: u8,
    sounds: bool,
    /// What the ladders or the sensor said when it was drawn.
    raw: [i16; 3],
}

impl CheckScreen {
    fn read<S: Services + ?Sized>(&self, svc: &S) -> [i16; 3] {
        match self.kind {
            KEYS => {
                let [a, b] = svc.key_ladders();
                [a, b, 0].map(|v| i16::try_from(v).unwrap_or(i16::MAX))
            }
            MOTION => svc.motion().unwrap_or([i16::MIN; 3]),
            _ => [0; 3],
        }
    }

    fn tone<S: Services + ?Sized>(&mut self, svc: &mut S, on: bool) {
        self.sounds = on;
        svc.test_tone(if on { [1, 3, 2].get(usize::from(self.at)).copied().unwrap_or(3) } else { 0 });
    }

    fn draw_keys(&self, g: &mut Gfx<'_>) {
        for (i, (_, name)) in (0i16..).zip(NAMES) {
            let r = Rect::new(4 + i % 3 * 41, 4 + i / 3 * 25, 38, 22);
            let bit = 1 << i;
            let (bg, fg) = if self.down & bit != 0 {
                (g.c(Role::Accent), g.c(Role::OnAccent))
            } else if self.seen & bit != 0 {
                (g.pal.mix(Role::Bg, Role::TextDim, 70), g.c(Role::Text))
            } else {
                (g.c(Role::Bg), g.c(Role::TextDim))
            };
            g.fill(r, bg);
            g.stroke(r, g.c(Role::TextDim));
            g.text_in(r.x + 1, r.y + 15, r.w - 2, name, FontId::Ui, fg, Align::Center);
        }
        let mut t = StrBuf::<24>::new();
        t.push_i32(self.raw[0].into());
        t.push_str("  ·  ");
        t.push_i32(self.raw[1].into());
        let (w, _) = g.size();
        g.text_in(4, 93, w - 8, t.as_str(), FontId::Ui, g.c(Role::Text), Align::Center);
    }

    fn draw_picture(&self, g: &mut Gfx<'_>) {
        let (w, h) = g.size();
        let all = g.bounds();
        match self.at {
            // Eight bars, bright and dark.
            0 => {
                for i in 0..8i16 {
                    let on = |bit: i16, v: u8| if (7 - i) & bit != 0 { v } else { 0 };
                    let x = w * i / 8;
                    for (y, v) in [(0, 255), (h / 2, 128)] {
                        let c = rgb(on(2, v), on(4, v), on(1, v));
                        g.fill(Rect::new(x, y, w / 8, h - h / 2), c);
                    }
                }
            }
            // Ramps of red, green, blue and grey.
            1 => {
                for x in 0..w {
                    let v = u8::try_from(x * 2 + x / 64).unwrap_or(255);
                    for (i, c) in (0..).zip([rgb(v, 0, 0), rgb(0, v, 0), rgb(0, 0, v), rgb(v, v, v)]) {
                        g.vline(x, h / 4 * i, h / 4, c);
                    }
                }
            }
            // Every second pixel, with a frame at the edge.
            2 => {
                g.fill(all, 0);
                for y in 0..h {
                    for x in (y % 2..w).step_by(2) {
                        g.pixel(x, y, 0xFFFF);
                    }
                }
                g.stroke(all, rgb(255, 0, 0));
            }
            i => {
                let c = [0xFFFF, 0, rgb(255, 0, 0), rgb(0, 255, 0), rgb(0, 0, 255)];
                g.fill(all, c.get(usize::from(i) - 3).copied().unwrap_or(0));
            }
        }
    }

    fn draw_sound(&self, g: &mut Gfx<'_>) {
        let (w, _) = g.size();
        let l = self.lang;
        for (i, s) in (0u8..).zip([Str::CheckLeft, Str::CheckBoth, Str::CheckRight]) {
            let y = 14 + i16::from(i) * 24;
            let on = self.at == i;
            let r = Rect::new(8, y, w - 16, 20);
            if on {
                g.fill(
                    r,
                    if self.sounds { g.c(Role::Accent) } else { g.pal.mix(Role::Bg, Role::TextDim, 70) },
                );
            }
            let c = g.c(match (on, self.sounds) {
                (true, true) => Role::OnAccent,
                (true, false) => Role::Text,
                _ => Role::TextDim,
            });
            g.text_in(r.x + 2, y + 14, r.w - 4, l.get(s), FontId::UiBold, c, Align::Center);
        }
    }

    fn draw_motion(&self, g: &mut Gfx<'_>) {
        let (w, _) = g.size();
        if self.raw[0] == i16::MIN {
            let c = g.c(Role::TextDim);
            g.text_in(4, 46, w - 8, self.lang.get(Str::NoSensor), FontId::UiBold, c, Align::Center);
            return;
        }
        let mid = w / 2 + 8;
        let rule = g.pal.mix(Role::Bg, Role::TextDim, 70);
        for (i, (name, v)) in (0i16..).zip(["X", "Y", "Z"].into_iter().zip(self.raw)) {
            let y = 14 + i * 28;
            let mut t = StrBuf::<12>::new();
            t.push_i32(v.into());
            g.text(4, y + 10, name, FontId::UiBold, g.c(Role::TextDim));
            g.text(16, y + 10, t.as_str(), FontId::Ui, g.c(Role::Text));
            // Two g to each side (1,024 a g, `orpheus_steps`).
            let half = w - 4 - mid;
            let len =
                i16::try_from((i32::from(v) * i32::from(half) / 2048).clamp(-i32::from(half), half.into()))
                    .unwrap_or(0);
            g.hline(mid - half, y + 16, half * 2, rule);
            g.vline(mid, y + 13, 7, rule);
            g.fill(Rect::new(mid + len.min(0), y + 14, len.abs().max(1), 5), g.c(Role::Accent));
        }
    }
}

impl<S: Services + ?Sized> Screen<S> for CheckScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, arg: Arg) {
        *self = CheckScreen {
            lang: cx.svc.lang(),
            kind: u8::try_from(arg.0).unwrap_or(KEYS),
            ..CheckScreen::default()
        };
        self.raw = self.read(cx.svc);
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        match *ev {
            Event::Key(k, phase) if self.kind == KEYS => {
                if let Some(i) = NAMES.iter().position(|(n, _)| *n == k) {
                    match phase {
                        KeyPhase::Down => {
                            self.down |= 1 << i;
                            self.seen |= 1 << i;
                        }
                        KeyPhase::Up { .. } => self.down &= !(1 << i),
                        _ => return Nav::Stay,
                    }
                    cx.ui.redraw();
                }
            }
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => return Nav::Pop,
            Event::Key(k @ (Key::Next | Key::Down | Key::Prev | Key::Up | Key::Ok), KeyPhase::Down) => {
                let n = if self.kind == DISPLAY { PICTURES } else { 3 };
                let ahead = matches!(k, Key::Next | Key::Down);
                match (self.kind, k) {
                    (SOUND, Key::Ok) => {
                        // Music or the radio would hide it.
                        if !self.sounds {
                            if cx.svc.player().source == Source::Playing {
                                cx.svc.command(PlayerCmd::PlayPause);
                            }
                            if cx.svc.radio().phase.is_on() {
                                cx.svc.radio_request(RadioRequest::Stop);
                            }
                        }
                        self.tone(cx.svc, !self.sounds);
                    }
                    (DISPLAY, Key::Ok) => self.at = (self.at + 1) % n,
                    (DISPLAY | SOUND, _) => {
                        self.at = (self.at + if ahead { 1 } else { n - 1 }) % n;
                        if self.sounds {
                            self.tone(cx.svc, true);
                        }
                    }
                    _ => return Nav::Stay,
                }
                cx.ui.redraw();
            }
            Event::Tick(_) => {
                if self.sounds {
                    self.tone(cx.svc, true);
                }
                let raw = self.read(cx.svc);
                if raw != self.raw {
                    self.raw = raw;
                    cx.ui.redraw();
                }
            }
            _ => {}
        }
        Nav::Stay
    }

    fn draw(&mut self, _cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        if dirty == Dirty::Changed {
            return;
        }
        if self.kind == DISPLAY {
            self.draw_picture(g);
            return;
        }
        g.clear(Role::Bg);
        match self.kind {
            KEYS => self.draw_keys(g),
            SOUND => self.draw_sound(g),
            _ => self.draw_motion(g),
        }
    }

    fn wants(&self) -> Wants {
        let l = self.lang;
        let (title, strip) = match self.kind {
            KEYS => (Str::CheckKeys, StripUse::Hint(l.get(Str::CheckHoldBack))),
            SOUND => (Str::GSound, StripUse::Hint(l.get(Str::CheckOkTone))),
            _ => (Str::CheckMotion, StripUse::Auto),
        };
        Wants {
            ticks: self.sounds || matches!(self.kind, KEYS | MOTION),
            full_screen: self.kind == DISPLAY,
            strip,
            title: Some(l.get(title)),
            menu_key: self.kind == KEYS,
            volume_keys: self.kind == KEYS,
            ..Wants::default()
        }
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, _cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let l = self.lang;
        match self.kind {
            KEYS => {
                d.title(l.get(Str::CheckKeys));
                for (i, (_, name)) in NAMES.iter().enumerate() {
                    if self.down & 1 << i != 0 {
                        d.say(name);
                    }
                }
            }
            DISPLAY => {
                d.title(l.get(Str::GDisplay));
            }
            SOUND => {
                d.title(l.get(Str::GSound));
                let s = [Str::CheckLeft, Str::CheckBoth, Str::CheckRight];
                d.say(l.get(s.get(usize::from(self.at)).copied().unwrap_or(Str::CheckBoth)));
            }
            _ => {
                d.title(l.get(Str::CheckMotion));
            }
        }
    }
}
