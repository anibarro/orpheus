//! Lyrics on the card (05 §7.1): find them for the track that plays and
//! fill the page around the position ([`orpheus_apps::lyrics`]).
//!
//! * `NAME.lrc` beside the file (the name in any case of ASCII letters),
//!   looked for a few folder entries at a time. A folder without any `.lrc`
//!   is remembered for the album's next tracks.
//! * Else the tags [`orpheus_meta::TagReader`] finds: ID3 `SYLT` (times in
//!   milliseconds) and `USLT`, `LYRICS` in FLAC, `Lyrics` in APE tags, `©lyr`
//!   in MP4. Text in them may be LRC. Not used: lyrics in an ID3 tag stored
//!   with unsynchronisation, and Ogg files' (their tags are not read).
//!
//! **Memory.** [`Desk`] (some 100 bytes) says where the lyrics are; the
//! lines are read again for each page, into memory lent for one step
//! ([`MEM`]). There is no index of lines: up to [`SMALL`] bytes the whole
//! text is read for each page, so its lines may be in any order and carry
//! several times each (songs with choruses). A larger one is read from near
//! the position on and is taken to be in time order; of a larger one
//! without times the first [`SMALL`] bytes are shown.
//!
//! **Turns.** [`Desk::step`] does bounded work: [`ENTRIES`] folder entries,
//! or the tags within [`BUDGET`], or a page ([`READS`] pieces of 512 bytes).

use core::ops::Range;
use core::task::Context;

use orpheus_apps::browse::FileRef;
use orpheus_apps::lyrics::{BEFORE, Builder, Head, PAGE, plain_row};
use orpheus_audio::ByteSource;
use orpheus_fs::{BlockDevice, DirCursor, DirEntry, Error, File, Locator, Volume};
use orpheus_index::card::spin_in;
use orpheus_meta::lrc::LrcReader;
use orpheus_meta::sylt::{SyltReader, SyltStep};
use orpheus_meta::text::{CodePage, Encoding, Text};
use orpheus_meta::window::{Budget, ReadAt, read_budgeted};
use orpheus_meta::{LyricsKind, Opts, Tags};

use crate::FileFormat;

/// Bytes [`Desk::step`] is lent at least: a page and the reading window.
pub const MEM: usize = PAGE + WINDOW;
/// The reading window: a line ends within it or is cut.
const WINDOW: usize = 640;
const PIECE: usize = 512;
/// Folder entries looked at in one step.
pub const ENTRIES: u32 = 16;
/// Pieces read for one page at most.
pub const READS: u32 = 20;
/// Text up to this size is read whole for every page.
pub const SMALL: u32 = 8 * 1024;
/// Reading the tags of one file.
pub const BUDGET: Budget = Budget { bytes: 12 * 1024, reads: 16, first: 1024 };

/// What the screen wants: the lyrics of `track` around `ms`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ask {
    pub track: Locator,
    pub ms: u32,
    pub duration_ms: u32,
}

/// What a step came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Did {
    Idle,
    More,
    /// A page: its rows are the first `len` bytes of the lent memory.
    /// `Kind::None`: this track has no lyrics.
    Page(Head),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    /// Lines of text, with times (LRC) or without.
    Text(Encoding),
    /// ID3 `SYLT`.
    Sylt,
}

/// Where the lyrics are.
#[derive(Clone, Copy)]
struct Body {
    /// The file they are in.
    at: Locator,
    offset: u32,
    len: u32,
    format: Format,
    /// Rows of text without times, once counted.
    plain: Option<u16>,
    /// Where to read on in a large text.
    mark: Mark,
    /// The last step looked for the place and did not get there.
    unfinished: bool,
}

/// A place in a text: the rows before it are at or before `ms`.
#[derive(Clone, Copy)]
struct Mark {
    at: u32,
    ms: u32,
    /// The reader there (it knows the text's `[offset:]`).
    lrc: Option<LrcReader>,
}

impl Mark {
    const START: Mark = Mark { at: 0, ms: 0, lrc: None };
}

#[derive(Clone, Copy)]
enum Phase {
    /// Look for the `.lrc`: the folder's next entry (`None`: from its start),
    /// the hash of the track's name, whether there was any `.lrc`.
    Folder {
        cur: Option<DirCursor>,
        name: u32,
        any: bool,
    },
    Tags,
    Text(Body),
    Nothing,
}

