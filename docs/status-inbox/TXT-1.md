# TXT-1: names typed on the player (2026-12-26, branch `wp/gamesnd`)

Host tests, the simulator and the firmware's build and static checks only:
**nothing was run on a player.**

## Files: Rename… and New folder…

* **Card work**: `To::Look`, `To::Rename` and `To::Make` of the playlists'
  desk, one piece of at most 5 sectors read and 12 written on the test cards
  (a new folder is a piece of its own: its cluster is zeroed). Host tests on
  FAT32 and exFAT cut the power at every write: 9 writes for a rename and 10
  for a folder on FAT32, 7 and 6-13 on exFAT; the file is whole under the old
  name or the new one every time.
* **What follows a renamed song**: queue, current track, open handles,
  bookmarks, automatic bookmarks, resume place; tested through a restart.
* **Fault found by reading, fixed before it could happen**: a renamed song's
  open handle belonged to an entry the next new file may take
  (`regress_a_renamed_open_file_was_refused_for_another_ones_save`).
* **What stays**: 05 §7.2. There is no setting for the library's folder (the
  whole card is searched), so none is protected as such.
* **Sizes** against 69be9dd0's 59,984 B resident and 11,620 B margin:
  resident 60,056 B, bss 140,864 -> 141,176 B (the name being typed), worst
  stack 13,468 -> 13,428 B, **margin 11,148 B**, room for code 71,240 B.
* **Random keys on the player** (`dev fuzz-ui`): OK on the name screen becomes
  Back, or the session would make folders and rename files outside
  `/.orpheus/`. A measurement run neither renames nor deletes (`Delete` went
  past its check since it is sent with `try_request`).
* The feature `names` is in the firmware's default set.
* The golden images of the Files menus and of the keyboard are **not made
  yet**: they wait for wp/ui7's new colours.

## To check on a player

* Rename the song that plays, let it play to its end into the next one.
* Rename a folder while music from it plays.
* New folder on a card with 128 KiB clusters while music plays: any dropout?
