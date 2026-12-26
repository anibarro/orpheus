//! This project's remote files: text, a line for each button.
//!
//! ```text
//! # Living room
//! name: Living room TV
//! layout: grid 3
//! volume: Louder, Quieter
//! Power = nec 4 8
//! Louder = samsung 7 7
//! Input = nec 0x4E87 0x10
//! Lamp = sony20 26.73 21
//! Heat 21 = raw 38000: 9000 4500 560 1690 560 | 9000 2250 560 96000
//! Old = pronto 0000 006D 0000 0002 0020 0020 0020 0600
//! macro Film = Power, 2 s, Input, 500 ms, Input
//! ```
//!
//! * `name = protocol device[.sub] function`; numbers decimal or `0x`.
//!   Kaseikyo's device is `maker:device[.sub]`.
//! * `raw [carrier] [xN]: marks and spaces in µs [| the repeated part]`; the
//!   carrier is 38000 without one; `xN` sends the repeated part at least N
//!   times. A `\` at a line's end goes on with the next line.
//! * `macro name = step, step`: a step is a button's name or a pause
//!   (`500 ms`, `2 s`).
//! * `layout: list` or `layout: grid 2` to `grid 4`: how it opens.
//! * `volume:` the two buttons the volume keys press, if they have unusual
//!   names.

use crate::carrier::{DEFAULT_HZ, MAX_HZ, MIN_HZ};
use crate::proto::{Code, Protocol};
use crate::remote::{Kind, LoadError, Remote, Span};
use crate::signal::{MAX_DURS, Signal};
use crate::text::{Lines, Out, number, same_name, trim, words};

/// A step of a macro.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// Wait, ms.
    Pause(u32),
    /// Press the button of this name.
    Button(Span),
}

/// Longest pause in a macro, ms.
pub const MAX_PAUSE: u64 = 600_000;

/// Longest time read after `raw`, µs: all a [`Signal`] can hold, so that
/// what [`write_raw`] writes is read back.
const MAX_RAW: u64 = 65_535 * MAX_DURS as u64;

/// Whether a line of `text` is a button of this format.
#[must_use]
pub fn found(text: &[u8]) -> bool {
    Lines::new(text, 0).any(|(at, l)| {
        !l.trim_ascii_start().starts_with(b"#")
            && l.iter()
                .position(|&c| c == b'=')
                .is_some_and(|eq| l.starts_with(MACRO) || kind(text, at + eq + 1, at + l.len()).is_some())
    })
}

const MACRO: &[u8] = b"macro ";

/// Read a file.
pub fn parse(text: &[u8], r: &mut Remote, scratch: &mut Signal) {
    let mut volume = Span::NONE;
    let mut lines = Lines::new(text, 0);
    while let Some((at, line)) = lines.next() {
        if trim(line).is_empty() || line.starts_with(b"#") {
            continue;
        }
        let mut end = at + line.len();
        let mut last = line;
        while trim(last).ends_with(b"\\")
            && let Some((a, l)) = lines.next()
        {
            end = a + l.len();
            last = l;
        }
        if let Some(eq) = line.iter().position(|&c| c == b'=') {
            let (name, k) = if line.starts_with(MACRO) {
                (at + MACRO.len(), Some(Kind::Macro(Span::trimmed(text, at + eq + 1, end))))
            } else {
                (at, kind(text, at + eq + 1, end))
            };
            match k {
                Some(k) => r.add(text, Span::trimmed(text, name.min(at + eq), at + eq), k, scratch),
                None => r.skip(),
            }
        } else if let Some(c) = line.iter().position(|&c| c == b':') {
            let value = Span::trimmed(text, at + c + 1, at + line.len());
            let v = value.of(text);
            match trim(&line[..c]) {
                b"name" => r.name = value,
                b"layout" => {
                    let mut w = words(v);
                    r.columns = match (w.next(), w.next().and_then(number)) {
                        (Some(b"grid"), Some(n @ 2..=4)) => n as u8,
                        (Some(b"grid"), None) => 3,
                        _ => 1,
                    };
                }
                b"volume" => volume = value,
                _ => r.skip(),
            }
        } else {
            r.skip();
        }
    }
    // A macro may only press buttons there are (and no macro).
    let is_code = |r: &Remote, n: Span| {
        r.find(text, n.of(text))
            .and_then(|i| r.buttons().get(usize::from(i)))
            .is_some_and(|b| !matches!(b.kind, Kind::Macro(_)))
    };
    r.retain(|r, b| match b.kind {
        Kind::Macro(s) => {
            let mut presses = false;
            steps(text, s).all(|step| match step {
                Step::Pause(_) => true,
                Step::Button(n) => {
                    presses = true;
                    is_code(r, n)
                }
            }) && presses
        }
        _ => true,
    });
    let mut names = volume.of(text).split(|&c| c == b',').map(trim);
    if let (Some(up), Some(down)) = (names.next(), names.next()) {
        r.volume = r.find(text, up).zip(r.find(text, down)).map(|(u, d)| [u, d]);
    }
}

