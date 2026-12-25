### 2026-12-25 — AU-14b: the rest of Pictures (worker, host only)

**State.** Done in the host crates and the simulator. In the firmware it is
the cargo feature `photos`, **off by default**: no room (figures below).
The fix for damaged pictures is not behind the feature and is in the default
image. Nothing here has run on the player.

**Done**

* **Thumbnail grid** (05 §7.6 "As built (AU-14b)"): 3 × 3, a list on
  request (new setting 0x0D04, Pictures › Thumbnails), usable at once while
  the thumbnails come. Cache under `/.orpheus/cache/thumbs`, at most
  10,354,688 B with the rotations, may be deleted; the key has the file's
  place, size and time. The camera's EXIF thumbnail is used where its shape
  and size fit. Made one at a time in the card task's idle loop and dropped
  when anything waits.
* **While a track is loaded no thumbnail is made**: the decoder arena is
  the audio decoder's. Cached ones appear, the rest stay placeholders. All
  memory is the idle arena and the stream ring; the only new static is one
  12-byte note of what a page waits for (with the feature).
* **Full size** with panning (64 px a press, 32 px a repeat), a map in the
  corner, by region; row marks let a baseline JPEG start near the part
  wanted. Progressive JPEG only from its DC scan; PNG inflated from its
  start for each part.
* **Rotation remembered**, **slideshow Shuffle and Repeat**.
* **Set as wallpaper** and Settings › Display › Wallpaper (0x0306: None,
  Picture): Home and the lock screen; text keeps 4.5:1 on any picture.
* **Delete…** with the file's name; deletes the file the question named;
  the viewer waits for the outcome (`other::PLAYLIST`, shared with UI-4b)
  and then moves on. `orpheus-fs`: `Volume::remove_file_at(locator, name)`.
* **Damaged and oversized pictures** (coordinator's finding: a 4 KiB
  progressive JPEG claiming 26,982 × 29,039 took 19 s in the sanitizer
  build): decoding ends where the data ends; more than 2^28 pixels as JPEG
  (268 MP, baseline and progressive) or 100 MP in the other formats is
  refused at the header, "too large for the player"; no step is longer than
  1,024 blocks or 16 rows and a key is looked for between two, in all
  formats, thumbnails and covers included; a cover that takes over 10 s
  counts as none. 04 §7 "Limits".

**Differs from the brief.** The coordinator suggested 200 MP for baseline
and 100 MP for progressive. Both are 268 MP: phones with 200 MP cameras
exist, and progressive reads only its first DC scan, less work per pixel
than baseline.

@@NUM@@

**Not built.** Animated GIF; a slideshow while music plays; art in the
mini-player; embedded art in unsynchronised ID3 tags and in Vorbis/Opus.

**Not run.** Anything on the player; the full gate; coverage, ASan, Miri.

**Open**

* `photos` can go on by default when PG-4 has made room.
* On the player a menu or toast over Home shows the plain background until
  it closes (pictures are not drawn under overlays).
* Text of the outcome is UI-4b's "Could not be changed" for a delete that
  failed; a wording of its own would need another event value.

**Device checks for the lead** (feature `photos` on; tests write only in
`/.orpheus/`; the delete check on a file made for it by the owner)

* Default image, no feature needed: open
  `tests/regress/decode/slow-progressive-26982x29039` without its first
  byte as a `.jpg`: seconds until the message, and Back meanwhile.
* Seconds for one thumbnail with and without an EXIF thumbnail, and for a
  folder's first page; keys while they are made.
* Full size: seconds from letting go of the key to the picture, 12 MP
  baseline, near the top and near the bottom, first and second time.
* Grid and Home with wallpaper while a FLAC and a 48 kHz MP3 play: no
  underruns (`job:image` times).
* Card and USB throughput against 06 §2.4 (no code on those paths changed;
  not measured).

**User checks**

* Pictures: thumbnails of your own photos, the right way up; zoom and move
  over one; is the step a good size?
* Set a photo as wallpaper: is Home easy to read in your theme?
