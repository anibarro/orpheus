# OGG-LEN: the length of songs whose decoder does not know it (2026-12-30)

Branch `wp/ogglen` on d1afbbdd. No device work.

## Ogg Vorbis, Opus, Speex

**Found.** All three showed length 0, `-0:00` and an empty bar; no automatic
bookmark in long files. The library did not know the length either: it listed
these files without reading them. Ogg FLAC is not played by Orpheus.

**Done.** `orpheus_ogg::length`: the last page's granule position less the
stream's start (04 §2.1b). `Ahead` reads one more window at the file's end
while the song before plays; a fresh start reads two windows before its first
block (`ogg_length`); the library's scan reads the same two places. No length
for cut, damaged, chained and late-starting files.

**Card work.** Read ahead: one window of 8 KiB more, its own chore piece (up
to nine more for a last page of 64 KiB). Fresh start: two reads. Join: none.
Library: an opened file and two reads for each Ogg file; none before.

**Size** (base d1afbbdd → this): room for code 46,156 → 43,378 B, bss
142,084 → 142,100 B, resident 60,740 B unchanged, stack margin 9,172 B.
`play-block` is as large as before: the length goes into `info` in
`track_starts`. per-step, per-block and `bank-run --static` pass; no limit
changed; `ogg_length` is a `[[rare]]` of per-block.

**Tests.** `crates/codecs/conformance/tests/ogg_length.rs`: the length against
the decoded one for the corpus (Vorbis and Opus to the sample, Speex within
its last packet and 20 ms), damaged, cut and chained files, hostile heads, the
library's budget. The fuzz target `probe` runs the preparation too.

**Not done.** No golden of Now Playing with an Ogg song: the simulator takes
its lengths from decoding whole files, so the image would not show this code.

## For the player

* Vorbis, Opus, Speex: length, remaining time and bar in Now Playing, after a
  fresh start and after a gapless join.
* `prep_us` and underruns at joins into such songs; time from key to sound at
  a fresh start.
* Seeking near the end; the automatic bookmark in a file over the long limit.
* Files already in the library get a length only when it is built anew or the
  file changes. Time of a scan with many Ogg files.

## Seen, not changed

* The library does not read the tags of Ogg files.
* A file joined from two copies of itself (same serial) has the length of its
  last part.
* Vorbis and Opus seeks take the stream to start at position 0; recordings
  cut out of a broadcast do not. They get no length.
