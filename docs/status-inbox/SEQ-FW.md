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
| Demo song (rearranged 2026-12-26) | 64 % | 114 % (57 % of 288 MHz) | 10 | whole, 288 MHz at times; whole too if everything costs a tenth more |
| Densest project (every step, 4 ratchets, chords, 240 BPM) | 232 % | 263 % (131 % of 288 MHz) | 17 | at least 7 voices |

The step player's own cost is not in the table. Counted with callgrind on the
host: 7 instructions a frame for the demo song, 15 for the densest project
(0.4 % of all), but they fall on the piece in which a step starts: about
40,000 for one step of the densest project. An M4 needs more, as they are
64- and 128-bit sums; the PCM ring carries it.
When late, in this order: clock up to 288 MHz, reverb off, voices faded down
to 2, and after 5 s in which nothing helps the project stops.

A song that needs too much is thinned for most of its length even if its mean
would fit: the governor sheds at each peak and gives back only after a calm
stretch, as it does for MIDI. It counts calm in pieces of up to 256 frames and
the Sequencer renders at most 96, so here it gives back up to 2.7 times sooner
than its constants say. The project's screens say so: "Busy: reverb off",
"Busy: fewer notes", once each in a play.

"Tram Lights" was such a song (224 % of 144 MHz, 112 % of 288 MHz). Same
patterns, bass and tempo; now no reverb, the piano with two operators, triads
and a 0.1 s release, a shorter crash and only one, no closed hat where an open one sounds,
fewer shakers. It is drier than before; on the player, which has no delay
effect either, it has no effect at all.

## Card

A save may lose the last change, never the project. It writes `SEQnn.NEW` and
syncs, renames the file of before to `SEQnn.OLD`, the new one to `SEQnn.OSQ`,
syncs, and removes the old one. The list and opening take the newest whole one
(CRC) and put the names right. Tested with the writes ending at every point of
a save, and for each of them at every point of the recovery, through the list
and through opening:

| | Cuts of the save: old / new project found | Cuts of the recovery |
|---|---|---|
| FAT32, second save / first | 14 / 23; none or new / 12 | 516; 300 |
| exFAT, second save / first | 11 / 16; none or new / 9 | 282; 656 |

No project in none of them (but for a first save not finished, which had
none before).

**The cause was `orpheus-fs`'s `rename`**: it deleted the old name before it
wrote the new one. It now writes the new name first; a file that is replaced
gets the new content's clusters in one sector write. For a moment two names
share clusters, which the crate had avoided so far: both are marked in a spare
bit of their entry, and clusters of a marked entry are never freed. The
power-cut test therefore accepts shared clusters **between the two names of a
rename that was cut off, and nowhere else**; after such a cut a computer's
`fsck` reports them. On exFAT, where the replaced file's entry crosses a
sector in one place of 16, a cut can still leave the new file under its old
name only; the callers here look there.

Who used `rename` in this way:

| | Before |
|---|---|
| Tape: a song recorded again (`….part` over the old song, `/Recordings/Radio/…`) | the song gone, both copies |
| IR remote: removing a favourite | all favourites gone |
| Sequencer: projects, exports | the project gone; an export gone |
| Everything else | does not rename: playlists append and overwrite in place, settings are in the flash |

Not changed, found by reading, not tested: files written over with
`OpenMode::Truncate`, without a second copy. A cut leaves them empty or cut
short: `queue.bin` (the queue), the step history, the Jack presets, a game's
save and a book's position when their length changes. Library, caches and
layouts of Books are written so too, but are made again.

**With FS-CUT (`wp/uifix`, 28b5b864)**: that package left `rename` as it was
("What is left: `rename`") and this one changes little else, so they add to
each other. The one overlap is the fault below, which both fix; there FS-CUT's
fix should stay. Both together, conflicts resolved in a scratch copy: all tests
of `orpheus-fs` pass, `powercut_every` and `powercut` included. At the merge:

* `dir.rs`, no conflict shown but it does not compile: `mark_twin` and
  `retarget` use `exfat_set` in place of `exfat_fix_checksum`, and the
  `flush_kinds` call in the folder's growth goes.
* `file.rs`, one conflict: the mark's bit is cleared inside `exfat_set`.
* `tests/powercut.rs`: `check_after` has a fourth argument, `&[]`.

A second fault found by the same tests: a folder that grew into another
sector of the FAT could be cut off with its chain leading into a cluster still
marked free. Fixed, with a test. It was in every version before.

## Numbers

Merged with integration-2026-12 at a5eacb9e; the first table at commit
3eaa83be, the second with the new save, the renames and the message. Budgets
not touched.

