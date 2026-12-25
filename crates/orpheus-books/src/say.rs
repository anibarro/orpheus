//! Read aloud (05 §7.15, BOOK-3), the text side: the normalised stream as
//! text for the speech engine, and its sentences and paragraphs.
//!
//! **The text** ([`Speech`]) has the stream's length, byte for byte, so a
//! word's position in what was fed is its offset in the book (highlight,
//! pages, resume) without any table: a style byte becomes the engine's
//! "nothing", a paragraph byte its blank line (or, between list items,
//! verse lines and lines of code, its spoken line end), and in a heading
//! set in capitals all but a word's first letter are made small (the
//! engine would spell "TOM"); Roman numerals stay. One book is one
//! utterance: there are no joins at sentences, pages or chapters.
//!
//! **Sentences** ([`starts`], [`next_start`], [`prev_start`]) are found
//! from the few bytes around a place alone, so every window of the book
//! gives the same ones, forwards and backwards. A sentence starts at a
//! paragraph's byte (not a break's, which has no text) or right after the
//! space that follows `.`, `!`, `?` or `…` (and closing quotes and
//! brackets), unless a small letter follows, or the full stop belongs to
//! an abbreviation, an initial or a list number.

use crate::norm::{Item, Kind, PARA, STYLE, item_at};

/// The engine's control bytes (`orpheus_tts::convert`: `SKIPPED`, `LINE`,
/// `PARAGRAPH`; `tests/aloud.rs` holds them equal).
pub const SKIPPED: u8 = 0x00;
pub const LINE: u8 = 0x0B;
pub const PARAGRAPH: u8 = 0x0C;

/// Bytes [`starts`] looks at before a place and after it: a window decides
/// the places at least this far from its ends.
pub const BEHIND: usize = 48;
pub const BEYOND: usize = 24;

/// The paragraph byte's kind.
fn para(c: u8) -> Option<Kind> {
    (PARA..PARA + Kind::COUNT).contains(&c).then(|| Kind::from_u8(c - PARA))
}

fn style(c: u8) -> bool {
    (STYLE..STYLE + 4).contains(&c)
}

// ----- the text ---------------------------------------------------------

/// How the letters of the word being written go.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Word {
    /// Between words.
    #[default]
    None,
    /// As they are.
    Keep,
    /// Small after the first.
    Small,
}

/// The stream made into the engine's text, piece by piece.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Speech {
    /// The paragraph before (a list's next item is a line, not a pause).
    kind: Option<Kind>,
    /// In a heading set in capitals.
    caps: bool,
    word: Word,
}

impl Speech {
    #[must_use]
    pub const fn new() -> Speech {
        Speech { kind: None, caps: false, word: Word::None }
    }

    /// The text of `w[at..]` into `out`, whole characters, one byte for
    /// each byte; returns how many. Pieces must follow each other; `w` may
    /// be any window that holds them (a heading's capitals are judged by
    /// what of it the window has).
    pub fn write(&mut self, w: &[u8], at: usize, out: &mut [u8]) -> usize {
        let mut n = 0;
        while let Some((it, len)) = item_at(w, at + n) {
            let i = at + n;
            let Some(dst) = out.get_mut(n..n + len) else { break };
            match it {
                Item::Para(k) => {
                    let line = matches!(k, Kind::Item | Kind::Verse | Kind::Pre) && self.kind == Some(k);
                    dst[0] = if line { LINE } else { PARAGRAPH };
                    self.kind = Some(k);
                    self.caps = (k.level().is_some() || k == Kind::Subtitle) && all_caps(w, i + 1);
                    self.word = Word::None;
                }
                Item::Style(_) => dst[0] = SKIPPED,
                Item::Char(c) => {
                    match w.get(i..i + len) {
                        // A stray control byte reads as a space.
                        Some(src) if src[0] >= 0x20 => dst.copy_from_slice(src),
                        _ => dst.fill(b' '),
                    }
                    if self.caps {
                        self.letter(w, i, c, &mut dst[0]);
                    }
                }
            }
            n += len;
        }
        n
    }

