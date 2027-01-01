# UPD-TURN: an update written by the running image broke off (2026-12-31)

**Seen on the player, 3 of 3** (tape-test build of `38d2298c`, `dev update` into
slot B): the watchdog after 5 to 6 s, at chunk 598, 496 and 503 of 1,888, 6 s
and 139 s after a start, with and without a song. `last reset: watchdog,
pc=0x00260234 exc=0, waiting for thread mode`. All installs before had been
written by the old image `0841bbb5`.

**Cause.** A chunk's erase and programs run inside the control request, and the
USB loop goes back to the executor only when no SETUP is there yet. Since the
code banks (PG-4) `Installer::write` lies on the same lines of the code cache
as the head of that loop, and `compress256` and `ep0_dma` on those of what
follows: about four loads of 175 µs (693 µs at the slow flash clock) between
the acknowledge and the look for the next SETUP. The host is faster. So no
other task of thread mode ran, the watchdog's among them. From the address map
of the image and the pc (the first instruction on the line that must be loaded
there); not simulated.

**Host (this helps images that run already).** `Link::update` pauses 20 ms
before a chunk when 200 ms or 32 chunks have gone by. Longest stretch without
a pause in the test, by what a chunk takes:

| A chunk takes | Longest stretch | Chunks |
|---|---|---|
| 1 ms | 32 ms | 32 |
| 4 ms | 128 ms | 32 |
| 10 ms (about what the player showed) | 200 ms | 20 |
| 45 ms (a slow host; it leaves gaps of its own) | 225 ms | 5 |
| 400 ms (assumed: a very slow erase in every chunk) | 400 ms | 1 |

About 2 s more per update. The page uses the same code and `setTimeout`; a tab
in the background makes the pauses longer, never shorter. `dev update
--no-pauses` leaves them out, to test the firmware; the page cannot.
After an update that broke off the page says that the version before still
runs, to try once more, and then to update from the card.

**Firmware (the cure).** `ControlPipe::setup()` lets the executor round once
before it takes a request that is there already. It holds for every control
request, whatever the layout. Not reached by it, because they do not come
through EP0: the card reader, File transfer and the data of `put` (bulk).
The cost was calculated as at most 3 s for an update; the player showed about
14 s, most of it from something else (below).

**On the player (2026-12-31, the device agent's runs).**

| Image that writes | Pauses | Result |
|---|---|---|
| 0.1.0 candidates and the draft `a735c8e5` | no | broke off, 4 of 4, after about 5 s |
| the same | yes | whole and verified, 16.8 and 17.2 s, 17 rounds of the screen's loop |
| `a5d201b5`, with the cure | no | `update-check` passed, 3 of 3: 31.5, 31.4 and 31.5 s, 31 rounds each |
| `a5d201b5` | yes | whole and verified, 34.7 and 33.9 s (without, in the same session: 31.9 s) |

**Where the 14 s go** (`dev stats` before and after, `prof --pc`, `prof
--faults`; `upd-time.txt` of the device agent): code lines. The update without
pauses took 108,370 line loads, 57 for each chunk, about 19 s at 175 µs. Nearly three
of four loads are two that push each other out: `test_delay` (35 %) and the
USB loop (37 %). `test_delay` is the hook of `usb delay`; `data_out` calls it
before every 64-byte packet, 16 in a chunk, also when nothing is armed. In
`bb09550b` it lay beside `ep0_dma` (line 16). With the cure the linker put it
at 0x2a0f70, on line 3, where the loop has the constants for the same packets:
two loads for each packet, 5.6 ms for a chunk. The turn itself is the 1 to 2 ms
that were calculated.

* Not the governor: it raised the clock, from `Base` to `Max`. Not waiting: the
  player was idle for 2.6 s of the 32.
* No fault: nothing is lost, and the other tasks have their turns. It is slow
  by a chance of the layout, and another image can have it or not.
* What else pays: every control request with data to the player, about 0.35 ms
  for each 64 bytes (`put` in its old form like the update; the suite's keys
  are one packet). Data to the computer (screen reads, `stats`) calls the hook
  twice in a transfer, not for each packet: under 1 ms. By the code; not
  measured.
* For after 0.1.0: look at `DELAY` in `data_out`, `data_in`, `accept` and
  `setup` and call the hook only when it is armed. Then its place no longer
  matters. Not done here.

**For 0.1.0 after that (`wp/updhost`, host and texts only).**

* After an error `Link::update` sends `OP_ABORT` if the player still answers.
  The firmware keeps the installer for the USB side until then, and its Update
  screen says "Another update is running" (seen on the player after three
  `update-check`s). A finished install is not aborted: `update-check` and
  `update --no-reboot` say that the Update screen refuses until the restart.
* When the cable was pulled nobody can send it: the page and install.md say to
  switch the player off and on before the Update screen is used.
* The release calls its update file `orpheus-0.1.0.ofw`, no longer
  `firmware.ofw`, which the Update screen does not list. `cargo xtask release`
  checks the name by the screen's rule, a test compares that rule with the
  firmware's source, and the page finds the file in the manifest by its ending.

Checked for these: tests and clippy of `orpheus-host` and `xtask`, the site, the
wasm modules, the installer's suite (13 tests) and its page in Chromium,
markdownlint. Not run: `cargo xtask release` itself (it builds the images), the
page with a real release's manifest, the player.

**The layout is as it was.** In this branch's default image the head of the USB
loop is still at 0x260234 (line 0) and `Installer::write` at the start of bank
`system` (lines 0 and 1), as in `bb09550b`. `update-check` on it therefore
tests the cure and not a lucky layout.

**Also here**: POST-1's cure for a text without a word (`a93bdeaa`), so that the
gate's fuzz target `tts_synth` passes. Its entry is on `post-0.1`.

**Checked** (host): image, size, check-resident, stack (margin 8,468 B),
per-block, per-step, both clippies, host tests, golden, settings-matrix, brand,
site, wasm with the installer's suite and its page in Chromium; `tts_synth`
fuzzed for 60 s. **Not run**: the emulated half of `bank-run` (no Unicorn here;
its static half agrees), the whole gate, the player.
