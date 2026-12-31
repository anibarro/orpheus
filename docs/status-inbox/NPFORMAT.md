# NPFORMAT: Now Playing kept the last song's format

2026-12-31, branch `wp/npformat` from `post-0.1` (28cab59b). PC only; not tried
on the player.

**Seen** on fe7c767f: after a join from Opus 48 kHz into Vorbis 44.1 kHz Now
Playing still said "Opus, 48 kHz, 93 kbit/s" beside the new title.

**Cause**, confirmed in the simulator: `Snap`, what Now Playing last drew, held
the file and the names but not the format. When a song is opened, by a skip or
by a join into another rate, its title is known first and its format only once
the decoder is open. Nothing asked for a drawing then.

**Cure**: the format is part of `Snap` (one number, 0 in the views that do not
show it). When only it changes, only the column right of the cover is drawn
again; the cover is not read again. The Details view draws its list again.

**Who else shows these values**:

* Details had the same fault; cured.
* Mini player, Home, Lock screen, Up next: do not show them.
* The screen reader reads the song afresh each time: was right.
* The length: a song opened *paused* kept the time left of the song before
  (the same kind of fault, found with the test); cured. While playing it put
  itself right within a second.

**Tests**: `regress_now_playing_kept_the_last_songs_format` and
`regress_now_playing_kept_the_last_songs_length` in `sim/tests/redraw.rs`; both
fail without the cure. The simulator can now tell the format late
(`Media::opened`).

**On the player to check**: the three songs again (MP3 48, Opus 48, Vorbis
44.1), once by joins and once by skips.

**Cost** (from the linked image, not measured on the player): resident code
47,080 B and bss 156,180 B as before; `draw` is 2,344 B (2,376 B before), and
what redraws the names line and the clock is now `draw_minor` (144 B) in the
same 1 KiB line as the names line's drawing. In this link `draw` begins 248 B
further into its line than before and so reaches into a fourth; that place
moves with every link.
