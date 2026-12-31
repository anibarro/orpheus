# FORK-1: covers, names and the computer at the cable from bertrandom/orpheus (2026-12-30)

Branch `wp/covers` on 695672b7, next-image (6bae44f9) merged in. From the public fork's branch `my-player`
(Apache-2.0, by Bertrand Fan, who ran it on their own YM03). Host-tested and
built here; **nothing of it has run on our player**. The figures "on the
fork's player" are the fork's own and belong to its older tree.

## Taken

| Fork's commit | What | Different here |
|---|---|---|
| 7fa3b2cb | A cover is a job of the chore scheduler (`job:artfind`, `job:art`): path walk, open, 1 KiB of pixels at a time while the budget lasts. The UI takes a request back only after 5 s without progress (`chore::LOST_MS`; it was 3 s after sending, before the starvation rule served it, so the wait began again) | State in a `.bss` cell of its own (124 B): the arena's end, where the fork has it, belongs to the playlists here (16 B left). So the file's place is kept and the file opened again for each piece. A job begun for another track's cover ends at once. Thumbnails and the wallpaper stay requests of their own |
| 3d5123d2, 5acbc91e, 0547c6af | Artist and title from the library on Now Playing, in the mini player and in "Resume ‹title›" after a stop; they redraw their line only; Big art keeps its cover through an album | Our library search already read artist, album and genre for the Bluetooth sink: it reads the title too (one more step), and the UI copies title and artist from there |
| ac72d7ef, 5f247441 | The last cover stays until the next one is in the frame buffer | Big art's title band still goes after 3 s (05 §7.1), not 5. A search for a cover that a request ends early leaves the track without art (the fork kept the last track's, wrong when the request was a pause) |
| 6fca71c5 | USB-4: a computer at the cable is noticed (`orpheus_usb::host`), the question or "When connected" follows; the card comes back when the reader is unplugged without an eject | Through the UI's event queue; held back during a measurement run too |

Not asked for and not taken: Home with three apps, the Home pictures, the
build without Books and speech, the removal of the WebUSB landing page.

**Left out: names in Up next, the bookmarks and the resume point after a
start.** Each row would need a library search of its own, about
2 × log₂(tracks) card reads, beside the one that opens the file; the rows show
the title only. The Bluetooth sink still gets the file name as the title;
`TrackTags` has the library's now, so it is one line when wanted.

`pictures::run`'s rest rule (2bea18a3) is untouched: it is about making
covers, this about showing them.

## Figures (release build, default features)

| | base 695672b7 | the four parts on it | merged with next-image |
|---|---|---|---|
| Resident (limit 61,440) | 60,372 B | 60,388 B | 60,500 B |
| `.bss` | 141,548 B | 141,796 B | 141,908 B |
| Common code pages free (at least 4) | 6 | 5 | 5 |
| Room for code | 50,610 B | 48,812 B | 46,624 B |

The merged column holds next-image's own changes too. On 695672b7 the
per-step check failed at Books' `bindex` steps with and without this package
(82 to 94 and 81 to 93 line loads, budget 70); on the merged tree it passes.

No line of the USB or card data path changed; throughput was not measured.

## Covers and gapless joins

From the moment the current file is read to its end until the hand-over no
request and no job runs, covers included (`tail` in `chore_due`, there
before). After the hand-over a cover piece may run on the RT executor as soon
as `chore::decide` allows it (it fits the PCM ring, or has starved for 2 s);
nothing holds it back
until the stream ring is full. No finding points at it, so nothing was built.

## For the device worker

1. **Big art while skipping**: 20 skips in a folder whose covers are in the
   cache already, MP3 and FLAC, 44.1 and 48 kHz: underruns 0 (`status`); no
   empty cover between two covers; the log's `art: shown after N ms, pieces M`
   gives the time to the cover (the fork: about 1 s on its player). Note the
   needs measured for `job:artfind` and `job:art` (seeds 12 and 8 ms,
   guesses); the cover's request itself goes at `job:artfind`'s need, so no
   `starved serve:picture` line belongs to a cover any more.
2. **First cover** of an album not seen before (delete nothing of the owner's;
   a copy under `/.orpheus/test/` with a new cover): the last cover stays until
   the new one is there, then `art: shown`. A key pressed meanwhile acts at
   once (`art: cancelled`), the cover comes after it.
3. **An album without gaps** in Big art over two joins: no `art:` line and no
   underrun at the join when the cover is the folder's; in Standard the names
   change about 2 s after the join, without the cover flickering.
4. **Pause while a cover is made** (first play of a track with a big embedded
   picture): the new track shows the empty cover, not the last track's.
5. **Pictures' grid and the wallpaper on Home** while music plays: as before.
6. **USB**: (a) running player, cable into a computer: the question within
   about 2 s; cable out: it goes. (b) A charger: no question. (c) When
   connected = File transfer: the reader opens by itself. (d) Reader open,
   nothing being copied, cable out without an eject: after 2 s the player has
   the card (Music lists, a track plays); in again: asked again, once.
   (e) `xtask dev` sessions and the suite: no question comes up in a test
   (the test mailbox, the test look or a settings test session is on); a cable
   that stays in over a restart is not asked about.
7. PERF-SD's read and write figures with the reader open, against the last
   ones: the package should not change them.

**User check**: does the question at every cable suit you, or should "Charge
only" be what a fresh player does? It is Settings › USB › When connected; the
default was "Ask" all along, only it never came.

## Open

* A cover file that a computer replaced under the same name, size and time is
  not noticed (as before).