| | Budget | Both off | `game-sound` | `seq` | Both on |
|---|---|---|---|---|---|
| Resident | ≤ 61,440 B | 59,336 | 59,488 | 59,624 | 59,784 |
| `.bss` | ≤ 147,456 B | 139,712 | 139,920 | 140,424 | 140,624 |
| Stack margin | ≥ 4,096 B | 13,380 | 13,132 with the line of GAME-SND.md, else fails | 12,364 | not judged (below) |
| Room for code | ≥ 16,384 B | 58,236 | 56,668 | 34,018 | **674: fails** |
| Common code pages free | ≥ 4 | 7 | 6 | **4: none to spare** | **0: fails** |
| Slot | 2,093,056 B | 1,810,432 | 1,810,432 | 1,916,928 | 1,949,696 |
| Changes of bank nested | ≤ 16 | 4 | 4 | 5 | 5 |

| 2026-12-26 | Both off | `seq` |
|---|---|---|
| Resident; `.bss` | 59,336; 139,744 B | 59,624; 140,456 B |
| Stack margin | 13,364 B | 12,348 B |
| Room for code | 57,246 B (−990) | 34,790 B |
| Common code pages free | **6** (7 before) | 4: none to spare |
| Bank `seq` | – | 68,042 of 131,072 B |

`game-sound` alone and both features together were not built again.

**After the merge of integration-2026-12 at 561f5d89 `seq` does not link**:
113 pages of common code, 112 there are, 44,032 B of them empty before
clusters. The layout of `wp/room` (4370858f, `at_lines`) wins that back; tried
in a scratch copy of both branches merged:

| | Merged, this `hot.toml` | With `wp/room`'s, `PcmOut::account` taken out of `play-pcm` for the trial |
|---|---|---|
| Default | all checks pass; 5 pages free, room 47,734 B, resident 59,440 B, margin 13,108 B | not built |
| `seq` | **does not link** | 5 pages free, room 45,740 B, resident 59,736 B; `size` passes, `stack` fails for the function taken out |
| `game-sound` | 5 free, 46,172 B; `stack` fails without the line in GAME-SND.md | not built |
| Both | **does not link** | 5 pages free, room 43,116 B, resident 59,896 B; `size` passes, `stack` fails for that and the line in GAME-SND.md |

Without the trial's change the build stops: `play-pcm` is 28 B over its five
lines with `seq`, 68 B with both. So both features fit once whoever owns
`hot.toml` finds 68 B there and adds the line in GAME-SND.md.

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

Again on 2026-12-26 with the save, the renames, the demo song and the message,
before the merge of 561f5d89:

| Check | Result |
|---|---|
| `cargo test --workspace` | 3,235 passed, 0 failed, 14 ignored |
| `regress_rename_cut_off_loses_the_file` (567 cuts on FAT16, FAT32, exFAT), `regress_a_folder_grown_into_a_free_cluster` | pass; each fails on the code before |
| Goldens: 8 changed (the lead track's sound has another name and release), `seq_thinned` added in both looks | looked at |
| fmt, clippy (as above, without `game-sound`), `settings-matrix --check`, `site --check`, xtask's tests | pass |
| `size --check`, `stack --check`, `check-resident`: default, `seq` | pass |
| `bank-run` with `seq` | pass |
| On the player; the complete gate; ASan, Miri, coverage, fuzzing | **not run** |

After the merge: `cargo test --workspace` 3,261 passed, 0 failed, 14 ignored
(goldens included); fmt, clippy (workspace, `fw`, firmware with both
features), `settings-matrix`, `site`, xtask's tests pass. Firmware: the table
under "Numbers"; `bank-run` was not possible, as `seq` does not link.

## For the lead: on the player (volume low; no recording of the room)

Build with `--features seq`; back up the card's `/.orpheus/seq/` if it exists.

1. Sequencer from Home: the list appears; New project; set steps; play. Note
   `seq status`: `piece_us=` (the longest render) against 2,177 µs a piece, `held_us=` (the longest
   wait for the screens; the ring holds 35–70 ms), `load=`, `lvl=`. `underruns=` must
   not move.
2. Play with the screen off for 10 minutes, then edit while it plays: every
   screen, held keys, the mixer.
3. Save while it plays: any gap? Reset in the middle of a save (`dev reset`,
   20 times): the project is there each time, the old or the new one.
4. The demo song "Tram Lights": `lvl=0` to its end, no message; it is
   thinned when `load=` (smoothed) passes 55 %; the model has 57 % at the
   fullest moment. Then a dense song (chords on both synth tracks, reverb
   sends): "Busy: reverb off" once, what is left of it by ear, the clock.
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
