//! USB sound card (06 §2.7, 05 §6.5, UAC-4): the player as a computer's
//! headphones and microphone.
//!
//! ```text
//! In use              2.0
//! Output   48 kHz · 24 bit
//! L ███████████▌      −12
//! R █████████▌         dB
//! Microphone 48 kHz · 16 bit
//!   ████▌             0 dB
//! Headphones + WH-1000XM4
//! ```
//!
//! OK plays and pauses on the computer, Prev/Next change its track and the
//! volume keys its volume (these with the screen off too); it then sets
//! the card's. Up/Down change the player's own volume, for a computer
//! that does not take the keys. Back takes the card away (asking first while
//! the computer uses it). The first time, a notice about the headphone
//! jack comes before the card is offered (07 §7).

use orpheus_ui::event::{BtState, Event, Key, KeyPhase, UiEvent};
use orpheus_ui::font::FontId;
use orpheus_ui::geom::Rect;
use orpheus_ui::gfx::{Align, Gfx};
use orpheus_ui::menu::MenuBuilder;
use orpheus_ui::nav::{Arg, Cx, Dirty, Nav, Resume, Screen, StripUse, Wants};
use orpheus_ui::text::StrBuf;
use orpheus_ui::theme::Role;
use orpheus_ui::widgets::dialog::DialogSpec;

use crate::icons;
use crate::services::{Services, UsbMode};
use crate::soundcard::{
    Format, GAIN_LABELS, GAINS, Info, MediaKey, Meter, Options, Phase, Request, Source, id, options, push_db,
    set_gain,
};
use crate::strings::{Lang, Str};

const M_MUTE_OUT: u16 = 1;
const M_MUTE_IN: u16 = 2;
const M_SOURCE: u16 = 3;
const M_CHANNELS: u16 = 4;
const M_MONITOR: u16 = 5;
const M_VERSION: u16 = 6;
const M_MUTE_PC: u16 = 7;
const M_GAIN: u16 = 8;
const M_SOURCE_0: u16 = 0x10;
const M_CHANNELS_0: u16 = 0x20;
const M_VERSION_0: u16 = 0x30;
const M_GAIN_0: u16 = 0x40;

const DLG_STOP: u16 = 0x1400;

/// The meters' floor, dBFS.
const FLOOR: i32 = -60;

fn source_label(s: Source) -> Str {
    match s {
        Source::Microphone => Str::Microphone,
        Source::Radio => Str::FmRadio,
        Source::Loopback => Str::CardLoopback,
        Source::Off => Str::CardNoInput,
    }
}

fn phase_label(p: Phase) -> Str {
    match p {
        Phase::Off | Phase::Waiting => Str::CardWaiting,
        Phase::Ready => Str::CardReady,
        Phase::Active => Str::CardActive,
        Phase::Asleep => Str::CardAsleep,
        Phase::Failed => Str::CardFailed,
    }
}

/// "48 kHz · 24 bit".
fn push_format<const N: usize>(f: Format, out: &mut StrBuf<N>) {
    out.push_u32(f.rate / 1000);
    if f.rate % 1000 != 0 {
        out.push('.');
        out.push_u32(f.rate % 1000 / 100);
    }
    out.push_str(" kHz · ");
    out.push_u32(u32::from(f.bits));
    out.push_str(" bit");
}

/// The same as the screen has room for: "24/44.1".
fn push_short<const N: usize>(f: Format, out: &mut StrBuf<N>) {
    out.push_u32(u32::from(f.bits));
    out.push('/');
    out.push_u32(f.rate / 1000);
    if f.rate % 1000 != 0 {
        out.push('.');
        out.push_u32(f.rate % 1000 / 100);
    }
}

/// The text lines (redrawn when they change).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lines {
    phase: Phase,
    play: Option<Format>,
    capture: Option<Format>,
    options: Options,
    bt: BtState,
    gaps: u32,
    lang: &'static str,
}

/// One direction's meter and level.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Row {
    meter: Meter,
    volume: i16,
    mute: bool,
    stereo: bool,
}

