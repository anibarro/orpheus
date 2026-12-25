# AU-12 (rest) and UI-4b: playlists, queue on containers, Go to folder, Delete (2026-12-25, host only)

**State.** Done in the host crates and the simulator. In the firmware it
is the cargo feature `playlists`, **off by default** until package PG-4
(code room) is in: beside WavPack, APE and read aloud its code does not fit
any more. Without it the rows are not in the menus; the Delete file… fix
below is in the screens and works without it. Nothing here has run on the
player.

## What was done

* **`crates/orpheus-playlist`** (new, `no_std`, no `unsafe`): M3U, M3U8, PLS
  and CUE read through a 1 KiB window, paths, the search for lists on the
  card, power-cut-safe edits, and the *desk*, which does all of it in bounded
  pieces. Spec as built: 04 §6.6.
* **Music › Playlists**: Favourites, Queue, and the lists on the card. Add to
  Favourites, Add to playlist… (new or existing), Remove from list, Play next
  and Add to queue on artists, albums, genres, playlists and folders, All
  songs, Details, Go to folder, Delete file… with its question. Spec as
  built: 05 §7.1.
* **Where the lists are**: `/Playlists/` in the card's root, `.m3u8` with
  relative paths. Not `/.orpheus/`, which 04 §6 calls a cache that may be
  deleted. This is the first folder outside `/.orpheus/` and `/Recordings`
  the player makes on its own. Tests on the player switch to
  `/.orpheus/test/Playlists` with `lists test on` (developer command, RAM).
* **CUE sheets** open from Files as a list of tracks. Playing one plays the
  big file from that track's start; the file is one queue item, so Next
  leaves the album.
* **Player queue**: `Edit::Insert` (Play next on containers keeps their
  order).
* **UI stack**: `UiRequests::toast` is no longer inlined; each copy had 52 B
  of the caller's frame.
* Manual: new page Playlists; Music, Now Playing, Files and FAQ changed.

## Measured (host)

* A step reads at most 4 sectors, or reads 4 and writes 11; making
  `/Playlists` zeroes one cluster and is a chore kind of its own (once per
  card). The steps are chores of three kinds (`job:lread`, `lwrite`,
  `lfolder`) and ask `piece_left` before each card operation. Their times on
  the player are **not measured**; the seeds (15, 20 and 40 ms) are guesses.
* Card and USB throughput: no code on those paths changed; not measured.
* Firmware against its budgets:

| | Limit | Before (671c142a) | Feature off | Feature on |
|---|---|---|---|---|
| Resident | ≤ 61,440 B | 61,340 | 61,364 | 61,396 |
| `.bss` | ≤ 147,456 B | 146,944 | 146,952 | 146,952 |
| Room for code | ≥ 16,384 B | 43,571 | 42,199 | **16,560** |
| Stack margin | ≥ 4,096 B | 4,112 | 4,112 | 4,112 |

After the merge with integration-2026-12 (659b652b: read aloud on, WavPack
and APE off):

| | Limit | Feature off (shipped) | Feature on |
|---|---|---|---|
| Resident | ≤ 61,440 B | 61,412 | 61,436 |
| `.bss` | ≤ 147,456 B | 146,584 | 146,584 |
| Room for code | ≥ 16,384 B | 28,142 | **2,726: 13,658 B short** |
| Stack margin | ≥ 4,096 B | 4,368 | 4,368 |

With WavPack and APE on as well it does not link (129 pages of 128).
The feature costs 25.6 KB: 22.5 KB in `orpheus-playlist` and its glue, the rest
in the screens and in instances of the file system. The card work first was
futures; as plain calls (`orpheus_playlist::card`) it left 7.5 KB more room
(4,354 → 11,908 B) and 1.3 KB more stack margin (2,196 → 3,468 B).

## Found by reading

* **Delete file… could delete another song than its question named**: the
  screens looked at the current track (Files: the focused row) again at the
  answer. In the base (671c142a) too, where the player deleted only
  recordings, so there it could take another recording; UI-4b lets it delete
  any file. The screens now keep the file they asked about.
* On the player Now Playing's delete skipped two songs (the screen and the
  firmware each sent Next). Only the service sends it now. The firmware's
  side has no host test.

## Found by the gate

* The device suite's `music` journey counted rows from the end of the Music
  root, where Folders moved up by one: it opened Recently added. Fixed
  (`up*3`), and the expected `files_menu` and `np_menu` frames redrawn. No
  journey picks a row of a menu that has Delete file….