/// What stands after a button's `=`.
fn kind(text: &[u8], at: usize, end: usize) -> Option<Kind> {
    let all = Span::trimmed(text, at, end);
    let s = all.of(text);
    let n = s.iter().position(u8::is_ascii_whitespace)?;
    let (first, rest) = s.split_at(n);
    let rest_span = Span::trimmed(text, all.start() + n, all.start() + s.len());
    if same_name(first, b"raw") {
        return Some(Kind::Raw(rest_span));
    }
    if same_name(first, b"pronto") {
        return Some(Kind::Pronto(rest_span));
    }
    let proto = Protocol::from_name(first)?;
    let mut w = words(rest);
    let (dev, f) = (w.next()?, w.next()?);
    if w.next().is_some() {
        return None;
    }
    let (maker, dev) = match dev.iter().position(|&c| c == b':') {
        Some(i) if proto == Protocol::Kaseikyo => (u16::try_from(number(&dev[..i])?).ok()?, &dev[i + 1..]),
        _ => (0, dev),
    };
    let (dev, sub) = match dev.iter().position(|&c| c == b'.') {
        Some(i) => (&dev[..i], Some(u8::try_from(number(&dev[i + 1..])?).ok()?)),
        None => (dev, None),
    };
    let device = u16::try_from(number(dev)?).ok()?;
    let function = u16::try_from(number(f)?).ok()?;
    Some(Kind::Code(Code { proto, maker, device, sub, function }))
}

/// The times written after `raw`.
///
/// # Errors
/// [`LoadError`].
pub fn encode_raw(s: &[u8], out: &mut Signal) -> Result<(), LoadError> {
    let bad = LoadError::Code;
    let (head, times) = match s.iter().position(|&c| c == b':') {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (&b""[..], s),
    };
    let mut hz = DEFAULT_HZ;
    let mut min = None;
    for w in words(head) {
        match w {
            [b'x', n @ ..] => min = Some(u8::try_from(number(n).ok_or(bad)?).map_err(|_| bad)?),
            _ => hz = u32::try_from(number(w).ok_or(bad)?).map_err(|_| bad)?,
        }
    }
    if !(MIN_HZ..=MAX_HZ).contains(&hz) {
        return Err(bad);
    }
    out.clear(hz);
    let mut split = false;
    let mut on = true;
    for w in words(times) {
        match w {
            b"\\" => {}
            b"|" if !split => {
                out.end_once().map_err(|_| LoadError::TooLong)?;
                split = true;
                on = true;
            }
            _ => {
                let us = number(w).filter(|&us| us <= MAX_RAW).ok_or(bad)?;
                out.push(on, us as u32).map_err(|_| LoadError::TooLong)?;
                on = !on;
            }
        }
    }
    if !split && !on {
        // Ends with a mark, so without the gap a repeat needs: sent once.
        out.end_once().map_err(|_| LoadError::TooLong)?;
    } else if out.once().is_empty() {
        out.min_repeats = 1;
    }
    if let Some(m) = min {
        out.min_repeats = m;
    }
    out.finish().map_err(|_| LoadError::TooLong)?;
    if out.has_mark() { Ok(()) } else { Err(bad) }
}

/// Write `sig` as the text after `raw ` ([`encode_raw`] reads it back).
pub fn write_raw(sig: &Signal, o: &mut Out<'_>) {
    o.num(sig.carrier);
    o.str(" x");
    o.num(u32::from(sig.min_repeats));
    o.str(":");
    for (part, sep) in [(sig.once(), ""), (sig.repeat(), " |")] {
        o.str(sep);
        let mut it = part.iter().map(|&d| u32::from(d)).peekable();
        while let Some(mut us) = it.next() {
            // A split time is written whole: it goes on after a zero.
            while it.peek() == Some(&0) {
                it.next();
                us += it.next().unwrap_or(0);
            }
            o.str(" ");
            o.num(us);
        }
    }
}

/// The steps of a macro.
pub fn steps(text: &[u8], macro_: Span) -> impl Iterator<Item = Step> + '_ {
    let s = macro_.of(text);
    let mut at = 0;
    core::iter::from_fn(move || {
        loop {
            let rest = s.get(at..).filter(|r| !r.is_empty())?;
            let n = rest.iter().position(|&c| c == b',').unwrap_or(rest.len());
            let from = macro_.start() + at;
            let span = Span::trimmed(text, from, from + n);
            at += n + 1;
            if !span.is_empty() {
                return Some(pause(span.of(text)).map_or(Step::Button(span), Step::Pause));
            }
        }
    })
}

/// "500 ms", "2 s" in ms.
fn pause(w: &[u8]) -> Option<u32> {
    let (n, unit) = match (w.strip_suffix(b"ms"), w.strip_suffix(b"s")) {
        (Some(n), _) => (n, 1),
        (None, Some(n)) => (n, 1000),
        _ => return None,
    };
    let ms = number(trim(n))?.saturating_mul(unit);
    Some(ms.min(MAX_PAUSE) as u32)
}

/// `name` as it can stand before a `=`: without the signs that mean
/// something there.
pub fn write_name(name: &[u8], o: &mut Out<'_>) {
    let name = trim(name);
    for (i, &c) in name.iter().enumerate() {
        o.bytes(&[match c {
            b'=' => b'-',
            b'#' if i == 0 => b'-',
            b'm' if i == 0 && name.starts_with(MACRO) => b'M',
            c => c,
        }]);
    }
}

/// Whether `text` has the line `line` already.
#[must_use]
pub fn has_line(text: &[u8], line: &[u8]) -> bool {
    Lines::new(text, 0).any(|(_, l)| trim(l) == trim(line))
}