#[derive(Default)]
pub struct SoundCardScreen {
    lang: Lang,
    /// The notice is up; the card is not offered yet.
    notice: bool,
    notice_drawn: bool,
    lines: Option<Lines>,
    /// As drawn (`Some(None)`: no input, no row).
    rows: [Option<Option<Row>>; 2],
}

impl SoundCardScreen {
    fn invalidate(&mut self) {
        self.notice_drawn = false;
        self.lines = None;
        self.rows = [None; 2];
    }

    fn start<S: Services + ?Sized>(cx: &mut Cx<'_, S>) {
        if !cx.svc.sound_card().phase.is_on() {
            cx.svc.select_usb(UsbMode::Audio);
            cx.svc.sound_card_request(Request::Start);
        }
    }

    fn stop<S: Services + ?Sized>(cx: &mut Cx<'_, S>) -> Nav {
        cx.svc.sound_card_request(Request::Stop);
        cx.svc.select_usb(UsbMode::ChargeOnly);
        Nav::Pop
    }

    fn draw_notice(&self, g: &mut Gfx<'_>) {
        let (w, h) = g.size();
        g.clear(Role::Bg);
        let l = self.lang;
        let warn = g.c(Role::Warning);
        let text = g.c(Role::Text);
        let dim = g.c(Role::TextDim);
        let title = l.get(Str::CardNoticeTitle);
        g.icon2(2, 0, &icons::WARNING, warn);
        g.text_in(28, 16, w - 30, title, FontId::UiBold, text, Align::Left);
        let body = l.get(Str::CardNoticeText);
        let pitch = g.line_pitch(body, FontId::Ui);
        let mut y = 26 + pitch - 3;
        g.wrap(body, FontId::Ui, w - 8, |g, line| {
            if y <= h - 2 {
                g.text_in(4, y, w - 8, line, FontId::Ui, dim, Align::Left);
            }
            y += pitch;
        });
    }

    fn draw_lines(&self, name: &str, g: &mut Gfx<'_>, li: &Lines) {
        let (w, _) = g.size();
        let l = self.lang;
        let text = g.c(Role::Text);
        let dim = g.c(Role::TextDim);
        let acc = g.c(Role::Accent);
        let warn = g.c(Role::Warning);
        for (y, h) in [(0, 29), (47, 15), (76, 20)] {
            g.fill_role(Rect::new(0, y, w, h), Role::Bg);
        }
        let on = li.phase == Phase::Active;
        let c = match li.phase {
            Phase::Active => acc,
            Phase::Failed => warn,
            _ => text,
        };
        g.text_in(4, 12, w - 32, l.get(phase_label(li.phase)), FontId::UiBold, c, Align::Left);
        let v = if li.options.version == orpheus_usb::uac::Version::Uac2 { "2.0" } else { "1.0" };
        g.text_in(w - 26, 12, 22, v, FontId::Ui, dim, Align::Right);
        for (y, label, f) in
            [(26, l.get(Str::Output), li.play), (59, l.get(source_label(li.options.source)), li.capture)]
        {
            let mut b = StrBuf::<24>::new();
            match f {
                Some(f) => push_short(f, &mut b),
                None => {
                    b.push('—');
                }
            }
            let fw = g.measure(b.as_str(), FontId::Ui);
            g.text_in(w - 4 - fw, y, fw, b.as_str(), FontId::Ui, dim, Align::Right);
            g.text_in(4, y, w - 12 - fw, label, FontId::Ui, text, Align::Left);
        }
        // The route, or how often the sound broke.
        let mut b = StrBuf::<64>::new();
        let c = if li.gaps > 0 {
            b.push_u32(li.gaps);
            b.push(' ');
            b.push_str(l.get(Str::CardGaps));
            warn
        } else {
            b.push_str(l.get(Str::Headphones));
            if matches!(li.bt, BtState::Connected | BtState::Streaming) {
                b.push_str(" + ");
                b.push_str_or_ellipsis(if name.is_empty() { l.get(Str::AppBluetooth) } else { name });
            }
            dim
        };
        g.text_in(4, 91, w - 8, b.as_str(), FontId::Ui, c, Align::Left);
    }

