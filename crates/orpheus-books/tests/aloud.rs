//! Read aloud (BOOK-3) over a real FAT32 image: [`Aloud`] with the shelf,
//! its card steps and the speech engine's converter as the voice ([`Mouth`]:
//! the firmware's 1 KiB queue, words with their real durations).
//!
//! * `spoken_*`: whole chapters of a TXT, a Markdown, an FB2 and an EPUB
//!   book as the engine speaks them, sentence by sentence
//!   (`tests/goldens/spoken-*.txt`; `ORPHEUS_WRITE_GOLDENS=1` rewrites
//!   them: look at the diff). Read through pages and windows, the words
//!   and their places are those of the whole text converted at once.
//! * `random_reading`: random pauses, skips, jumps, layouts, closings:
//!   nothing lost or said twice, every start a sentence's, the sentence
//!   and the page always the ones being heard.
//! * The rest: resume, the language, the sleep timer, another voice.
//!
//! The image is made by `mkfs.fat` (skipped if missing).

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Command;

#[path = "common/epubkit.rs"]
mod kit;

#[path = "../../../tests/keep.rs"]
mod kept;
use kept::keep;

use orpheus_books::aloud::{Aloud, Note, PIECE, Run, Sleep, State, Voice};
use orpheus_books::files::{self, CACHE_DIR, NORM_HEADER};
use orpheus_books::inflate::SCRATCH;
use orpheus_books::layout::{self, Mark, Metrics, Params};
use orpheus_books::say::{self, Speech, Unit};
use orpheus_books::shelf::{Books, LibPhase, Phase, Req, Scope};
use orpheus_fs::host::{RamDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, Volume};
use orpheus_tts::{Converter, Token};

/// The engine's control bytes are the ones the text is made with.
#[test]
fn control_bytes_are_the_engines() {
    use orpheus_tts::convert::{LINE, PARAGRAPH, SKIPPED};
    assert_eq!((say::SKIPPED, say::LINE, say::PARAGRAPH), (SKIPPED, LINE, PARAGRAPH));
}

#[test]
fn ram() {
    let n = core::mem::size_of::<Aloud>();
    assert!(n <= 96, "Aloud is {n} B");
}

// ----- the voice --------------------------------------------------------

/// The queue between the reader and the speech task.
const QUEUE: usize = 1024;

/// One run of the voice.
#[derive(Clone, Debug, Default)]
struct Said {
    base: u32,
    /// Words with their places.
    words: Vec<(u32, String)>,
    done: bool,
}

struct Mouth {
    conv: Converter,
    queue: VecDeque<u8>,
    end: bool,
    going: bool,
    cut: bool,
    /// Somebody else speaks.
    other: bool,
    runs: Vec<Said>,
    watch: u32,
    /// Speech converted ahead of the time (ms); time without text while
    /// some was to come.
    ahead: i64,
    starved: i64,
}

impl Mouth {
    fn new() -> Mouth {
        Mouth {
            conv: Converter::default(),
            queue: VecDeque::new(),
            end: false,
            going: false,
            cut: false,
            other: false,
            runs: Vec::new(),
            watch: u32::MAX,
            ahead: 0,
            starved: 0,
        }
    }

    fn place(&self) -> u32 {
        self.runs.last().and_then(|r| r.words.last()).map_or(0, |w| w.0)
    }

    /// `ms` of speech; true when the reader is to look.
    fn speak(&mut self, ms: i64) -> bool {
        if !self.going {
            return false;
        }
        let before = self.place();
        self.ahead -= ms;
        while self.ahead < 0 && self.going {
            while self.conv.space() >= PIECE && !self.queue.is_empty() {
                let n = self.queue.len().min(PIECE);
                let piece: Vec<u8> = self.queue.drain(..n).collect();
                assert_eq!(self.conv.feed(&piece), n);
            }
            if self.queue.is_empty() && self.end {
                self.conv.finish();
            }
            let token = self.conv.next_token();
            let run = self.runs.last_mut().unwrap();
            match token {
                Some(Token::Word(w)) => {
                    let t = String::from_utf8_lossy(self.conv.word_text()).to_lowercase();
                    run.words.push((run.base + w.pos, t));
                }
                Some(Token::Phone(s)) => self.ahead += i64::from(s.ms),
                Some(Token::Break(p)) => self.ahead += i64::from(p.ms),
                None if self.conv.is_done() => {
                    run.done = true;
                    self.going = false;
                }
                None => {
                    self.starved -= self.ahead;
                    self.ahead = 0;
                    break;
                }
            }
        }
        let now = self.place();
        !self.going || (now >= self.watch && before < self.watch) || self.queue.len() < QUEUE / 2
    }

