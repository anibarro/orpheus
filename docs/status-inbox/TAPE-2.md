# TAPE-2: a tape on a slow card, the recording before the songs (2026-12-30)

Branch `wp/rec`. Host-tested and built for the player; **nothing here has run
on a player**.

## Causes

* **74.7 s lost of a 20-minute FLAC tape** (b0169fb2, old 1.9 GB card): the card
  stands still for about 1.1 s, the stage bridges 240 ms. Extraction wrote and
  read beside the ring whatever the card did, and ended each of the encoder's
  blocks inside a sector: one or two single-sector writes each, 205 ms apiece.
* **The start and the ring's start again**: nothing but the ring's chunks is
  written there (model: no single write in the first 35 s). The card pauses
  after its write stream moves to another place. Moved before the capture all
  the same: the "in use" mark, waiting sectors, 4 MiB of clusters, the folder.
* **The watchdog reset** in a song of 525 s: the extraction's steps came one
  after another with only a yield between them. Now `audio::rest()` (REST-1).
* Found on the way: a tape was silent after its first overflow (REC-FIX's own
  bug, fixed in 1e9cc39c); a tape stopped in a pause of the card never ended;
  only four gaps were remembered.

## Done

05 §7.3.1 "Slow cards" has it as built. Songs wait on a card that pauses, and
are saved after the tape; one that the ring overtakes is given up and counted,
never the recording. While songs are saved: "saving songs", OK held asks "Stop
saving?". A note after a tape that lost a second or more. The Recorder's note
says "try ADPCM" when a recording in another format has gaps.

## Figures (model, `orpheus-tape/tests/slow_card.rs`; 12 min, FLAC, songs of 150 s, Buffer 10 min)

| Card | s lost, before / after | Saving after the stop, s | Single-sector writes |
|---|---|---|---|
| Good | 0.2 / 0.0 | 979 / 731 | 9,895 / 99 |
| Old, pauses every 768 KB | 251.5 / 126.2 | 5,509 / 1,089 | 1,361 / 2 |
| Old, pauses for 8 MB after its writes moved | 234.2 / 21.0 | not ended after 8,000 / 996 | 1,367 / 2 |

The third row is nearest to the player's tape: 6.9 s in the first 35 s
(measured 10.7), 9.1 s when the ring starts again (9.8). For the code before,
the model loses more than the player did (74.7 s of 20 minutes).

## Default format

FLAC stays. The ring file is PCM whatever the format, so ADPCM leaves no fewer
gaps in a tape; it only shortens the saving. **Proposals, not built**: an ADPCM
ring file for ADPCM tapes (would bridge about 1 s, by calculation); a ring that
grows instead of starting again while songs wait.

## Open

* On the old card saving takes about as long as the songs last, or longer: FLAC
  is encoded at 0.6 times real time on the player (measured before).
* **The Recorder on 4aa149d8**: 7 or 8 gaps in 10 s of `rec start fm wav 10`,
  against 2 in 100 s on b0169fb2. The trace shows 2 to 5 data writes of 0.4 to
  1.1 s, more than the ring bridges in stereo WAV (0.31 s). Two things:
  * One pause was counted as several gaps: fixed
    (`regress_one_pause_of_the_card_counted_as_several_gaps`).
  * 5 to 7 halves (35 ms each) that the capture lost: **cause not known**. The
    ring's halves were 46 ms before 70492a91. The log's `rec saved:` line now
    says the longest time between two halves: `late=ALL/WORK/TURN loads=N` (ms,
    code lines loaded), and each loss has a line `rec: late …`: the half's own
    work, thread mode's turn, code lines, NOR sectors erased (interrupts are
    masked for that), the writer's longest run without a wait.
  * Whether the card itself pauses more often than under b0169fb2 is open: only
    both images on the same card on the same day show it.
* First on the player: tapes of 5 minutes in FLAC and in ADPCM, then 20 minutes,
  FM at volume 0: `tape status`, `tape steps`, `rest`, the log's `tape: end …
  pause=` (the longest step, ms) and `lost=`; then stop during "saving songs"
  with OK held, and once by a reboot from the menu.

## Checks

`d15751cb` (next-image 722123b3 merged): formatting, clippy (workspace, firmware
default and all features), build, size, check-resident, stack (margin 9,428 B),
golden, settings-matrix, site: pass. Host tests: 3,932 pass, 1 failed:
`the_nor_driver_is_a_residency_root` looked for the masked section in
`erase_sector`, which WEB-3 moved into `erase_raw`; it now looks there and that
nothing else lets the chip write (xtask's 306 tests pass). Resident 60,740 B, 36 B
more than next-image.
