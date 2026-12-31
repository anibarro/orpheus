# Now Playing

The screen of the playing track: the cover with the file's format beside
it (type, sample rate, bit depth, bit rate) and its place in the queue;
below them, on one line across the whole screen, the artist and the title,
which scroll by three times when they are too long, then stay still, cut
short with "…" (always still when Settings › Display › Animations is off
or in Battery saver);
then the progress bar and the time. Large text shows the title, artist and
album in big letters instead of the cover.

![Now Playing](../shots/media_np_dark_latin.png)

The artist and title come from the music library. A song that is not in it
yet shows its file name, and so does the next song for its first seconds
when tracks play without a gap.

## Keys

| Key | Press | Hold |
|---|---|---|
| **OK** | Play / pause | Stop |
| **Next** | Next track | Seek forward, faster the longer you hold |
| **Prev** | Back to the start of the track; within its first 3 s, the previous track | Seek back |
| **Up / Down** | Change the view | |
| **Menu** | Options (below) | Quick settings |
| **Back** | Leave; the music keeps playing | Home |

## Views

Up and Down cycle through the views; the player remembers your choice.

| View | Shows |
|---|---|
| Standard | Cover, format, artist and title, progress |
| Big art | The cover over the whole screen; the text appears for 3 s after a key |
| Up next | The queue. OK jumps to a track; Menu removes or moves it |
| Details | Codec, bit rate, sample rate, channels, file |
| Lyrics | The words, from an `.lrc` file beside the song (same name) or from its tags. Without times they move evenly with the song. **Not tried on the player yet**; `.kar` files show theirs in the simulator only |
| Levels | How loud the left and right sound is, and its bass to treble in 16 bars |

![Big art](../shots/media_np_bigart_dark_latin.png)
![Up next](../shots/media_np_upnext_dark_latin.png)

**Covers** come from a picture embedded in an MP3 or FLAC file, or from a
picture named like `cover`, `folder` or `front` in the track's folder. The player makes a small copy the first time and keeps it in
`/.orpheus/cache/art` on the card. Making that copy can cause a short
dropout at the start of a track (known issue).

## Menu

![Now Playing menu](../shots/media_np_menu_dark_latin.png)

* **Shuffle**, **Repeat** (off, one, all)
* **Add to Favourites**, **Add to playlist…** (see
  [Playlists](playlists.md))
* **Bookmark here**: saves the position; Music › Bookmarks lists them
* **A–B repeat**: set A, set B, clear
* **Equaliser…**, **Sleep timer…**
* **Go to album / artist** (songs from the library), **Go to folder**
* **Delete file…**: asks first, then deletes the song from the card. While
  music plays on, that can take over a minute ([Files](files.md#menu))
* **Details**: the file's format, size and place
* On a track in Up next: **Properties** (its file), **Remove from queue**, **Move up**, **Move down**
* **Speed**: 0.5× to 2× with the pitch kept, for a talk or for learning a
  piece. Very low notes can warble. MIDI files, stereo Opus files and a few
  very large FLAC files always play at 1.0× (no memory is left beside their
  decoders); the menu shows that. A song that takes too much work to decode
  at the speed you chose goes on at the nearest one that works: the player
  says "Too fast, now 1.5×", and the menu shows it. The next song starts at
  your speed again. New: measured on the player, not yet judged by ear (user
  check 45)

## Sound

Volume works on every screen. The equaliser (presets and a 5-band custom
curve), balance, bass, crossfeed and channel mode are in Settings › Sound
and apply while you listen.