/// The state between steps.
pub struct Desk {
    ask: Option<Ask>,
    /// The page asked for is not out.
    due: bool,
    phase: Phase,
    /// The folder (its first cluster) last found without any `.lrc`.
    bare: Option<u32>,
}

type R<T, D> = Result<T, Error<<D as BlockDevice>::Error>>;

/// The name without its extension, ASCII letters in lower case (FNV-1a).
fn stem(name: &str) -> u32 {
    let s = name.rsplit_once('.').map_or(name, |(s, _)| s);
    s.bytes().fold(0x811C_9DC5, |h, b| (h ^ u32::from(b.to_ascii_lowercase())).wrapping_mul(0x0100_0193))
}

fn is_lrc(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, x)| x.eq_ignore_ascii_case("lrc"))
}

impl Default for Desk {
    fn default() -> Self {
        Self::new()
    }
}

impl Desk {
    #[must_use]
    pub const fn new() -> Desk {
        Desk { ask: None, due: false, phase: Phase::Nothing, bare: None }
    }

    /// The card changed hands: nothing is known of it any more.
    pub fn forget(&mut self) {
        *self = Desk::new();
    }

    /// The screen wants this page (instead of one not yet out).
    #[inline(always)] // from outside its code bank
    pub fn ask(&mut self, a: Ask) {
        if self.ask.is_none_or(|b| b.track != a.track) {
            self.phase = Phase::Folder { cur: None, name: 0, any: false };
        }
        self.ask = Some(a);
        self.due = true;
    }

    #[must_use]
    #[inline(always)] // asked in every pass of the playback loop
    pub fn busy(&self) -> bool {
        self.due
    }

    /// One piece of the work. `mem`: at least [`MEM`] bytes; `left` is asked
    /// between folder entries. What cannot be read counts as not there.
    pub fn step<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        cx: &mut Context<'_>,
        e: &mut DirEntry,
        mem: &mut [u8],
        cp: CodePage,
        left: impl FnMut() -> bool,
    ) -> Did {
        let Some(a) = self.ask.filter(|_| self.due) else { return Did::Idle };
        let file = FileRef { dir: a.track.dir, index: a.track.index };
        let r = match self.phase {
            Phase::Nothing => Ok(None),
            Phase::Folder { cur, name, any } => self.folder(vol, cx, e, a, (cur, name, any), left).map(Some),
            Phase::Tags => {
                find_tags(vol, cx, e, a.track, mem, cp).map(|b| Some(b.map_or(Phase::Nothing, Phase::Text)))
            }
            // Nothing but empty lines.
            Phase::Text(Body { plain: Some(0), .. }) => Ok(None),
            Phase::Text(ref mut b) => match page(vol, cx, e, b, &a, mem, cp) {
                Ok(Some(h)) => {
                    self.due = false;
                    return Did::Page(h);
                }
                Ok(None) => return Did::More,
                Err(x) => Err(x),
            },
        };
        match r {
            Ok(Some(next)) => {
                self.phase = next;
                Did::More
            }
            Ok(None) | Err(_) => {
                self.phase = Phase::Nothing;
                self.due = false;
                Did::Page(Head { file, ..Head::default() })
            }
        }
    }

    #[inline(never)]
    fn folder<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<'_, D>,
        cx: &mut Context<'_>,
        e: &mut DirEntry,
        a: Ask,
        (cur, name, mut any): (Option<DirCursor>, u32, bool),
        mut left: impl FnMut() -> bool,
    ) -> R<Phase, D> {
        let Some(mut cur) = cur else {
            spin_in(cx, || vol.open_locator(a.track, e))?;
            let name = stem(e.name());
            if self.bare == Some(a.track.dir) {
                return Ok(Phase::Tags);
            }
            let mut cur = e.cursor();
            spin_in(cx, || vol.seek_dir(&mut cur, 0))?;
            return Ok(Phase::Folder { cur: Some(cur), name, any });
        };
        for i in 0..ENTRIES {
            if i > 0 && !left() {
                break;
            }
            if !spin_in(cx, || vol.read_dir(&mut cur, e))? {
                if !any {
                    self.bare = Some(a.track.dir);
                }
                return Ok(Phase::Tags);
            }
            if e.is_dir() || !is_lrc(e.name()) {
                continue;
            }
            any = true;
            if stem(e.name()) == name && e.size() > 0 {
                return Ok(Phase::Text(Body {
                    at: e.locator(),
                    offset: 0,
                    len: u32::try_from(e.size()).unwrap_or(u32::MAX),
                    format: Format::Text(Encoding::Utf8),
                    plain: None,
                    mark: Mark::START,
                    unfinished: false,
                }));
            }
        }
        Ok(Phase::Folder { cur: Some(cur), name, any })
    }
}