    fn draw_row(&self, g: &mut Gfx<'_>, y: i16, h: i16, r: &Row, plus: bool) {
        let (w, _) = g.size();
        g.fill_role(Rect::new(0, y, w, h), Role::Bg);
        let dim = g.c(Role::TextDim);
        let text = g.c(Role::Text);
        let warn = g.c(Role::Warning);
        let bar_c = if r.mute {
            dim
        } else if r.meter.clip {
            warn
        } else {
            g.c(Role::Accent)
        };
        let track = g.pal.mix(Role::Bg, Role::TextDim, 60);
        let mut b = StrBuf::<16>::new();
        if r.mute {
            b.push_str_or_ellipsis(self.lang.get(Str::RadioMuted));
        } else {
            push_db(r.volume, plus, &mut b);
        }
        let vw = 46;
        let vc = if r.mute { warn } else { dim };
        g.text_in(w - vw - 4, y + h / 2 + 4, vw, b.as_str(), FontId::Ui, vc, Align::Right);
        let rows: &[(&str, usize, i16, i16)] =
            if r.stereo { &[("L", 0, 1, 7), ("R", 1, 10, 7)] } else { &[("", 0, 2, 9)] };
        for &(label, ch, dy, bh) in rows {
            let x0 = if label.is_empty() { 4 } else { 14 };
            if !label.is_empty() {
                g.text(3, y + dy + 8, label, FontId::UiBold, dim);
            }
            let bar = Rect::new(x0, y + dy, w - x0 - vw - 8, bh);
            g.fill_round(bar, 2, track);
            let px = |db: i8| {
                let v = (i32::from(db).clamp(FLOOR, 0) - FLOOR) * i32::from(bar.w) / -FLOOR;
                i16::try_from(v).unwrap_or(0)
            };
            let v = px(r.meter.bar[ch]);
            if v > 0 {
                g.fill_round(Rect::new(bar.x, bar.y, v.max(4), bar.h), 2, bar_c);
            }
            if i32::from(r.meter.hold[ch]) > FLOOR {
                let x = bar.x + px(r.meter.hold[ch]).min(bar.w - 2);
                g.fill(Rect::new(x, bar.y, 2, bar.h), text);
            }
        }
    }

    fn rows(info: &Info, input: bool) -> [Option<Row>; 2] {
        let c = &info.controls;
        [
            Some(Row { meter: info.out, volume: c.play.volume, mute: c.play.mute, stereo: true }),
            // The microphone is one channel, whatever the computer gets.
            input.then_some(Row {
                meter: info.input,
                volume: c.capture.volume,
                mute: c.capture.mute,
                stereo: false,
            }),
        ]
    }

    fn pick<S: Services + ?Sized>(&mut self, cx: &mut Cx<'_, S>, mid: u16, value: u16) -> Nav {
        let on = value != 0;
        let mut set = |k, v: u16| {
            cx.svc.set_setting(k, i16::try_from(v).unwrap_or(0));
            cx.svc.sound_card_request(Request::Apply);
        };
        match mid {
            M_MUTE_OUT => cx.svc.sound_card_request(Request::MuteOutput(on)),
            M_MUTE_PC => cx.svc.sound_card_request(Request::Key(MediaKey::Mute)),
            M_MUTE_IN => cx.svc.sound_card_request(Request::MuteInput(on)),
            M_MONITOR => set(id::MONITOR, u16::from(on)),
            m if (M_SOURCE_0..M_SOURCE_0 + 4).contains(&m) => set(id::SOURCE, m - M_SOURCE_0),
            m if (M_CHANNELS_0..M_CHANNELS_0 + 2).contains(&m) => set(id::CHANNELS, m - M_CHANNELS_0),
            m if (M_VERSION_0..M_VERSION_0 + 2).contains(&m) => set(id::VERSION, m - M_VERSION_0),
            m if (M_GAIN_0..M_GAIN_0 + GAINS.len() as u16).contains(&m) => {
                cx.svc.sound_card_request(Request::Gain(GAINS[usize::from(m - M_GAIN_0)]));
            }
            _ => {}
        }
        Nav::Stay
    }
}