    /// `c` at `i` of a heading in capitals, written as `dst`.
    fn letter(&mut self, w: &[u8], i: usize, c: char, dst: &mut u8) {
        if c.is_ascii_uppercase() {
            match self.word {
                Word::None => self.word = if roman(letters(w, i)) { Word::Keep } else { Word::Small },
                Word::Small => *dst = c.to_ascii_lowercase() as u8,
                Word::Keep => {}
            }
        } else if c.is_ascii() && c != '\'' {
            self.word = Word::None;
        } else if self.word == Word::None && !c.is_ascii() && !matches!(c, '\u{2010}'..='\u{205E}') {
            // An accented first letter.
            self.word = Word::Small;
        }
    }
}

/// The run of ASCII capitals at `i`.
fn letters(w: &[u8], i: usize) -> &[u8] {
    let rest = w.get(i..).unwrap_or(&[]);
    let n = rest.iter().position(|b| !b.is_ascii_uppercase()).unwrap_or(rest.len());
    &rest[..n]
}

/// The paragraph text at `i` has capitals (two or more) and no small
/// letters.
fn all_caps(w: &[u8], i: usize) -> bool {
    let rest = w.get(i..).unwrap_or(&[]);
    let mut n = 0u32;
    for &b in rest.iter().take_while(|&&b| para(b).is_none()) {
        if b.is_ascii_lowercase() {
            return false;
        }
        n += u32::from(b.is_ascii_uppercase());
    }
    n >= 2
}

/// A Roman numeral up to 399 (I … CCCXCIX), as chapters are numbered.
fn roman(s: &[u8]) -> bool {
    /// Up to three of `one`; or `one five`, `one ten`, `five` and up to
    /// three more: the bytes taken.
    fn digit(s: &[u8], one: u8, five: u8, ten: u8) -> usize {
        let ones = |s: &[u8]| s.iter().take(3).take_while(|&&b| b == one).count();
        match s {
            [a, b, ..] if *a == one && (*b == five || *b == ten) => 2,
            [a, rest @ ..] if *a == five => 1 + ones(rest),
            _ => ones(s),
        }
    }
    let mut i = digit(s, b'C', 0, 0);
    i += digit(&s[i..], b'X', b'L', b'C');
    i += digit(&s[i..], b'I', b'V', b'X');
    !s.is_empty() && i == s.len()
}

// ----- sentences and paragraphs -----------------------------------------

/// Titles and other abbreviations whose full stop never ends a sentence.
const ABBREVIATIONS: [&[u8]; 32] = [
    b"mr", b"mrs", b"ms", b"mx", b"dr", b"prof", b"rev", b"hon", b"gen", b"gov", b"sen", b"rep", b"capt",
    b"lt", b"col", b"sgt", b"maj", b"mt", b"st", b"messrs", b"mme", b"mlle", b"mgr", b"cf", b"viz", b"vs",
    b"eg", b"ie", b"approx", b"supt", b"adm", b"cmdr",
];

/// Abbreviations before a number.
const NUMBERED: [&[u8]; 14] = [
    b"no", b"nos", b"vol", b"vols", b"p", b"pp", b"ch", b"chap", b"fig", b"figs", b"art", b"sec", b"pt",
    b"op",
];

/// A word (letters only) in a table, any case.
fn is_in(w: &[u8], table: &[&[u8]]) -> bool {
    table.iter().any(|t| t.eq_ignore_ascii_case(w))
}

/// Whether a paragraph with text starts at `i`.
#[must_use]
pub fn starts_para(b: &[u8], i: usize) -> bool {
    b.get(i).and_then(|&c| para(c)).is_some_and(|k| k != Kind::Break)
}

/// Whether a heading starts at `i` (a chapter of the contents).
#[must_use]
pub fn heading(b: &[u8], i: usize) -> bool {
    b.get(i).and_then(|&c| para(c)).is_some_and(|k| k.level().is_some())
}

