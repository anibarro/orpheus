//! LIRC remote files (`lircd.conf`), written from the documented format
//! (the `lircd.conf` manual page), not from LIRC's source: remotes with
//! space-encoded codes and with raw codes.
//!
//! ```text
//! frame: header plead pre_data pre data post post_data ptrail foot gap
//! ```
//!
//! Numbers send their highest bit first (`REVERSE`: lowest). With `repeat`
//! a held key sends lead, that pair and `ptrail` instead of the frame;
//! otherwise the frame again, without its header (`NO_HEAD_REP`) or foot
//! (`NO_FOOT_REP`). `CONST_LENGTH` makes `gap` the whole frame's length.
//! `toggle_bit_mask` is honoured, the older `toggle_bit` is not (the code
//! is sent with it as written).
//!
//! Remotes in the other encodings (RC5, RC6, RC-MM, …) are left out and
//! counted: their codes can be written in this project's format, which has
//! RC-5 and RC-6.

use crate::carrier::{MAX_HZ, MIN_HZ};
use crate::remote::{Kind, LoadError, Remote, Span};
use crate::signal::{Full, MAX_US, Signal};
use crate::text::{Lines, number, words};

/// The description of a remote.
#[derive(Clone, Copy, Debug, Default)]
struct Params {
    header: [u32; 2],
    one: [u32; 2],
    zero: [u32; 2],
    pre: [u32; 2],
    post: [u32; 2],
    foot: [u32; 2],
    repeat: [u32; 2],
    plead: u32,
    ptrail: u32,
    gap: u32,
    repeat_gap: u32,
    bits: u32,
    pre_bits: u32,
    post_bits: u32,
    pre_data: u64,
    post_data: u64,
    toggle: u64,
    min_repeat: u8,
    frequency: u32,
    raw: bool,
    space_enc: bool,
    reverse: bool,
    no_head_rep: bool,
    no_foot_rep: bool,
    const_length: bool,
    repeat_header: bool,
    /// An encoding this module does not send.
    other: bool,
}

/// Sections of a file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    Outside,
    Remote,
    Codes,
    Raw,
}

/// Follow `begin` and `end` lines; `None` for any other line.
fn section(at: At, w: &[&[u8]; 2]) -> Option<At> {
    Some(match (w[0], w[1]) {
        (b"begin", b"remote") => At::Remote,
        (b"begin", b"codes") if at != At::Outside => At::Codes,
        (b"begin", b"raw_codes") if at != At::Outside => At::Raw,
        (b"end", b"codes" | b"raw_codes") if at != At::Outside => At::Remote,
        (b"end", b"remote") => At::Outside,
        _ => return None,
    })
}

/// The first two words of a line; `None` for an empty line or a comment.
fn head(line: &[u8]) -> Option<[&[u8]; 2]> {
    let mut w = words(line);
    let first = w.next().filter(|f| !f.starts_with(b"#"))?;
    Some([first, w.next().unwrap_or(b"")])
}

/// Whether `text` is such a file.
#[must_use]
pub fn found(text: &[u8]) -> bool {
    Lines::new(text, 0).any(|(_, l)| head(l) == Some([b"begin", b"remote"]))
}

