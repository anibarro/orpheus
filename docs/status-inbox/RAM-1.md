# RAM-1: room in the static RAM (2026-12-25, host only)

**Result.** Measured at 139318d1 (the last commit with code): `.bss` 7,480 B
smaller, resident 1,512 B smaller, static stack margin 9,212 B larger. Room
for new statics: 9,228 B by the stack margin, 7,992 B by the `.bss` budget,
which is **200 B short of the 8 KiB asked for**. Accepted by the lead: what
is left is pieces of 64 to 500 B. Room for code: 36,689 B.

| | base 671c142a | 850cbf13 | b9001214 | 139318d1 |
|---|---|---|---|---|
| resident (limit 61,440 B) | 61,340 | 59,780 | 59,812 | 59,828 |
| `.bss` (limit 147,456 B) | 146,944 | 143,408 | 141,352 | 139,464 |
| stack margin (at least 4,096 B) | 4,112 | 9,348 | 11,532 | 13,324 |
| room for new `.bss` by the margin | 16 | 5,252 | 7,436 | 9,228 |
| room for new `.bss` by its budget | 512 | 4,048 | 6,104 | 7,992 |

A feature's statics have to fit both. No budget was raised; none was lowered
either, because the room is for the features being built (`budgets.toml` says
so).

**How.** Memory that was reserved for one use although another could never
need it at the same time now has one owner at a time, and the deepest calls
were taken apart. The mechanism and the four ways a feature claims memory are
in 02 §1.3 ("Claiming memory"):

* another task gets the pool as a typed loan (`orpheus_audio::pool::Loan`,
  `firmware::pool`): card reader and USB Drive, whose own futures lie in it
  too (at most 7,064 B, checked when the firmware is built);
* a feature beside a decoder asks `Beside::claim`, which refuses rather than
  take a byte from the decoder or from another feature. Nobody claims yet.
  **Opus stereo leaves 2,360 B**, so a feature that needs 4 KiB (speed)
  needs an answer for Opus;
* the largest file that plays is unchanged (62,368 B of arena; tested at the
  limit with FLAC and Vorbis).

