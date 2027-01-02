//! Pronto hex ("Pronto IR Formats", JP1 Remotes wiki): groups of four hex
//! digits. Learned codes (`0000`: divider, pairs sent once, pairs
//! repeated, times in carrier periods) and the predefined RC-5 (`5000`),
//! RC-6 (`6000`) and NEC (`900A`) codes.
//!
//! A file of them holds one code after the other, each after its name: on
//! the same line (`Power: 0000 006D …`, any separator) or on the line
//! above. A code may go over several lines.

use crate::carrier::{MAX_HZ, MIN_HZ};
use crate::proto::{Code, Protocol};
use crate::remote::{Kind, LoadError, Remote, Span};
use crate::signal::Signal;
use crate::text::{Lines, radix, trim, words};

/// Pronto's clock, Hz.
const CLOCK: u64 = 4_145_146;

/// The word `s`, exactly four hex digits.
fn word(s: &[u8]) -> Option<u16> {
    (s.len() == 4).then(|| radix(s, 16))?.map(|v| v as u16)
}

/// The predefined code in `text`, if it is one.
#[must_use]
pub fn predefined(text: &[u8]) -> Option<Code> {
    let mut w = words(text).map(word);
    let format = w.next()??;
    // The divider and the lengths are unused here.
    let _ = (w.next()??, w.next()??, w.next()??);
    let (a, b) = (w.next()??, w.next()??);
    let code = match format {
        0x5000 => Code::new(Protocol::Rc5, a, None, b),
        0x6000 => Code::new(Protocol::Rc6, a, None, b),
        // Each byte as sent, the first in the high half.
        0x900A => {
            let ([d, s], [f, inv]) = (a.to_be_bytes(), b.to_be_bytes());
            if f != !inv {
                return None;
            }
            Code::new(Protocol::Nec, u16::from(d), Some(s), u16::from(f))
        }
        _ => return None,
    };
    code.check().ok().map(|()| code)
}

/// The code in `text` as times; predefined codes with `toggle`.
///
/// # Errors
/// [`LoadError`].
pub fn encode(text: &[u8], toggle: bool, out: &mut Signal) -> Result<(), LoadError> {
    let mut w = words(text).map(|s| word(s).ok_or(LoadError::Code));
    let mut next = || w.next().unwrap_or(Err(LoadError::Code));
    if next()? != 0 {
        return predefined(text).ok_or(LoadError::Code)?.encode(toggle, out).map_err(|_| LoadError::Code);
    }
    let divider = u64::from(next()?);
    if divider == 0 {
        return Err(LoadError::Code);
    }
    let hz = ((CLOCK + divider / 2) / divider) as u32;
    if !(MIN_HZ..=MAX_HZ).contains(&hz) {
        return Err(LoadError::Code);
    }
    out.clear(hz);
    let (once, repeat) = (next()?, next()?);
    if once == 0 {
        out.min_repeats = 1;
    }
    for (pairs, last) in [(once, false), (repeat, true)] {
        for i in 0..2 * u32::from(pairs) {
            let us = (u64::from(next()?) * divider * 1_000_000 + CLOCK / 2) / CLOCK;
            out.push(i % 2 == 0, us as u32).map_err(|_| LoadError::TooLong)?;
        }
        if last { out.finish() } else { out.end_once() }.map_err(|_| LoadError::TooLong)?;
    }
    // Nothing may follow.
    if w.next().is_some() || !out.has_mark() {
        return Err(LoadError::Code);
    }
    Ok(())
}

/// What may stand between a name and its code.
fn separator(c: u8) -> bool {
    c.is_ascii_whitespace() || matches!(c, b':' | b'=' | b',' | b';' | b'"')
}

/// Where the first code in `line` starts: one of the format words
/// followed by another word of four hex digits.
fn code_start(line: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let n = rest.iter().position(|&c| separator(c)).unwrap_or(rest.len());
        let (w, after) = rest.split_at(n);
        if matches!(word(w), Some(0 | 0x5000 | 0x6000 | 0x900A))
            && after.first().is_some_and(u8::is_ascii_whitespace)
            && words(after).next().is_some_and(|x| word(x).is_some())
        {
            return Some(i);
        }
        i += n + 1;
    }
    None
}

/// Whether `text` has a code (to tell the format of a file).
#[must_use]
pub fn found(text: &[u8]) -> bool {
    Lines::new(text, 0).any(|(_, l)| code_start(l).is_some())
}

/// Whether the code in `text` has all the words its head counts.
fn complete(text: &[u8]) -> bool {
    let mut w = words(text);
    let mut count = || w.nth(2).and_then(word);
    // Words 2 and 3: the pairs of the two parts.
    let Some(once) = count() else { return false };
    let Some(repeat) = w.next().and_then(word) else { return false };
    w.count() >= 2 * (usize::from(once) + usize::from(repeat))
}

/// Read the codes of a file.
pub fn parse(text: &[u8], r: &mut Remote, scratch: &mut Signal) {
    let mut lines = Lines::new(text, 0);
    // The last line that held no code: a name.
    let mut above = Span::NONE;
    while let Some((at, line)) = lines.next() {
        let Some(k) = code_start(line) else {
            if !trim(line).is_empty() && !line.starts_with(b"#") {
                above = Span::trimmed(text, at, at + line.len());
            }
            continue;
        };
        // The name: before the code, without its separator.
        let end = line[..k].iter().rposition(|&c| !separator(c)).map_or(0, |i| i + 1);
        let mut name = Span::trimmed(text, at, at + end);
        if name.is_empty() {
            name = core::mem::replace(&mut above, Span::NONE);
        }
        // The code goes on with the next line until it has all its words.
        let mut stop = at + line.len();
        while let Some(code) = text.get(at + k..stop)
            && !complete(code)
        {
            let mut ahead = lines.clone();
            match ahead.next() {
                Some((a, l)) if !trim(l).is_empty() && words(l).all(|w| word(w).is_some()) => {
                    stop = a + l.len();
                    lines = ahead;
                }
                _ => break,
            }
        }
        r.add(text, name, Kind::Pronto(Span::trimmed(text, at + k, stop)), scratch);
    }
}