/// Whether a sentence starts at `i` (the byte after a space, or a
/// paragraph's byte), from the [`BEHIND`] bytes before it and the
/// [`BEYOND`] after.
#[must_use]
pub fn starts(b: &[u8], i: usize) -> bool {
    if starts_para(b, i) {
        return true;
    }
    if i == 0 || b.get(i - 1) != Some(&b' ') || i >= b.len() {
        return false;
    }
    let low = i.saturating_sub(BEHIND);
    // Back over the space, closing quotes and brackets, style bytes.
    let before = strip_closers(b.get(low..i - 1).unwrap_or(&[]));
    let Some(&end) = before.last() else { return false };
    let stop = match end {
        b'.' => true,
        b'!' | b'?' => false,
        _ if before.ends_with("…".as_bytes()) => false,
        _ => return false,
    };
    let Some(next) = first_char(b, i) else { return false };
    if next.is_ascii_lowercase() || matches!(next, 'ß'..='ö' | 'ø'..='ÿ') {
        return false;
    }
    !stop || full_stop_ends(&before[..before.len() - 1], next)
}

/// `s` without closing quotes, brackets and style bytes at its end.
fn strip_closers(mut s: &[u8]) -> &[u8] {
    loop {
        s = match s {
            [rest @ .., c] if style(*c) || matches!(c, b'"' | b'\'' | b')' | b']' | b'}' | b'*') => rest,
            [rest @ .., 0xE2, 0x80, 0x99 | 0x9D | 0xBA] => rest,
            [rest @ .., 0xC2, 0xBB] => rest,
            _ => return s,
        };
    }
}

/// The first letter or digit of the word at `i` (opening quotes, dashes,
/// brackets and style bytes skipped), or the first other character.
fn first_char(b: &[u8], i: usize) -> Option<char> {
    let mut k = i;
    let mut last = None;
    while k < i + BEYOND {
        let Some((it, n)) = item_at(b, k) else { break };
        match it {
            Item::Char(c) => {
                last = Some(c);
                if c.is_ascii_alphanumeric() || (!c.is_ascii() && !opener(c)) {
                    break;
                }
            }
            Item::Para(_) => break,
            Item::Style(_) => {}
        }
        k += n;
    }
    last
}

fn opener(c: char) -> bool {
    matches!(c, '“' | '‘' | '„' | '‚' | '«' | '‹' | '—' | '–' | '…' | '¿' | '¡' | '”' | '’' | '»')
}

/// Whether the full stop after `before` ends its sentence, `next` being
/// the first character of the word after it (not a small letter).
fn full_stop_ends(before: &[u8], next: char) -> bool {
    match before.last() {
        // An ellipsis of three stops.
        Some(b'.') => return true,
        // A stop on its own (". . ."; a row of dots).
        Some(..=b' ') | None => return false,
        _ => {}
    }
    // The word: back to a space, a paragraph's start, or an opening quote
    // or bracket.
    let cut = before
        .iter()
        .rposition(|&c| c <= b' ' || matches!(c, b'(' | b'[' | b'"' | 0x80..=0xBF))
        .map_or(0, |k| k + 1);
    let (head, word) = before.split_at(cut);
    let head = strip_openers(head);
    if word.is_empty() {
        return true;
    }
    // A list or chapter number at the start of a paragraph: "1.", "IV.".
    let at_start = head.last().is_some_and(|&c| para(c).is_some());
    let number = word.iter().all(|c| c.is_ascii_digit() || *c == b'.');
    if at_start && (number || word.len() == 1 || roman(word)) {
        return false;
    }
    if word.iter().all(u8::is_ascii_alphabetic) {
        // An initial ("J. Smith"; "I." may end a sentence).
        if word.len() == 1 && word[0].is_ascii_uppercase() && word[0] != b'I' {
            return false;
        }
        return !(is_in(word, &ABBREVIATIONS) || (next.is_ascii_digit() && is_in(word, &NUMBERED)));
    }
    // Letters with stops between them: "e.g.", "i.e.", "J.R.R.", "U.S."
    // go on; "a.m.", "p.m." may end (a capital follows).
    if word.contains(&b'.') && word.split(|&c| c == b'.').all(|p| p.len() == 1 && p[0].is_ascii_alphabetic())
    {
        let e = word[0].to_ascii_lowercase();
        return !(word[0].is_ascii_uppercase() || e == b'e' || e == b'i');
    }
    true
}

