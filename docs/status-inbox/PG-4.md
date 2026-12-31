# PG-4: code banks, and the finished features on (2026-12-25, branch `wp/room`)

Design and as-built description: docs/plan/02-architecture.md §3.7.

## What was done

* **Code banks.** The last 16 of the 128 code pages are a window that up to 15
  groups of code share. Eight are used: `books`, `games`, `pictures`, `auth`
  (authenticator, vault, USB keyboard), `system` (updates, storage care, USB
  Drive, Bluetooth and clock screens, steps), `lists` (playlists, the
  library's build), `radio` (radio, presets, recorder) and `dev` (the developer channel's tests).
* **On in the firmware now**: `playlists`, `wavpack`, `ape`, `alac`, `aac`,
  `mp4`, `speed`, `photos`. Still off: `jack` with `ir` (see below), `remote`
  and `usb-audio`.
* **Merged**: `wp/au12b-device` at `2f375752` (RAM-1, AU-6, AU-12b with
  `b583aef1`, JACK-2, UAC-4, the player fixes up to `734780fc`, the boot
  log's line on the last reset), then `wp/photos` at `7544b76c` (AU-14b, UI-6b).
* **Photos in the bank `pictures`**: screens, thumbnails, decoders. Not the
  wallpaper's job: Home asks for it twice after a step of the focus, so it
  is common code (about 1.5 KB) and `stack --check` fails if it reaches a bank.
* **Checks**: `stack --check` fails when an interrupt handler or a function
  with an audio deadline reaches a bank, or when more than 16 changes can
  nest; `size --check` has floors for the room in the slot and for free common
  code pages. STATS and `dev prof` count bank calls and changes.
* **The finished slot image is checked before a player sees it** (`cargo xtask
  bank-run`, two steps of the gate): all 10,343 long branches of the five banks
  lead where the linker's do. Then the image runs in an emulated Cortex-M4 with
  the NOR, DMA and MPU modelled. All of it passed: the start-up to the
  executor; all 720 banked functions called from thread mode and back; an
  interrupt at 424 points inside banked code that calls other banks (the
  results stay right); 16 changes nested; five wrong jumps, each ending in the
  right fault record; the other slot with an image without banks, and back.
* **`hot.toml` names constants by what refers to them** (`constants_of`);
  `check-resident` fails on a pattern that matches nothing. 46 such patterns
  and 29 names of constants went; no code cluster moved. The settings tables had
  shared two physical lines again and now share none.
* **Found on the way, fixed with tests**: fault records lost the MemManage
  status and address; playlists and the Jack tools polled the UI from the RT
  executor (docs/regressions.md).

## Numbers

| | Before banks | Merge of `2f375752` | **Now, with `photos`** | Trial with `jack` and `ir`, no `photos` |
|---|---|---|---|---|
| Room for code (32 KB wanted) | 10,273 B | 63,698 B | **57,518 B** | 29,900 B |
| Common code pages (112, 4 to stay free) | – | 105, 7 free | **105, 7 free** | 109, 3 free |
| Resident image (budget 61,440 B) | 59,872 B | 60,304 B | **59,296 B** | 61,040 B |
| `.bss` (budget 147,456 B) | 139,464 B | 139,496 B | **139,712 B** | not noted |
| Slot (2,093,056 B) | 1,630,208 B | 1,785,856 B | **1,810,432 B** | 1,884,160 B |
| Stack margin (floor 4,096 B) | not noted | 12,716 B | **13,388 B** | not noted |
| Changes of bank nested (limit 16) | – | 4 | **4** | not noted |

"Before" is the firmware with speech and Books, without the new features.
The trial (before the last-reset line, +232 B resident) had the remote's screens and parsers in the bank `jack` and the
decoders' clusters not in their places: as the features are, the common code
needs 113 pages and the image does not link.

**Changes of bank per frame** (limits: 20 changes, 200 calls by link address).
Counted with `tests/banks/frames.py` in the simulator under callgrind, each function placed where the
firmware's link put it. Every call from common code into a bank is a change
and back, 16 µs at 144 MHz.

| Screen | Changes per drawn frame |
|---|---|
| Home, Now Playing, Files, Settings, quick panel | 0 |
| Blocks | 1 |
| Salvo | 2 |
| Bricks | 2.3 |
| 4096 | 4.4 |
| List of games; reader; list of books | 10; 11; 16 |
| Bluetooth | 2 |
| Home with a wallpaper, grid of thumbnails | 0 |
| Picture at full size, moved over | 4 (1 per pass) |
| Recorder; radio (step 2) | 2.9; 14.4 |

The lists and the reader look high because the simulator passes its loop 8 to 14
times for each frame that changes something; one pass makes at most 3 changes
(48 µs at 144 MHz). Stopwatch, Steps and USB Drive drew nothing new in the
test and made 1 change per pass. The list titles made another 2 to 3 per pass
until they became common. A picture job of the card task (a page of
thumbnails, a picture, a part of one) is one change more, and one after each
rest of a long job. Calls by link address inside a bank: one per row
handed to the picture scaler, 160 for the test picture, in the card task.

Limits of the count: the host inlines differently, and code that only the
firmware has is not in it (reading aloud: one change per pass, by reading).

## Places in the code cache (2026-12-26)

On `29847454` of `wp/device`. Host and link only; the player's figures come
from the device worker.

* **A cluster names its lines** (`at_lines` in hot.toml, first and last). The
  build fails when it grows past them or when more than 16 KB stay empty
  before it; what lies between two clusters is filled with loose code. The
  four filling clusters are gone.
* **Clear of `play-pcm` (18–22) and `play-block` (23–1)**: every decoder but
  Opus and AAC, which do not fit beside them. New: `speex-frame` and
  `speex-dsp`, `mp4-track`; Vorbis with its two functions per packet. The
  other decoders start on line 8 and no longer meet a refill of the ring.
* **The time stretch** (8 lines) has no clear place: its inner loops are on
  5–7, the feeder on 29–1 over the part of `play_file` that opens a file.
  Budgets: 3,072 B (2,974 used) and 5,120 B (4,956 used).
* **After the first measurement on the player** (nearly all rows better, FLAC
  with the equaliser on worse, 96 kHz FLAC given up): `FlacDecoder::metadata`
  was called in every block and lay on `Ditherer::quantize`'s line 6.
  `decode` now asks first, and `quantize` is on lines 2–3, where it also no
  longer meets Vorbis, Speex and the time stretch. `orpheus_dsp::decimate`
  (88.2/96 kHz only) is on 4–6. Not yet measured again.
* **`flac-frame`** has 8,438 of 10,240 B: 1,802 B free.
* **`play-bits`** (2–6) also holds the header reads of a block, MP3's header
  parser and `orpheus_dsp::decimate`; 184 B are free.

| | `29847454` | With the places |
|---|---|---|
| Room for code | 48,136 B | 66,124 B |
| Common code pages (112) | 107, 5 free | 104, 8 free |
| Left empty in the code window | 10,240 B | 0 |
| Resident, `.bss`, stack margin | 59,296 B, 139,752 B, 13,388 B | the same |

**Per-block check** (`cargo xtask per-block`, in `stack --check`; 07 §5.6): a
list, counted on the host, of what 30 cases run per block; no two functions
of one block may lie on one line. A merge that moves
such a function, or adds one nobody has counted, now fails at the desk. It
found five functions without a place (FLAC's and ALAC's bit reader,
`element_done`, `Track::done`, `Plan::within`, which runs 10 to 17 times per
block) and gave them one. Exceptions with reasons: Opus, AAC, `play_midi`,
the level display; small functions that share a line.

`wav-fill` had cost 7 KB: it held `create_entry` (7,780 B, `[cold]`) in the
code window.

## Step 1: the bank `auth` (2026-12-26)

With `wp/otp2` at `89b76b5c` (the vault's journal always on; `otp-entry` a
feature, off), `integration-2026-12` at `561f5d89` and `wp/device` at
`c99e1b92`. The authenticator, its vault and the USB keyboard left `system`.

| | Bytes | Pages of 16 |
|---|---|---|
| `auth` | 46,950 | 6 |
| `system` | 49,534 | 7 |

| | Before (`76ea3b41`) | Step 1 |
|---|---|---|
| Room for code | 66,124 B | 65,926 B |
| Common code pages free | 8 | 8 |
| Resident | 59,296 B | 59,408 B |
| `.bss` | 139,752 B | 139,752 B |
| Stack margin | 13,388 B | 13,604 B |
| Slot | 1,810,432 B | 1,818,624 B |

**The journal and an erased NOR.** Its code is all in the bank `auth`. What
runs between the erase or program command and the chip's "ready" is
`atj2157_hal::nor`, with interrupts masked. That module is a root of
`check-resident`: all code and constants it reaches are resident, or the
build's check fails. A page fault cannot happen while the NOR is busy,
whatever bank the caller is in.

`bank-run` runs SHA-1 (`auth`) and SHA-256 (`system`) to their end in the
emulator, interrupted at each of the first 60 instructions and at random ones
after them.

## Merge of `wp/dsp96` at `59301f24` (2026-12-26)

Placement in `hot.toml` for what DSP-96 changed:

| Cluster | Lines | Bytes | What is new |
|---|---|---|---|
| `play-block` | 23 to 1 | 11,032 of 11,264 | the trial's state is out of the loop |
| `trial` (new) | 17 | 1,000 of 1,024 | `measure`: per block above 1×, and in the first second above 48 kHz |
| `vorbis-frame` | 4 to 17 | 14,264 of 14,336 | the new transform, `Book::add_pairs`, `Bits::refill` |
| `flac-frame` | from 8 | 8,106 | `FlacDecoder::parts`, frames above 14 KiB |
| `mp4-track` | 5 to 6 | 1,980 of 2,048 | `tempo::block`, once per block of the time stretch |
| `bit-reader` (new) | 7 | 1,010 of 1,024 | the bit reader and CRC of FLAC, ALAC, AAC |

`tempo::block` shares a line with the middle of `tempo-stretch`, once per
block: `tempo-run` has no room for it (`[[share]]` in
`tests/per-block/rules.toml`).

| | Step 1 | With DSP-96 |
|---|---|---|
| Room for code | 65,926 B | 71,782 B |
| Common code pages free | 8 | 8 |
| Resident | 59,408 B | 59,480 B |
| `.bss` | 139,752 B | 139,952 B |
| Stack margin | 13,604 B | 13,068 B |
| Slot | 1,818,624 B | 1,810,432 B |

Outside every cluster, each call site read: `track_starts` (once a track),
`try_out` (another sound or speed), `slow_down`, `slower`, `refused`,
`damaged` (a trial that failed, damaged data), `PcmOut::new`.

## Step 2: the banks `lists` and `radio` (2026-12-26)

| | Bytes | Pages of 16 |
|---|---|---|
| `lists`: playlists, the library's build | 43,960 | 6 |
| `radio`: the screens of radio, presets, recorder | 14,604 | 2 |
| `games`, now with `Fw::games_due` | 76,974 | 10 |

| | With DSP-96 | Step 2 |
|---|---|---|
| Room for code | 71,782 B | 89,134 B |
| Common code pages free | 8 | 10 |
| Resident | 59,480 B | 59,480 B |
| `.bss` | 139,952 B | 139,952 B |
| Stack margin | 13,068 B | 13,068 B |
| Slot | 1,810,432 B | 1,810,432 B |

**`lists` changes the bank once per turn of the card task**, not per row:
each step of the playlists and of the build is one call from common code.
Common by name: the tag reader's window (`orpheus_meta::window`, which the
decoders reach through a pointer), `playlists::busy` (the playback asks after
each block), and what is called through pointers in a loop (how the sort
compares two rows, whether a playlists' step goes on).

**`games_poll`**, which every UI loop calls, only looks whether an answer or
an operation waits. The rest is `games_due` in the bank. Home and Now Playing
stay at 0 changes per frame.

**Functions with a branch table may be in a bank.** Eight functions
(`Run::sort` of the library's build, 7,260 B, `start_session`, the events of
the radio, recorder and picture screens) had stayed common because they hold
the address of their own table (`ADR` + `TBB [PC, Rm]`). Such an address
cannot leave the function; `banks.rs` now accepts exactly that case. A
common `Run::sort` would have changed the bank several times per row.

## Steps of card work and gapless joins (2026-12-26)

`cargo xtask per-step` (07 §5.6), part of `stack --check`: line loads of a step
from the order of its functions on the host and the addresses of the image.
The model's figures; the worst step of each kind, from an empty cache.

| | Its code, lines | 59a2f22f | 4bdb1306 | Merged with 106a796c | Budget |
|---|---|---|---|---|---|
| `bconv` EPUB | 64 | 155 | 95 | 109 | 60 (110) |
| `bconv` FB2 | 72 | not traced then | 80 | 91 | 60 (110) |
| `bconv` Markdown, text | 67 | 78 (text) | 75 | 86 | 60 (110) |
| `bscan` | 62 | 142 | 76 | 86 | 60 (88) |
| `bindex` | 55 | 63 | 65 | 68 | 60 (70) |
| `blay`, `bread`, `bwrite` | 16 to 38 | 18 to 44 | 16 to 40 | 16 to 39 | 60 |
| Join into Vorbis | 35 | 447 | 47 | 40 | 150 |
| Join into Opus | 52 | 104 | 55 | 54 | 150 |
| Join into M4A | 46 | 47 | 49 | 50 | 150 |
| Join into AAC (ADTS) | 39 | 38 | 44 | 37 | 150 |
| Other joins | 14 to 23 | 16 to 42 | 16 to 42 | 16 to 41 | 150 |

* **In brackets**: the exceptions in `tests/per-step/rules.toml`. No place
  gets these steps below 60: their code alone is 55 to 72 lines. The first step
  of a conversion makes its files and converts; splitting it is the books
  author's.
* **What was wrong** was chance, another pair in each image: `ced6deae` 592
  loads for a join into M4A, `5cec0ca5` up to 3,188 for an EPUB step.
* **The merge** moved the file system's functions, which have no fixed
  place: 3 to 14 loads more for the steps that write. The conversion of an EPUB
  is one load below its exception. The traces were recorded anew after the merge,
  the codecs had changed.
* **The merge after it** (bd3a9563, small files replaced whole) needed two
  places. `create_entry` was cold code among the constants, on the line of the
  file name it reads: 145 loads in a step of the search. It stands at the end of
  the cold list now, back in the code window, at no cost in room.
  `Bits::float32` had no place: 249 loads for a join into Vorbis; it is in
  `open-tables`. Now: search 82, EPUB 102, joins 15 to 64.
* **So that not every merge asks**: a function called more than 100 times in a
  step must have a place, or the check fails. Only two had none.
* **How the order was found**: a search over the order of 13 groups of
  functions at the start of the bank `books` and the lines of two clusters.
* **Against the player** (fault captures of the device worker, 5cec0ca5).
  For an EPUB with much markup the model gives up to 3,188 loads for a step,
  `OutBuf` against `On::text`. The player shows the same pair on the same lines,
  and in 60 s of conversion its longest gaps between two answers were 802, 741
  and 706 ms with 4,434, 3,981 and 3,792 loads (whatever else ran is in them;
  288 MHz, nothing playing: an EPUB's conversion waits while a track is loaded).
  For a plain text beside an MP3 the step's own code loads 57 to 61 lines
  there, 60 to 74 in the model. No capture holds a whole step.
* **Not explained**: steps of 236 to 242 loads beside music (ced6deae). One
  capture shows the UI's task in the middle of a step.
* The bank's order and the clusters are in `resident.toml` and `hot.toml`; room,
  resident memory and the slot are as before.

### After the player's first run (2026-12-26)

885c9252 against 5cec0ca5, an EPUB with a tag at every word, nothing playing,
60 s (device worker): longest gap 261 instead of 802 ms, 1,395 instead of 4,434
loads, gaps over 100 ms 39 instead of 117, the conversion 2.3 times as fast.

* **What was left**: `OutBuf::room` against `xhtml::element`, once a tag. The
  test book had almost no tags. With the player's book, cut to two chapters, the
  model shows the same pair: 248 of 300 loads in the worst step.
* **The books in the check** now have markup in every form, FB2 verses and
  links, Markdown with styled words, code and quotes, and text in Windows-1252.
  Only the EPUB showed new pairs.
* **The preparation of the next song** (`prepare`) is traced as the player does
  it, read from a card. `Head` and its window have a cluster (`mp4-head`). The
  266 to 277 loads the player counts for an M4A also hold the decoding of the
  current song; the model gives 41 for the preparation alone.
* **The new order**: EPUB 193 (books with markup, order before) -> 107 loads.
  The search had promised 84: the file system's functions moved with the link.

* **The recorder** (REC-FIX, merged with this): its block path had no place.
  Traced now (`rec-flac`, `rec-adpcm`, `rec-wav`: half a capture ring) and in the
  cluster `rec-block`: 8 loads a block for FLAC, its own 8 lines; budget 12.
  Its capture loop (`firmware::rec::run`, 11.4 KB) is not traced.

* **With the player's book** (two chapters of it) the worst step has 112 loads,
  300 with 885c9252; the usual step of the conversion about 80 instead of 215.
* **Cost**: the order and the cluster `mp4-head` 736 B of room, `rec-block`
  none. Merged with 468d1ef4: room 70,112 B, 8 common pages free, resident
  59,580 B, stack margin 12,132 B.

### Whose loads they are (2026-12-26)

The log line of a slow step has two numbers more: `books: bconv 41 ms r=1 w=4
bp=9 pl=240 th=120 irq=6` (example, not a measurement). `th` are the lines
loaded for thread mode (UI, USB, sensor), `irq` for interrupts; the rest of `pl`
is the RT executor's, the step itself and the audio's pump. Counted only when a
line is loaded, not in every fault. 48 B resident, two counters.

## The link step for the overlay, and the same bytes everywhere (2026-12-30)

On `b0169fb2`. Description: 02 §3.8 "The link step", 07 §2 `same-bytes`.

* **Overlay**: with `--features usb-audio` the packet handler and what only
  it reaches (4,316 B) lie in the mode pool's memory instead of the resident
  image. Resident +304 B against the image without the feature, all budgets
  kept. `run_uac` does not load it yet (UAC's), so the feature stays off and
  such an image must not be installed. Stage 2 is unchanged.
* `play-pcm` was 40 B over its five lines with `usb-audio`: every rare mode
  (tape, Sequencer, Jack tools, sound card, hand-over of the card) was an arm
  in the card task's own poll function, which runs per block. They are one
  arm now, `audio::run_mode`, a future of its own: its poll went from
  928 to 696 B (1,052 to 708 B with `usb-audio`), `play-pcm` from 5,048 to
  4,816 B, 304 B free, whichever modes are on. Costs 170 B of room for code
  and one small poll function more per wake-up of a rare mode.
* **Same bytes**: cargo put the checkout's path into the symbol names of
  `crates/*`. The firmware is now compiled through `xtask` as rustc's wrapper.
  The first build after this compiles the device workspace anew.
* Merged with next-image `1b2d9ba1`: `idle-home` was 64 B over its 12 lines
  with `usb-audio`; what the USB supervisor does for a computer's reboot
  request is `usbdev::reattach_or_reboot` now, not in the poll that runs once
  a second on Home (cluster 11,968 -> 11,764 B). Room for code 50,124 B, six
  common pages free; with `usb-audio` 37,174 B and four.
* Not run on a player.

## More cold code, and which features fit together (2026-12-31)

On `4423a222`. More rare code of the card task and the settings store is in
`[cold]` (`resident.toml`): room for code 50,124 -> 70,812 B, common pages
free 6 -> 8. Some of it runs beside NOR writes. No page can be loaded while
the NOR is busy, wherever the caller lies: the whole busy time is inside
`atj2157_hal::nor` with interrupts masked, that module is a residency root
(`check-resident` follows it), and `the_nor_driver_is_a_residency_root` holds
both.

Every row is a build with the default features and those named. Limits: room
32,768 B, 4 pages, resident 61,440 B less 500 B, slot 2,027,520 B, stack
margin 4,096 B (nowhere near).

| Features | Room for code | Pages free | Resident | Slot | Fits |
|---|---|---|---|---|---|
| default | 70,812 B | 8 | 60,424 B | 1,892,352 B | yes |
| `remote` | 66,566 B | 8 | 60,588 B | 1,908,736 B | yes |
| `otp-entry` | 68,322 B | 8 | 60,456 B | 1,900,544 B | yes |
| `game-sound` | 68,368 B | 8 | 60,584 B | 1,892,352 B | room yes; beside the synth 23 lines of 18, five functions without a place |
| `seq` | 51,448 B | 6 | 60,712 B | 1,974,272 B | yes |
| `usb-audio` | 58,304 B | 7 | 60,728 B | 1,925,120 B | yes; `run_uac` does not load the overlay yet |
| `meas` (a tool) | 55,704 B | 6 | 60,464 B | 1,908,736 B | yes |
| `voice-rec` | 53,246 B | 6 | 61,096 B | 1,908,736 B | resident 156 B over; Speex's per-block functions are not counted yet |
| `jack` | 42,624 B | 5 | 61,016 B | 1,941,504 B | resident 76 B over; one `bindex` step 74 loads of 70 |
| `ir` (with `jack`) | 35,554 B | 4 | 61,200 B | 1,982,464 B | resident 260 B over |
| `ir`, `remote`, `otp-entry` | 29,142 B | 3 | 61,380 B | 2,023,424 B | no: room, pages, resident |
| ... and `game-sound` | 26,568 B | 3 | 61,540 B | 2,027,520 B | no |
| ... and `voice-rec` | 11,516 B | 1 | 62,052 B | 2,043,904 B | no |
| ... and `seq` | - | - | - | - | does not link: `idle-home` 12 B over its lines |
| ... and `usb-audio` | - | - | - | - | does not link: `idle-home` 268 B over |
| ... and `seq`, `game-sound` | - | - | - | - | larger than a slot |

All of them together do not compile on this tree (settings keys).

## Places for folders, new files and playlists; what is resident without need (2026-12-30)

`per-step` now also runs a folder's listing (`listing`: `count`, `index`,
`focus`, `rows`, `win`) and the playlists' desk (`lists`: `lread`, `lwrite`,
`lfolder`). On next-image 722123b3 they, and the books' `bindex`, were far
over: three functions of a folder entry's name lay on one line, and every
merge moved `create_entry` (6.7 KB, in no cluster). Two clusters, `dir-read`
and `make-entry` (hot.toml), and the `first` list of the bank `lists` hold
them now; order and lines are from a search over all traces.

| Kind | Loads before | Loads now | Lines of code | Limit |
|---|---|---|---|---|
| books `bindex` | 81 to 87 | 68 | 56 | 70 |
| books `bscan` | 88 | 70 | 59 | 88 |
| books `bconv`, the worst | 104 | 97 | 48 | 110 |
| `listing` `count` | 276 | 18 | 18 | 60 |
| `listing` `rows` | 99 | 39 | 31 | 60 |
| `listing` `win` | 152 | 23 | 23 | 60 |
| `lists` `lwrite` | 194 | 47 | 36 | 60 |
| `lists` `lfolder` | 204 | 92 | 55 | 100 (new) |
| `lists` `lread` | 305 | 110 | 59 | 120 (new) |

(Loads of the model, nothing measured on the player.) The cost: 7,880 B of
the room for code (52,326 B left) and one common page (6 free); resident
memory and the slot are as before. `next_set` (`dir-walk`) and `read_dir`
still meet in `lread`: for the last round, after the books and the tape.

Checks on 722123b3 with these places: `per-step`, `per-block`, `size`,
`check-resident`, `stack` (margin 9,428 B), `bank-run` with the emulated run,
both clippies, golden, `site`, `settings-matrix`; 3,923 workspace tests pass
and one fails, `the_nor_driver_is_a_residency_root`: it failed before this
work too, and next-image's ccc68ac2 has the cure. `bank-run` failed as well:
the faster JPEG code took `ycc` into its caller, so the emulator now runs
`orpheus_img::probe` from the bank `pictures`. Wanted on the player: a list
opened and a folder added beside music, no underrun (`lread` is about 20 ms
of line loads at 180 us each).

### The last round, with the books and the recorder (next-image 4b3aed64)

All runs traced anew (the books' steps are cut differently now, `rec-room` is
new). One search moved four sets at once: `dir-read`, `make-entry`, the
`first` lists of the banks `lists` and `books`; it started from the books
worker's order. `make-entry` also holds `memrchr` and what makes room ahead
of a recording. Literals are in the search's model now, so it is within a few
loads of the check for most kinds.

| Kind | Before | Now | Lines of code | Limit |
|---|---|---|---|---|
| `bconv`, an EPUB | 120 | 82 | 62 | 92 (was 110) |
| `bconv`, a text | 141 | 48 | 44 | the same |
| `bscan` | 218 | 65 | 56 | 75 (was 88) |
| `bindex` | 59 | 56 | 52 | 60 (was 70) |
| `bwrite` | 60 | 57 | 53 | 60 |
| `room` | 23 | 9 | 9 | 60 |
| `lread` | 123 | 100 | 56 | 120 |
| `lfolder` | 114 | 88 | 51 | 100 |

("Before": the new traces on 4b3aed64 with the books worker's order.) Joins:
58 at most. Room for code 46,572 B, 5 common pages free, resident 60,744 B,
slot 1,925,120 B, all as before the round to 30 B.

After the merge of dcd80ea6 and c44e07bd the same limits hold (the figures of
the table to one load). The Vorbis decoder no longer has a `header_packets`,
so `check-resident` failed there: `open-tables` holds `load_setup` in its
place, and the run `vorbis` is traced anew. Room 46,230 B, 5 pages free, slot
1,933,312 B (one page of constants more, not from the places), stack margin
9,172 B.

### The ten largest resident items that no interrupt or fault reaches

From the relocations of the image (`needed` is what the vectors, the RT
executor's entry, the timers, the pager and the NOR's writes reach: 16.6 KB
of the 44.6 KB of code and constants). "Image" counts against the 61,440 B;
"RAM" is what the stack would get. The audio task has a deadline, but it is
a task: it may fault, and every decoder but MP3 runs paged. Nothing here was
moved.

| | Item | Image B | RAM B | Who needs it, and what moving it costs |
|---|---|---|---|---|
| 1 | constant pools `.rodata.cst4/8/16/32` | 5,056 | 5,056 | Read by paged code almost only (speech, Opus, AAC, synth, MP3). The linker merges them for the whole image. Paged as they are they would meet the tables of Opus and the synth in the 16 lines for constants: needs a run of `per-block` and the player |
| 2 | `audio::SERVER` (`.data`) | 5,008 | 0 | 28 bytes are not zero |
| 3 | `orpheus_codec_mp3::tables::TABS` | 4,328 | 4,328 | MP3's Huffman tables, every granule; 5 of the 16 lines for constants |
| 4 | `media::BROWSE` (`.data`) | 3,616 | 0 | 196 bytes are not zero |
| 5 | `services::UI_BROWSE` (`.data`) | 3,616 | 0 | the same |
| 6 | `mp3::synth::synth::<i16, 2>` | 2,068 | 2,068 | MP3 in stereo, every frame. The playback clusters take all 32 lines, so it costs loads per frame |
| 7 | `dsp::eq::Tone::process` | 1,696 | 1,696 | every block while bass or treble is set |
| 8 | `services::UI_TEXT` (`.data`) | 1,556 | 0 | 4 bytes are not zero |
| 9 | `dsp::eq::Equalizer::process` | 1,508 | 1,508 | every block while the equaliser is on |
| 10 | `memmove` | 1,416 | 1,416 | called from everywhere; the first to leave alone |

Next: `mp3::synth::synth::<i16, 1>` (1,308 B, mono files only, so it could
share the lines of its stereo twin), `synth_pair` (1,184 B), `G_WIN` (960 B),
`u64_div_rem` (864 B, no caller in an interrupt).

Cheapest first: the `.data` items. `.data` is 15.8 KB, nearly all zeros. Its
first values could lie in the paged constants and be copied at start-up
(what runs before the pager would have to stay out), or the four statics
above start as zeros and get their values in `main`. That is up to 13.8 KB
of image for no cost while running, but no byte of RAM.

## Per codec

No decoder code is in a bank, cold parts included: MP3, FLAC, WAV, Vorbis,
Opus, Speex, WavPack, APE, ALAC, AAC, MP4 container, synthesiser. The card
task opens the next file while the last one plays (gapless join), so opening,
headers and seek tables have a deadline too. `alac-frame` now lies on the
lines of `mp3-frame` (before, it shared 5 with `play-pcm`). AAC's 20 lines do
not fit beside the playback clusters.

## Checks run

On the merged tree with `photos` (firmware image of `4c41bf9b`, host tests of
`444dc02e`, which changes no firmware source), passed: host tests of the
workspace, golden images, `settings-matrix --check`, `site --check`, fmt and
clippy of both workspaces (the firmware also with `ir,remote`), the firmware
build with `size --check`, `stack --check`, `check-resident` and `bank-run`
(static, emulated, other slot).

`tests/banks/frames.py` was run for the photo screens only; the other
screens' figures are from the merge `69338ce3`. `proto_records` was fuzzed for
60 s before the merges, not again. Not run: the full gate, the other fuzz
targets, ASan, coverage, the browser build. Nothing ran on a player.

## Not covered

* The firmware with banks has not run on a player. Only `bankjump` has.
* `stack --check` stops at `audio::chores` and `Server::serve` (`bank_jobs` in
  stack.toml). These jobs do reach banks, so their cost in a change of bank
  and its line loads counts against the chore budgets; not measured.
* The emulated run executes few of the banks' branches (`bank-run --static`
  checks all of them), and has no clocks, timing, NOR errors or real
  interrupts: the RT executor's interrupt is entered by the script, and what
  it polls there is the script's choice of banked and common functions, not
  the card task itself.
* Three functions left their `hot.toml` clusters when they were renamed, some
  time before PG-4: `audio::prepare` (now `Apart<…prepare…>::poll`, 688 B),
  the methods of `WindowSource` (236 B) and the USB task's poll (2.6 KB).
  Putting them back moves the playback clusters, whose places were measured
  on the player: to do with `dev prof --faults`.
* `play-fill` shares one physical line with each decoder's cluster (as in the
  integration image): the clusters of playback need 33 of the 32 lines since
  AU-6. Not measured what a refill costs now.