/// A file as the tag reader's.
struct Card<'r, 'v, 'w, D: BlockDevice> {
    vol: &'r mut Volume<'v, D>,
    cx: &'r mut Context<'w>,
    f: File,
}

impl<D: BlockDevice> ReadAt for Card<'_, '_, '_, D> {
    type Error = Error<D::Error>;
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.f.set_position(offset);
        spin_in(self.cx, || self.vol.read_exact_or_eof(&mut self.f, buf))
    }
}

/// The lyrics in the tags of `track`.
#[inline(never)]
fn find_tags<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    cx: &mut Context<'_>,
    e: &mut DirEntry,
    track: Locator,
    mem: &mut [u8],
    code_page: CodePage,
) -> R<Option<Body>, D> {
    spin_in(cx, || vol.open_locator(track, e))?;
    let Some(format) = FileFormat::of(e.name()).tag_format() else { return Ok(None) };
    let f = vol.open_entry(e)?;
    let len = f.size();
    let mut card = Card { vol, cx, f };
    let mut tags = Tags::default();
    read_budgeted(&mut card, len, format, Opts { code_page }, mem, BUDGET, &mut tags)?;
    for l in [tags.synced_lyrics, tags.lyrics].into_iter().flatten() {
        let Ok(offset) = u32::try_from(l.at.offset) else { continue };
        if l.at.unsync || l.at.len == 0 {
            continue;
        }
        let format = match l.kind {
            LyricsKind::Synced => {
                // Encoding, language, time format: 2 is milliseconds.
                let mut b = [0u8; 5];
                if card.read_at(l.at.offset, &mut b)? < 5 || b[4] != 2 {
                    continue;
                }
                Format::Sylt
            }
            LyricsKind::Unsynced(enc) => Format::Text(enc),
            LyricsKind::Utf8 => Format::Text(Encoding::Utf8),
        };
        return Ok(Some(Body {
            at: track,
            offset,
            len: l.at.len,
            format,
            plain: None,
            mark: Mark::START,
            unfinished: false,
        }));
    }
    Ok(None)
}

/// The text through the reading window.
struct Win<'r, 'v, 'w, D: BlockDevice> {
    vol: &'r mut Volume<'v, D>,
    cx: &'r mut Context<'w>,
    f: File,
    buf: &'r mut [u8],
    /// The window's unread bytes, and where in the text they end.
    lo: usize,
    hi: usize,
    end: u32,
    base: u32,
    len: u32,
    reads: u32,
}

impl<D: BlockDevice> Win<'_, '_, '_, D> {
    /// Where in the text the next unread byte is.
    fn at(&self) -> u32 {
        self.end - (self.hi - self.lo) as u32
    }

    /// Read on, if there is anything left and room for it.
    fn fill(&mut self) -> R<(), D> {
        self.buf.copy_within(self.lo..self.hi, 0);
        self.hi -= self.lo;
        self.lo = 0;
        let n = PIECE.min(self.buf.len() - self.hi).min((self.len - self.end) as usize);
        if n > 0 {
            self.f.set_position(u64::from(self.base) + u64::from(self.end));
            let to = &mut self.buf[self.hi..self.hi + n];
            let got = spin_in(self.cx, || self.vol.read_exact_or_eof(&mut self.f, to))?;
            self.reads += 1;
            self.hi += got;
            self.end += got as u32;
            if got < n {
                // The file is shorter than it said.
                self.len = self.end;
            }
        }
        Ok(())
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.lo..self.hi]
    }
}

impl<D: BlockDevice> ByteSource for Win<'_, '_, '_, D> {
    fn peek(&self, n: usize) -> Option<(&[u8], &[u8])> {
        self.unread().get(..n).map(|b| (b, &[][..]))
    }
    fn available(&self) -> usize {
        self.hi - self.lo
    }
    fn consume(&mut self, n: usize) {
        self.lo += n.min(self.hi - self.lo);
    }
    fn position(&self) -> u64 {
        u64::from(self.at())
    }
    fn len(&self) -> Option<u64> {
        Some(u64::from(self.len))
    }
    fn at_end(&self) -> bool {
        self.end >= self.len
    }
}

