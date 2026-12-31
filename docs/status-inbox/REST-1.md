# REST-1: every loop of the card task gives thread mode its turn (2026-12-30)

Not tried on the player. All times below are of the host model
(`orpheus_fs::TimedDisk`): a write command takes 0.7 ms (*fast*) or 0.2 s
(*slow*), a read command 0.4 ms and 0.1 ms a sector; the CPU's own time is not
in them.

## What was wrong

Three watchdog resets in a week, and a fourth reported while this was written
(a radio tape's song of 525 s being cut out), have one cause: a loop of the
card task on the real-time executor beside which thread mode (screen, USB, the
watchdog's task) gets no turn. There were nine different rests, each with a
clock of its own, and three of them were too short to help: thread mode needs
about 3 ms (`pace::RELOAD_US`) to load its code again, so a rest of 1 or
1.5 ms gives a busy thread mode nothing.

## What is there now

* **One account** (`atj2157_hal::executor`, rule `pace::owed_after`): the run
  time of the real-time executor, less what thread mode really got. A finished
  round of the main executor clears it; the first 3 ms of a wait count as run
  time, each µs after them pays for six.
* **One helper**, `audio::rest()`: called after every step of a loop. Nothing
  below 8 ms owed; then as long as owed, 0.1 s at most, ended as soon as
  thread mode sleeps. Not in a chore of playback (it has a budget).
  `audio::rest_or_work()`: the same, cut short by a request.
* **Steps end after one write command** (`Storage::tired`; two until 2026-12-31, see the end): nothing can rest
  inside a synchronous card session, so its length is the longest stretch.
* **The count**: `rest` answers `rest: held=<ms>/<card ms>/<job> sound=…`: the
  most owed outside and in loops of sound, the longest single command of the
  card in it, and what the card task did. `rest clear` starts it again. The
  card's one command is taken off before the limit is applied: the card in the
  player takes 1.1 s for a single write now and then, which no rest shortens. After a
  watchdog reset the log's second line has `mark=… job=…`. `dev suite` fails a journey, `dev soak` (every scenario,
  `mixed` too) reports `held`, above 500 ms; beside sound above 1,100 ms, as
  the playback loop's own rule (`HOLD_US`) gives a turn at 1 s owed.
* **The check** `xtask/src/waits.rs::regress_a_loop_of_card_work_without_a_rest`:
  a loop in `fw/firmware/src` with a card session, a decoder's or an
  installer's step needs the helper, or `// RESTS: <who rests>` above it. Nine
  places came up, five are explained that way. Plain `vol.read(…).await` loops
  are not asked for: the card rests before each transfer.

## The loops

"Longest" is one stretch without a possible rest, fast / slow card.
"—": awaited card work, each command on its own.

| Work | Loop | Rest before | Now | Longest |
|---|---|---|---|---|
| Pictures full size, thumbnails, covers | `pictures::run` | 8 ms after the last card read (2bea18a3: a quarter of the time) | helper | one decoder step |
| Embedded cover | `pictures::embedded` | 1.5 ms after 8 ms | helper | one tag step |
| Folder's cover | `pictures::find_cover` | the card's | the card's, 250 ms in all | — |
| Thumbnail or cover into the cache | `pictures::store` | none, all at once | steps of 1 KiB, helper | 3 sectors: 2 / 600 ms; a new bucket's index (≤ 3 KiB) 7 sectors: 5 ms / 1.4 s |
| Keeping the wallpaper | `photos::keep` | none, 32 KiB at once | steps of 1 KiB, helper | 3 sectors: 2 / 600 ms |
| Wallpaper shown, thumbnails of a page | `photos::wallpaper`, `thumbs`, `build` | as long as worked | helper | reads only |
| Library update, "Rebuild" | `library::slot` | as long as the step | helper, steps of a write | 19 ms / 0.6 s |
| Folder index in the background | `audio::build_slot` | as long as the step | the same | 17 ms / 0.22 s |
| Folder index of up to 128 entries | `Server::browse` | none: 56 ms / 11.2 s | the same steps, before the listing shows | 8 ms / 0.2 s |
| Pausing either build | `suspend`, `pause_in` | none | in steps, helper | as above |
| Abandoned build's files | `clean_orphan` | none, three removals at once | one each, helper | 3 writes: 2 / 600 ms |
| Listing: focused row of a long folder | `publish_index` | none, all rows | 128 rows a time, helper | reads only |
| Listing pieces, lyrics, games, playlists | `audio::job_piece` | only playlists' | helper after each | one piece |
| Up next from an index | `queue_from_index` | none | none, one session | reads only: 75 ms for 3,000 rows |
| Shuffle all | `build_all_queue`, `library::sample` | as long as 8 entries | helper | one entry; 1 session |
| Names of queued songs | `audio::name_queue` | none | helper after 8 | reads only |
| Playlists: play, finish, save | `playlists::queue`, `finish` | a quarter, 200 µs at least | helper; 10 ms while a notice waits | the library's journal, 4 writes: 3 / 800 ms |
| Books: opening, conversion | `books::run_idle`, `run_paused` | as long as the step | helper | 2 writes: 2 / 400 ms |
| Deleting a file | `desk` (`To::Bin`), `remove_step` | a quarter; the first piece wrote all that waited in the cache (0.96 s measured on 4aa149d8) | what waits goes first, a sector a piece; helper | 6 writes: 4 ms / 1.2 s |
| Clear caches | `care::clear` | as long as a file (f0659125) | helper | — |
| Settings' speed test, `card bench` | `bench::pass` | 2 ms a piece, 0.7 ms of it of use | helper | one piece (32 KiB) |
| A slideshow's kept view | `photos::keep_view` | 1.5 ms after 8 ms | as the thumbnails | as the thumbnails |
| Card check, Format | `care::check`, `format_card` | the card's | the card's | — |
| Update from the card | `update::install_file` | 1 ms after 4 KiB | helper | one 4 KiB step of the flash |
| Free space after a power cut | `idle` (`count_step`) | the card's | and the helper | — |
| Sequencer export, synth's long opening | `seq::export_piece`, `synth::run_steps` | after 4 ms: as long, 1.5 ms | helper | one step |
| Recordings (header repair, spare room, finishing) | `rec`, `rec/voice` | `pace::Capture`, 1 s | unchanged | — |
| Tape: cutting out songs, recovery | `tape::card_loop` | `yield_now` only | **open: TAPE-2** (wp/rec) puts the helper in | — |
| Long tags of a file that plays | `Ring::ahead` chores | playback's budget | unchanged | — |

## What is left

* A session of two writes: a book's step (0.4 s at 0.2 s a write), and each
  step of a deletion.
* `LATER` in `xtask/src/waits.rs` leaves out `tape.rs` until TAPE-2 is merged.
* The measured worst case of the recorder and of playback is allowed 1.1 s,
  not 500 ms: their rule gives the first turn at 1 s.

* `xtask stack --check` fails in one part: per step, a book's index file
  (`bindex` of books-text, -markdown, -fb2: 81 line loads, -epub: 87; limit
  70). `Volume::create_entry` (6.7 KB) has no fixed place, so each link moves
  it; now it lies over `Cache::load`. PG places it after the next merges
  (lines 17 to 23 are clear of `load` and of the books' `work_step`).
* Resident: 60,688 of 61,440 B. 240 B are this package's: the account in
  `executor::on_rt` 176, `card::ended` 64. Neither can be paged: the first runs
  at every interrupt of the executor beside playback, the second would be the
  16th line of `games-io` (budget 15).

## To check on the player

1. `rest clear`, then: the folder with the 9 MB picture; "Clear caches";
   "Rebuild"; a list made of a big folder; an update from the card; Shuffle
   all. After each `rest`: `held` below 500.
2. A folder of 10–128 files never opened before: it shows sorted at once,
   without the on-disk order flashing up.
3. The library's update in the background: its time against b0169fb2 (more,
   shorter steps; the rests are shorter too).
4. Throughput of `fput` and the card reader against b0169fb2 (the card's own
   rest now comes only when thread mode is owed one).

## After the first run on the player (2026-12-31, on d1afbbdd)

The suite on ac26c5d4 failed twice at the limit of 500 ms: `music` 839 ms ("a
folder's index"), `storage` 1,051 ms ("the library's update"), each with one
card command of 206 or 207 ms in it. **The changes below were not tried on the
player.**

**Cause.** No loop without a rest, but single steps with many card commands:
nothing can rest inside a synchronous session. Closing, making, emptying,
syncing and deleting the build's files, the volume's mark and FSINFO are each
a write command or several, and `tired` was asked only after them. Counted on
the host: up to 11 writes in a step of the folder index, 17 in one of the
library's update. A card that stops for 0.2 s now and then can stop several
times in such a step; 633 and 844 ms are three and four stops. That the stops
on the player fell there is concluded from these counts, not measured: the
player's log names the job, not the commands.

The source check could not see it: the loops do call the helper.

**Now.**

* A build in steps (`Handles::settled`) leaves those operations to its owner,
  who does them between the sessions with awaited commands
  (`orpheus_index::card::settle`, `close`, `remove`): the card rests before
  each.
* A step ends after one write command, or once thread mode is owed 60 ms
  (`BlockDevice::waited_for`), also between the up to twelve reads that begin a
  merge.
* A build suspended meanwhile reads those heads again in one step, or it would
  never get on (`regress_a_merge_suspended_after_every_step_never_ended`). That
  step is not shortened: up to twelve reads.

| Longest stretch, host model | Before | Now |
|---|---|---|
| Folder index, every write 0.2 s | 1.8 s (small folder), 2.2 s | 0.20, 0.22 s |
| Library, every write 0.2 s | 3.4 s | 0.60 s (3 writes: a new cluster's FAT sector, twice, and the data) |
| Either, 0.21 s at every 20th command | not measured | 0.22 s: one stop |
| Either, 0.21 s at every 8th command | not measured | 0.43 s: two stops |
| Either, 0.21 s at every 5th command | not measured | 0.64 s: three stops |

**Playing, mark 11** (855 ms beside sound, limit 1,100): `audio::save_store`,
the place in the song and the bookmarks written to the card. Its commands are
awaited one by one; beside sound playback's own rule gives the turn, at 1 s
owed. Not changed.

To check on the player: `rest clear`, then a folder never opened before,
"Rebuild", and the suite's `music` and `storage`; `held` less its one command
below 500.

## Deletions, cached pictures, the journal, the resume point (2026-12-31, on b7fdfd0a)

Not tried on the player.

**A correction.** Above it says that the card rests before each awaited
command. It did, but always for 5 ms, which pays for 9 ms: after a command of
0.2 s a busy thread mode stayed owed nearly all of it, and awaited commands
added up like those in a session (`pace` shows it: beyond 5.6 s with 30 s of
writes of 0.2 s). A thread mode with nothing left to do was served all the
same. Now the rest is as long as pays for what is owed (`pace::card_us`: 5 ms
as before up to 9 ms owed, 38 ms after 0.2 s, 0.1 s at most); in loops of
sound it stays 5 ms. So `settle` above does what is said there only from here
on.

Counted on the host, FAT32 (exFAT writes less: no second table):

| Work | Sectors written, before | Now |
|---|---|---|
| Deleting a file, first step | 3, or 4 (mark, entry) | 2, then 1 or 2: the mark is a step of its own |
| Cached picture, a step | up to 9 (an eviction takes along what must be before it) | none: written before the step, awaited, a rest before each |
| Library's journal after a deletion | 9 at the first row, then 6, in one session | as many, awaited, a rest before each |
| Resume point (`audio::save_store`) | 6, 5 ms before each | 1 |
| Resume point and a long file's place | 12, a new copy of the file | 2 |
| Bookmarks (across two sectors) | 12, a new copy of the file | the same, with the longer rests |

* **Resume point**: `Volume::save_range` writes a part that lies in one sector
  over the old bytes with that one write, if nothing else waits to be written.
  No record is appended: the two slots of `player.bin` are that already. The
  volume is not marked as in use for it, and the file keeps its time: nothing
  of the file system changes. (`powercut_every` asked for the mark at every
  first write; a single write is now let off, with everything else checked.)
* **Order**: a long file's place goes before the resume point; a cut between
  them leaves the new place with the resume point of the save before.
  Bookmarks still go with the resume point in one new copy.
* `audio::save_store` is only called while the DAC stands, so it counts as
  *paused* in `rest`, with the 500 ms limit, no longer as *playing*.

Power cuts after every write: `regress_a_resume_point_took_six_writes`,
`regress_bookmarks_lost_by_a_power_cut`, `powercut_every` (deletions in steps,
saves of a part), `a_cut_after_any_write_leaves_a_whole_picture_or_none`.

To check on the player: `rest clear`, then delete a long file; open a folder of
pictures not seen before; pause and go on a few times, also in a file over
20 min; skip a track. Each time `held` less its one command below 500; the
position is there after a restart. Then the speed of `fput` (the rest before a
command is longer after a slow one).