* `play-pcm` (5 lines), `lossless-cold` and `window-fill` must fit their
  places in `hot.toml`: one byte over a line and up to 32 KB per hole stay
  empty. It happened three times in these merges. `cargo xtask build` prints
  "code window left empty before starts_over clusters": 9,216 B is normal.
* The viewer's key handling (`event_of` of `PictureScreen`, 1,904 B) stays
  common: the compiler puts an address into it that a bank cannot move.
* Which physical lines two banks that alternate use was not tuned.

## Checks wanted on the player (after the lead's review)

1. Start, `status`, the start-up log; `dev prof` for bank changes per second:
   idle Home, each app, and 0 in steady playback of every format.
2. Line loads of idle Home and of music against the image before (`dev prof
   --faults`): the constants of the cluster `idle-home` moved.
3. AAC, ALAC, WavPack and APE: underruns, and `dev prof --faults` of AAC and
   ALAC; gapless joins between formats.
4. Playlists with music playing: a big folder into a list, screen and USB
   responsive, no watchdog reset; then a list played, Delete file….
5. `dev update` onto the inactive slot, and the on-player Update screen with
   music playing: both run from the bank `system` between the NOR's erases.
6. The first start: the library is built again (version 3), so that `.m4a`
   files get their tags. Note how long it takes on the owner's card, with and
   without music playing. "Recently added" is by file date afterwards.