## Merged with WavPack/APE, the jack tools and read aloud

`services::other::PLAYLIST` is 16 (13 player, 14 jack, 15 read aloud).
What merged without a conflict and was wrong, or was found by looking:

* **A CUE track's start** was a seek sent after the queue. When the file is
  skipped ("APE level too high") the next track started there. And track 1
  of a disc image over 20 min began where the image had been left. The
  player is now told before the file opens (`Command::StartAt`).
* **Missing entries counted as places in the queue**: 200 at a list's start
  left 56 tracks, 256 or more left none. They are passed over now, 1,024
  tried at most. How long that takes on a card is not measured.
* **Read aloud starved**: books' card work came after every job, and adding
  a big folder to a list is one job for minutes. They take turns now; an
  alert is let through too when nothing plays. The rule is host-tested, the
  idle and the paused loop are not (no host test reaches them).
* Looked at and right: `.wv` and `.ape` in lists, CUE sheets, Add to queue
  and Delete (test added); the skip's toast beside a list's; a file deleted
  while a book or the read-ahead has it open (only read through that
  handle: an error on FAT, the old bytes on exFAT until they are reused).
* While the jack tools have the output, playlist work asked for before
  waits until they are closed; their screens cannot ask for any.
* **While a MIDI file played, books got no card work at all**: no book
  opened, and one read aloud fell silent at the end of the text in memory.
  Found by reading, fixed on wp/au12b-device (below).
* The player gives up after ten files in a row it cannot play (as in a
  folder), also when later ones of the list would play.

## wp/au12b-device: rehearsal of the merge with wp/device (75796ef0)

Kept for the lead, not for the player. Git named five conflicts. Three more
places merged and were wrong: read aloud's sentence search used the Books
desk's old buffer (lent per step since RAM-1); `jack.rs::quiet` polled
thread mode every 1 ms from the RT executor (a signal now); the pool's room
for a USB personality's future is 4,752 bytes with `playlists`, 7,064
without (its assertion knew one; both futures fit in either).

Then, in a commit of its own, **books beside MIDI**: the MIDI loop gives
books and playlist work turns, and only from what the load governor does not
need (04 §9). Read aloud and MIDI sound together, the MIDI lowered or paused
as other music (Settings › Accessibility). What the user can see: in a song's
densest passages, with the clock at its top, a card step that needs more than
the ring can spare waits; then a book opens late, or the reading pauses until
the passage is over.

The reset when a track starts with a book open (until the DAC runs, a chore's
budget had no end and `books::chore` laid out the whole rest of the book) is
fixed on wp/device (f4484920), merged here with ca4628ea; a MIDI file has the
bound too. The device worker reports it reproduced and gone on the player.
Open and theirs: `job:bread` pieces of 200-294 ms while a book is laid out.

**integration-2026-12** (028e134e, then 79f91600) merged without a conflict
for git. Wrong all the same: the USB sound card served jobs without memory,
and to their end before anything else (`audio::job_piece` now, from the arena
behind its block); RAM-1's test of the arena's limit used the codec tests'
old helper. Books get no card work while the sound card is on (open).

**A fault of this package**, found on the way: with `playlists` on, a long job
in the idle and paused loops never rested and kept the screen, USB and the
watchdog's feeding from running. Fixed (`regress_a_long_job_leaves_thread_mode_its_turns`).

| Firmware, room for code (floor 16,384 B) | `playlists` off | on |
|---|---|---|
| a3c7a6d7: with wp/device | 16,327 B (57 short) | does not link: 33 groups of 16 KiB, 32 fit |
| 2bbe2d15: and books beside MIDI | 16,337 B (47 short) | not built |
| ec2cbc20: and integration-2026-12 | 12,081 B (4,303 short) | does not link: 33 groups, 32 fit |
| c69a1578: and AU-6 (fbc9da31) | 8,076 B (8,308 short) | not built |
| and MP4 tags only with `mp4` | **11,240 B (5,144 short)** | does not link: 33 groups, 32 fit |

The last row with `playlists` off: resident 59,684 B, .bss 139,424 B, stack
margin 13,628 B, `check-resident` passes; `size --check` **fails** on the room
for code alone (accepted until PG-4). With `speed`: it links, 2,432 B of room,
resident 59,708 B, stack margin 13,620 B, `check-resident` passes.

