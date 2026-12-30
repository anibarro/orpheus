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

**User check** (for USER-CHECKS when it is on the player): a song with an
`.lrc` in your own script: the line changes with the voice; a song with words
in its tags without times: the pace is bearable.