/// The description of the remote whose block starts at `block`; `None` if
/// a value in it is wrong.
fn params(text: &[u8], block: usize) -> Option<Params> {
    let mut p = Params { frequency: crate::carrier::DEFAULT_HZ, ..Params::default() };
    let mut at = At::Outside;
    for (_, line) in Lines::new(text, block) {
        let Some(h) = head(line) else { continue };
        if let Some(s) = section(at, &h) {
            if s == At::Outside || (s == At::Remote && at == At::Remote) {
                break;
            }
            p.raw |= s == At::Raw;
            at = s;
            continue;
        }
        if at != At::Remote {
            continue;
        }
        let mut w = words(line).skip(1);
        let mut time = || w.next().and_then(number).filter(|&v| v <= u64::from(MAX_US)).map(|v| v as u32);
        let mut pair = || Some([time()?, time()?]);
        let big = || number(h[1]);
        let count = || number(h[1]).filter(|&n| n <= 64).map(|n| n as u32);
        match h[0] {
            b"header" => p.header = pair()?,
            b"one" => p.one = pair()?,
            b"zero" => p.zero = pair()?,
            b"pre" => p.pre = pair()?,
            b"post" => p.post = pair()?,
            b"foot" => p.foot = pair()?,
            b"repeat" => p.repeat = pair()?,
            b"plead" => p.plead = time()?,
            b"ptrail" => p.ptrail = time()?,
            // A second value is for receiving.
            b"gap" => p.gap = time()?,
            b"repeat_gap" => p.repeat_gap = time()?,
            b"bits" => p.bits = count()?,
            b"pre_data_bits" => p.pre_bits = count()?,
            b"post_data_bits" => p.post_bits = count()?,
            b"pre_data" => p.pre_data = big()?,
            b"post_data" => p.post_data = big()?,
            b"toggle_bit_mask" => p.toggle = big()?,
            b"min_repeat" => p.min_repeat = u8::try_from(big()?).ok()?.min(100),
            b"frequency" => p.frequency = u32::try_from(big()?).ok()?,
            b"flags" => {
                for f in words(line).skip(1).flat_map(|w| w.split(|&c| c == b'|')).filter(|f| !f.is_empty()) {
                    match f {
                        b"SPACE_ENC" => p.space_enc = true,
                        b"REVERSE" => p.reverse = true,
                        b"NO_HEAD_REP" => p.no_head_rep = true,
                        b"NO_FOOT_REP" => p.no_foot_rep = true,
                        b"CONST_LENGTH" => p.const_length = true,
                        b"REPEAT_HEADER" => p.repeat_header = true,
                        b"RAW_CODES" => p.raw = true,
                        _ => p.other = true,
                    }
                }
            }
            b"three" | b"two" => p.other = true,
            // Receiving, and names.
            _ => {}
        }
    }
    let fits = p.bits + p.pre_bits + p.post_bits <= 64;
    let lit = p.raw || (p.one[0] > 0 && p.zero[0] > 0 && p.bits > 0);
    // Without flags a remote with bit times is space-encoded.
    (fits && (lit || p.other) && (MIN_HZ..=MAX_HZ).contains(&p.frequency)).then_some(p)
}

/// The `n` lowest bits of `v`.
fn low(v: u64, n: u32) -> u64 {
    if n >= 64 { v } else { v & ((1 << n) - 1) }
}

fn bits(s: &mut Signal, p: &Params, v: u64, n: u32) -> Result<(), Full> {
    (0..n).try_for_each(|i| {
        let k = if p.reverse { i } else { n - 1 - i };
        let [mark, space] = if v >> k & 1 == 1 { p.one } else { p.zero };
        s.pair(mark, space)
    })
}

/// The gap that ends a part.
fn gap(s: &mut Signal, p: &Params, repeat: bool) -> Result<(), Full> {
    let g = if repeat && p.repeat_gap > 0 { p.repeat_gap } else { p.gap };
    match g {
        0 => s.push(false, 50_000),
        g if p.const_length => s.pad_to(g, 5000),
        g => s.push(false, g),
    }
}

/// A whole frame; `again`: as a repeat.
fn frame(s: &mut Signal, p: &Params, [pre, data, post]: [u64; 3], again: bool) -> Result<(), Full> {
    let pair = |s: &mut Signal, [m, sp]: [u32; 2]| s.pair(m, sp);
    if !(again && p.no_head_rep) {
        pair(s, p.header)?;
    }
    s.push(true, p.plead)?;
    bits(s, p, pre, p.pre_bits)?;
    if p.pre_bits > 0 {
        pair(s, p.pre)?;
    }
    bits(s, p, data, p.bits)?;
    if p.post_bits > 0 {
        pair(s, p.post)?;
    }
    bits(s, p, post, p.post_bits)?;
    s.push(true, p.ptrail)?;
    if !(again && p.no_foot_rep) {
        pair(s, p.foot)?;
    }
    gap(s, p, again)
}

/// The code `code` of the remote at `block` as times.
///
/// # Errors
/// [`LoadError`].
pub fn encode(text: &[u8], block: usize, code: u64, toggle: bool, out: &mut Signal) -> Result<(), LoadError> {
    let p = params(text, block).ok_or(LoadError::Code)?;
    if p.other || p.raw {
        return Err(LoadError::Unsupported);
    }
    // The toggle mask is over the three fields put together.
    let mask = if toggle { p.toggle } else { 0 };
    let shifted = |n: u32| if n >= 64 { 0 } else { mask >> n };
    let parts = [
        low(p.pre_data ^ shifted(p.bits + p.post_bits), p.pre_bits),
        low(code ^ shifted(p.post_bits), p.bits),
        low(p.post_data ^ mask, p.post_bits),
    ];
    out.clear(p.frequency);
    build(out, &p, parts).map_err(|Full| LoadError::TooLong)?;
    if out.has_mark() { Ok(()) } else { Err(LoadError::Code) }
}