    /// The screen reader speaks: what was being read is dropped.
    fn interrupt(&mut self) {
        self.cut = self.going;
        self.going = false;
        self.other = true;
    }
}

impl Voice for Mouth {
    fn start(&mut self, base: u32) -> bool {
        if self.other {
            return false;
        }
        assert!(!self.going, "stopped first");
        self.conv = Converter::default();
        self.queue.clear();
        (self.end, self.going, self.cut, self.ahead) = (false, true, false, 0);
        self.watch = u32::MAX;
        self.runs.push(Said { base, ..Said::default() });
        true
    }
    fn room(&self) -> usize {
        QUEUE - self.queue.len()
    }
    fn feed(&mut self, text: &[u8]) {
        assert!(self.going && !self.end && text.len() <= PIECE.min(self.room()));
        self.queue.extend(text);
    }
    fn finish(&mut self) {
        assert!(self.going && !self.end);
        self.end = true;
    }
    fn stop(&mut self) {
        self.going = false;
        self.cut = false;
    }
    fn heard(&self) -> (Option<u32>, Run) {
        let r = self.runs.last();
        let state = match r {
            _ if self.cut => Run::Cut,
            Some(r) if r.done => Run::Done,
            _ => Run::Going,
        };
        (r.and_then(|r| r.words.last()).map(|w| w.0), state)
    }
    fn watch(&mut self, at: u32) {
        self.watch = at;
    }
}

/// The words of `text[base..]` read in one go, with their places.
fn reference(text: &[u8], base: u32) -> Vec<(u32, String)> {
    let mut buf = vec![0u8; text.len() - base as usize];
    let n = Speech::new().write(text, base as usize, &mut buf);
    let mut out = Vec::new();
    Converter::default().convert(&buf[..n], |c, t| {
        if let Token::Word(w) = t {
            out.push((base + w.pos, String::from_utf8_lossy(c.word_text()).to_lowercase()));
        }
    });
    out
}

// ----- the books --------------------------------------------------------

const STORY: &str = include_str!("aloud/story.md");

/// The story's Markdown as plain text.
fn story_txt() -> Vec<u8> {
    let mut s = String::from("Title: The Harbour Clock\r\nAuthor: Orpheus\r\n\r\n");
    for l in STORY.lines().skip_while(|l| !l.starts_with("# ")) {
        let l = l.trim_start_matches('#').trim_start().replace('*', "");
        s.push_str(l.strip_prefix("> ").unwrap_or(&l));
        s.push_str("\r\n");
    }
    s.into_bytes()
}

/// `(tag, text)` of the story's blocks.
fn blocks() -> Vec<(char, String)> {
    let mut out: Vec<(char, String)> = Vec::new();
    let mut open = false;
    for l in STORY.lines().skip_while(|l| !l.starts_with("# ")) {
        let (tag, text) = match l {
            "" => {
                open = false;
                continue;
            }
            "***" => ('*', ""),
            l if l.starts_with("## ") => ('2', &l[3..]),
            l if l.starts_with("# ") => ('1', &l[2..]),
            l if l.starts_with("> ") => ('>', &l[2..]),
            l if l.starts_with("- ") => ('-', &l[2..]),
            l => ('p', l),
        };
        match out.last_mut() {
            Some((t, s)) if open && *t == tag && matches!(tag, 'p' | '>') => {
                s.push(' ');
                s.push_str(text);
            }
            _ => out.push((tag, text.into())),
        }
        open = true;
    }
    out
}

/// `*x*` to `open x close`.
fn inline(s: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    for (i, p) in s.split('*').enumerate() {
        if i > 0 {
            out.push_str(if i % 2 == 1 { open } else { close });
        }
        out.push_str(p);
    }
    out.replace(" & ", " &amp; ")
}

