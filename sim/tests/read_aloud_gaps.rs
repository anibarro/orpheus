//! Read aloud (BOOK-3): no gap in the speech at a page's or a chapter's
//! end, on a host model of the player with the numbers measured there.
//!
//! The parts are the real ones: the reader ([`Aloud`]), the book and its
//! card steps on the simulator's card, the 1 KiB utterance queue, the
//! engine rendering 1,024-sample batches into a 2,048-sample ring (as
//! `fw/firmware/src/speech.rs`). The clock is a model, in microseconds: the
//! speech task and the UI task share thread mode (one runs at a time), the
//! card task answers after a chore's time, the DAC takes 16 samples a
//! millisecond. Measured on the player (docs/STATUS.md, 2026-11-27/28):
//!
//! * a line load 180 µs; speech alone ≈ 1,200 loads/s and ≈ 4 ms of CPU a
//!   batch: ≈ 18 ms a 64 ms batch;
//! * over music every batch within an utterance started with ≥ 512 samples
//!   (32 ms) in the ring, the first of a text took up to 205 ms;
//! * a Books read chore while a track plays: 83 ms at the worst.
//!
//! What drawing a page of a book costs was not measured: the model finds
//! how much it may cost ([`a_page_may_take`]).

use std::fmt::Write as _;

use orpheus_apps::books::{FACES, Face};
use orpheus_books::aloud::{Aloud, Note, Run, State, Voice};
use orpheus_books::layout::Params;
use orpheus_books::shelf::{Books, LibPhase, Phase, Req, Scope};
use orpheus_fs::OpenMode;
use orpheus_fs::host::block_on;
use orpheus_sim::AppSim;
use orpheus_tts::{Config, Event, Options, Speaker, Speed, Voice as Sound};
use orpheus_ui::a11y::{Piece, Utterance, UtteranceQueue};
use orpheus_ui::text::StrBuf;

const RING: u64 = 2048;
const BATCH: u64 = 1024;
const CHUNK: u64 = 256;

/// Microseconds.
#[derive(Clone, Copy)]
struct Costs {
    /// A batch of speech: its code loaded (when another task ran since,
    /// over music always) and its 1,024 samples; the first of a text.
    load: u64,
    batch: u64,
    first: u64,
    /// A UI loop without a drawing, and one that draws the page.
    ui: u64,
    draw: u64,
    /// A step of card work.
    card: u64,
    /// A track plays: its code evicts the speech's all the time.
    music: bool,
    /// The ring is filled before a page is drawn.
    top_up: bool,
}

const ALONE: Costs = Costs {
    load: 14_000,
    batch: 4_000,
    first: 60_000,
    ui: 5_000,
    draw: 40_000,
    card: 20_000,
    music: false,
    top_up: true,
};
/// Over music: a batch as slow as the measured levels allow.
const MUSIC: Costs = Costs {
    load: 28_000,
    batch: 4_000,
    first: 205_000,
    ui: 5_000,
    draw: 40_000,
    card: 83_000,
    music: true,
    top_up: true,
};

struct Mouth {
    queue: UtteranceQueue<1024>,
    run: Run,
    heard: Option<u32>,
    watch: u32,
    wake: bool,
    asked: bool,
}

impl Voice for Mouth {
    fn start(&mut self, base: u32) -> bool {
        self.queue.clear();
        self.queue.push_read(base);
        (self.run, self.heard, self.watch, self.asked) = (Run::Going, None, u32::MAX, false);
        true
    }
    fn room(&self) -> usize {
        self.queue.free().saturating_sub(4)
    }
    fn feed(&mut self, text: &[u8]) {
        assert!(self.queue.push_read_text(text));
        self.asked = false;
    }
    fn finish(&mut self) {
        assert!(self.queue.push_read_end());
    }
    fn stop(&mut self) {
        self.queue.clear();
    }
    fn heard(&self) -> (Option<u32>, Run) {
        (self.heard, self.run)
    }
    fn watch(&mut self, at: u32) {
        self.watch = at;
    }
}

/// The speech task and the DAC, over the model's clock.
struct Speech {
    sp: Speaker,
    costs: Costs,
    /// µs; samples in the ring; the voice has begun; what was seen.
    now: u64,
    ring: u64,
    begun: bool,
    /// All of the text was rendered: the ring may run out.
    over: bool,
    seen: Seen,
    /// The text being read, and whether all of it went in.
    reading: Option<(u32, bool)>,
}

