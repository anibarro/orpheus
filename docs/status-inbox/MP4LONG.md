# MP4LONG: an M4A is prepared before its turn comes (2026-12-31)

**Seen on the player** (48b5ca9e, 3 of 3): a song, then an ALAC M4A of 90
minutes. Up to 6 underruns while it was prepared (steps of 66 to 86 ms), and 3
or 4 at the join, where it opened in 144 to 154 ms.

**Why** (from the log, the code and counts on the host):

* The first look into the file read ahead takes 30 to 42 ms. It set the need of
  the whole kind of chore above what the PCM ring can hide, so every further
  look waited 2 s. An M4A needs 6 to 10 looks. By the sums in the log, 5 of 10
  were done in one of the runs when the join came; the join did the rest.
* The next song was asked for 256 KiB before the end: 2 s of FLAC. By the time
  line on the host, an ordinary M4A of 4 minutes is no better off than a long
  one. This was not seen on the player: its tests had songs of 13 s.
* Each look took a copy of the file's handle, whose first read walks the FAT
  over the whole file.

## What changed

1. `Volume::read_near`, for `prepare` alone: one sector of the FAT a step, and
   what it found is kept for the next look (12 bytes). Card commands for the
   player's file, by the host: 53 -> 18 with clusters of 16 KiB (the player's
   card), 279 -> 37 with 4 KiB.
2. The first look is a kind of chore of its own (`prep:find`), so the others
   learn their own need. One look a chore.
3. The next song is asked for when 40 s are left (80 s at another speed), or
   256 KiB, whichever comes first; not in a song's first 3 s; by time only if
   its length is known. Until the last 256 KiB, a request of the user goes
   before it.
4. If the queue or files on the card change meanwhile (deleted, renamed), the
   file read ahead is let go of and opened again, every 2 s at most.

**Time line on the host** (`prepare_in_time`; a FLAC or MP3 of some minutes
before; one card command in 40 takes 25 ms): before, never ready at the join;
now ready 27 s or more before it, in 360 runs.

**Measured after that on the player** (48b5ca9e, still the old code; a FLAC of
12 s before): an M4A of 2.3 MB with tables as large as the long one's opened in
140 and 145 ms with sound lost, and in 10.6 ms without loss in the one start of
three where the preparation was through. A FLAC of 17.5 MB lost nothing (10.5
ms). So the number of looks decides, not the file's size, and the walk over the
FAT is the smaller part. The looks after the first took 15 to 39 ms, not 8 to
18 as in short files. With such looks the time line gives, in 100 runs each
after a FLAC of 4 minutes: always ready, 16 s or more before the join.

## Not cured

* Looks of 15 to 39 ms still run starved. In the time line a card that stops
  for 25 ms in one is heard: 28 times in 100 runs, before the join.
* The first look is still one piece of 30 to 42 ms. A card that stops for 25 ms
  just then is heard: 2 of 40 runs of the 4-minute song.
* After a song of about 12 s there is often no time: with looks as in short
  files 3 of 40 runs were late, with those of 15 to 39 ms 76 to 84 of 100.
* The stream ring's own first read of the next file still walks its whole run
  of clusters in one, as before.
* Vorbis: its setup header is read and taken apart in one step.

**To test on the player:** a FLAC of some minutes, then an M4A of 4 to 5
minutes and the one of 90 minutes, three starts each: `join#` with `open_us`
near 14 ms, `u=0`, and no `chore: prep` line above its budget by much. Then: skip,
seek back, Repeat One and deleting the next song within the last 40 s.