fn story_fb2() -> Vec<u8> {
    let mut b = String::new();
    let mut open = false;
    for (t, s) in blocks() {
        let s = inline(&s, "<emphasis>", "</emphasis>");
        if t == '2' && core::mem::replace(&mut open, true) {
            b.push_str("</section>");
        }
        b.push_str(&match t {
            '1' => format!("<title><p>{s}</p></title>"),
            '2' => format!("<section><title><p>{s}</p></title>"),
            '*' => "<empty-line/>".into(),
            '>' => format!("<cite><p>{s}</p></cite>"),
            _ => format!("<p>{s}</p>"),
        });
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><FictionBook><description><title-info><book-title>The \
         Harbour Clock</book-title><lang>en</lang></title-info></description><body>{b}</section></body>\
         </FictionBook>"
    )
    .into_bytes()
}

fn story_epub() -> Vec<u8> {
    let mut b = String::new();
    let mut list = false;
    for (t, s) in blocks() {
        let s = inline(&s, "<em>", "</em>");
        if list != (t == '-') {
            b.push_str(if list { "</ul>" } else { "<ul>" });
            list = !list;
        }
        b.push_str(&match t {
            '1' | '2' => format!("<h{t}>{s}</h{t}>"),
            '*' => "<hr/>".into(),
            '>' => format!("<blockquote><p>{s}</p></blockquote>"),
            '-' => format!("<li>{s}</li>"),
            _ => format!("<p>{s}</p>"),
        });
    }
    let opf = "<package version=\"3.0\"><metadata><dc:title>The Harbour Clock</dc:title>\
               <dc:language>en-GB</dc:language></metadata><manifest><item id=\"c\" href=\"c.xhtml\" \
               media-type=\"application/xhtml+xml\"/></manifest><spine><itemref idref=\"c\"/></spine></package>";
    let xhtml = format!("<html><head><title>x</title></head><body>{b}</body></html>");
    let container = b"<container><rootfiles><rootfile full-path=\"b.opf\"/></rootfiles></container>";
    kit::zip(
        &[
            kit::Part::new("mimetype", b"application/epub+zip", false),
            kit::Part::new("META-INF/container.xml", container, true),
            kit::Part::new("b.opf", opf.as_bytes(), true),
            kit::Part::new("c.xhtml", xhtml.as_bytes(), true),
        ],
        b"",
    )
}

// ----- the rig ----------------------------------------------------------

struct Mono;
impl Metrics for Mono {
    fn advance(&self, c: char, _: u8) -> u16 {
        if c == ' ' { 4 } else { 6 }
    }
}

const P: Params =
    Params { width: 115, height: 112, line: 16, gap: 3, indent: 8, inset: 8, justify: false, font: 0 };

fn image() -> Option<RamDisk> {
    let name = std::thread::current().name().unwrap_or("test").replace("::", "-");
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("orpheus-books-aloud");
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join(format!("{name}.img"));
    std::fs::File::create(&p).unwrap().set_len(40 << 20).unwrap();
    let made = Command::new("mkfs.fat").args(["-F", "32", "-s", "1"]).arg(&p).output();
    let ok = made.is_ok_and(|o| o.status.success());
    let bytes = std::fs::read(&p).unwrap();
    std::fs::remove_file(&p).unwrap();
    if !ok {
        eprintln!("mkfs.fat missing: skipped");
    }
    ok.then(|| RamDisk::from_bytes(bytes))
}

type Vol = Volume<'static, RamDisk>;

struct Rig {
    vol: Vol,
    books: Books,
    aloud: Aloud,
    mouth: Mouth,
    now: u32,
    /// Card steps per 64 ms of time.
    pace: u32,
    scratch: Vec<u8>,
    notes: Vec<Note>,
    /// The open book's text.
    text: Vec<u8>,
    /// Where its sentences start (from the whole text).
    sentences: Vec<u32>,
    hold: bool,
}