/// `s` without opening quotes, brackets and style bytes at its end.
fn strip_openers(mut s: &[u8]) -> &[u8] {
    loop {
        s = match s {
            [rest @ .., c] if style(*c) || matches!(c, b'"' | b'\'' | b'(' | b'[') => rest,
            [rest @ .., 0xE2, 0x80, 0x98 | 0x9C] => rest,
            _ => return s,
        };
    }
}

/// What a skip goes by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unit {
    Sentence,
    Paragraph,
}

impl Unit {
    /// Whether one starts at `i`.
    #[must_use]
    pub fn starts(self, b: &[u8], i: usize) -> bool {
        match self {
            Unit::Sentence => starts(b, i),
            Unit::Paragraph => starts_para(b, i),
        }
    }
}

/// The first start at or after `from`, or where to go on with more text
/// (`Err`, at most [`BEYOND`] bytes before the end of `b`; the end itself
/// if `at_end`). `b` holds [`BEHIND`] bytes before `from`, or starts the
/// book.
pub fn next_start(b: &[u8], from: usize, at_end: bool, unit: Unit) -> Result<usize, usize> {
    let end = if at_end { b.len() } else { b.len().saturating_sub(BEYOND) };
    match (from..end).find(|&i| unit.starts(b, i)) {
        Some(i) => Ok(i),
        None => Err(end.max(from)),
    }
}

/// The last start before `to`, from `low` on (`b` holds [`BEHIND`] bytes
/// before `low`, or starts the book, and [`BEYOND`] after `to`).
#[must_use]
pub fn prev_start(b: &[u8], low: usize, to: usize, unit: Unit) -> Option<usize> {
    (low..to.min(b.len())).rev().find(|&i| unit.starts(b, i))
}

// ----- the language -----------------------------------------------------

/// Whether a book tagged `lang` (its first four bytes, 0 where none) can
/// be read: the engine speaks English only (D-14). No tag is not known to
/// be another language: the text decides ([`mostly_latin`]).
#[must_use]
pub fn readable(lang: [u8; 4]) -> bool {
    let eq = |t: &[u8; 3]| lang[..3].eq_ignore_ascii_case(t);
    let two = lang[..2].eq_ignore_ascii_case(b"en") && !lang[2].is_ascii_alphabetic();
    lang[0] == 0 || lang[0] == b' ' || two || eq(b"eng") || eq(b"und") || eq(b"mul") || eq(b"zxx")
}

