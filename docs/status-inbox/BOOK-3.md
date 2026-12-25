### 2026-12-25 — BOOK-3: read aloud (worker, no hardware)

A book is read aloud from the reading position: the sentence marked, the
pages following, with the screen off, a sleep timer, its own Speech rate
and Voice, and going on at the sentence where it stopped. In the simulator
and in the firmware (feature `read-aloud`, **on by default: it fits**).
Nothing was run on the player.

**Done**

* `orpheus-books::say` (spoken text byte for byte as long as the book's
  stream; sentence search) and `aloud` (the controller); three control
  bytes in `orpheus-tts`'s converter; book pieces in the toolkit's
  `UtteranceQueue`; `orpheus-apps::read_aloud`, the reader's keys, menus
  and mark; `firmware::speech::read`. The design: 05 §7.15 "As built
  (BOOK-3)", 04 §8.
* One utterance to the end of the book, so nothing starts new at a page's
  or a chapter's end.
* The key map is this package's design (the spec names no keys): OK
  pause / go on, Next/Prev sentence, Down/Up paragraph, hold Next/Prev
  chapter, hold OK reader menu, Back stop.
* Books items it needed: FB2's `<lang>` is kept; the page stays shown while
  its window reloads; "CHAPTER I." is one sentence; the book's reading
  state is in RAM once (−420 B; may overlap with RAM-1's work).

**Numbers** (`xtask build`, `size`, `stack`, `check-resident`)

| | base 671c142a | feature off | on (default) | budget |
|---|---|---|---|---|
| resident | 61,340 B | 61,364 B | 61,388 B | 61,440 B |
| .bss | 146,944 B | 146,512 B | 146,576 B | 147,456 B |
| stack margin | 4,112 B | 4,368 B | 4,368 B | ≥ 4,096 B |
| room for code | 42,597 B | 41,987 B | 31,404 B | ≥ 16,384 B (build warns below 32,768) |
| pages code / rodata | 127 / 62 | 127 / 62 | 127 / 63 | 128 / 64 |
| `speech-render` reach | 22 lines | 19 | 21 | 22 lines |

`hot.toml`: `Dsp::new` and `Resampler::new` (once, at an utterance's end)
and read aloud's rare calls are now stops of `speech-render`; without
that it reached 24 lines of its 22.

**Gap model** (`sim/tests/read_aloud_gaps.rs`; the costs measured in
TTS-3b, a page's drawing assumed 40 ms): whole books at 1×, 4× and 10×,
alone and over music, 43–259 pages: no gap, text never late. A page may
take 95 ms to draw alone and 50 ms over music before there is a gap.

**Gate** (`xtask gate --no-dev` on 0f9d8ce3): all host steps passed (fmt,
clippy, tests, goldens, codecs, 49 fuzz targets × 60 s with 0 crashes,
settings matrix, brand, site, build, size, check-resident, stack); `dev
hil smoke` **not run**. Coverage, ASan and Miri not run. New tests: 12 in
`orpheus-books/tests/aloud.rs` (spoken goldens of TXT, Markdown, FB2 and
EPUB; random reading: 20,000 steps passed once with `ORPHEUS_LONG=1`), 12
in `sim/tests/read_aloud.rs`, 3 in the gap model, fuzz target `books_say`
(169,152 runs), 11 golden screens, suite journey `read_aloud` (run on the
simulator only).

**Open**

* The drawing time of a book page on the player was never measured; over
  music the model's room is 50 ms.
* The first batch of a text over music took 205 ms (TTS-3b): heard at a
  start, a skip and after another voice, not between pages.
* Lines of a TXT or Markdown list without blank lines between them are
  one paragraph (BOOK-1's conversion) and are read as one.

**Lead's checks on the player**

1. `dev suite` journey `read_aloud` (new), then `books` and
   `screen_reader`.
2. Reading alone and over an MP3 for 10 minutes at 1× and at 4×:
   `ui speech` `late=` must not rise at page turns; `ui top` for the
   drawing time (≤ 50 ms); 0 underruns.
3. Line loads per second while reading (≈ 1,200 for the screen reader).

**User checks wanted** (for USER-CHECKS.md)

> **Listen to a chapter (BOOK-3).** Open an English book, Menu › Read
> aloud. 1. Does it read a whole chapter without a pause or a click at the
> page turns, and does the marked sentence match what you hear? 2. Try OK,
> Next/Prev, Down/Up: do they do what you expect? 3. Turn the screen off
> and let it go on; set the sleep timer to 15 minutes: does it pause, and
> go on at the same sentence the next day? 4. Is the default speed right
> for a book, and are headings and lists clear?
