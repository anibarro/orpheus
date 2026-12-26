# SEQ-FW: the Sequencer in the firmware (2026-12-25, branch `wp/gamesnd`)

Firmware feature `seq`, **off. Nothing of it has run on a player**: every
statement about timing below is from counted costs or from the code. Design
and as-built description: docs/plan/05-ui-apps.md §7.16, "SEQ-FW".

## Why it was not wired

Engine 62 KB + project 36 KB + player 4 KB = 102 KB, more than the mode pool
(78,488 B with playlists); no room for its code before PG-4; saving and the
MIDI export wanted the whole file in one buffer; nothing said how the screens
and the card task share a project.

## Done

* **`orpheus-seq`**: no delay line in a build without `delay`; files read and
  written, MIDI and WAV exported, in pieces; engine and project made in place.
* **`orpheus-apps`** `seq::desk` (requests, one at a time) and `seq::card`
  (files), host-tested, used by the simulator and the firmware. The screens
  work without a project at hand and with late answers.
* **`fw/firmware/src/audio/seq.rs`**: the mode in the card task: the player
  and the card work take turns; an open project takes the pool; anything else
  that needs it saves and closes the project. `seq status` on the developer
  channel.
* **Bank `seq`**: screens, files, exports and the card half. **Common, because
  they have a deadline**: `audio::seq::run` and `player`, `plan_piece`,
  `render_piece`, `after_piece`, `orpheus_seq::player`, the synthesiser.
  `stack --check` fails if the player reaches a bank. While a piece is due
  the card half is polled every 20 ms at most, so the task's other wake-ups
  change no bank.
* `Governor::plan`, `Governor::measured` and `Engine::set_fx_enabled` are
  `inline(always)`: with a second caller they left MIDI playback's per-piece
  code, and `stack --check` found its cluster 3 lines over its budget. About
  1 KB twice; MIDI's code is as before.

## In SEQ-2's row and missing in the simulator too

MIDI clock out over USB and its setting (the clock itself is built; no FIFO
is left, 06 §2.7); micro-timing before the step; the choice of the project
folder. None was built here.

## Deviation

"Exports as chores that rest beside music": they rest as chores do, but not
beside music. Engine and project need the pool a decoder needs. Music ends
an export, without a file.

## The worst case per block

A piece is 96 frames, 2.2 ms. Costs are those measured for MIDI on a player
at 144 MHz (`load::PLAYER`), cycles a frame; 3,265 are 100 % of 144 MHz,
6,531 of 288 MHz.

| | |
|---|---|
| Engine with nothing sounding | 245 |
| 16 voices, synth / the dearest drum | 280 / 737 each |
| Reverb; chorus (unused); delay (not in the build) | 671; 0; 0 |

| `orpheus-seq/tests/load.rs` | Mean | Most | Voices | With the governor |
|---|---|---|---|---|
| Drum demo | 53 % of 144 MHz | 109 % | 7 | whole, 288 MHz at times |
| Demo song | 123 % | 224 % (112 % of 288 MHz) | 15 | **without reverb 98.8 % of the time, fewer voices 92 %**, at least 6; 114 notes cut in 60 s |
| Densest project (every step, 4 ratchets, chords, 240 BPM) | 232 % | 263 % (131 % of 288 MHz) | 17 | at least 7 voices |

The step player's own cost is not in the table. Counted with callgrind on the
host: 7 instructions a frame for the demo song, 15 for the densest project
(0.4 % of all), but they fall on the piece in which a step starts: about
40,000 for one step of the densest project. An M4 needs more, as they are
64- and 128-bit sums; the PCM ring carries it.
When late, in this order: clock up to 288 MHz, reverb off, voices faded down
to 2, and after 5 s in which nothing helps the project stops.

The song is thinned for most of its length although its mean would fit:
the governor sheds at each peak and gives back only after a calm stretch, as
it does for MIDI. It counts calm in pieces of up to 256 frames and the
Sequencer renders at most 96, so here it gives back up to 2.7 times sooner
than its constants say.

## Card

A save is written beside the old file and renamed. Cut off at every sector
write in turn: FAT32 2 of 27 places, exFAT 1 of 19, leave neither file (between
the two directory writes of the rename); everywhere else the old or the new
project is there, whole.

## Numbers

Merged with integration-2026-12 at a5eacb9e; measured at commit 3eaa83be
(after it only a test, two goldens and documents changed). Budgets not
touched.