impl Rig {
    fn new(files: &[(&str, Vec<u8>)]) -> Option<Rig> {
        let cache: &'static mut [CacheSlot] = keep(vec![CacheSlot::EMPTY; 8].into_boxed_slice());
        let mut vol: Vol = block_on(Volume::mount(image()?, cache, MountOptions::default())).unwrap();
        block_on(vol.create_dir("/Books")).unwrap();
        for (n, d) in files {
            let mut f = block_on(vol.open(&format!("/Books/{n}"), OpenMode::CreateNew)).unwrap();
            block_on(vol.write(&mut f, d)).unwrap();
            block_on(vol.close(f)).unwrap();
        }
        let mut r = Rig {
            vol,
            books: Books::new(),
            aloud: Aloud::new(),
            mouth: Mouth::new(),
            now: 0,
            pace: 4,
            scratch: vec![0; SCRATCH],
            notes: Vec::new(),
            text: Vec::new(),
            sentences: Vec::new(),
            hold: false,
        };
        r.library();
        Some(r)
    }

    /// A fresh model over the card (a start of the player).
    fn library(&mut self) {
        self.books = Books::new();
        self.books.request(Req::Library(Scope::BooksFolder));
        self.books.request(Req::Params(P));
        self.idle();
        assert_eq!(self.books.lib.phase, LibPhase::Ready);
        self.books.request(Req::Rows(0));
        self.idle();
    }

    fn card(&mut self) -> bool {
        block_on(self.books.step_with(&mut self.vol, &Mono, Some(&mut self.scratch)))
    }

    fn idle(&mut self) {
        for _ in 0..100_000 {
            if !self.card() {
                return;
            }
        }
        panic!("never idle");
    }

    /// Open library row `row`; its text read back from the cache.
    fn open(&mut self, row: u16) {
        self.books.request(Req::Open(row));
        self.idle();
        assert_eq!(self.books.book.phase, Phase::Ready);
        let mut p = files::PathBuf::new();
        let path = p.file(CACHE_DIR, self.books.book.id, "txt");
        let mut f = block_on(self.vol.open(path, OpenMode::Read)).unwrap();
        let mut b = vec![0u8; f.size() as usize];
        block_on(self.vol.read_exact_or_eof(&mut f, &mut b)).unwrap();
        self.text = b[NORM_HEADER..].to_vec();
        self.sentences = self.places(say::starts);
    }

    fn step(&mut self) {
        let (sh, v) = (&mut self.books.shelf, &mut self.mouth);
        if let Some(n) = self.aloud.step(sh, v, &Mono, self.hold, self.now) {
            self.notes.push(n);
        }
    }

    /// 64 ms: the voice, the card, the reader if there is something for it.
    fn tick(&mut self) {
        self.now += 64;
        let mut look = self.mouth.speak(64);
        for _ in 0..self.pace {
            look |= self.card();
        }
        if look {
            self.step();
        }
    }

    fn start(&mut self) {
        self.aloud.start(&self.books.shelf, self.now);
        self.settle();
    }

    fn pause(&mut self) {
        self.aloud.pause(&mut self.books.shelf, &mut self.mouth);
    }

    fn stop(&mut self) {
        self.aloud.stop(&mut self.books.shelf, &mut self.mouth);
    }

    /// Until the reader waits for nothing but the voice.
    fn settle(&mut self) {
        for _ in 0..40 {
            self.step();
            self.idle();
        }
    }

    fn last(&self) -> &Said {
        self.mouth.runs.last().unwrap()
    }

    fn heard(&self) -> u32 {
        self.last().words.last().map_or(self.last().base, |w| w.0)
    }

    /// What is shown: the page's range.
    fn page(&self) -> (u32, u32) {
        let b = &self.books.book;
        let (base, w, at_end) = b.window().expect("a window");
        let p = self.books.params.unwrap();
        let info = layout::page(w, base, at_end, b.top, b.skip, p, &Mono, &mut |_, _| {});
        (b.top.offset, info.next.map_or(u32::MAX, |n| n.offset))
    }

    /// The places in the text (whole) where `f` holds.
    fn places(&self, f: impl Fn(&[u8], usize) -> bool) -> Vec<u32> {
        (0..self.text.len()).filter(|&i| f(&self.text, i)).map(|i| i as u32).collect()
    }

    fn sentence_at(&self, p: u32) -> (u32, u32) {
        let s = &self.sentences;
        let k = s.iter().rposition(|&x| x <= p).unwrap();
        (s[k], s.get(k + 1).copied().unwrap_or(self.text.len() as u32))
    }