impl<S: Services + ?Sized> Screen<S> for SoundCardScreen {
    fn enter(&mut self, cx: &mut Cx<'_, S>, _arg: Arg) {
        self.lang = cx.svc.lang();
        self.invalidate();
        self.notice = cx.svc.setting(id::NOTICE_READ) == 0;
        if !self.notice {
            Self::start(cx);
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, S>, ev: &Event) -> Nav {
        if self.notice {
            if ev.is_tap(Key::Back) {
                return Nav::Pop;
            }
            if ev.is_tap(Key::Ok) {
                cx.svc.set_setting(id::NOTICE_READ, 1);
                self.notice = false;
                self.invalidate();
                cx.ui.invalidate_all();
                Self::start(cx);
            }
            return Nav::Stay;
        }
        let l = self.lang;
        match *ev {
            Event::Key(Key::Back, KeyPhase::Up { held: false }) => {
                if cx.svc.sound_card().phase != Phase::Active {
                    return Self::stop(cx);
                }
                cx.ui.dialog(DialogSpec::confirm(
                    DLG_STOP,
                    l.get(Str::CardStopQ),
                    l.get(Str::CardStopText),
                    l.get(Str::Cancel),
                    l.get(Str::StopBtn),
                ));
            }
            Event::Ui(UiEvent::Dialog { id: DLG_STOP, button: 1 }) => return Self::stop(cx),
            Event::Ui(UiEvent::Menu { id, value }) => return self.pick(cx, id, value),
            // Something else had the output meanwhile, which ended the card.
            Event::Key(Key::Ok, KeyPhase::Up { held: false }) if !cx.svc.sound_card().phase.is_on() => {
                Self::start(cx);
            }
            Event::Key(k @ (Key::Ok | Key::Prev | Key::Next), KeyPhase::Up { held: false }) => {
                let k = match k {
                    Key::Prev => MediaKey::Previous,
                    Key::Next => MediaKey::Next,
                    _ => MediaKey::PlayPause,
                };
                cx.svc.sound_card_request(Request::Key(k));
            }
            Event::Key(k @ (Key::Up | Key::Down), KeyPhase::Down | KeyPhase::Repeat) => {
                cx.svc.sound_card_request(Request::Volume(if k == Key::Up { 1 } else { -1 }));
            }
            _ => {}
        }
        Nav::Stay
    }

    fn draw(&mut self, cx: &Cx<'_, S>, g: &mut Gfx<'_>, dirty: Dirty) {
        if dirty == Dirty::All {
            g.clear(Role::Bg);
            self.invalidate();
        }
        if self.notice {
            if !self.notice_drawn {
                self.draw_notice(g);
                self.notice_drawn = true;
            }
            return;
        }
        let info = cx.svc.sound_card();
        let li = Lines {
            phase: info.phase,
            play: info.play,
            capture: info.capture,
            options: options(&*cx.svc),
            bt: cx.svc.bt(),
            gaps: info.gaps,
            lang: self.lang.code(),
        };
        if self.lines != Some(li) {
            self.draw_lines(cx.svc.bt_device(), g, &li);
            self.lines = Some(li);
        }
        for (i, r) in Self::rows(&info, li.options.source != Source::Off).into_iter().enumerate() {
            if self.rows[i] != Some(r) {
                let (y, h) = if i == 0 { (29, 18) } else { (62, 14) };
                match &r {
                    Some(r) => self.draw_row(g, y, h, r, i == 1),
                    None => {
                        let (w, _) = g.size();
                        g.fill_role(Rect::new(0, y, w, h), Role::Bg);
                    }
                }
                self.rows[i] = Some(r);
            }
        }
    }

    fn menu(&self, cx: &Cx<'_, S>, out: &mut MenuBuilder) {
        if self.notice {
            return;
        }
        let l = self.lang;
        let svc = &*cx.svc;
        let cur = |k| usize::try_from(svc.setting(k)).unwrap_or(0);
        let c = svc.sound_card().controls;
        match out.parent() {
            None => {
                out.action(M_MUTE_PC, l.get(Str::CardMutePc));
                out.toggle(M_MUTE_OUT, l.get(Str::CardMuteOut), c.play.mute);
                let input = cur(id::SOURCE) != 3;
                if input {
                    out.toggle(M_MUTE_IN, l.get(Str::CardMuteIn), c.capture.mute);
                    out.sub(M_GAIN, l.get(Str::InputGain));
                }
                out.sub(M_SOURCE, l.get(Str::RecSource));
                if cur(id::SOURCE) == 0 {
                    out.toggle(M_MONITOR, l.get(Str::Monitor), cur(id::MONITOR) != 0);
                }
                if input {
                    out.sub(M_CHANNELS, l.get(Str::Channels));
                }
                out.sub(M_VERSION, l.get(Str::CardVersion));
            }
            Some(M_SOURCE) => {
                out.title(l.get(Str::RecSource));
                for (n, s) in
                    [Source::Microphone, Source::Radio, Source::Loopback, Source::Off].into_iter().enumerate()
                {
                    out.radio(M_SOURCE_0 + n as u16, l.get(source_label(s)), cur(id::SOURCE) == n);
                }
            }
            Some(M_GAIN) => {
                out.title(l.get(Str::InputGain));
                for (n, db) in GAINS.into_iter().enumerate() {
                    let mut v = c;
                    set_gain(&mut v, db);
                    out.radio(M_GAIN_0 + n as u16, GAIN_LABELS[n], c.capture.volume == v.capture.volume);
                }
            }
            Some(M_CHANNELS) => {
                out.title(l.get(Str::Channels));
                for (n, s) in [Str::Mono, Str::Stereo].into_iter().enumerate() {
                    out.radio(M_CHANNELS_0 + n as u16, l.get(s), cur(id::CHANNELS) == n);
                }
            }
            Some(M_VERSION) => {
                out.title(l.get(Str::CardVersion));
                for (n, s) in ["2.0", "1.0"].into_iter().enumerate() {
                    out.radio(M_VERSION_0 + n as u16, s, cur(id::VERSION) == n);
                }
            }
            Some(_) => {}
        }
    }

    fn wants(&self) -> Wants {
        let hint = if self.notice { Str::CardNoticeHint } else { Str::CardHint };
        Wants {
            ticks: !self.notice,
            title: Some(self.lang.get(Str::UsbAudio)),
            strip: StripUse::Hint(self.lang.get(hint)),
            is_player: true,
            ..Wants::default()
        }
    }

    fn save(&self) -> Resume {
        Resume::default()
    }

    fn restore(&mut self, cx: &mut Cx<'_, S>, _r: &Resume) {
        self.lang = cx.svc.lang();
        self.notice = cx.svc.setting(id::NOTICE_READ) == 0;
        self.invalidate();
    }

    #[cfg(feature = "screen-reader")]
    fn describe(&self, cx: &Cx<'_, S>, d: &mut orpheus_ui::a11y::Desc) {
        let l = self.lang;
        d.title(l.get(Str::UsbAudio));
        if self.notice {
            d.say(l.get(Str::CardNoticeTitle));
            d.say(l.get(Str::CardNoticeText));
            return;
        }
        let info = cx.svc.sound_card();
        let c = &info.controls;
        // The output's volume: said when Up or Down changes it. The phase is
        // a part of the value, which is not said when it changes by itself:
        // a program may open and close its streams all day.
        let mut b = StrBuf::<64>::new();
        b.push_str(l.get(Str::Output));
        b.push(' ');
        if c.play.mute {
            b.push_str(l.get(Str::RadioMuted));
        } else {
            push_db(c.play.volume, false, &mut b);
        }
        b.push_str(", ");
        b.push_str(l.get(phase_label(info.phase)));
        d.focus(orpheus_ui::a11y::Role::Text, l.get(Str::UsbAudio)).value(b.as_str());
        for (label, f) in
            [(l.get(Str::Output), info.play), (l.get(source_label(options(&*cx.svc).source)), info.capture)]
        {
            d.say(label);
            if let Some(f) = f {
                b.clear();
                push_format(f, &mut b);
                d.say(b.as_str());
            }
        }
        if options(&*cx.svc).source != Source::Off {
            if c.capture.mute {
                d.say(l.get(Str::RadioMuted));
            } else {
                b.clear();
                push_db(c.capture.volume, true, &mut b);
                d.say(b.as_str());
            }
        }
        if info.gaps > 0 {
            d.say_u32(l.get(Str::CardGaps), info.gaps);
        }
    }
}