/// What a run showed.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    /// Speech there was none of in the ring after it had begun (µs), and
    /// how often.
    gap: u64,
    gaps: u32,
    /// The least in the ring when a batch was begun (samples).
    least: u64,
    pages: u32,
    /// Of speech (µs).
    spoken: u64,
    /// Times the speaker had no text.
    starved: u32,
    /// The book was read to its end.
    ended: bool,
}

impl Speech {
    /// `us` go by: the DAC takes them out of the ring.
    fn pass(&mut self, us: u64) {
        self.now += us;
        let want = us * 16 / 1000;
        if self.ring < want && self.begun && !self.over {
            self.seen.gap += (want - self.ring) * 1000 / 16;
            self.seen.gaps += 1;
        }
        self.ring -= want.min(self.ring);
    }

    /// A step of the speech task with `room` samples to fill, at the least;
    /// `again`: right after another one.
    fn step(&mut self, v: &mut Mouth, room: u64, again: bool) {
        if self.reading.is_none()
            && let Some(Utterance::Read(base)) = v.queue.pop(&mut StrBuf::new())
        {
            self.reading = Some((base, false));
        }
        let Some((base, mut end)) = self.reading else { return };
        if RING - self.ring < room || v.run != Run::Going {
            return;
        }
        let mut buf = [0u8; 64];
        while !end {
            match v.queue.read(&mut buf) {
                Piece::Bytes(n) => {
                    let took = self.sp.feed(&buf[..n]);
                    v.queue.read_taken(took);
                    if took < n {
                        break;
                    }
                }
                Piece::Later => break,
                Piece::End => {
                    self.sp.finish();
                    end = true;
                }
            }
        }
        self.reading = Some((base, end));
        if !end && v.queue.free() >= 516 && !v.asked {
            v.asked = true;
            v.wake = true;
        }
        let mut block = [0i16; BATCH as usize];
        let want = (RING - self.ring).min(BATCH);
        let want = (want - want % CHUNK) as usize;
        let n = self.sp.render(&mut block[..want], |_, e| {
            if let Event::Word { pos, .. } = e {
                v.heard = Some(base + pos);
                if base + pos >= v.watch {
                    v.watch = u32::MAX;
                    v.wake = true;
                }
            }
        }) as u64;
        if n > 0 {
            if self.begun {
                self.seen.least = self.seen.least.min(self.ring);
            }
            let load = if again && !self.costs.music { 0 } else { self.costs.load };
            let cost = load + self.costs.batch * n / BATCH;
            self.pass(if self.begun { cost } else { self.costs.first });
            self.ring += n;
            self.seen.spoken += n * 1000 / 16;
            self.begun = true;
        }
        if end && self.sp.is_idle() {
            v.run = Run::Done;
            self.over = true;
            v.wake = true;
        } else if n == 0 {
            self.seen.starved += 1;
        }
    }
}

/// A book of `chapters` chapters, about 3 KB each.
fn book(chapters: u32) -> Vec<u8> {
    let mut b = String::from("# The Long Voyage\n\n");
    for c in 0..chapters {
        let _ = write!(b, "## Chapter {}\n\n", c + 1);
        for p in 0..8 {
            let _ = write!(
                b,
                "It was the {p}th morning of the voyage, and Mr. Hale stood at the rail with his glass. The sea \
                 lay flat and grey; nothing moved on it. \u{201c}Do you see her?\u{201d} asked the boy, who had \
                 not slept. \u{201c}Not yet,\u{201d} he said, \u{201c}but she will come before the {}th.\u{201d} \
                 They waited, as they had waited every day since the island went under the horizon.\n\n",
                c + p
            );
        }
    }
    b.into_bytes()
}

