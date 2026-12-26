# UI-7: the screens against the plan and the manual (2026-12-26, simulator only)

Every app of 05 and every page of docs/user was compared with what the
simulator draws. What was a fault or a small gap is fixed, each with a
`regress_` test (docs/regressions.md, package UI-7). No player was used.

## Fixed

* **Long titles** rest after three rounds and ask for no ticks while they
  rest (merged before, 00abbe47).
* **Short presses under load** are no holds: edges carry their sample time.
* **A tape or a recording** is not ended without "Stop recording?"; while a
  tape runs with Partial songs off the question says that the song being
  taped is not kept. The Sequencer does not ask yet (`seq.rs` belongs to
  wp/gamesnd).
* **Cut texts.** 41 texts that never scroll were cut in one of the three
  languages (hints, dialog titles, buttons), and about 30 setting names in
  English. They are shorter; a focused row shows its value whole and scrolls
  its name; in large text a dialog or a hint that does not fit is drawn in
  the normal size instead of being cut. A test draws every golden screen in
  three languages and fails on a cut text of the string table.
* **Overlaps**: the Recorder's state under its digits; the USB Drive's file
  name on the picture; the reason of a refused image without its last line.
* **A line ("Started") over the button** of a dialog that opens after it.
* **"Not available yet"** in places where the function exists: Now Playing in
  the quick panel, Music without a library (now: how to get one), an update
  file in Files (now: the Update screen).
* The simulator offers "Original firmware" only with `set:dual=1`, as the
  player (full layout) does not have it.
* Manual and plan: names of settings, radio over Bluetooth, Home's grid,
  update files.

## Second look (coordinator, 2026-12-26)

The test for cut texts left out lists in Russian and Japanese and lines
joined of several texts ("WAV · 44.1 kHz · Mono"). With both it found 116
more in the two packs, all shortened; the Japanese "write", "preparing",
"dropped" and "caution" were transliterated for want of glyphs (28 added to
the simulator's subset from Unifont 17.0.05). Left out: the Sequencer, lists
in large text (the focused row scrolls), values other than the ones the
scripts and defaults show. In the firmware's English: "Clear caches?" lost
its last line; the camera profile's row is shorter.

## Audits

Each run over the golden scenes, without a player:

* Every key on up to six scenes a screen: no dead key costs a function.
* The quick panel opened and closed over each scene: a time being set was
  lost, Up next forgot its row and the equaliser its band, a
  picture at full size came back fitted (all fixed). Left: the
  Authenticator's form (off in the firmware) comes back at its first row, to
  be done before it is switched on; the PIN has to be entered again on
  purpose.
* Large and Extra large text: Infrared and one menu title (fixed).
* Five themes, three accents: nothing drawn over another.
  Rotation, lock and screen saver are as 05 says.
* Contrast: every text of the golden scenes has 4.5:1 in the five themes, as
  drawn, and every pairing of the theme with every accent. Before, in Dark:
  a focused row's value 3.6, "FM"/"MIC" 4.0, red buttons 3.7 and 3.0 with the
  focus, "Preparing the book" 3.9; the screen saver in the light themes 1.8.
  Not yet: the Sequencer's grid and keys (with its author).
* Texts of toasts fit their 48 bytes.

## Missing translations

573 of 1,280 texts (9e5b5c77) have no Russian and 610 no Japanese
one; they show in English. The packs exist only in the simulator and are not reviewed
(decision 2026-12-26: not translated now). `sim/tests/packs.rs` fails when
the number grows.

## Pictures

`cargo xtask screens` writes `docs/screens/`, an index by app that points to
the goldens (10 MB, kept once). A test of xtask fails when it is out of date.

## Larger gaps, not started

What the plan (05) promises and the simulator does not have. Sizes are
guesses from similar code, not measurements: S under 2 KB of paged code, M 2
to 8 KB, L more or a new part of the firmware.

| Missing | Size | Note |
|---|---|---|
| Rename (files, presets, recordings, playlists), New folder | M | with the Authenticator's `TextEntry`; cost below |
| Steps: Month tab | M | needs 30 days of history on the card |
| Alarm: actions and volume ramp | M | |
| Full Diagnostics page | M | |
| Language packs on the player | L | packs exist in the simulator only |
| Lyrics on the player | M | the screen exists in the simulator |
| Animated GIF | M | |
| Slideshow over music | S | |
| Slide animation between screens | M | needs a second frame or drawing twice |
| Stopwatch goes on across a restart | S | |
| Recorder: new file at a mark | S | |
| USB: start while holding Next, recent images | S | |
| Order of Home's icons | S | |
| Remote over Bluetooth, pointer | L | |
| Fade around a skip | S | in the audio path, needs the player |
| File info in the queue's entries | S | |