**Faults found on the way** (the second and the fourth are this package's own)

1. The developer upload's DMA could still write into the arena after the
   upload had ended (5dca3650, found by reading).
2. The fix for it hung the player, 4 of 4, when a bulk `fput` was cut off and
   a card command followed: the card task polled every 500 us for the USB
   task and kept evicting its code. Fixed in 70fd3a96; the rule is 02 §3.2
   item 7.
3. A second `prof off` could write 4 bytes into the text viewer's window
   (72f5f4ad, found by reading).
4. 305fa203 took the card's bounce block for good at the first
   `Card::open`. Formatting a card that does not mount opens the card a
   second time and failed ("care: format failed", 2 of 2 on the player,
   together with the device worker's `care::rescue`). The fix is the device
   worker's **be8182b1 on wp/device** (`Card` gives the block back when it is
   dropped, `regress_card_opened_once_only`); it is **not on wp/ram**. The two
   branches are merged together, never wp/ram by itself (the lead's
   decision). `git merge-tree` finds no conflicts.

One fault was in a test, not in the firmware: the fuzz target `bt_tx` took two
volume reports completed by one operation for a fault (orpheus-bt unchanged
since the base). Fixed, input kept in `tests/regress/bt_tx`.

**Short waits.** One wait could starve what it waited for (`end_staging`,
fixed). `resume_at_start` waits for the UI too, but every 20 ms and for 2 s at
most; left as it is.

**Looked at and not done:** see 02 §1.3 (an app slot, one listing window, a
shorter arena). Also: the games' memory shared with the text viewer's window,
because the games go on saving after their screen has closed. Open, in
old code, found by reading: stopping a bulk USB DMA also stops EP0's, and the
other way round. The player showed no fault from it (uploads cut off while
`status` was polled, 8 of 8 pass), so the fix that was drafted is not
committed.

**Checks**

`cargo xtask gate --no-dev` on 139318d1: **passed**.

| Step | |
|---|---|
| fmt, fmt (fw), clippy, clippy (fw) | passed |
| test all | passed (host, golden, pagelink, conformance, Opus vectors, 48 fuzz targets of 60 s, settings matrix 13,719 of 13,765 cells) |
| brand, site | passed |
| build --release | passed (slot 1,622,016 B, 127 code and 63 rodata pages) |
| size, check-resident, stack | passed (13,300 of 26,624 B nested) |
| dev hil smoke | **not run** |

The run before it, on 5c45e62e, failed in the fuzz target `bt_tx` only (above).

For a bisect. Built and measured alone: 305fa203, 5dca3650, 850cbf13 (just
before it was formatted), b9001214, 7be4c700, 5c45e62e, 139318d1.
**Never built alone** (the lead's decision, round one on the player found no
regression that needs it): 2f9c4273, 3821d2e9, fbcf639e, 56167330, 12b31f5f,
2fb3f87e, 72f5f4ad, 70fd3a96, 1e594bab, a745d9d8, 2b1fb892, 88c491f9,
3e57b004, f6d4de04, 2cbd0ae8, af128dbf, 5805d9eb; of these 2cbd0ae8, af128dbf
and 5805d9eb passed `clippy (fw)`. Known: 850cbf13 fails `clippy (fw)` (fixed
in 88c491f9); 7be4c700 builds but fails `stack --check`, by an indirect call
that came with 70fd3a96 (fixed in 1e594bab without an exemption).

Slow units of that gate run, tried again alone. `ui_keys`: 30 s of CPU time
at the base and at the tip alike (sanitizer build), so not from here.
`orpheus-img` `decode`, unchanged by this package: **a truncated 4 KiB
progressive JPEG whose header says 26,982 x 29,039 pixels costs 19 s of CPU
time** on the workstation (sanitizer build); `MAX_DIM` allows it. Open: how
long the player works on such a file, and whether a limit on the pixel count
is wanted.

Creating files costs what it did (2fb3f87e): 1,600 files in 4 folders on
FAT16 take 108,295 sector reads and 14,928 writes before and after, the card
image is identical, instructions within 0.03 %.

**The device step was not run by this package.** The device worker reported,
on the player:

* 850cbf13: playback CRCs, 7 card reader rounds and 2 USB Drive rounds pass,
  stack free at run time 4,896 -> 13,240 B; faults 2 and 4 above.
* with 72f5f4ad, 70fd3a96, 1e594bab and be8182b1 (build 10792e6f): bulk
  uploads cut off 12 of 12 pass, cut off while `status` is polled 8 of 8,
  time-out and chunked `fput` pass, no "usb: recovery" line; an unreadable
  card is formatted, and a mounted one; a long text paged while 48 kHz Vorbis
  plays, 0 underruns; `prof off` twice with the text open, text unchanged.
* one fault there: after the profiler had taken the viewer's window, the page
  stayed blank on Next and Down until Prev. The device worker has the fix in
  `screens/text.rs` (`regress_text_viewer_stayed_blank_after_a_lost_window`),
  not on wp/ram.

## For the lead: second round on the player

Done: everything up to 850cbf13, and 72f5f4ad, 70fd3a96, 1e594bab with
be8182b1 (results above). These later commits change what runs on the
player; one image with all of them is enough. If something fails, the commit
is the one named.

| Commit | What changed | What to check |
|---|---|---|
| 2b1fb892 | Vorbis set-up is read table by table | Vorbis files of several qualities: open, seek, gapless join, against the known CRCs; `Chained` Ogg if at hand |
| 88c491f9 | album art lookup, same logic written differently | album art from the cache, from the file and from the folder, while playing |
| 3e57b004 | the Authenticator's list reads an entry before its code; its card work is pinned in place | unlock, the list with TOTP and HOTP entries, scrolling it, next HOTP code, PIN change, import; all while music plays |
| b9001214, 2cbd0ae8 | the DSP's piece buffer lies in the arena's last 2 KiB, which the chores use in turn | **every codec** and MIDI with EQ on, 16 and 24 bit, against the known CRCs, **while** the text viewer pages, a folder is sorted, the library builds and state is saved; pause and resume; `synth bench` hashes; screen reader over music |
| 5805d9eb | a Books step's buffer and directory entry are lent | first search of a library, open TXT, FB2 and EPUB, page both ways, contents, bookmarks, close and reopen at the same place; a book opened and laid out **while music plays**, while paused, and idle; read aloud; the card reader with a book open, then the book again |

a745d9d8, f6d4de04, af128dbf, 9bbd100c and 139318d1 change no code that runs. For all of them:
`xtask dev msc-bench` not below the targets of 06 §2.4, decode times in
`status` not above the old image's, no underruns, stack free at run time.

## User checks

* Copy music to the player through the card reader, eject it, and play it at
  once. Repeat it with a book open.
* Read a book for a few pages while music plays, connect the player to the
  computer as a card reader, disconnect it, and go on reading: the page is the
  same.
* Open a long text file, page through it both ways while music plays: no line
  is missing or wrong, and the music does not stutter.