    /// The runs say the text as it is, from where each began.
    fn check_runs(&self) {
        for r in &self.mouth.runs {
            // (A cut run: the text to a little past its last word.)
            let far = r.words.last().map_or(r.base, |w| w.0) as usize + 400;
            let mut end = if r.done { self.text.len() } else { far.min(self.text.len()) };
            while end < self.text.len() && self.text[end] & 0xC0 == 0x80 {
                end += 1;
            }
            let want = reference(&self.text[..end], r.base);
            assert!(r.words.len() <= want.len());
            for (k, w) in r.words.iter().enumerate() {
                assert_eq!(w, &want[k], "word {k} of the run from {}", r.base);
            }
            if r.done {
                assert_eq!(r.words.len(), want.len(), "read to the end");
            }
        }
    }
}

/// The spoken text, a line per sentence: its place, the words and the
/// pauses' marks.
fn spoken(text: &[u8]) -> String {
    let mut buf = vec![0u8; text.len()];
    assert_eq!(Speech::new().write(text, 0, &mut buf), text.len());
    let mut out = String::new();
    let starts: Vec<usize> = (0..text.len()).filter(|&i| say::starts(text, i)).collect();
    let mut k = 0;
    Converter::default().convert(&buf, |c, t| match t {
        Token::Word(w) => {
            let was = k;
            while k < starts.len() && starts[k] <= w.pos as usize {
                k += 1;
            }
            if k > was {
                let _ = write!(out, "\n{:5}", starts[k - 1]);
            }
            let word = String::from_utf8_lossy(c.word_text()).into_owned();
            let _ = write!(out, " {}", if w.spelled { word.to_uppercase() } else { word.to_lowercase() });
        }
        Token::Break(p) => {
            let _ = write!(out, " {}", orpheus_tts::prosody::mark(p.kind, p.contour));
        }
        Token::Phone(_) => {}
    });
    out.push('\n');
    out.trim_start_matches('\n').to_string()
}

fn golden(name: &str, text: &str) {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/goldens/spoken-{name}.txt"));
    if std::env::var_os("ORPHEUS_WRITE_GOLDENS").is_some() {
        std::fs::write(&p, text).unwrap();
    }
    let want = std::fs::read_to_string(&p).unwrap_or_default();
    for (a, b) in text.lines().zip(want.lines()) {
        assert_eq!(a, b, "{name}");
    }
    assert_eq!(text, want, "{name}");
}

/// The golden of a book; then the book read from its start to its end,
/// page by page: the same words at the same places.
fn chapter(name: &str, file: &str, data: Vec<u8>) {
    let Some(mut r) = Rig::new(&[(file, data)]) else { return };
    r.open(0);
    golden(name, &spoken(&r.text));
    r.start();
    let mut pages = vec![r.page().0];
    let mut sentences = Vec::new();
    for _ in 0..200_000 {
        r.tick();
        if !r.aloud.is_on() {
            break;
        }
        let (at, end) = r.aloud.sentence().unwrap();
        let p = r.heard();
        assert_eq!((at, end), r.sentence_at(p), "at word {p}");
        if sentences.last() != Some(&at) {
            sentences.push(at);
        }
        let page = r.page();
        assert!(page.0 <= p && p < page.1, "word {p} on page {page:?}");
        if pages.last() != Some(&page.0) {
            pages.push(page.0);
        }
    }
    assert_eq!(r.notes, [Note::End]);
    assert_eq!(r.mouth.runs.len(), 1, "one utterance");
    assert!(r.last().done);
    r.check_runs();
    assert_eq!(r.mouth.starved, 0, "never without text");
    assert_eq!(sentences, r.places(say::starts), "every sentence once, in order");
    assert_eq!(pages.len() as u32, r.books.book.pages, "every page once, in order");
    assert!(pages.is_sorted());
}

#[test]
fn spoken_txt() {
    chapter("txt", "clock.txt", story_txt());
}

#[test]
fn spoken_md() {
    chapter("md", "clock.md", STORY.as_bytes().to_vec());
}

#[test]
fn spoken_fb2() {
    chapter("fb2", "clock.fb2", story_fb2());
}

#[test]
fn spoken_epub() {
    chapter("epub", "clock.epub", story_epub());
}

/// A small generator (xorshift).
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32 % n
    }
}

