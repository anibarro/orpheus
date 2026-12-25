# Playlists

![Playlists](../shots/playlist_root_dark_latin.png)

**Not on the player yet**: playlists are built, but the firmware has no room
for them at the moment. They work in the simulator and on the website's
[Try it](https://timschmidt.github.io/orpheus/try.html) page.

Music › Playlists shows your **Favourites**, the play **Queue**, and the
`.m3u`, `.m3u8` and `.pls` files in the card's folders (up to 64). OK opens
a list; OK on a song plays the list from there. A song whose file is not on
the card is shown dimmed and passed over.

* **Menu on a song**: Play next, Add to queue, Add to Favourites, Add to
  playlist…. Artists, albums, genres, folders and whole playlists have Play
  next, Add to queue and Add to playlist… too.
* **Add to playlist…** offers your lists and *New playlist*, which makes
  "Playlist 1" and so on. The player has no keyboard: rename the file on a
  computer.
* **Remove from list** takes a song off a playlist. The song stays on the
  card.
* The player keeps its lists in the folder **`/Playlists`** on the card.
  They are ordinary `.m3u8` files that other programs can play; copy them
  to keep them.
* A **`.cue`** file opened in Files shows the tracks of its album file; OK
  plays the album from that track.