7. Speed at 0.5×, 1.5× and 2× with MP3, FLAC and AAC: underruns. Stereo Opus
   must show 1.0×.
8. Photos: docs/status-inbox/AU-14b.md, "Device checks"; and moving the focus
   on Home with a wallpaper while music plays: no underrun, no change of bank.
9. Storage care, authenticator, games (Bricks with music), Books with reading
   aloud, pictures with music: no fault, no underrun.

## Open questions

* After the release image, a package of its own (lead, 2026-12-30): the four
  `.data` statics of the list above out of the image. `.bss` is at 141,980 of
  147,456 B, so 13.8 KB more there breaks its budget although the RAM taken
  stays the same: `budgets.toml` then gets one figure, `.data` + `.bss` +
  resident code (the RAM taken before the stack), with the measured numbers
  in the same commit, not a higher limit for `.bss`.
* What makes room for `jack` and `ir`: the remote's parsers and screens into a
  bank (32 KB of common code), then one more common page and about 100 B of
  resident memory. Photos and the authenticator's text entry come first.

### PG-4, 2026-12-31: the slow voice of 97aa4ae9, and a check that finds such places

* **Cause** (the device agent's profile and the images in the emulator agree):
  `firmware::speech::tap`, called for every frame, was in no cluster. 344 B
  more in front of it put it from line 2 onto line 3, the mixer's. The image's
  own `speech::alone`, 3,072 frames, loads 12,303 lines in 97aa4ae9, 19 in
  ac26c5d4, 11 with the fix.
* **Fix**: `tap` and `tap_played` in `speech-out` (277853a7).
* **Check**: `xtask/src/loops.rs`, in `stack --check` and `per-block`. It reads
  the loops from the image, so a new function needs no entry to be found. It
  fails on 97aa4ae9 and on 31dea922, with the same four functions: `tap`,
  `tap_played`, `Edge::risen` (every frame of a fade-in, lucky so far) and the
  fold in `channel::shape` of AAC (a window backwards; on a line of
  `aac-frame` already). The last two have places now, in the last lines of
  `play-pcm` and `aac-frame`: no line more.
* **Open: what the check does not see.** Calls through pointers, and the
  loops of futures that `[loops] futures` does not name; in 48b5ca9e that is
  79 calls and 97 futures and closures. `stack --check` and `per-block` say
  both numbers with every result, `per-block --loops` lists the futures. The
  ones that matter are the recorder's and the tape's: `rec::record` and
  `tape::capture` call `tape::capture_half`, `tape::feed_radio` and
  `Splitter::push` once per DMA half. By reading the layout of 97aa4ae9 these
  three share no line with their callers, which the next link may change. To
  close it, name those loops in `[loops] futures` and give what then fails a
  place or a `[[once]]`.
* Not run: anything on the player.

### PG-4, 2026-12-31: preparing the next song, and traces that were a day old

* **Open, first: the check cannot tell when its traces are older than the
  code.** That is how the step below passed. A cheap way (lead): keep a hash of
  the sources of the traced crates beside each trace, and fail when it differs.
* **Found**: in 48b5ca9e the step that prepares an ALAC file loads 254 lines
  (budget 60), and the check passed. Its traces were of 2026-12-30; since then
  a preparation reads the tables of an MP4 file ahead (86704b94), and the
  traces had none of those calls. All traces are made anew from 37f2fd92.
* **Cure**: `View::range` and `View::copy_to` on line 2 instead of 3, by the
  order inside `play-bits`; nothing outside that cluster moves. ALAC 69 -> 51,
  Vorbis 58 -> 36, MP3 53 -> 31 loads for a whole preparation (37f2fd92 before
  and after, emulated; not measured on the player).
* The tracer names a table by what is read most, not by what is read first
  (`regress_a_table_was_taken_for_the_text_before_it`).
* **Was clear by luck**: `Track::tables` (1,016 B, 551 calls in the join of an
  M4A) was in no cluster. On lines 27-28 it cost the 254 loads; wp/rest moved
  it to 29-30, MP4LONG's first commit back (M4A's join 593 loads of 150). It
  has a place now (`mp4-tables`, 29; 8 B free, more ends the build), and
  `[[chance]]`, which had let it pass on 29-30 only, has no entry left.