/// Lines of text in any of the encodings.
struct Lines {
    enc: Encoding,
    /// Bytes of a character unit, and which of them is not zero in ASCII.
    unit: usize,
    low: usize,
    /// The last line ended with CR (an LF after it belongs to it), or was cut
    /// (its rest is passed over).
    cr: bool,
    skip: bool,
}

impl Lines {
    fn new(enc: Encoding) -> Lines {
        let (unit, low) = match enc {
            Encoding::Utf16 => (2, 0),
            Encoding::Utf16Be => (2, 1),
            _ => (1, 0),
        };
        Lines { enc, unit, low, cr: false, skip: false }
    }

    /// The next line's bytes in the window ([`Win::buf`], until its next
    /// `fill`); `None` at the end.
    fn next<D: BlockDevice>(&mut self, t: &mut Win<'_, '_, '_, D>) -> R<Option<Range<usize>>, D> {
        loop {
            let b = t.unread();
            let ch = |c: &[u8]| {
                if c.iter().enumerate().all(|(i, x)| i == self.low || *x == 0) { c[self.low] } else { 1 }
            };
            if self.cr && b.len() >= self.unit {
                self.cr = false;
                if ch(&b[..self.unit]) == b'\n' {
                    t.lo += self.unit;
                    continue;
                }
            }
            let brk = b.chunks_exact(self.unit).position(|c| matches!(ch(c), b'\n' | b'\r'));
            let (n, used) = match brk {
                Some(i) => {
                    self.cr = ch(&b[i * self.unit..(i + 1) * self.unit]) == b'\r';
                    (i * self.unit, (i + 1) * self.unit)
                }
                // Read on while the line may still end in the window.
                None if !t.at_end() && b.len() < PIECE => {
                    t.fill()?;
                    continue;
                }
                None if b.is_empty() => return Ok(None),
                None => (b.len() / self.unit * self.unit, b.len().max(1)),
            };
            let line = t.lo..t.lo + n;
            t.lo += used;
            let rest = core::mem::replace(&mut self.skip, brk.is_none() && !t.at_end());
            if !rest {
                return Ok(Some(line));
            }
        }
    }

    fn decode(&self, b: &[u8], cp: CodePage) -> Text {
        let enc = match self.enc {
            // An `.lrc` or a tag that says UTF-8 and is not.
            Encoding::Utf8 if core::str::from_utf8(b).is_err() => Encoding::Latin1,
            e => e,
        };
        enc.decode(b, cp)
    }
}

/// The page of `b` around `a.ms`; `None`: not yet (the text turned out to
/// have no times, or the place in a large one is still being looked for).
#[inline(never)]
fn page<D: BlockDevice>(
    vol: &mut Volume<'_, D>,
    cx: &mut Context<'_>,
    e: &mut DirEntry,
    b: &mut Body,
    a: &Ask,
    mem: &mut [u8],
    cp: CodePage,
) -> R<Option<Head>, D> {
    let file = FileRef { dir: a.track.dir, index: a.track.index };
    spin_in(cx, || vol.open_locator(b.at, e))?;
    let f = vol.open_entry(e)?;
    let (rows, window) = mem.split_at_mut(PAGE.min(mem.len()));
    let n = WINDOW.min(window.len());
    let whole = b.plain.is_some() || b.format == Format::Sylt;
    if a.ms < b.mark.ms {
        b.mark = Mark::START;
    }
    let mut t = Win {
        vol,
        cx,
        f,
        buf: &mut window[..n],
        lo: 0,
        hi: 0,
        end: b.mark.at,
        base: b.offset,
        len: if whole { b.len.min(SMALL) } else { b.len },
        reads: 0,
    };
    t.fill()?;
    let mut out = Builder::new(rows, a.ms);
    let enc = match b.format {
        Format::Sylt => {
            sylt(&mut t, &mut out, cp)?;
            return Ok(Some(out.head(file)));
        }
        Format::Text(enc) => enc,
    };
    let start = if b.mark.at == 0 { t.unread() } else { &[] };
    if start.starts_with(&[0xFE, 0xFF]) && enc == Encoding::Utf16 {
        b.format = Format::Text(Encoding::Utf16Be);
    }
    let mut lines = Lines::new(match b.format {
        Format::Text(enc) => enc,
        Format::Sylt => enc,
    });
    if let Some(total) = b.plain {
        let total = u32::from(total);
        let first = plain_row(total, a.ms, a.duration_ms).saturating_sub(BEFORE - 1);
        for i in 0..total {
            let Some(l) = lines.next(&mut t)? else { break };
            if i >= first && !out.plain(lines.decode(&t.buf[l], cp).as_str().trim_end()) {
                break;
            }
        }
        return Ok(Some(out.head_plain(file, first, total)));
    }
    let skipped = b.mark.at > 0;
    timed(&mut t, &mut lines, &mut out, b, a, cp)?;
    if b.unfinished || out.is_empty() && !skipped {
        return Ok(None);
    }
    let h = out.head(file);
    Ok(Some(Head { before: h.before || skipped, ..h }))
}