/// A longer book of the same kinds of text.
fn long_book(seed: u64) -> Vec<u8> {
    let mut g = Rng(seed);
    let words = [
        "the",
        "clock",
        "Mr. Fox",
        "harbour",
        "*slowly*",
        "“Stop!”",
        "J. R. Hale",
        "No. 5",
        "rain",
        "e.g. ropes",
        "3.5",
        "1984",
        "**bold**",
        "naïve",
        "sea—grey",
        "and",
        "of",
        "it",
        "was",
        "said",
    ];
    let mut s = String::from("# The Long Watch\n\n");
    for c in 0..12 {
        let _ = write!(s, "## CHAPTER {}\n\n", ["I", "II", "III", "IV", "V", "VI"][c % 6]);
        for _ in 0..4 + g.below(8) {
            let item = g.below(5) == 0;
            for _ in 0..1 + g.below(3) {
                if item {
                    s.push_str("- ");
                }
                // Now and then a paragraph or a sentence longer than a
                // window.
                let sentences = if g.below(20) == 0 { 60 } else { 1 + g.below(6) };
                for _ in 0..sentences {
                    s.push_str("The");
                    let n = if g.below(40) == 0 { 300 } else { 1 + g.below(18) };
                    for _ in 0..n {
                        s.push(' ');
                        s.push_str(words[g.below(words.len() as u32) as usize]);
                    }
                    s.push_str([". ", "! ", "? ", "… ", ".” "][g.below(5) as usize]);
                }
                s.push('\n');
            }
            s.push('\n');
        }
    }
    s.into_bytes()
}

/// Random reading (the property test of BOOK-3): whatever the keys, the
/// layout and the card do, each run of the voice says the text from where
/// it began without a word lost or repeated, a pause goes on at the
/// sentence that was heard, a skip lands on the sentence, paragraph or
/// heading it names, and the sentence and the page are the ones heard.
/// `ORPHEUS_LONG=1`: many more.
#[test]
fn random_reading() {
    let Some(mut r) = Rig::new(&[("a.md", long_book(7))]) else { return };
    let steps = if std::env::var_os("ORPHEUS_LONG").is_some() { 20_000 } else { 700 };
    let mut g = Rng(0x5EED_CAFE);
    r.open(0);
    let (paragraphs, headings) = (r.places(say::starts_para), r.places(say::heading));
    r.start();
    let mut counts = [0u32; 12];
    for n in 0..steps {
        r.pace = 1 + g.below(6);
        for _ in 0..g.below(120) {
            r.tick();
        }
        r.settle();
        if !r.aloud.is_on() {
            // The end was reached: from somewhere else again.
            assert_eq!(r.notes.pop(), Some(Note::End));
            r.books.request(Req::Permille(g.below(900) as u16));
            r.idle();
            r.start();
        }
        r.notes.clear();
        let runs = r.mouth.runs.len();
        let (at, end) = r.aloud.sentence().unwrap();
        let p = r.heard();
        let whole = r.sentence_at(p);
        // (A page's first line may be the middle of a sentence.)
        assert_eq!(at, whole.0.max(r.last().base), "step {n}: the sentence of {p}");
        assert!(end == whole.1 || end == u32::MAX, "step {n}: {p} in {at}..{end}");
        let page = r.page();
        assert!(page.0 <= p && p < page.1, "step {n}: word {p} on page {page:?}");
        let op = g.below(12);
        counts[op as usize] += 1;
        let after = |v: &[u32], x: u32| v.iter().copied().find(|&s| s > x);
        let before = |v: &[u32], x: u32| v.iter().copied().rfind(|&s| s < x);
        // Where the next run is to begin, if one does.
        let want = match op {
            0 | 1 => {
                r.pause();
                r.settle();
                assert!(!r.mouth.going && r.mouth.runs.len() == runs, "silent");
                r.aloud.resume(r.now);
                Some(at)
            }
            2..=5 => {
                let unit = if op < 4 { Unit::Sentence } else { Unit::Paragraph };
                let next = op % 2 == 0;
                let v = if op < 4 { r.sentences.clone() } else { paragraphs.clone() };
                let want = if next {
                    after(&v, at)
                } else {
                    let here = before(&v, at + 1).unwrap();
                    if here == at && p < here + 24 { before(&v, here) } else { Some(here) }
                };
                let (sh, m) = (&mut r.books.shelf, &mut r.mouth);
                let note = r.aloud.skip(sh, m, unit, next);
                assert!(note.is_none() || want.is_none(), "step {n}: op {op}");
                want
            }
            6 | 7 => {
                let v = &headings;
                let (sh, m) = (&mut r.books.shelf, &mut r.mouth);
                r.aloud.chapter(sh, m, op == 6);
                if op == 6 { after(v, at) } else { before(v, at) }
            }
            8 => {
                // Another layout: the reading goes on.
                r.books.request(Req::Params(Params { width: 90, ..P }));
                r.settle();
                r.books.request(Req::Params(P));
                r.settle();
                assert_eq!(r.mouth.runs.len(), runs, "not begun again");
                None
            }
            9 => {
                // Closed and opened again: at the sentence.
                r.stop();
                r.books.request(Req::Close);
                r.idle();
                r.open(0);
                r.start();
                Some(at)
            }
            10 => {
                r.books.request(Req::Permille(g.below(1000) as u16));
                r.settle();
                (r.mouth.runs.len() > runs).then_some(r.books.book.top.offset)
            }
            _ => {
                r.mouth.interrupt();
                r.settle();
                assert_eq!(r.mouth.runs.len(), runs, "waits for the other voice");
                r.mouth.other = false;
                Some(at)
            }
        };
        r.settle();
        match want {
            Some(w) => {
                assert_eq!(r.last().base, w, "step {n}: op {op} at {at}, heard {p}");
                assert_eq!(r.mouth.runs.len(), runs + 1, "step {n}: op {op}: one new run");
            }
            None => assert_eq!(r.mouth.runs.len(), runs, "step {n}: op {op}: goes on"),
        }
    }
    assert_eq!(r.mouth.starved, 0, "never without text");
    r.check_runs();
    assert!(counts.iter().all(|&c| c > 30), "{counts:?}");
}

