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
