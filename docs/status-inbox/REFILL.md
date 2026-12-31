# REFILL: a refill looks up only what it reads (2026-12-31)

**Seen on the player** (8a4c4e5b): a FLAC of 65.5 MB lost 17 ms of sound 33.4 s
into the song, in every run; one refill took 36 ms there.

**Counted on the host:** `Volume::read` walks the whole piece of a file it
comes to. A break at 8.1 MB, which is 33.4 s into that song, costs 29 card
commands in one refill, where others take 1 or 2.

**That it is this:** the file was written over a shorter one of the same name,
whose last cluster ended at 8,142,848 B, where the loss is. Two more songs
written that way lost sound where their older files ended, at 61.75 s (refill
23 ms) and at 99.58 s (25 ms); the last place was foretold, 99.6 s. Nothing was
lost elsewhere in those runs. The FAT itself was not read: nothing on the player
lists a file's pieces.

**What changed:** the stream ring alone (`Ring::fill_in`, this file and the
next) asks first how much of what it wants is known to lie together
(`Volume::known`, no card access). If that is less, `Volume::find_on` looks up
what is wanted and uses up the sector of the FAT it read. `read`, `cluster_at`
and all their other callers are as they were; `read_near` (`prepare`) uses the
sector up as well.

Card commands for the 65.5 MB file, all of it / the longest refill, in refills
of 16 KiB:

| Card | Pieces | Before | After |
|---|---|---|---|
| FAT32, 16 KiB clusters | one | 4,031 / 33 | 4,031 / 2 |
| | two | 4,035 / 33 | 4,032 / 2 |
| | 200 | 4,263 / 3 | 4,233 / 2 |
| FAT32, 4 KiB | one | 4,124 / 126 | 4,124 / 2 |
| | two | 4,141 / 127 | 4,126 / 3 |
| | 200 | 4,460 / 4 | 4,339 / 3 |
| FAT16, 4 KiB | two | 4,070 / 64 | 4,063 / 2 |
| FAT16, 32 KiB | two | 4,008 / 9 | 4,008 / 2 |
| exFAT, 4 KiB | two | 4,141 / 127 | 4,126 / 2 |
| exFAT, 32 KiB | two | 4,017 / 17 | 4,016 / 2 |

(In two pieces the longest is the one before the break or the one behind it.)

**Not changed:** a seek far into a file on a FAT card still walks to its place
in one go.

## After the release: `cluster_at` itself

`cluster_at` walks a piece to its end wherever it is asked, and starts at the
piece's first cluster again when it goes on behind it. All of `read`, `write`,
`extend`, `truncate` and `replace` use it. Card commands for one read of 8 KiB
with a new handle, counted on the host (the volume's cache held a few sectors of
the FAT from writing the file):

| Card | File | At the start | At 90 % | The ring, start / 90 % |
|---|---|---|---|---|
| FAT32, 16 KiB clusters | 5 MB | 1 | 3 | 1 / 1 |
| | 30 MB | 15 | 18 | 1 / 16 |
| | 65.5 MB | 32 | 35 | 1 / 32 |
| FAT32, 4 KiB | 5 MB | 10 | 12 | 2 / 12 |
| | 30 MB | 58 | 60 | 2 / 55 |
| | 65.5 MB | 125 | 127 | 2 / 116 |
| FAT16, 32 KiB | 65.5 MB | 8 | 11 | 1 / 11 |

* **Scanning** the library opens every file anew, so it pays the first column
  for each: with 4 KiB clusters 10 commands for a song of 5 MB and 58 for one
  of 30 MB, where 1 or 2 would do. Here is the most to gain.
* **Seeking** needs the way to the place, and no shortcut in the reader changes
  that: a FAT is a chain. Going on from the known run instead of the file's
  start is there already; a few places kept per file would help seeks back.
* **USB** (card reader, and a file served as a drive) works on sectors and asks
  `next_extent` for a file's pieces: not concerned (by reading).
* **Reading in long pieces** (copying) must keep its long commands: a new
  `cluster_at` has to walk to the end of what the call wants, use the sector up,
  and go on from the end of the known run. `approach` does that; `refill.rs`
  has the counts to hold it to.
* **Writing** (`extend`, `truncate`, `replace`) needs all power-cut tests again
  if it changes, and gains little.