/// Paused and closed, the book goes on at the sentence; a page turned by
/// hand forgets it: the page's first line then.
#[test]
fn resumes_at_the_sentence() {
    let Some(mut r) = Rig::new(&[("a.md", long_book(3))]) else { return };
    r.open(0);
    r.start();
    assert_eq!(r.last().base, 0);
    for _ in 0..700 {
        r.tick();
    }
    let at = r.sentence_at(r.heard()).0;
    r.stop();
    assert_eq!(r.books.book.state.said, Some(at));
    r.books.request(Req::Close);
    r.idle();
    r.library();
    r.open(0);
    r.start();
    assert_eq!(r.last().base, at);
    r.stop();
    // The reader's keys: a page on, its first line the position.
    let next = Mark { offset: r.page().1, ..r.books.book.top };
    r.books.request(Req::Show(next));
    r.books.request(Req::Seen(next));
    r.idle();
    r.start();
    assert_eq!(r.last().base, next.offset, "the page's first line");
}

/// The sleep timer counts reading, not pauses; a chapter's end pauses
/// before the next heading; the timer is off after it.
#[test]
fn sleep_timer() {
    let Some(mut r) = Rig::new(&[("a.md", long_book(3))]) else { return };
    r.open(0);
    r.aloud.set_sleep(Sleep::After(20_000));
    r.start();
    for _ in 0..100 {
        r.tick();
    }
    r.pause();
    r.now += 3_600_000;
    r.aloud.resume(r.now);
    r.settle();
    let t0 = r.now;
    while r.aloud.state() == State::Reading {
        r.tick();
        assert!(r.now - t0 < 60_000);
    }
    assert_eq!(r.notes, [Note::Slept]);
    let ms = 6_400 + r.now - t0;
    assert!((14_000..32_000).contains(&ms), "{ms} ms of reading");
    assert_eq!(r.aloud.sleep(), Sleep::Off);
    assert!(!r.mouth.going);

    // The chapter: the book's title and "CHAPTER I" are no chapter's end.
    r.books.request(Req::Permille(0));
    r.settle();
    r.aloud.resume(r.now);
    r.settle();
    r.aloud.set_sleep(Sleep::Chapter);
    r.notes.clear();
    while r.aloud.state() == State::Reading {
        r.tick();
    }
    assert_eq!(r.aloud.sentence().unwrap().0, r.places(say::heading)[2], "before CHAPTER II");
    assert_eq!(r.notes, [Note::Slept]);
}

