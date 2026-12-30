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
* **Sizes**, the same tree without and with the feature `names`: resident
  60,096 B both (four small tables and texts were of exactly 8 or 32 bytes
  and one static began as `None`: 02 §3.4), bss +324 B (the name being typed,
  292 B), worst stack 13,436 B, **margin 11,140 B**. With recordings and
  playlists, on next-image 623b47c3: resident 60,128 B, stack the same.
* **Random keys on the player** (`dev fuzz-ui`): OK on the name screen becomes
  Back, or the session would make folders and rename files outside
  `/.orpheus/`. A measurement run neither renames nor deletes (`Delete` went
  past its check since it is sent with `try_request`).
* The feature `names` is in the firmware's default set.
* Golden images: the keyboard, a taken name, a song's present name, the
  question about playlists, a folder that keeps its name.

## Recordings and playlists

* **Recordings**: Rename… in the list's menu. Nothing else finds a recording
  by its name but playlists.
* **Playlists**: Rename… on a list (all but the Favourites), a typed name for
  New playlist. `From::List` with `To::Look` and `To::Rename`; the list keeps
  its number, the others too.
* **Fault found by reading** in the Files part: an entry that was gone gave no
  answer about a name and the keyboard could not be used until the next mount
  (`regress_a_gone_entry_kept_the_name_buffer`).

## What goes by a name or a place

| What | After a rename of the song | of a folder above it |
|---|---|---|
| Queue, resume place, bookmarks (also automatic) | follow | nothing changes |
| The song that plays, A-B | go on | go on |
| Library | old entry gone at once, new one with the next update; may be in Recently added again | the same songs, new folder with the next update |
| Play counts | the player has none | |
| Cover | follows (picture in the folder or the file) | follows |
| `.lrc` beside it (not on the player yet) | lost until it has the new name too | follows |
| Playlists, `.cue` sheets | missing; the question says it for playlists, the manual for both | missing, but for lists inside the folder |

The queue and the bookmarks are written at the next pause or track change
(as every change of them): power lost before that leaves the old name there.

**Power cut in a rename**: `orpheus-fs` `tests/powercut_every.rs` (`renames`)
cuts after every sector write on FAT12, 16, 32 and exFAT: whole under one of
its names, no cluster free and in a chain, or in two but for the two names;
the same folder with a longer name was there, a folder that grows for it is
new. `tests/powercut.rs::regress_rename_cut_off_loses_the_file` then removes or
truncates one of two names and fills the card: the other's file is whole.

## To check on a player

* Rename the song that plays, let it play to its end into the next one.
* Rename a folder while music from it plays.
* New folder on a card with 128 KiB clusters while music plays: any dropout?