/// The book read through at `quarters` (4: 1×) for at most `minutes`.
fn read(costs: Costs, quarters: u8, chapters: u32, minutes: u64) -> Seen {
    let mut s = AppSim::new();
    let vol = s.sys.media.volume();
    let _ = block_on(vol.create_dir("/Books"));
    let mut f = block_on(vol.open("/Books/aaa.md", OpenMode::Truncate)).unwrap();
    block_on(vol.write(&mut f, &book(chapters))).unwrap();
    block_on(vol.close(f)).unwrap();
    let face: &Face = &FACES[0];
    let params =
        Params { width: 115, height: 112, line: 16, gap: 3, indent: 8, inset: 8, justify: false, font: 0 };
    let mut b = Books::new();
    let work = |b: &mut Books, vol: &mut _| while block_on(b.step_with(vol, face, None)) {};
    b.request(Req::Library(Scope::BooksFolder));
    work(&mut b, vol);
    assert_eq!(b.shelf.lib.phase, LibPhase::Ready);
    let row = (0..b.shelf.lib.count)
        .find(|&i| {
            b.shelf.request(Req::Rows(i));
            work(&mut b, vol);
            b.shelf.lib.row(i).is_some_and(|r| r.title.as_str() == "The Long Voyage")
        })
        .expect("the book is listed");
    b.request(Req::Params(params));
    b.request(Req::Open(row));
    work(&mut b, vol);
    assert_eq!(b.shelf.book.phase, Phase::Ready);

    let mut v = Mouth {
        queue: UtteranceQueue::new(),
        run: Run::Going,
        heard: None,
        watch: u32::MAX,
        wake: true,
        asked: false,
    };
    let cfg = Config {
        rate: 16_000,
        channels: 1,
        voice: Sound::NEUTRAL,
        speed: Speed::from_quarters(quarters),
        seed: 0x5EED,
    };
    let mut a = Aloud::new();
    a.start(&b.shelf, 0);
    let mut s = Speech {
        sp: Speaker::new(cfg, Options::default()),
        costs,
        now: 0,
        ring: 0,
        begun: false,
        over: false,
        seen: Seen { least: RING, ..Seen::default() },
        reading: None,
    };
    let mut second = 0;
    let mut card: Option<u64> = None;
    let mut top = b.shelf.book.top.offset;
    while a.state() == State::Reading && s.now < minutes * 60_000_000 {
        // The card task answers (above thread mode).
        if card.is_some_and(|t| t <= s.now) {
            let more = block_on(b.step_with(vol, face, None));
            card = more.then_some(s.now + costs.card);
            v.wake |= more;
        }
        // The speech task: a batch once there is room for one.
        s.step(&mut v, BATCH, false);
        // The UI task: woken, or once a second.
        if core::mem::take(&mut v.wake) || s.now >= second {
            second = s.now + 1_000_000;
            let note = a.step(&mut b.shelf, &mut v, face, false, (s.now / 1000) as u32);
            let turned = b.shelf.book.top.offset != top;
            top = b.shelf.book.top.offset;
            s.seen.pages += u32::from(turned);
            if core::mem::take(&mut b.shelf.asked) && card.is_none() {
                card = Some(s.now + costs.card);
            }
            s.pass(costs.ui);
            if a.take_changed() || turned {
                // `speech::read::top_up`, then the page.
                if costs.top_up {
                    s.step(&mut v, CHUNK, false);
                    s.step(&mut v, CHUNK, true);
                }
                s.pass(costs.draw);
            }
            if note == Some(Note::End) {
                s.seen.ended = true;
                break;
            }
            assert_eq!(note, None);
            continue;
        }
        s.pass(1000);
    }
    s.seen
}

/// Whole books of chapters at 1×, 4× and 10×, alone and over music: no gap,
/// at no page's and no chapter's end; the text never late.
#[test]
fn no_gap_at_pages_and_chapters() {
    for (name, costs) in [("alone", ALONE), ("over music", MUSIC)] {
        for (quarters, chapters) in [(4, 2), (16, 6), (40, 12)] {
            let s = read(costs, quarters, chapters, 60);
            println!("{name} {}x, {chapters} chapters: {s:?}", f32::from(quarters) / 4.0);
            assert!(s.ended && s.pages > 15 * chapters, "{s:?}");
            assert_eq!((s.gaps, s.starved), (0, 0), "{name} at {quarters}/4: {s:?}");
        }
    }
}

/// How long the drawing of a page may take before the speech has a gap: the
/// figure to hold against the player's. Without the ring topped up before
/// it, it is about a third less.
#[test]
fn a_page_may_take() {
    let most = |costs: Costs| {
        let fits = |ms: &u64| read(Costs { draw: ms * 1000, ..costs }, 40, 3, 60).gaps == 0;
        (20..200).step_by(5).take_while(fits).last().unwrap_or(0)
    };
    for (name, costs, at_least) in [("alone", ALONE, 70), ("over music", MUSIC, 50)] {
        let with = most(costs);
        let without = most(Costs { top_up: false, ..costs });
        println!("{name}: {with} ms, without the top-up {without} ms");
        assert!(with >= at_least && with > without, "{name}: {with} ms, {without} ms");
    }
}

/// The model does show gaps and late text.
#[test]
fn the_model_shows_gaps_and_late_text() {
    let s = read(Costs { load: 80_000, ..MUSIC }, 16, 1, 60);
    assert!(s.gaps > 10, "{s:?}");
    let s = read(Costs { card: 20_000_000, ..ALONE }, 40, 4, 60);
    assert!(s.starved > 0 && s.gaps > 0, "a card that takes 20 s a step: {s:?}");
}
