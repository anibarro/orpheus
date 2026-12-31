# GAPS-1: gaps between plan and firmware (2026-12-30)

Branch `wp/gaps`. Host-tested and built for the player; **nothing here has
run on a player**.

## 1 Lyrics on the player

As built: 05 §7.1. The simulator runs the same code (`orpheus_library::lyrics`).

Bytes, against 9b5b313a (release build, default features):

| | Before | With lyrics |
|---|---|---|
| Resident | 60,092 | 60,196 (+104) |
| `.bss` | 140,872 | 140,912 (+40; the page uses the text viewer's window) |
| Bank `lists` | 44,700 | 52,032 (+7,332) |
| Common code pages free | 8 | 7 |
| Room for code | 69,238 | 65,150 (−4,088) |
| Stack margin | 11,364 | 11,364 |

Merged with next-image b0169fb2 (Sequencer and library merges, the alarm beside
a recording): resident 60,196, `.bss` 140,912, room for code 62,964, 7 common
pages free, `lists` 53,076, stack margin 11,356; all within budgets.

The common part (about 2.8 KB) is Now Playing's drawing and the page's reader;
the resident part the calls into the bank and the new chore's costs.

Tests: `crates/orpheus-library/tests/lyrics.rs` on a card image (beside the
file; ID3 in three encodings behind a 200 KB picture, SYLT, FLAC; choruses in
any order; 1,500 lines with seeks both ways, one step per page when followed;
folders in pieces; 300 files of hostile bytes), `orpheus_apps::lyrics`,
`sim/tests/media.rs::lyrics_follow_the_song`, two new golden scenes.

**For the player** (files under `/.orpheus/test/`):
1. A FLAC and an Opus file with an `.lrc` each, in a folder of 300 files, the
   Lyrics view open for a whole track: underruns 0; `chore:` lines of
   `job:lyrics` and their needs. The seed is 20 ms, a guess.
2. Seek back and forth by 1 minute; skip to a track without lyrics ("No
   lyrics" comes, how long after?).
3. Text viewer open, quick panel, Now Playing › Lyrics, back twice: the text
   is there again.
4. Lyrics during a capture of the profiler: the page is lost and comes within
   2 s after it.

5. Rename the song that plays with its lyrics open (TXT-1): "No lyrics" comes;
   rename its `.lrc` the same way: they are back.

**User check** (for USER-CHECKS when it is on the player): a song with an
`.lrc` in your own script: the line changes with the voice; a song with words
in its tags without times: the pace is bearable.

## 2 Small ones, and a row's label

`orpheus_apps::kept`: what apps keep over a restart, three records of the
settings store in their stored form (`0x06F2` stopwatch 8 B, `0x06F3` Home's
order 24 B, `0x06F4` USB Drive's last images 144 B), written by the UI loop
like the radio presets, held back in a test session, cleared by a factory
reset. They are not in the settings table and so not in `effects.toml`; their
tests are named below.

* **Stopwatch over a restart** (05 §7.8): right to a second, laps not kept.
  Switched off, it counts on as far as the clock does (which has stopped after
  some restarts: then it stands). `sim/tests/tools.rs::stopwatch_over_a_restart`.
* **Properties of a queued track**: Up next › Menu › Properties, a chore of the
  card task in the place of the titles' window.
* **Home's order**: Home screen › Menu › Move up, Move down. Settings is no
  longer in that list (it cannot be hidden and is last), so the list has room
  for every app again: with 15 apps the last had no row.
  `sim/tests/apps.rs::home_order_is_the_users`.
* **USB Drive's last three images**, with the mode they had; the name is
  checked before the card is lent. `sim/tests/usb_drive.rs::last_images_…`.
* **A setting's label beside a long value** (from the player, 12-30): the
  label keeps half the row, focused or not; the value is cut and moves in the
  focused row; when both are too long both move. The extra room information
  pages gave the value (`wide_value`) is gone: one rule for all rows.
  `sim/tests/ui7.rs::regress_a_long_value_cut_the_label_to_a_letter`.

Merged with next-image cff28da8 (TXT-1, VER-5): resident 60,332, `.bss`
141,532, room for code 58,548, 7 common pages free, `lists` 55,644, stack
margin 10,628; all within budgets.

**For the player**: start the stopwatch, `reboot`, look (± 1 s); move two apps,
reboot, look; present an image, disconnect, present it again from the first
page; Properties of a queued track while a FLAC plays (underruns 0).

## Item 3: the alarm's sound (2026-12-30)

* `tools::ring` (host crate, both the firmware and the simulator): what
  sounds and how loud. Each alarm: beep, music where it stopped, the radio's
  last station; if nothing sounds within 6 s, it beeps.
* Alarm volume (as player, at least 15 of 30; or 10 to 30) and Rising volume
  (from 5, 30 s), the timer's too, bounded by the volume limit. One place sets
  the level (`Fw::alert_volume`): the DAC, the tuner's pair, and the music's
  amplifier gain while it beeps beside the radio.
* Settings `0x0D45, 46, 48–4B` packed into `0x0D3C`; the new service context
  `alert` in effects.toml.
* Tests: `sim/tests/tools.rs` (own volume, radio, music),
  `loudness_is_heard_and_within_the_limit`, `an_alarm_has_the_musics_gain`
  (orpheus-fm).

Resident 60,332 (unchanged), `.bss` 141,540 (+8), room for code 57,628 (−920),
stack margin 10,628.

**For the player**: volume 0, timer 1 min: the beep is heard; the same with the
radio on at volume 1, and beside a tape (`rec status` alarm=); the radio is as
loud as before after it. An alarm with Music and one with Radio, OK stops them.
Rising volume by ear. With Bluetooth headphones connected: is it heard there
(the module's feed is behind the DAC's volume)?

## Item 4: Steps' Month tab (2026-12-30)

Thirty bars, Up/Down choose a day, its date, count and distance below. The
history holds 30 days (96 B more on the card, 68 B more in SRAM3, taken from the
trace ring); the file is the old 68 bytes and 96 more behind them, so either
firmware reads the other's (`the_seven_day_file_reads_both_ways`, and the
adversarial tests over both parts).

**For the player**: after the update Week shows the same days as before.

## Item 5: slideshow over music; fade around a skip (2026-12-30)

* The decoder's memory: MP3 leaves some 41 KB of the arena, FLAC 24 KB, Opus
  2 KB, and the stream ring is in use, so decoding beside music would work
  for some files only, as work cut into the playback loop. Instead the viewer
  keeps what it showed (32 KiB a picture, 512 at most) and shows that beside
  music, as Big art does. The slideshow passes over the others.
  `sim/tests/photos.rs::slideshow_over_music`.
* Cost: the first look at a picture writes 32 KiB before it appears.
* Fade around a skip: built since AU-6 (10 ms); 05 §7.1 said otherwise.

**For the player**: run a slideshow of 10 photos once, play a FLAC, run it
again: underruns 0; time of a picture's first look before and after
(`pic:` lines); `dev suite` pictures journeys.

## The alarm's volume stays the alarm's (2026-12-30)

After an alarm nobody stopped, its music or radio plays on at the alarm's
volume, and the player's own volume is not touched: it returns at a pause, a
stop, the end of the queue or when something else is started (a folder, a list,
a bookmark, a station). A volume key goes on from what is heard and is the
user's. The firmware stores no volume at all (it starts at 12), so nothing of
the alarm's can outlive a restart. `sim/tests/tools.rs::
an_alarms_volume_never_becomes_the_users`.

## Item 6: Diagnostics' checks (2026-12-30)

Keys, Display, Sound, Motion, Card speed (05 §7.11); not built: sweep, random
read latency, the event list. The screen is in the bank `system`.

**For the player**: (a) Keys: each key lights, two at once; the ladder values
per key are worth writing down. (b) Sound: left is left. (c) Motion: flat on
the table Z is near 1,000. (d) Card speed against `dev card bench 8`.

## Store keys (2026-12-30)

With every feature the settings store had fewer than 32 of its 192 keys free.
The alarms' days and on (eight keys) are bits of `0x0D3D`/`0x0D3E` now, the
Recorder's eight small settings of `0x0D52`. At the start the firmware reads
the old records once, writes the words and removes the old ones and the four
retired since November; a removed key's place is given away when a new one
needs it (`orpheus-settings`), so they no longer count. An older firmware
started afterwards shows defaults for those sixteen settings.

**For the player**: before the update note the alarms and the Recorder's
settings, after it they are the same; `test info` shows fewer keys.

## Language packs: a measured plan, no code (2026-12-30)

**Size.** 1,302 texts, 19.2 KB in English. The two test packs translate 721
(Russian, 15.7 KB) and 670 (Japanese, 10.3 KB): 1.77 and 1.23 times the
English bytes of the same texts. Complete packs, with their table of 4 B a
text (5.2 KB): Russian about 39 KB, Japanese about 29 KB.

**Fonts.** Russian needs none (Cyrillic is in the UI font). Japanese: the
firmware draws no fallback glyph at all today (`Gfx::new(.., None)`), so also
Japanese file names are boxes. The 670 texts use 360 characters; a complete
pack perhaps 600 to 900, as a subset of 34 B each 20 to 31 KB. The whole
Unifont for names and tags is 2,162,688 B.

**Where.**

| | Texts | Japanese subset | Whole font |
|---|---|---|---|
| Paged rodata, in the firmware | 68 KB of some 142 KB free (before the merge); updated with the texts' numbers | 20 to 31 KB more | no |
| Resources, NOR `0x400000`, 2,359,296 B, not used by the firmware | needs a reader and a RAM copy: a text is a `&'static str` everywhere | possible | fits, 196,608 B left; written by `install-full` or a new update path only |
| Card | as before, and no language without the card | possible | possible, slow while music plays |

**Cost of a lookup.** A table entry and the text, each perhaps a line load
from flash (180 µs), nothing when the line is there; English costs the same
two. A list page of seven rows cold: 14 loads, 2.5 ms. A fallback glyph: 33 B
through `GlyphSource`, once each, then from the cache of 64 (2.2 KB RAM).

**Proposal.** Both packs in paged rodata behind a cargo feature each, first
Russian (39 KB, no font work), then Japanese with its subset (about 60 KB);
the whole font for names apart, in the resources region, as it needs a way to
install it. Before any of it: 581 and 632 texts to translate, and a reader of
each language to check them.

## Figures of items 4 to 6 with next-image 2b1a9c12 merged (2026-12-30)

| | Item 3 (before the merge) | Now, both together |
|---|---|---|
| Resident | 60,332 B | 60,420 B of 61,440 |
| `.bss` | 141,540 B | 141,644 B |
| Room for code | 57,628 B | 48,870 B |
| Common pages free | 7 | 5 |
| Rodata window free | 142 KB | 132,637 B |
| Stack margin | 10,628 B | 10,012 B |
| Banks `system`, `lists`, `pictures` | pictures 68,614 B | 54,990, 58,048, 70,054 B |

The difference holds next-image's own work too; it was not measured apart.
The move of the old settings at the start first landed in the UI task's poll
(+1.2 KB, 312 B over `idle-home`'s lines, no build); it is polled in a
function of its own now (556 B).

`settings_mount` fuzzed for 60 s (68,735 runs, no finding); it uses 16 keys,
so a full index is covered by `full_index_before_full_sector` only.