fn build(s: &mut Signal, p: &Params, parts: [u64; 3]) -> Result<(), Full> {
    if p.repeat[0] > 0 {
        frame(s, p, parts, false)?;
        s.end_once()?;
        if p.repeat_header {
            s.pair(p.header[0], p.header[1])?;
        }
        s.push(true, p.plead)?;
        s.pair(p.repeat[0], p.repeat[1])?;
        s.push(true, p.ptrail)?;
        gap(s, p, true)?;
        s.min_repeats = p.min_repeat;
    } else if p.no_head_rep || p.no_foot_rep || p.repeat_gap > 0 {
        frame(s, p, parts, false)?;
        s.end_once()?;
        frame(s, p, parts, true)?;
        s.min_repeats = p.min_repeat;
    } else {
        frame(s, p, parts, false)?;
        s.min_repeats = p.min_repeat + 1;
    }
    s.finish()
}

/// The raw code `times` of the remote at `block`.
///
/// # Errors
/// [`LoadError`].
pub fn encode_raw(text: &[u8], block: usize, times: &[u8], out: &mut Signal) -> Result<(), LoadError> {
    let p = params(text, block).ok_or(LoadError::Code)?;
    out.clear(p.frequency);
    for (i, w) in words(times).enumerate() {
        let us = number(w).filter(|&us| us <= u64::from(MAX_US)).ok_or(LoadError::Code)?;
        out.push(i % 2 == 0, us as u32).map_err(|_| LoadError::TooLong)?;
    }
    gap(out, &p, false).and_then(|()| out.finish()).map_err(|_| LoadError::TooLong)?;
    out.min_repeats = p.min_repeat + 1;
    if out.has_mark() { Ok(()) } else { Err(LoadError::Code) }
}

/// Read the remotes of a file; `true` if one was of an encoding not sent.
pub fn parse(text: &[u8], r: &mut Remote, scratch: &mut Signal) -> bool {
    let mut at = At::Outside;
    let mut block = 0;
    let mut p: Option<Params> = None;
    let mut names = 0;
    let mut unsupported = false;
    // The raw code being read: its name, the first and the last time.
    let mut raw: Option<(Span, usize, usize)> = None;
    for (pos, line) in Lines::new(text, 0) {
        let Some(h) = head(line) else { continue };
        let next = section(at, &h);
        if (next.is_some() || (at == At::Raw && h[0] == b"name"))
            && let Some((name, from, to)) = raw.take()
        {
            r.add(text, name, Kind::LircRaw { block, times: Span::trimmed(text, from, to) }, scratch);
        }
        let word = |w: &[u8]| {
            // `w` is a piece of `line`.
            let i = line.windows(w.len().max(1)).position(|x| core::ptr::eq(x.as_ptr(), w.as_ptr()));
            i.map_or(Span::NONE, |i| Span::trimmed(text, pos + i, pos + i + w.len()))
        };
        if let Some(s) = next {
            if s == At::Remote && at != At::Codes && at != At::Raw {
                block = u16::try_from(pos).unwrap_or(0);
                p = params(text, pos);
                names += 1;
                unsupported |= p.is_some_and(|p| p.other);
            }
            at = s;
            continue;
        }
        match at {
            At::Remote if h[0] == b"name" => r.name = if names == 1 { word(h[1]) } else { Span::NONE },
            At::Codes => {
                let mut rest = words(line).skip(2);
                // Several codes for a key are a sequence: not sent.
                let single = rest.next().is_none_or(|w| w.starts_with(b"#"));
                let code = number(h[1]).filter(|_| single && p.is_some_and(|p| !p.other && !p.raw));
                match code {
                    Some(code) => r.add(text, word(h[0]), Kind::Lirc { block, code }, scratch),
                    None => r.skip(),
                }
            }
            At::Raw if h[0] == b"name" => {
                raw = Some((word(h[1]), pos + line.len(), pos + line.len()));
            }
            At::Raw => match raw.as_mut() {
                Some(x) => x.2 = pos + line.len(),
                None => r.skip(),
            },
            _ => {}
        }
    }
    if let Some((name, from, to)) = raw {
        r.add(text, name, Kind::LircRaw { block, times: Span::trimmed(text, from, to) }, scratch);
    }
    unsupported
}