/// The rows with times of a text; notes in `b` where to read on for a later
/// place, or that there are no times in it.
fn timed<D: BlockDevice>(
    t: &mut Win<'_, '_, '_, D>,
    lines: &mut Lines,
    out: &mut Builder<'_>,
    b: &mut Body,
    a: &Ask,
    cp: CodePage,
) -> R<(), D> {
    let large = b.len > SMALL;
    let mut lrc = b.mark.lrc.unwrap_or(LrcReader::new(cp));
    // The last two places where a piece was read: from the earlier one on
    // there are always rows before `a.ms`.
    let mut marks = [b.mark; 2];
    let (mut last, mut reads) = (b.mark.ms, t.reads);
    let (mut n, mut total, mut any) = (0u32, 0u32, false);
    b.unfinished = false;
    loop {
        if large && t.reads != reads && last <= a.ms {
            reads = t.reads;
            marks = [marks[1], Mark { at: t.at(), ms: last, lrc: Some(lrc) }];
            b.unfinished = t.reads >= READS && any && !out.reached() && marks[0].at > b.mark.at;
            if b.unfinished {
                break;
            }
        }
        if large && (out.full() && out.reached() || !any && b.mark.at == 0 && t.at() >= SMALL) {
            break;
        }
        let Some(l) = lines.next(t)? else { break };
        n += 1;
        let raw = &t.buf[l];
        if raw.iter().any(|c| *c > b' ') {
            total = n;
        }
        // (A line's times may be longer than a `Text`.)
        let wide = (lines.unit > 1).then(|| lines.decode(raw, cp));
        if let Some(x) = lrc.parse_line(wide.as_ref().map_or(raw, |t| t.as_str().as_bytes())) {
            any = true;
            let text = words(x.text.as_str());
            for ms in x.times.iter().take(usize::from(x.n)) {
                out.timed(*ms, text.as_str().trim());
                last = *ms;
            }
        }
    }
    if !any && b.mark.at == 0 {
        // Shown as text without times from the next step on; nothing in it:
        // no lyrics.
        b.plain = Some(u16::try_from(total).unwrap_or(u16::MAX));
    } else if large {
        b.mark = marks[0];
    }
    Ok(())
}

/// A line without the times of its words (`<00:12.34>`, "enhanced" LRC).
fn words(s: &str) -> Text {
    let mut out = Text::default();
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        let tag = rest[i + 1..].split_once('>').map(|(t, _)| t);
        let time = tag
            .filter(|t| t.contains(':') && t.bytes().all(|c| c.is_ascii_digit() || c == b':' || c == b'.'));
        let n = i + time.map_or(1, |_| 0);
        rest[..n].chars().for_each(|c| {
            out.push(c);
        });
        rest = &rest[n + time.map_or(0, |t| t.len() + 2)..];
    }
    rest.chars().for_each(|c| {
        out.push(c);
    });
    out
}

/// An ID3 `SYLT` frame: each entry is a row.
fn sylt<D: BlockDevice>(t: &mut Win<'_, '_, '_, D>, out: &mut Builder<'_>, cp: CodePage) -> R<(), D> {
    let mut r = SyltReader::new(t.len, cp);
    loop {
        match r.next(t) {
            SyltStep::Entry(x) => {
                let text = x.text.as_str().trim();
                if !text.is_empty() {
                    out.timed(x.time, text);
                }
            }
            SyltStep::NeedData(_) => t.fill()?,
            SyltStep::Done => return Ok(()),
        }
    }
}
