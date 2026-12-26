### 2026-12-26 — BOOK-GAP: book steps beside music (worker, no hardware)

Two steps of the books' card work still cost sound (device worker, image
27445aec): `job:bconv` 185-250 ms twice a run, `job:blay` 210-215 ms in every
start of an Opus file. Both causes are found and fixed on the host; the
player has not run this build.

**Causes**

* `bconv`: music was started into a running EPUB conversion. Without its
  scratch the job began again at once, truncated its files and made them
  anew, up to 4 card writes in one step (reproduced on the host with the
  same order of events), only to wait for the scratch.
* `blay`: no card work. In that image `Metrics::advance` and the end of
  `Font::glyph` lie on the same line of the direct-mapped code cache (read
  from its ELF), and the layout called both for every character: 512
  characters, about 1,000 line loads of 0.18 ms. The figure fits the
  measured 214 ms; the line loads themselves were not measured.

**Done**: every step bounded (05 §7.15 "What one step may cost"); the kind is
asked again before each step; a log line for steps of 30 ms or more.

**Counts** (host; most in one step, over FAT32 and exFAT with 64 / 128 KiB
clusters and FAT32 with 512 B clusters)

| kind | writes before | after | reads after (512 B clusters) |
|---|---|---|---|
| bwrite | 15 | 2 | 5 (7) |
| bscan | 13 | 2 | 4 (16) |
| bread | 0 | 0 | 5 (16) |
| bconv | 9 (10 when music starts) | 2 | 3 (21) |
| blay | 0 | 0 | 5 (17) |
| bindex | 2 | 2 | 3 (4) |

Characters asked of the fonts in one layout step: 512 -> 22 (Latin text: 42
in the whole book). First opening of an EPUB beside music: 1 step with a
write -> none.

**Cost**: a 900 KB book has about as many conversion steps and writes as
before (3,483-3,569 steps -> 3,487-3,579; about 1,750 writes -> 1,720).
Layout of Latin text: the same number of steps. Text in Chinese characters
is laid out in shorter steps (each new character ends one sooner; 180 KB:
2,823). Card and USB throughput: the shared paths are not touched.

**Open**

* A single card write may still take 200 ms, and the chore is awaited in the
  playback loop: a plain text's conversion beside music (about 1,700 writing
  steps) and the reading state stay exposed. Plan: the card's busy time left
  behind in the driver (own commits, mode off).
* On 512 B clusters a read can walk 16-21 FAT sectors (`cluster_at`).
* The reader's page turn and read aloud (UI task) still ask the fonts for
  every character; they do not hold the audio.

**Device checks wanted** (lead / device worker)

* `laid.py now`, EPUB, MP3 started into the conversion, 10 runs: no
  `job:bconv` line, underruns 0; else the `books:` and `pcm: head` lines.
* Six Opus starts beside the half laid out book: `blay` steps under 30 ms (no
  `books: blay` line); if one comes, its `pl=`.
* A plain text of 1 MB converted beside an MP3: underruns, `books:` lines
  with `bp=`.
* Layout time of a long book, idle, before and after.

### 2026-12-26 — BOOK-GAP B: card writes that leave the card busy (worker, no hardware)

The driver can return from a write when the card has the data and leave its
busy time (up to 200 ms on this card) to the next command. **Not built in by
default, tried on no player**: feature `card-late`, which also has the
developer test. Nothing else takes the mode.

* `orpheus_sdcard::late` (state and rules, host-tested), `Sd::set_late`,
  `settle`, `sync` (`atj2157_hal::sd`), `yoton_bsp::card::LateWrites` and
  `busy()`. Rules: 03 §9.
* Without the feature the new code is left out: every function of the
  driver and the card layer has the size it had in the commit before
  (compared by symbol), so USB and card throughput do not change by it. **`msc-bench` was not run** (no player);
  it matters when the feature is switched on, where the USB card reader still
  never writes late (it spins).
* With the feature: resident +40 B, .bss +40 B, code +4.3 KB (2.5 KB of it the
  test). `xtask stack --check` **fails** with it: `games-io` reaches 21 lines
  of its 15 (`sync`, `settle`, `leave`, the log line). It needs entries in
  `hot.toml` before the mode may be switched on.
* Found on the way: the last step of `Volume::flush_step` writes the clean
  mark and waits for it (`sync` twice in one step): with late writes that one
  write per flush would still stop the sound. For the `orpheus-fs` package,
  with the FAT's second copy.
* Who takes `Ok` from a write as "is on the card": looked for by name, not by
  reading every caller. Outside the file system only the USB card reader
  writes to the card directly (never late); the rest write through the
  volume, whose cache holds sectors back today already, and end in a flush.
* Power-off, restart and the card's hand-over to USB end in `Volume::flush`,
  which ends in `sync`; `Card::reinit` and `Sd::high_speed` settle first. No
  code stops the SD clock or its gate (searched). A reset by the watchdog or
  a card pulled out can lose the last late write.

**Device check wanted** (build with `--features card-late`):
`card bench late 1000` (about two minutes, writes only
`/.orpheus/test/bench.bin`). Wanted: `bad=0 err=0 stuck=0`. `busy=a/b/c/d/e`
tells how many of 200 looks each saw the card busy after 0/1/10/50/300 ms.
`stuck` above 0 with `bad=0`: the card needs a command's clocks to let go of
DAT0, and the busy query has to send CMD13. Then `card bench 16` and
`msc-bench` with and without the feature.

**Checks** (both parts, at the last code commit): host, golden,
settings-matrix, site, fmt, clippy (firmware, firmware with all features,
host with all targets), build, size, check-resident, stack: passed. With
`card-late`: build and size passed, stack failed as above. Fuzz, 60 s each:
`books_layout`, `books_convert`, `books_epub`, `books_say`: no finding. The gate
(`cargo xtask gate`), coverage and everything on the player: not run.
