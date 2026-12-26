# GAME-SND: the games' sound effects (2026-12-25, branch `wp/gamesnd`)

Host and simulator, and the firmware's part behind the feature `game-sound`,
**off. Nothing of it has run on a player.** Design and as-built description:
docs/plan/05-ui-apps.md §7.13; for the owner: docs/user/games.md.

## Done

* `orpheus_dsp::effects`: three voices of square, triangle or noise, made by
  host code while they sound; no samples. Peak −12 dBFS at the loudest of the
  three volumes.
* Events of Blocks, 4096, Solitaire, Salvo and Bricks
  (`orpheus_apps::games::sound`).
* Three settings (Games › Menu, and each game's pause menu): effects on/off
  `0x0EC1` (on), their volume `0x0EC2` (Medium), lower the music while a game
  runs `0x0EC3` (off, 12 dB). Entries in `tests/settings/effects.toml`,
  differential tests in `sim/tests/settings_matrix.rs`.
* **Into the output** at the key click's places: after the DSP chain, before
  speech, so at the player's volume and under its limit.
* **Not heard**: while speech sounds, over the radio, the Jack tools, the USB
  sound card and a live microphone. An effect asked for more than 200 ms ago
  is dropped.
* **Alone** (nothing plays): by the code, the DAC starts about 70 ms after
  the first effect, stays on for 1 s of silence and stops as after a track,
  so the card task idles about 1.1 s after the last effect. An alert, speech
  or work for the card ends it in a few ms with a short decay, not a cut.
  The library build and the other chores wait while effects keep coming.

## Not done

* The browser build does not sound the effects.
* No measurement or listening on a player: whether starts and stops are free
  of pops is not known. The path is the key click's.

## Numbers

In the table of SEQ-FW.md: +152 B resident, +208 B `.bss`, 1,568 B of room
for code, one common page (6 free).

**`stack --check` fails with the feature on**: the effects can be reached from
every piece of a MIDI file, and count into the cluster `synth-render` (23
lines, budget 18). They run only while a game sounds, as the key click and the
speech do, which `hot.toml` leaves out by name. It needs this line in the
cluster's `stop` list, beside `"?*firmware::audio::speech::*"`:

    "?*firmware::audio::effects::*",

`hot.toml` was not mine to edit. Tried with the line in a
local copy: `stack --check` passes, margin 13,132 B; the file is as it was.

## Checks

On commit 19122129, exported clean: the tests of `orpheus-dsp` (effects),
`orpheus-games`, `orpheus-apps` (games, salvo, bricks, game-sound) and the
whole of `orpheus-sim` with its goldens, no bless: 877 passed, 0 failed. The
new and changed goldens (`games_sounds*`, the pause menus) were looked at.
The later checks of the branch are in SEQ-FW.md.

## For the lead: on the player (volume low; no recording of the room)

Build with `--features game-sound`.

1. No music. Blocks: move, turn, drop. Is each heard, and how late does the
   first one feel? Stop for 3 s, move again: is there a pop at the start or
   when the output stops?
2. The same with music, then Games › Menu › lower the music: down on entering
   a game, up again on leaving it.
3. Volume Low / Medium / High; effects off: silence.
4. Screen reader on: no effect over speech. Start a timer, play Bricks until
   it rings: the alert is heard at once.
5. Radio on: no effects, the radio undisturbed.
6. Bricks for 5 minutes over an MP3 and over a 24-bit FLAC: `ub=` in the log
   unchanged.
7. Leave the game: the DAC off after about 1 s, the clock down as before.
