//! CSV of protocol, device and function: a line for each button. With a
//! first line of column names (`functionname,protocol,device,subdevice,
//! function` or any of them in any order), or without, in that order. A
//! sub-device of −1 or nothing is none. Fields may be in double quotes.

use crate::proto::{Code, Protocol};
use crate::remote::{Kind, Remote, Span};
use crate::signal::Signal;
use crate::text::{Lines, number, same_name, trim};

/// Columns looked at.
const COLUMNS: usize = 12;

/// The fields of the line at `at..end` (without their quotes) and how many
/// there are (at most [`COLUMNS`]).
fn fields(text: &[u8], at: usize, end: usize) -> ([Span; COLUMNS], usize) {
    let mut out = [Span::NONE; COLUMNS];
    let mut n = 0;
    let mut start = at;
    let mut quoted = false;
    for i in at..=end {
        let c = text.get(i).filter(|_| i < end);
        let ends = match c {
            None => true,
            Some(b'"') => {
                quoted = !quoted;
                false
            }
            Some(b',' | b';') => !quoted,
            Some(_) => false,
        };
        if !ends {
            continue;
        }
        let Some(slot) = out.get_mut(n) else { break };
        let s = Span::trimmed(text, start, i);
        let f = s.of(text);
        *slot = if f.len() >= 2 && f.starts_with(b"\"") && f.ends_with(b"\"") {
            Span::trimmed(text, s.start() + 1, s.start() + f.len() - 1)
        } else {
            s
        };
        n += 1;
        start = i + 1;
    }
    (out, n)
}

/// What a column holds, by its heading: name, protocol, device,
/// sub-device, function.
fn column(s: &[u8]) -> Option<usize> {
    const NAMES: [&[&[u8]]; 5] = [
        &[b"functionname", b"name", b"button", b"key"],
        &[b"protocol"],
        &[b"device", b"address"],
        &[b"subdevice", b"sub"],
        &[b"function", b"command", b"obc"],
    ];
    NAMES.iter().position(|names| names.iter().any(|n| same_name(n, s)))
}

/// The columns' places if the line is a heading.
fn heading(text: &[u8], f: &[Span]) -> Option<[Option<usize>; 5]> {
    let mut at = [None; 5];
    for (i, s) in f.iter().enumerate() {
        if let Some(c) = column(s.of(text)) {
            at[c].get_or_insert(i);
        }
    }
    (at[1].is_some() && at[2].is_some() && at[4].is_some()).then_some(at)
}

/// Whether the first line that says something is a heading or a code.
#[must_use]
pub fn found(text: &[u8]) -> bool {
    Lines::new(text, 0).find(|(_, l)| !trim(l).is_empty() && !l.starts_with(b"#")).is_some_and(|(at, l)| {
        let (f, n) = fields(text, at, at + l.len());
        heading(text, &f[..n]).is_some() || (n >= 5 && Protocol::from_name(f[1].of(text)).is_some())
    })
}

/// Read the buttons of a file.
pub fn parse(text: &[u8], r: &mut Remote, scratch: &mut Signal) {
    let mut at = [Some(0), Some(1), Some(2), Some(3), Some(4)];
    let mut first = true;
    for (start, line) in Lines::new(text, 0) {
        if trim(line).is_empty() || line.starts_with(b"#") {
            continue;
        }
        let (f, n) = fields(text, start, start + line.len());
        let f = &f[..n];
        if core::mem::take(&mut first)
            && let Some(h) = heading(text, f)
        {
            at = h;
            continue;
        }
        let span = |c: usize| at[c].and_then(|i| f.get(i)).copied().unwrap_or(Span::NONE);
        match code(|c| span(c).of(text)) {
            Some(c) => r.add(text, span(0), Kind::Code(c), scratch),
            None => r.skip(),
        }
    }
}

/// The code in a line's fields.
fn code<'a>(get: impl Fn(usize) -> &'a [u8]) -> Option<Code> {
    let sub = match get(3) {
        b"" | b"-1" => None,
        s => Some(u8::try_from(number(s)?).ok()?),
    };
    Some(Code::new(
        Protocol::from_name(get(1))?,
        u16::try_from(number(get(2))?).ok()?,
        sub,
        u16::try_from(number(get(4))?).ok()?,
    ))
}