/// English only (D-14): the language tag decides, without one the script.
#[test]
fn languages() {
    let ru = "# Глава первая\n\nВсе счастливые семьи похожи друг на друга.\n";
    let fb2 = String::from_utf8(story_fb2()).unwrap().replace("<lang>en<", "<lang>de<");
    let files =
        [("a.md", ru.as_bytes().to_vec()), ("b.fb2", fb2.into_bytes()), ("d.md", STORY.as_bytes().to_vec())];
    let Some(mut r) = Rig::new(&files) else { return };
    let mut heard = 0;
    for i in 0..r.books.lib.count {
        r.open(i);
        r.notes.clear();
        r.start();
        if r.aloud.is_on() {
            heard += 1;
            r.stop();
        } else {
            assert_eq!(r.notes, [Note::NotEnglish]);
        }
    }
    assert_eq!((heard, r.mouth.runs.len()), (1, 1), "the English one only");
}

/// Held (an alarm, a recording): silent, then on at the sentence. The
/// book closed under the reader: off.
#[test]
fn held_and_lost() {
    let Some(mut r) = Rig::new(&[("a.md", long_book(3))]) else { return };
    r.open(0);
    r.start();
    for _ in 0..300 {
        r.tick();
    }
    let at = r.sentence_at(r.heard()).0;
    r.hold = true;
    r.settle();
    assert!(!r.mouth.going && r.aloud.state() == State::Reading);
    r.hold = false;
    r.settle();
    assert_eq!((r.mouth.runs.len(), r.last().base), (2, at));
    r.books.request(Req::Close);
    r.settle();
    assert_eq!((r.aloud.state(), r.mouth.going), (State::Off, false));
    assert_eq!(r.notes, [Note::Lost]);
}

/// The keys at the ends of a book without headings, and while nothing is
/// read: no way on is said, and nothing moves.
#[test]
fn keys_where_there_is_nothing() {
    let text = b"One is here. Two is here. Three is the last.".to_vec();
    let Some(mut r) = Rig::new(&[("a.txt", text)]) else { return };
    let skip = |r: &mut Rig, unit, next| {
        let n = r.aloud.skip(&mut r.books.shelf, &mut r.mouth, unit, next);
        r.settle();
        n
    };
    // No book open, then one open and not read.
    r.aloud.start(&r.books.shelf, 0);
    assert_eq!(r.aloud.state(), State::Off);
    r.open(0);
    assert_eq!(skip(&mut r, Unit::Sentence, true), None);
    assert_eq!(r.aloud.chapter(&mut r.books.shelf, &mut r.mouth, true), None);
    assert!(r.mouth.runs.is_empty() && r.aloud.sentence().is_none());
    r.start();
    let all = r.sentences.clone();
    assert_eq!(all.len(), 3);
    for next in [true, false] {
        assert_eq!(r.aloud.chapter(&mut r.books.shelf, &mut r.mouth, next), Some(Note::NoMore));
        assert_eq!(skip(&mut r, Unit::Paragraph, next), Some(Note::NoMore));
    }
    assert_eq!(r.aloud.sentence().unwrap().0, all[0]);
    for at in &all[1..] {
        assert_eq!(skip(&mut r, Unit::Sentence, true), None);
        assert_eq!(r.aloud.sentence().unwrap().0, *at);
    }
    assert_eq!(skip(&mut r, Unit::Sentence, true), Some(Note::NoMore));
    assert_eq!(r.aloud.sentence().unwrap().0, all[2], "still the last one");
    // It is read to its end; the reader is off.
    for _ in 0..400 {
        r.tick();
    }
    assert_eq!((r.aloud.state(), r.notes.as_slice()), (State::Off, &[Note::End][..]));
}

/// A check of the fixture itself.
#[test]
fn the_story_has_every_kind() {
    let kinds: Vec<char> = blocks().iter().map(|b| b.0).collect();
    for k in ['1', '2', 'p', '>', '-', '*'] {
        assert!(kinds.contains(&k), "{k}");
    }
}