| | Budget | Both off | `game-sound` | `seq` | Both on |
|---|---|---|---|---|---|
| Resident | ≤ 61,440 B | 59,336 | 59,488 | 59,624 | 59,784 |
| `.bss` | ≤ 147,456 B | 139,712 | 139,920 | 140,424 | 140,624 |
| Stack margin | ≥ 4,096 B | 13,380 | 13,132 with the line of GAME-SND.md, else fails | 12,364 | not judged (below) |
| Room for code | ≥ 16,384 B | 58,236 | 56,668 | 34,018 | **674: fails** |
| Common code pages free | ≥ 4 | 7 | 6 | **4: none to spare** | **0: fails** |
| Slot | 2,093,056 B | 1,810,432 | 1,810,432 | 1,916,928 | 1,949,696 |
| Changes of bank nested | ≤ 16 | 4 | 4 | 5 | 5 |

* The default image against a5eacb9e: +40 B resident, −8 B of stack margin,
  +718 B of room for code (MIDI without the delay line's code).
* Bank `seq`: 63,662 of 131,072 B.
* **Both on do not fit.** Most of that is not code: 41,984 B of the code window
  stay empty before clusters that start at a line of their own
  (`starts_over`), 11,264 B with `seq` alone. The order of the clusters in
  `hot.toml` decides that. A build with both also fails `stack --check` for
  the reason in GAME-SND.md.
* Two of the bank's functions stay common (`KeysScreen`'s events, 1,448 B;
  `push_lock`, 356 B): the linker step cannot move them.
* Changes of bank a frame (`tests/banks/frames.py`; limit 20): list 10, grid
  16, grid while playing 13, keys 8, transport 16.
* The first link had a stack margin of 5,164 B: the MIDI export (1 KB) was
  moved by value six times in one frame. It stays in place now.

## For whoever owns `hot.toml`

Not edited. `synth-render` and `synth-inner` cover the engine and `pace_rest`
here too. Wanted when this is measured: a cluster `seq-inner` right after
`synth-inner` with `firmware::audio::Apart<firmware::audio::seq::player::*>`,
`firmware::audio::seq::plan_piece`, `render_piece`, `after_piece` and
`orpheus_seq::player::Sequencer>::render_i16`, `latch`, `emit`, `push` and
`orpheus_seq::player::scaled_frames`. It never runs together with
`audio::synth`, so it may share the lines of `synth-block` and `synth-note`'s
MIDI part. `latch` and `scaled_frames` run once a step, not once a piece.

## Checks

Both packages, on the merged branch.

| Check | Result |
|---|---|
| `cargo test --workspace` (goldens without bless) | 3,230 passed, 0 failed, 14 ignored |
| After it: golden `seq_exporting` added (looked at), goldens again; xtask's tests | 3 passed; 239 passed |
| fmt and clippy, workspace and `fw`; `orpheus-apps` with `seq`, `game-sound`, both; firmware with both features | pass |
| `settings-matrix --check`, `site --check` | pass |
| `size --check`, `stack --check`, `check-resident`: both off, `seq` | pass |
| The same with `game-sound` | `stack --check` **fails** without the line in GAME-SND.md, the rest pass |
| The same with both features | `size` and `stack` **fail** |
| `bank-run` with `seq`, Unicorn 2.1.4 | pass: 849 functions of 6 banks, 423 preemption points. "The other slot" not run (no `--unbanked` image) |
| Fuzz `seq_load`, 150 s | no finding, 160,279 runs (nightly-2026-11-05) |
| On the player; the complete gate; ASan, Miri, coverage | **not run** |

## For the lead: on the player (volume low; no recording of the room)

Build with `--features seq`; back up the card's `/.orpheus/seq/` if it exists.

1. Sequencer from Home: the list appears; New project; set steps; play. Note
   `seq status`: `piece_us=` (the longest render) against 2,177 µs a piece, `held_us=` (the longest
   wait for the screens; the ring holds 35–70 ms), `load=`, `lvl=`. `underruns=` must
   not move.
2. Play with the screen off for 10 minutes, then edit while it plays: every
   screen, held keys, the mixer.
3. Save while it plays: any gap? Reset in the middle of a save (`dev reset`,
   20 times): the project is there each time.
4. A dense song (chords on both synth tracks): what is left of it by ear, the
   clock, `load=`. This is where the model says the reverb goes.
5. Music playing, open a project: the music stops with its place kept. Play
   music from Home: the project is saved and closed; the Sequencer shows its
   list.
6. Radio on while it plays: the project stops, no noise. A timer rings while
   it plays: heard, and the project still open.
7. Plug in USB storage while it plays: saved, the card handed over in time.
8. Export WAV and MIDI: how long; the UI stays usable; then stop one with Play:
   no file. Compare the MIDI file with the simulator's of the same project.
9. Battery saver: it plays, sheds, does not stop.
10. Power off with an edited project open: saved at the next start.
