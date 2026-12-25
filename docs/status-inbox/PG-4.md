# PG-4: code banks, and the finished features on (2026-12-25, branch `wp/room`)

Design and as-built description: docs/plan/02-architecture.md §3.7.

## What was done

* **Code banks.** The last 16 of the 128 code pages are a window that up to 15
  groups of code share. Five are used: `books`, `games`, `pictures`, `system`
  (authenticator, updates, storage care, USB Drive, Bluetooth and clock
  screens, steps) and `dev` (the developer channel's tests).
* **On in the firmware now**: `playlists`, `wavpack`, `ape`, `alac`, `aac`.
  Still off: `jack` (fits, see below) and `usb-audio`.
* **Checks**: `stack --check` fails when an interrupt handler or a function
  with an audio deadline reaches a bank, or when more than 16 changes can
  nest; `size --check` has floors for the room in the slot and for free common
  code pages. STATS and `dev prof` count bank calls and changes.
* **The finished slot image is checked before a player sees it** (`cargo xtask
  bank-run`, two steps of the gate): all 10,017 long branches of the five banks
  lead where the linker's do. Then the image runs in an emulated Cortex-M4 with
  the NOR, DMA and MPU modelled. All of it passed: the start-up to the
  executor; all 703 banked functions called from thread mode and back; an
  interrupt at 507 points inside banked code that calls other banks (the
  results stay right); 16 changes nested; five wrong jumps, each ending in the
  right fault record; the other slot with an image without banks, and back.
* **`hot.toml` names constants by what refers to them** (`constants_of`);
  `check-resident` fails on a pattern that matches nothing. 46 such patterns
  and 29 names of constants went; no code cluster moved. The settings tables had
  shared two physical lines again and now share none.
* **Found on the way, fixed with tests**: fault records lost the MemManage
  status and address; playlists and the Jack tools polled the UI from the RT
  executor (docs/regressions.md).

## Do not install before this is merged

**`b583aef1` on `wp/au12b-device` (AU-12b: a long playlist job rests between
its pieces).** It fixes a fault that `playlists` brings with it: a big folder
put into a list keeps the screen, USB and the watchdog's feeding from running
for minutes. `wp/room` does not have it. Merging the two conflicts in
`docs/regressions.md` and in the firmware's `audio.rs`, `jack.rs`,
`playlists.rs`, `pool.rs` and `uac.rs` (`git merge-tree`). In `playlists.rs`
both changed the same two waits: keep `rest()` of `wp/room`, it also covers
the UI's full queue.

## Numbers

| | Before banks | Now | With `jack` too |
|---|---|---|---|
| Room for code | 10,273 B | 77,918 B | 48,160 B |
| Common code pages (112) | – | 103 needed, 9 free | 107 needed, 5 free |
| Resident image (budget 61,440 B) | 59,872 B | 60,288 B | 61,000 B |
| `.bss` | 139,464 B | 139,120 B | 139,248 B |
| Slot (2,093,056 B) | 1,630,208 B | 1,769,472 B | 1,843,200 B |
| Stack margin (floor 4,096 B) | not noted | 13,252 B | 12,212 B |
| Changes of bank nested (limit 16) | – | 4 | 4 |

"Before" is the firmware with speech and Books, without the five features.
The `jack` column was measured before three list titles (140 B) became common.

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

The lists and the reader look high because the simulator passes its loop 8 to 14
times for each frame that changes something; one pass makes at most 3 changes
(48 µs at 144 MHz). Stopwatch, Steps and USB Drive drew nothing new in the
test and made 1 change per pass. The list titles made another 2 to 3 per pass
until they became common. Calls by link address inside a bank: one per row
handed to the picture scaler, 160 for the test picture, in the card task.

Limits of the count: the host inlines differently, and code that only the
firmware has is not in it (reading aloud: one change per pass, by reading).

## Per codec

No decoder code is in a bank, cold parts included: MP3, FLAC, WAV, Vorbis,
Opus, Speex, WavPack, APE, ALAC, AAC, MP4 container, synthesiser. The card
task opens the next file while the last one plays (gapless join), so opening,
headers and seek tables have a deadline too. `alac-frame` now lies on the
lines of `mp3-frame` (before, it shared 5 with `play-pcm`). AAC's 20 lines do
not fit beside the playback clusters.

## Checks run

Passed: host tests of the workspace with golden images, `settings-matrix
--check`, `site --check`, fmt and clippy of both workspaces, the firmware
build with `size --check`, `stack --check` and `check-resident`, and
`proto_records` fuzzed for 60 s (3.4 million runs). Not run: the full gate,
the other fuzz targets, ASan, coverage, the browser build.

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
* Which physical lines two banks that alternate use was not tuned.

## Checks wanted on the player (after the lead's review, with `b583aef1`)

1. Start, `status`, the start-up log; `dev prof` for bank changes per second:
   idle Home, each app, and 0 in steady playback of every format.
2. Line loads of idle Home and of music against the image before (`dev prof
   --faults`): the constants of the cluster `idle-home` moved.
3. AAC, ALAC, WavPack and APE: underruns, and `dev prof --faults` of AAC and
   ALAC; gapless joins between formats.
4. Playlists with music playing: a big folder into a list, screen and USB
   responsive, no watchdog reset; then a list played, Delete file….
5. `dev update` onto the inactive slot, and the on-player Update screen with
   music playing: both run from the bank `system` while the NOR is erased.
6. Storage care, authenticator, games (Bricks with music), Books with reading
   aloud, pictures with music: no fault, no underrun.

## Open questions

* `jack` fits. Speed and ir come first in the lead's order and are not merged;
  with `jack` 440 B of resident memory are left for them.
