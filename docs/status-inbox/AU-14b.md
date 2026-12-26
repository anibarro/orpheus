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

**Measured** (`xtask build`, `size`, `stack`, `check-resident`; merged with
integration-2026-12 at 028e134e, whose own image has 61,428 B resident,
146,576 B `.bss`, 4,360 B of stack margin)

| | Budget | Feature off (default) | `photos` on |
|---|---|---|---|
| Resident | ≤ 61,440 B | 60,348 | 60,396 |
| `.bss` | ≤ 147,456 B | 146,576 | 146,704 |
| Stack margin | ≥ 4,096 B | 5,384 | 5,352 |
| Room for code | ≥ 16,384 B | 20,474 | **1,098: 15,286 short** |

Room for code is now all that `photos` lacks; it takes 19.4 KB of it. The
image with the feature links; it was not started anywhere.

*1,080 B of RAM for everybody*: UI texts of exactly 4, 8, 16 or 32 bytes
(140 of them) were in sections of mergeable constants, which stay resident.
The string table now gives them one byte more; they are paged. It costs
867 B of the default image's room for code.

**`xtask build` gives what was asked for.** After `--features x`, a plain
build that found cargo's output ready linked the saved link of the image
with `x` again (three workers met it). The build now compares the saved
link's output with cargo's; another one is compiled and linked anew. The
features are in `layout.json` and in the `build: ok` line. `size`, `stack`,
`check-resident`, `hot` and `metrics` refuse when the last build failed or a
file it was made from is newer (AU-6's finding); a failed build leaves no
`firmware.yfw`. `--elf` still judges any file.

Host: thumbnails, wallpaper and the regions of a JPEG are compared pixel by
pixel or by PSNR in `orpheus-img/tests/{region,exif_wall,steps}.rs`; the
12 tests of `sim/tests/photos.rs` run the screens; a power cut at every
write of a delete leaves the file whole or gone on FAT16, FAT32 and exFAT
(`orpheus-fs/tests/powercut.rs::powercut_delete_a_picture`).

**Checks** (on the merged branch): passed: `test host`, `test golden`,
`settings-matrix --check`, fmt and clippy of both workspaces (the firmware
also with `photos`), firmware build, `size --check`, `stack --check`,
`check-resident` (default features), tests of `sim/web`. `site --check`
fails on `docs/user/music.md` (617 of 600 words, not this package's page); it
passes with integration's 79f91600 of that page. Fuzz, 150 s each, no
finding: thumb 249,823 runs, exif_thumb 6,136,342, wallpaper 50,149, region
2,388, decode 27,419 (the machine was heavily loaded; region and decode ran
300 s each on the same decoder before the merge: 15,760 and 119,272).

**Merged with wp/au12b-device** (acb1278d, then 2f375752: RAM-1, the
player's fixes, IR, speed, the sound card's speech; same day)

* The arena and the ring: only borrows from the idle loop (02 §1.3); no
  code here had another way to them.
* Thumbnails and wallpaper take turns as the other chores do: outside a
  chore, 8 ms of card work or more is followed by a rest as long (2-100 ms),
  and the idle loop rests between two thumbnails. In the playback loop they
  stay within their chore's budget, also before the DAC has started; the
  wallpaper's 32 KiB read cannot be split there and runs whole when the
  headroom covers its measured need.
* A thumbnail being made now also gives way to an alert, to speech and to a
  book (it gave way to requests only, and may take seconds). Test:
  `xtask` `waits::regress_thumbnails_rest_and_give_way`.
* `regress_service_kinds_screen_ids_setting_ids_unique` passes with any
  features: definitions are asked for the ids the build has.

| With the merge | Budget | Default image | `photos` on |
|---|---|---|---|
| Resident | ≤ 61,440 B | 58,840 | default + 48 |
| `.bss` | ≤ 147,456 B | 139,448 | default + 120 |
| Stack margin | ≥ 4,096 B | 14,364 | default − 320 |
| Room for code | ≥ 16,384 B | **7,769: fails, as on the base** | **does not link: 33 groups of 16 KiB, the window holds 32** |

The differences were measured on an image without `speech` and `read-aloud`
(it links with `photos`: 57,384 → 57,432 B, 129,328 → 129,448 B, 25,924 →
25,604 B). `photos` takes 17.1 KB of room there. With
`photos,playlists` the code itself is 2 pages too long for the code window
(130 of 128).

Checks after the merge: passed: `test host`, `test golden`,
`settings-matrix --check`, `site --check`, xtask's tests, `orpheus-apps`
without features, fmt and clippy of both workspaces (the firmware also with
`photos`, `playlists` and both), firmware build, `stack --check`,
`check-resident`. Failed, accepted: `size --check` (room for code),
`build --features photos`. The fuzz targets were not run again: the
decoders did not change.

**Not built.** Animated GIF; a slideshow while music plays; art in the
mini-player; embedded art in unsynchronised ID3 tags and in Vorbis/Opus.

**Not run.** Anything on the player; the full gate; coverage, ASan, Miri.

**Open**

* `photos` can go on by default when PG-4 has made room.
* The rests lengthen a page of thumbnails a little (at most 0.2 s for each);
  whether a page of nine still comes quickly enough shows on the player.
* On the player a menu or toast over Home shows the plain background until
  it closes (pictures are not drawn under overlays).
* Text of the outcome is UI-4b's "Could not be changed" for a delete that
  failed; a wording of its own would need another event value.

**Device checks for the lead** (feature `photos` on; tests write only in
`/.orpheus/`; the delete check on a file made for it by the owner)

* Default image, no feature needed: open
  `tests/regress/decode/slow-progressive-26982x29039` without its first
  byte as a `.jpg`: seconds until the message, and Back meanwhile.
* An alarm, and the screen reader, while thumbnails of large pictures are
  made: at once, not after the thumbnail.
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
