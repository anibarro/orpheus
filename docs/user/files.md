# Files

A browser for everything on the microSD card. Folders come first, then
files, in natural order ("Track 2" before "Track 10"), ignoring case.

![Files](../shots/media_files_root_dark_latin.png)

## What OK does

| On | OK |
|---|---|
| A folder | Opens it |
| A music file | Plays it; the rest of the folder becomes the queue |
| A picture (JPEG, PNG, BMP, QOI, GIF) | Opens it in the [picture viewer](pictures.md) |
| A MIDI file (`.mid`, `.kar`, …) | Plays it ([MIDI files](music.md#midi-files)) |
| A text file (`.txt`, `.lrc`, `.cue`, `.md`, `.log`, `.nfo`) | Opens it in the text viewer |
| A disk image (`.iso`, `.img`, …) | Opens it in [USB Drive](usb-drive.md) |
| An update file (`.ofw`) | Opens Update firmware ([install](install.md#update)) |
| `otp-import.txt` | Opens the [Authenticator](authenticator.md) to import accounts |

The **text viewer** wraps words to the screen; Prev and Next turn pages,
and it remembers where you were.

## Moving fast

* **Prev / Next** turn a page of the list.
* **Hold Prev or Next** in a long list to jump by first letter: the letter
  shows large in the middle while you hold.
* Large folders open at once. The first visit lists names in the order
  they are stored and sorts them in the background; the sorted order is
  kept in `/.orpheus/cache/` on the card, so the next visit is sorted
  immediately.

![Jump by letter](../shots/media_files_letter_dark_latin.png)

## Menu

![Files menu](../shots/media_files_menu_dark_latin.png)

| Entry | What it does |
|---|---|
| Play folder / Shuffle folder | Plays the whole folder as the queue |
| Play next | Puts the file after the current track; a folder's or a playlist's songs too |
| Add to queue | Puts it at the end of the queue (256 songs at most) |
| Add to playlist… | Adds it to one of your [playlists](playlists.md) |
| Mount on USB… | A disk image: opens it in USB Drive |
| Properties | Size and date; tags for music files |
| Sort | Name, Date or Size |
| Show hidden | Shows dot-files, `System Volume Information` and `/.orpheus` |
| Rename… | Type a new name for a file or folder ([below](#names)) |
| Delete… | Asks, then deletes the file from the card |
| New folder… | Type its name; it is made in the folder shown |
| Card info | Capacity, free space, file system |

**New, not yet checked on the player**: Rename… and New folder…, Add to
playlist…, Play next and Add to queue on a folder or a playlist, opening a
playlist or a `.cue` sheet, and Delete… on anything but your recordings in
`/Recordings`. Orpheus writes only inside `/.orpheus/` on the card, in
`/Playlists` and (the [Recorder](recorder.md)) in `/Recordings`; it changes
other files only when you rename or delete them.

## Names

Type with the on-screen keyboard; hold OK when you are done. The ending
(`.mp3`) stays as it is. A song that plays goes on playing under its new
name, and the queue and its bookmarks keep it.

* Playlists and `.cue` sheets find songs by file name: after a rename they
  show the song as missing. The player asks first if there are playlists.
* Music finds the song again when its library is next updated; it may then be
  among the recently added ones.
* Books, and folders the player looks for (`/Books`, `/Recordings`,
  `/Playlists` …), keep their names.
* Stop a recording first.

## Cards

FAT32 and exFAT cards work. If there is no card, Music, Files and Pictures
say so and the rest of the player keeps working.

While the player is a card reader for a computer (Settings › USB, or the
dialog when you plug it in), the card belongs to the computer and Files is
not available; eject it on the computer before you unplug.
The question comes when a computer is plugged into the running player;
Settings › USB › When connected can answer it for good. A charger is not
asked about, nor a cable that was in when the player started.
