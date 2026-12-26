## 2026-12-25 — JACK-0 (host and firmware-build part), JACK-1, JACK-3: Jack tools

Branch `wp/jack`. **Nothing here has run on a player and no adapter has been
built.** The firmware part is behind the feature `jack`, which is off: it
does not fit (numbers below).

**Done**

* `crates/orpheus-jack`: the output engine (independent L/R, 10 ms ramps,
  silence on exit and on interruption), the generator, the peripheral
  controls and the profile parser, presets, `keyed` for the IR remote
  (JACK-2; frozen since `d95e97c8`).
* App "Jack tools": signal generator with 8 presets and four of the user's own, four
  settings pages, Peripherals; 38 golden images, looked at; 38 journeys in
  `sim/tests/jack.rs` judged by the samples that go out; VER-13 entries
  `0x1201–0x121D` and the packed words `0x1280–0x1286`; screen reader lint.
* Firmware: `fw/firmware/src/jack.rs`, a mode of the card task. Music stops
  with its place kept, radio and recording end, nothing goes over Bluetooth,
  the status bar shows the wave. DAC code 183 and amplifier gain 7, both
  already used by the drivers. `jack status` on the developer channel.
* The measurement for U-AUD-15/16, written, not run: 07 §5.11,
  `tests/jack/output.txt`, `cargo xtask jack-measure`, suite journey
  `jack_tools` (skipped by an image without the feature).
* Five adapter designs and profiles in `docs/hardware/`, marked as built and
  verified by nobody.

**Measured on the host** (48 kHz): frequency within 0.0005 Hz from 440 Hz to
20 kHz; level within 0.01 dB; phase within 0.01°; THD −110.2 dB (440 Hz at
−20 dBFS) to −128.7 dB; noise about −93.3 dBFS. Fuzz target `jack_profile`:
its first 607,447 runs found nothing, the gate's smoke then found an overflow
(below); after the fix 671,137 runs in 301 s, nothing.

**What the feature needs** (measured 2026-12-25; "full" is the shipped set,
speech and books; "no speech" was built only to measure, because the full set
with `jack` does not link)

| Budget | full, without | no speech: without → with | `jack` adds | full, with (calculated) |
|---|---|---|---|---|
| resident (61,440 B) | 61,340 B | 59,648 → 60,344 B | 696 B | 62,036 B: **596 B over** |
| `.bss` (147,456 B) | 146,944 B | 137,176 → 137,288 B | 112 B | 147,056 B: fits |
| stack margin (4,096 B) | 4,112 B | 15,640 → 14,616 B | 1,024 B less room, same worst depth | 3,088 B: **1,008 B short** |
| room for code (16 KiB) | 42,485 B | 96,424 → 48,562 B | 47,862 B | **5,377 B short of fitting, 21,761 B of the 16 KiB** |

`xtask build --release --features jack` ends with "paged rodata and cold code
need 33 groups of 16 KiB … the window holds 32"; the last group holds 10,606 B.
Of the RAM, `MAIL` (328 B, in `.data`, so it counts as resident) is the largest
piece. The mode's state is leased from the decoder arena only while it runs:
5,008 B (`Shared`: engine 3,384 B, of which the profile 1,420 B; a keyed
code; one block) and 4,097 B to read a profile or the presets.

Without the feature every section keeps its size to the byte.

**Bugs found and fixed here**

* A sawtooth or triangle of about 1 Hz and −70 dBFS went silent by itself: it
  stands 50 ms on each sample step and the guard took that for a constant
  level. Found by the random-case test; dithered now
  (`regress_a_slow_quiet_slope_is_no_constant_level`).
* A plain pulse of 43 s or longer in a profile overflowed the check against
  constant levels, and `wait 999999999h` the time itself: a panic on the
  host, a wrong answer in the firmware's release build
  (`regress_a_very_long_plain_pulse_is_refused`,
  `regress_a_duration_of_many_hours_is_refused`,
  `tests/regress/jack_profile/`).
* The mode's state was made on the card task's stack first (a frame of
  8,944 B, 3,032 B more than the image's worst); written in place now. Found
  by `xtask stack`; that check is its regression test, with the feature on.

`App::on_player` says no for Jack tools (as for the Sequencer) until the
feature is on in the shipped image; turning it on changes Home's positions
that `xtask`'s soak and suite tests expect.

**Decisions made here, to confirm**

* Until U-AUD-15/16 are measured: no constant level, no 96 kHz, nothing above
  the level of music at volume step 30. So CV and gate need the adapter that
  rectifies a tone. No DC offset, no dBV.
* The output ends when any cable is plugged in, charger or computer (the
  firmware cannot tell them apart); starting while one is connected is
  allowed after a note shown once.
* Not built: the generator over Bluetooth.
* A 16th app does not fit `0x0107`'s 16-bit mask (Home's apps): Jack tools is
  the 15th.

**Found, not changed**: `cargo test -p orpheus-apps` without features fails
`regress_service_kinds_screen_ids_setting_ids_unique` (`READER` exists only
with `screen-reader`); `cargo clippy -p orpheus-jack` alone reports
`needless_return` in `orpheus-synth`'s `fx.rs` without its default features.
The workspace runs are clean.

**Device checks for the lead** (once an image with the feature fits)

1. `xtask dev suite jack_tools`, nothing in the jack.
2. `jack status` while the generator plays: `underruns=0`; `block_us` below
   2,667 (128 frames at 48 kHz).
3. The measurement of 07 §5.11, then `orpheus_jack::limits` and 01 §9.
4. Music › Play after the generator goes on where it was; Bluetooth audio
   comes back; held Back is silent at once.

**User checks wanted** (for USER-CHECKS.md, after the lead's)

> **Jack tools.** Do not wear the headphones; hold them near your ear. Home ›
> Jack tools › Signal generator, OK: a steady tone. Up/Down on the frequency
> follows without clicks; Back is silent. Menu › Presets › the 20 Hz–20 kHz
> sweep runs smoothly. Report clicks, breaks, or a tone that goes on after
> Back.

> **One adapter** (only if you want to build one): choose it in
> `docs/hardware/`, check it with a multimeter first, then try its profile.