/// Whether the text is written in Latin letters for the most part (a book
/// without a language tag; the engine leaves other scripts out).
#[must_use]
pub fn mostly_latin(b: &[u8]) -> bool {
    let (mut latin, mut other) = (0u32, 0u32);
    let mut i = 0;
    while let Some((it, n)) = item_at(b, i) {
        i += n;
        match it {
            Item::Char(c) if c.is_ascii_alphabetic() || ('\u{C0}'..'\u{250}').contains(&c) => latin += 1,
            Item::Char('\u{370}'..='\u{1FFF}' | '\u{2E80}'..='\u{FFEF}' | '\u{10000}'..) => other += 1,
            _ => {}
        }
    }
    latin >= other
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;
    use std::vec::Vec;

    /// `¶` a body paragraph's byte, `#` a heading's, `•` an item's, `~`
    /// verse, `=` a break's, `*` a style byte.
    fn stream(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for c in s.chars() {
            match c {
                '¶' => out.push(PARA),
                '#' => out.push(PARA + 1),
                '•' => out.push(PARA + 8),
                '~' => out.push(PARA + 6),
                '=' => out.push(PARA + 10),
                '*' => out.push(STYLE | 2),
                c => out.extend(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
        out
    }

    /// The stream cut at its sentences, joined by `|`.
    fn cut(s: &str) -> String {
        let b = stream(s);
        let mut out = String::new();
        let mut at = 0;
        for i in 1..=b.len() {
            if i == b.len() || starts(&b, i) {
                if at > 0 {
                    out.push('|');
                }
                let part: Vec<u8> = b[at..i].iter().copied().filter(|&c| c >= 0x20).collect();
                out.push_str(std::str::from_utf8(&part).unwrap().trim_end());
                at = i;
            }
        }
        out
    }

    #[test]
    fn sentences() {
        for (text, want) in [
            ("¶One. Two! Three? Four… Five", "One.|Two!|Three?|Four…|Five"),
            ("¶One. two three", "One. two three"),
            ("#Title¶Text", "Title|Text"),
            ("¶A=¶B", "A|B"),
            // Quotes, brackets, style bytes around the stop.
            ("¶“Go!” He went. (So did I.) “Well.”", "“Go!”|He went.|(So did I.)|“Well.”"),
            ("¶“Go!” he said. *“Now.”* She did.", "“Go!” he said.|“Now.”|She did."),
            ("¶'Yes.' 'No.'", "'Yes.'|'No.'"),
            ("¶It ended.* Then", "It ended.|Then"),
            // Abbreviations, initials, numbers.
            ("¶Mr. Smith met Dr. J. R. Jones. Then", "Mr. Smith met Dr. J. R. Jones.|Then"),
            ("¶See No. 5. No. He left.", "See No. 5.|No.|He left."),
            ("¶At 5 p.m. He left the U.S. Army.", "At 5 p.m.|He left the U.S. Army."),
            ("¶Fruit, e.g. Apples, i.e. Those.", "Fruit, e.g. Apples, i.e. Those."),
            ("¶It cost 3.50. Too much. In 1984. Then", "It cost 3.50.|Too much.|In 1984.|Then"),
            ("¶(Mr. Fox) “Mr. Fox” *Mr. Fox", "(Mr. Fox) “Mr. Fox” Mr. Fox"),
            ("¶It was I. He knew.", "It was I.|He knew."),
            // List and chapter numbers.
            ("•1. Apples•2. Pears. Good.", "1. Apples|2. Pears.|Good."),
            ("#IV. THE END#A. First", "IV. THE END|A. First"),
            ("¶*1.2. Title", "1.2. Title"),
            // Ellipses, repeated marks.
            ("¶Wait... What?! No... no.", "Wait...|What?!|No... no."),
            ("¶¿Qué? ¡Sí! Él fue. Été", "¿Qué?|¡Sí!|Él fue.|Été"),
            ("¶— Well. — Yes.", "— Well.|— Yes."),
            ("¶No stop at all", "No stop at all"),
            ("¶. . .", ". . ."),
        ] {
            assert_eq!(cut(text), want, "{text}");
        }
    }

    /// Every window that holds the bytes a place needs decides it the
    /// same; searching in pieces finds what the whole does.
    #[test]
    fn windows_agree() {
        let text = "#CHAPTER I. THE START¶Mr. Fox (of No. 5, St. James's) ran. “Stop!” *he* cried… Nobody—not \
                    even J. R. R. Tolkien—did.=•1. One. Two•2. Three¶";
        let b = stream(&text.repeat(6));
        let all: Vec<usize> = (0..b.len()).filter(|&i| starts(&b, i)).collect();
        for lo in 0..b.len() - 200 {
            let hi = lo + 200;
            let w = &b[lo..hi];
            for i in BEHIND..200 - BEYOND {
                assert_eq!(starts(w, i), starts(&b, lo + i), "window {lo}, place {i}");
            }
        }
        for piece in [BEHIND + BEYOND + 1, 100, 333] {
            let (mut got, mut at) = (Vec::new(), 0usize);
            loop {
                let lo = at.saturating_sub(BEHIND);
                let hi = (lo + piece).min(b.len());
                match next_start(&b[lo..hi], at - lo, hi == b.len(), Unit::Sentence) {
                    Ok(i) => {
                        got.push(lo + i);
                        at = lo + i + 1;
                    }
                    Err(_) if hi == b.len() => break,
                    Err(i) => {
                        assert!(lo + i > at || i == at - lo, "goes on");
                        at = (lo + i).max(at + usize::from(lo + i == at));
                    }
                }
            }
            assert_eq!(got, all, "piece {piece}");
        }
        for (k, &s) in all.iter().enumerate().skip(1) {
            assert_eq!(prev_start(&b, 0, s, Unit::Sentence), Some(all[k - 1]));
        }
        assert_eq!(prev_start(&b, 0, 0, Unit::Sentence), None);
    }

    fn spoken(s: &str) -> String {
        let b = stream(s);
        let mut out = std::vec![0xFFu8; b.len()];
        assert_eq!(Speech::new().write(&b, 0, &mut out), b.len());
        String::from_utf8(out).unwrap().replace('\0', "0").replace('\u{b}', "/").replace('\u{c}', "¶")
    }

    #[test]
    fn text_for_the_engine() {
        assert_eq!(spoken("¶One *two* three"), "¶One 0two0 three");
        // Items, verse: lines; the list's start and end pause.
        assert_eq!(spoken("¶List•a•b¶c~d~e=¶f"), "¶List¶a/b¶c¶d/e¶¶f");
        // Headings in capitals.
        assert_eq!(spoken("#CHAPTER XIV. THE OLD MAN'S TOM"), "¶Chapter XIV. The Old Man's Tom");
        assert_eq!(spoken("#THE ILL MIX OF CIVIL DIM"), "¶The Ill Mix Of Civil Dim");
        assert_eq!(spoken("#A TALE OF NASA¶THE BBC"), "¶A Tale Of Nasa¶THE BBC");
        // A heading with small letters keeps its acronyms.
        assert_eq!(spoken("#The BBC and Tom"), "¶The BBC and Tom");
        assert_eq!(spoken("#X"), "¶X");
    }

    /// In pieces of any size: the same text, whole characters.
    #[test]
    fn text_in_pieces() {
        let b = stream("#THE CAFÉ’S “OLD” TOM¶Caf*é — naïve…•one•two¶日本");
        let mut whole = std::vec![0u8; b.len()];
        assert_eq!(Speech::new().write(&b, 0, &mut whole), b.len());
        for piece in 4..40 {
            let (mut s, mut got) = (Speech::new(), Vec::new());
            while got.len() < b.len() {
                let mut buf = std::vec![0u8; piece];
                let n = s.write(&b, got.len(), &mut buf);
                assert!(n > 0 && std::str::from_utf8(&buf[..n]).is_ok());
                got.extend_from_slice(&buf[..n]);
            }
            assert_eq!(got, whole);
        }
        // Damaged bytes keep their places too.
        let bad = [0x10, b'a', 0xFF, 0x01, 0x0C, 0xC3, b'b', 0x1F, 0xE2, 0x80];
        let mut out = [0u8; 10];
        let n = Speech::new().write(&bad, 0, &mut out);
        assert_eq!(n, 8, "all but the character cut at the end");
        assert_eq!(&out[..n], &[PARAGRAPH, b'a', 0xFF, b' ', b' ', 0xC3, b'b', b' ']);
    }

    #[test]
    fn roman_numerals() {
        for y in ["I", "II", "IV", "IX", "XIV", "XL", "XCIX", "CCCXCIX", "LXXVIII"] {
            assert!(roman(y.as_bytes()), "{y}");
        }
        for n in ["", "IIII", "VX", "ILL", "CIVIL", "IC", "DIM", "MIX", "THE", "LL"] {
            assert!(!roman(n.as_bytes()), "{n}");
        }
    }

    #[test]
    fn languages() {
        for y in [*b"en\0\0", *b"en-U", *b"EN_g", *b"eng\0", *b"und\0", [0; 4], *b"en  "] {
            assert!(readable(y), "{y:?}");
        }
        for n in [*b"ru\0\0", *b"de-D", *b"enm\0", *b"fr\0\0", *b"rus\0", *b"e\0\0\0"] {
            assert!(!readable(n), "{n:?}");
        }
        assert!(mostly_latin("Été at the café, 1984".as_bytes()) && mostly_latin(b"") && mostly_latin(b"12"));
        assert!(!mostly_latin("Война и мир (War)".as_bytes()) && !mostly_latin("枕草子".as_bytes()));
        assert!(!mostly_latin("한국어".as_bytes()) && !mostly_latin("Ελλάδα".as_bytes()));
    }
}
