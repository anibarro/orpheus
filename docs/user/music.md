# Music

Music finds your songs on the microSD card two ways: by **folder** (works
at once) and through a **library** of artists, albums and genres that the
player builds in the background.

![Music](../shots/media_music_dark_latin.png)

## The list

| Entry | What it does |
|---|---|
| Now Playing | Back to the playing track (only while there is a queue) |
| Resume "title" | Continue where you stopped, after switching off |
| Shuffle all | Plays up to 256 songs from the whole card in random order |
| Artists, Albums, Songs, Genres | The library (below) |
| Recently added | Songs by the date they arrived on the card |
| Folders | The card's folders, music files only |
| Bookmarks | Places you saved in long files |

OK on a song plays it, and the list it is in becomes the **queue** (the
rest of the album or folder, in list order). OK on an artist, album or
folder opens it. **Menu** on any of them: Play, Shuffle, Play next, Add to
queue (up to 256 songs). A song no longer on the card is passed over.

## The library

With a new card the player reads every file's tags, while no song is loaded
(playing or paused). Until then the library entries show "Building library…";
Folders and Shuffle all work. About 5,700 files took 11 minutes.

After you used the player as a card reader it updates the library by itself.
If you filled the card elsewhere, choose Settings › Storage › **Rebuild
library**. That is the same update, not a start from nothing: only new and
changed files are read; the others (same name, size and date) keep their entry.

Files without tags show up as "Unknown artist", and albums take the folder
name; so do Ogg Vorbis, Opus and Speex files, whose tags are not read yet. The
library is kept on the card in `/.orpheus/`.

## Playing

* **Formats**: MP3, FLAC, WAV, Ogg Vorbis, Opus and Speex, and MIDI
  files (below). AAC and ALAC (`.m4a`, `.mp4`, `.aac`), WavPack and Monkey's
  Audio decode right on the player; nobody has listened yet.
* **WavPack** (`.wv`): lossless and hybrid, mono and stereo. `.wvc`
  correction files are not used. DSD and surround do not play.
* **Monkey's Audio** (`.ape`): levels Fast, Normal and High, made with version
  3.99 or later. Extra High and Insane need more than the player has and are
  skipped. Seeking is slower than in other formats.
* **High sample rates**: WAV plays up to 192 kHz, FLAC up to 96 kHz
  (not `ffmpeg`'s above 48: [known issues](../../CHANGELOG.md)).
  What is too much is skipped with "Sample rate too high".
* **Gapless**: consecutive tracks join without a gap; some formats can still
  have a short one ([known issues](../../CHANGELOG.md)).
* **Resume**: the player remembers the queue and the position when it is
  switched off or restarted, and opens that track paused at the same
  place (Settings › Playback › Auto resume).
* **Shuffle, repeat**: Settings › Playback, or Menu on Now Playing.
* **A–B repeat** and the **sleep timer**: Menu on Now Playing.
* Browsing a large folder does not interrupt an MP3 (measured).

What the player shows while playing is on [Now Playing](now-playing.md).

## MIDI files

`.mid`, `.midi`, `.kar` and `.rmi` files play from Music and Files like
any song, with pause and seek. The player's own synthesiser plays
them with the project's own General MIDI sound set (32 sounds shared by
the 128 instruments), so they sound different from a computer.
If a file is too heavy, the player leaves out the effects (chorus, delay,
reverb), then some notes. The lyrics of `.kar` files show in the simulator only.

## Playlists and speed

Music › [Playlists](playlists.md), and [Speed](now-playing.md) in Now
Playing's menu, both tested on the player, not yet judged by a person.