* **Next for the tracer**: an M4A with a cover; what the playing decoder
  evicts between two steps of a preparation (the player counted 334 to 502
  loads for ALAC over all steps, the trace of it alone has 69).

### PG-4, 2026-12-31: one way round the playback loop, by hand, and traces of one look

* **Traces made anew** on e97c8dfe: a step is one look at the next song
  (`find`, `prepare`), with the calls the firmware makes for it
  (`Volume::read_near` on a copy of the handle, `File::go_on`, `File::run`).
* **`log_due`, asked after every block, had no place**: on line 31 with
  `play_file`'s loop, two line loads a block in every format, in 48b5ca9e and
  8a4c4e5b too. Now in `play-pcm`, and in the per-block check's list (the loop
  check does not look into `play_file`, a future). Calculated, not measured:
  FLAC hands out 256 frames a block, so up to 375 loads/s at 48 kHz.
* **Open, after the release: `playlists::busy`** (through
  `Server::has_job`) is asked after every block too, is `[cold]` and lies on
  line 5. There it meets, two loads each time: `Decimator::process` above
  48 kHz (every block, up to 750/s for FLAC at 96 kHz), the time stretch at
  another speed, and once a packet or so Vorbis' `Reader::next`, ALAC's
  `Track::next` and Speex. FLAC and MP3 up to 48 kHz at 1x: nothing. The cure
  is a flag asked instead. A place on line 4 (`play-bits`) was built and
  dropped: it cures all but Vorbis and Speex, which run line 4 as well, needs
  two exceptions in the check and moves 352 functions instead of 197. The
  per-block check does not list it yet.
* **Read by hand for FLAC, the ordinary way round** (no chore, refill or
  change): the audio task's poll and the futures down to `play_block`, the
  half's wait and `Room`, the decoder's hand-out, `Feeder::run`, `after_block`,
  `chore_due`, `reader_check`. Up to 48 kHz no other two
  share a line. `on_dac_dma`,
  `irq_dispatch`, `on_rt` and the wakers are resident.
* **Not cured, small**: once per FLAC frame (12/s) the CRC tables `T8` and
  `T16` take lines 0 and 1, of which `play_file`'s loop uses 0; once a second
  `Server::feed` (19), `next_check` (29) and, when an A-B repeat jumps,
  `Flow::of` (7); four times a second the `rt_beat` task (29); once a second
  the turn's `rest_until` (14-15, FLAC's lines).
* **Checks** (e97c8dfe with this): resident 60,896 B, bss 142,156 B, margin
  8,212 B; size, check-resident, stack, per-step, per-block, bank-run static
  and emulated, 327 xtask tests, fmt, clippy (xtask, conformance) pass. 197
  functions lie on other lines, no cluster moved. Not run: the other workspace
  tests, same-bytes, the site, anything on the player.