**AU-6 merged** (c69a1578). The time stretch outlives a gapless join, so its
state must lie at the same bytes for every file: `pool::Beside::claim_end`
takes the arena's last bytes and leaves the block copies a whole piece.
Stereo Opus takes 60,032 B (AU-6 had counted 60,008); with what the library
keeps since RAM-1 the state was 8 bytes short, and Speed would have stayed at
1.0× for every stereo Opus file without a word. `STATE_MIN` is 2,336 B now
and `audio/tempo.rs` asserts the room at build time. With `playlists` on it
does not fit (INTEGRATION.md). `check-resident`: the one function it named,
`orpheus_dsp::eq::section`, runs on a sound change and while the equaliser
glides after it, never per sample; listed with the reason.

**What 028e134e had linked with its features off** (4,256 B): most of it the
MP4 tag reader (`TagReader::step` +3,104 B, `length::duration_ms` +532 B,
`after_leading` 164 B). It hangs on the feature `mp4` now (`orpheus-meta`,
`orpheus-library`; on by default, off in the firmware): 3,164 B back. Left:
the probe's ADTS check (about 650 B; it makes the player refuse a raw AAC
file by name instead of searching it for MPEG frames), and small changes to
code that is used.

Checks at 3c2980e2 (the same code; only this entry came after): 2,881
workspace tests with the goldens (14 ignored), settings matrix (0 errors),
host clippy, `site --check`, fmt, `playlist_scan` for 61 s (77,305 runs);
firmware clippy by itself, with `speed`, `mp4`, `playlists`,
`usb-audio,playlists` and all features; firmware build, stack and
check-resident pass, `size --check` fails as above. Not run: the full gate,
anything on a player.

## Not built

Rename… and New folder… (no text entry), lyrics on the player, the fade
around a skip, CUE tracks as separate queue items (every queue entry would
need a start and an end). Speed and Levels are AU-6's.

## Gate

Host gate with `--no-dev`: every step passed except `test all`, which
stopped at the fuzz target `mount_walk`: its seed images in
`target/tmp/orpheus-fs/fuzz-seeds` had been deleted by this worker's own
clean-up while the gate ran. By themselves afterwards, on e3956fc6: all
2,484 workspace tests with the goldens, the settings matrix, `mount_walk`
(13,263 runs) and `playlist_scan` (81,467 runs). Not run: the fuzz targets
after `mount_walk` in the gate's order that are not this package's.

After the merge (no full gate, the lead runs it): workspace tests with the
goldens (2,703 passed), settings matrix, `site --check`, both clippies
(firmware also with `playlists`), `playlist_scan` for 60 s (112,127 runs),
firmware build, size, stack and check-resident as shipped: passed. With
`playlists` on, `size --check` fails as in the table.

## Not run

`xtask dev hil smoke`, and anything else on the player.

## Open questions

* Is `/Playlists` in the card's root right for the owner?
* The first 64 lists by name are shown. Is that enough?

## User checks wanted (after it is on the player)

* Music › Playlists: a list made on a computer (with folders, umlauts,
  a missing file) shows its songs; the missing one is dimmed and passed over.
* Add to playlist… › New playlist, twice; read `/Playlists` on a computer.
* Remove from list; Delete file… on the song that plays: the next one starts.
* Go to folder from Now Playing for a song started from Albums.
* A `.cue` with one big FLAC: OK on track 5 starts there.

## Device checks for the lead

* First `lists test on`; `lists test off` or a reboot at the end.
* During a 320 kbit/s MP3 and a 16/44.1 FLAC: open Playlists, scroll a long
  list, add an album to the queue and to a list. Underruns stay 0; note the
  measured `job:lread`, `job:lwrite` and `job:lfolder`.
* `lfolder` on a card with 128 KiB clusters (256 sectors zeroed in one go):
  the one step that cannot be cut shorter.
* The stack's high-water mark after playing a playlist and after Delete.
* A book read aloud, over music, paused and alone, while a folder of
  hundreds of songs is added to a list: the reading has no gap.
* A list with 1,000 missing entries at its start: how long until it plays.
* With a long book just opened (`books status`: `laid=0`), start a MIDI file:
  no reset (needs the bound above).
* With `playlists` on: a folder of thousands of songs into a list with nothing
  playing, and paused: the screen and USB answer all the time.
* While a dense MIDI file plays (Etude 2, Hill Song): open a book, turn
  pages, read it aloud for some minutes; the same in Battery saver. `syn:`
  must show no more shedding and no more underruns than without the book.
