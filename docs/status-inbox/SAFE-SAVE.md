# SAFE-SAVE: small files are replaced whole (2026-12-26, branch `wp/gamesnd`)

Host tests, the simulator and the firmware's build and static checks only:
**nothing was run on a player.**

## What it is

Files with something of the user's were opened with `OpenMode::Truncate` and
written anew. A power cut (or a full card) in between left them empty or cut
short. `orpheus-fs` now has one way to replace a small file:
`Volume::save(path, data)`, `save_step` for the same in steps beside music,
`replace` for content that comes in pieces. New clusters → flush → the entry
in one sector write → flush → the old clusters are freed. No second name, so
nothing to recover when a file is opened. Order and rules: `orpheus-fs`
README, "Write ordering and power cuts".

* **In place** only where the volume itself sees that one sector write does it
  (same length, at most 512 bytes, or the bytes that differ within one
  sector). `Volume::rewrite` has the same rule now; it used to take longer
  files. Books' positions (460 bytes) are within it.
* **The checks when reading stay** (CRC, magic): a card may damage the sector
  it writes when the power goes.
* **An error frees the new clusters and leaves the old file.** Every single
  write was refused, once and for good (`tests/replace.rs`).
* **A handle from before is refused** (`NotFound`), never given another file's
  bytes. The volume remembers the last 12 replaced files. A handle not used
  while more were replaced would be refused too: a paused song is kept
  (`Volume::keep`, the paused loop).

## Where

| Used for | How |
|---|---|
| Queue (`queue.bin`), bookmarks and resume place (`player.bin`), step history | `save`, `save_range` |
| Jack generator presets, IR remote favourites | `save` |
| Games: saves, scores | `save_step`, a step per piece of card work |
| Sequencer projects | `replace`, in pieces; the recovery with `.NEW`/`.OLD` is gone |
| The simulator's writers of the same files | `save` |

| Left out | Why |
|---|---|
| Playlists, battery log, step trace | only appended to, or a mark written over |
| Recordings, tape songs, Sequencer exports | long; written as `.part`/`.TMP`, then renamed |
| Library, art, Books' caches, picture rotations | made again |
| Wallpaper, Authenticator import | the original is still there |
| Settings, stations, vault | not on the card (flash, with a journal of their own) |
| A book's position (`shelf.rs`) | `wp/books` changes that file; 460 bytes, always the same length, so in place today. `Volume::save` takes it as it is |

The user hears "Bookmarks not saved. Check the card." and "Game not saved. Card
full?", once until a save works again. A game that was not saved was taken for
saved before. The Sequencer had its own message.

## Card writes

Sectors written for one save, before (truncate, write, close) and after; in
brackets the most in one step of `save_step`:

| | FAT32, 4 KB clusters | exFAT, 32 KB clusters |
|---|---|---|
| 300 B, same length | 10 → 6 (2) | 6 → 4 (1) |
| 300 B, other length | 10 → 11 (2) | 6 → 6 (1) |
| 2,068 B | 14 → 15 (2) | 10 → 10 (1) |

No change to reading, recording or USB.

## Playback

The battery and step logs run as chores of the playback loop now (`log_due`
after `chore_due`, one `await`), as the steps' save had made the drop code in
`play-bits` longer and moved a function onto the decoders' line. Same rule as
before (never forced, only with room to spare, only when no chore waits), but
one of them per block where it could be both. `play-block` is 288 B smaller.

## Tests

* Every cut of every save on FAT12, FAT16, FAT32 and exFAT, 2 to 8 cache
  slots, alone and among random work on the card: the old file or the new one,
  whole (`tests/powercut_every.rs`).
* Each place has a `regress_…_lost_by_a_power_cut` that fails with the old
  way of writing.
* Reader and writer open while the file is replaced, once and twice, with a
  third file on the freed clusters; a full card; the write prefix.

## Checked, on the merge with integration-2026-12 (cf1f3929)

* `cargo test -p orpheus-fs` (all) and the workspace without it (3,451 tests):
  passed. clippy (workspace and `fw`), formatting, `settings-matrix --check`:
  passed. `mount_walk` with the saves in it: 52,906 runs in 10 minutes, no
  finding.
* Firmware: `build`, `stack --check` (margin 11,956 of 25,600 B; budget
  4,096), `check-resident`: passed. Resident 59,472 B, `.bss` 140,856 B;
  `games-io` 15 of 15 lines. The per-block list was made again
  (`xtask per-block --update`): three drop functions and `log_rows` new, no
  count changed.
* After the merge with 106a796c again: the tests of `orpheus-apps`,
  `orpheus-player`, the codecs' conformance and the simulator (983), clippy,
  formatting, `site --check`, the firmware's build and static checks (margin
  12,132 B, sizes the same): passed. Not again: `orpheus-fs`, the rest of the
  workspace, the fuzzing, the builds with features.
* With `game-sound` the firmware builds. With `seq` it had not compiled since
  AU-10 (`Ring::prepared`; 9e5b5c77); it compiles again, but `play-pcm` is 8 B over its
  five lines: open, for PG-4.
* Not run: the player, the full gate, ASan, Miri, coverage.

## Open

* Books keeps files of the open book. If no page is read while more than 12
  different files are saved, its next read is refused and the page stays
  empty: `Volume::keep` on them, or open them again on `NotFound`. For
  `wp/books`.
* On the player: save beside music (games, bookmark, steps) and look at
  `status` for underruns; the two messages with a full card.
