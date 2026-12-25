### 2026-12-25 — UAC-4: the screen reader over the computer's sound (worker, no player)

Owner's answer of 2026-12-25: the screen reader shall speak while the player
is a sound card. Built as an overlay on the stream, not by taking the output:
the alarm's way would have silenced the computer for every word. Nothing here
has run on a player.

* **One way for all the player's own voices** (06 §2.7, `orpheus_usb::uac::
  desk`): the card task lays speech and an alarm's beeps over the next 3 ms of
  the ring; the packets do not wait for it. Speech follows Speech volume and
  Music while speaking (Paused silences the computer, which the player cannot
  pause). The player's volume holds for the voice, the computer's for the
  computer; where the one DAC volume has to move, it moves in under 12 ms of
  silence at each end.
* **Simulated** (`sim/tests/soundcard.rs`, `under_the_speech`): real speech, 44.1
  and 48 kHz, clocks ±500 ppm apart, packets up to 0.7 ms and the card task
  up to 1 ms late: no gap, never under 300 of 384 frames of reserve, every
  sample of the speech heard once. Card task up to 40 ms late (`desk::tests`):
  the voice has holes, the stream none.
* **Recording**: neither the loopback source nor the microphone's or the
  radio's samples get the voice added; the loopback is not lowered either.
* **By ear**: Up/Down say "Output minus 2 dB" (they said nothing), Volume keys
  the volume once; Back's question and both answers are spoken, also with the
  screen dark. Spoken journey `sound_card`.
* **Bugs fixed**, with `regress_` tests: "where am I" said a screen's summary
  twice (every screen with one, so in the shipped firmware too); the end of
  the computer's stream cut 2 ms out of an alarm's beep.
* `usb-audio` no longer compiled at 028e134e (`Server::step` takes memory since
  the playlists): it gets what the card's block leaves of the arena, and a
  playlist's long work gives way to the next request.
* Settings matrix: context `speech-sound-card`, ten settings.

**The microphone, announced** (the lead's decision, for the owner to know)

* With the reader on: "A computer is recording the microphone" when it begins,
  on every screen, locked or dark; "The microphone is no longer recorded" when
  it has been over for a second. The computer gets silence until the first has
  begun to sound. "Where am I" begins with it on every screen. Rules and
  bounds: 06 §2.7, `orpheus_ui::a11y::mic`.
* A program that opens and closes the stream for ten minutes: at most a dozen
  sentences, whatever its period (seven tried).
* The card's screen no longer speaks when "In use" and "Ready" change by
  themselves: it would have followed such a program without end. It is said
  when the screen opens, with the volume, and by "where am I".
* With the card on and the reader on, the UI loop runs four times a second:
  nothing else wakes it when a computer opens a stream.
* The screen turned off by hand still sends silence (owner).

**Checks** (host at 575a9daa, after the merge of fbc9da31)

* `cargo test --workspace`: 282 test binaries, 2,880 passed, 0 failed, 14
  ignored. `settings-matrix --check`: 237 settings, 0 errors. `site --check`,
  fmt, clippy of both workspaces; the firmware also with `--all-features`,
  `usb-audio,jack`, `usb-audio` without `speech`, and no features.
* Firmware with the feature off: build, `size --check`, `stack --check`,
  `check-resident` pass.
* `usb_uac` fuzzed for 61 s at fa3454af: 1,198,830 runs, no crash; the crate has
  not changed since.
* Not run: the complete gate, asan, miri, other packages' fuzz targets, the
  player (`UAC-2-device.md`, steps 15 and 16).

**Bytes** (the shipped set: `speech`, `books`, `read-aloud`)

| | shipped set, off | shipped set, on | no read-aloud, off | no read-aloud, on | budget |
|---|---|---|---|---|---|
| resident | 61,180 B | — | 61,156 B | 65,636 B | 61,440 B |
| .bss + .uninit | 146,880 B | — | 146,816 B | 146,916 B | 147,456 B |
| stack margin | 4,360 B | — | 4,360 B | −584 B | 4,096 B |
| code / rodata pages | 128 / 64 | 33 groups of 32 | 127 / 63 | 128 / 64 | 128 / 64 |
| room for code | 20,001 B | none | 30,548 B | 1,535 B | 16,384 B |

With the shipped set the image with `usb-audio` cannot be laid out (paged code
and rodata need 33 groups of 16 KiB, the last with 9,260 B; the window holds
32): it waits for PG-4. The other two columns leave `read-aloud` out to get the
numbers at all. The feature adds 4,480 B of resident code there (4,112 B before
the speech): `apply_level` (254 B) and a longer `fade_out` (338 B) run with every
packet. B's overlay gets second paged copies of both and of `track` (252 B).

### 2026-12-25 — UAC-1…4: the USB sound card, host side and firmware build (worker, no player)

Nothing here has run on a player. The firmware feature `usb-audio` is off
and does not fit yet (bytes below).

**Done**

* **UAC-1, the class** (`orpheus_usb::uac`): USB Audio 2.0 and the 1.0
  variant with golden descriptors, every class request, stalls for the rest;
  explicit feedback (±2,000 ppm, jitter, missed readings simulated),
  packets of at most nominal + 1 frames, 24 → 16 bit with dither, the
  playback ring that fades, refills and counts gaps, the capture side, HID
  media keys. The adaptive resampler exists and is tested, but is not linked:
  the feedback works.
* **UAC-2/3, the personality** (`fw/firmware/src/uac.rs`): one DMA per packet
  in the USB interrupt; DAC and ADC at their own rates; microphone, radio
  or the played sound as the source; monitor; volume, mute and gain from the
  feature units; about 11 KiB lent from the decoder's arena while no music
  plays, no static buffers. `dev cmd 'usb audio …'` for tests.
* **UAC-4, the app**: "Sound card" in the USB dialog and in Settings › USB,
  the jack caution, the screen, its menu, settings 0x1401–0x1405 (one stored
  word, 0x1480), a fake computer in the simulator, also one that ignores the
  media keys. Manual page `docs/user/usb-sound-card.md`.
* `tools/uac/alsa_test.py` (06 §2.7): its analysis was checked on generated
  tones; it has never talked to a device.
* `resident.toml` roots may be optional (`?`), as in `stack.toml`.

**Changed from the specification** (06 §2.7 "As built" has the reasons)

* No volume notifications of the audio class: the one interrupt endpoint
  carries the media keys, and the player's volume keys go to the computer as
  HID Volume Up/Down (lead's decision; the owner can reverse it).
* No output route setting, no resampler fallback, no WebUSB interface while
  the player is a sound card (EP0's developer channel stays).
* Not built: MIDI clock out over USB (SEQ-2): no FIFO is left.

**After the merge with integration-2026-12** (WavPack/APE, jack tools, read
aloud)

* Settings lists: 0x12 jack, 0x13 empty (IR remote), 0x14 the card; the
  settings tests pass in all eight combinations of `seq`, `jack` and
  `sound-card`.
* Who has the output: the table in 06 §2.7, in the firmware and the
  simulator, a test for each pair. Gaps found: music was only queued on the
  player and burst out when the card ended, and played beside the computer in
  the simulator; the card started over a running recording (simulator), over
  the generator and over a book; alarms made no sound; OK with the screen off
  could start music; a click pressed under the card sounded after it; a
  power-off waited for a card task that did not listen.
* The microphone: before, the computer could open it whenever the card was on,
  with nothing to see outside the card's own screen, and "Mute input" (which
  the computer can undo) was the only refusal. Now a red microphone on every
  screen while it is recorded, silence while the screen is dark, and Source ›
  No input.

**What `usb-audio` needed before the screen reader's part** (`xtask build --features usb-audio`; merged tree
4457190c, WavPack and APE off)

| | off | on | on, packet code not resident | budget | short (on) |
|---|---|---|---|---|---|
| resident | 61,396 B | 65,508 B | 61,748 B | 61,440 B | **4,068 B** |
| .bss + .uninit | 146,576 B | 146,652 B | 146,652 B | 147,456 B | fits (804 B left) |
| stack margin | 4,368 B | −28 B | 3,556 B | 4,096 B | **4,124 B** |
| code / rodata pages | 127 / 63 | 128 / 64 | 128 / 64 | 128 / 64 | fits |
| room for code | 30,249 B | 4,594 B | 966 B | 16,384 B | **11,790 B** |

The third column is a link for the study of an overlay only (`on_packet` out
of `resident.toml`'s roots): such an image faults in the interrupt. In the
first two rows about 4 KB of SRAM0 are missing, nearly all of it the packet
handler: 3,752 B that only it reaches, and it stacks 300 B more. The room
for code is new since the merge: read aloud took what was left, PG-4 (code
banks) is the answer to that. The packet code is free of panics on purpose: with one, 12 KB of panic text become resident
and the image does not link. Such an image must not be installed: the
stack bound is negative.

When the feature is switched on in the firmware: `usb-audio` in the default
features, `set:uacbuilt=0` out of `tests/suite/journeys.toml` (the player's
suite expects no sound card row until then) with its frames renewed, and the
"not in the released firmware" line out of the manual page.

**Checks on the merged tree**

* At 43383c0a: `cargo test --workspace` 264 test binaries, 2,722 passed, 0
  failed (golden and settings matrix among them); `settings-matrix --check`
  237 settings, 0 errors; `site --check`; fmt and clippy of both workspaces,
  the firmware also with `usb-audio,jack`.
* At 4457190c, which differs only in the firmware's default features and a
  status file: clippy of the firmware workspace, plain and with
  `usb-audio,jack`; build, `size --check`, `stack --check`, `check-resident`
  with the feature off: passed. With it on: build and `check-resident` pass,
  `size --check` and `stack --check` fail by the table.
* `usb_uac` fuzzed for 61 s: 1,524,573 runs, no crash.
* **Not run**: the complete gate (the lead runs it), the other fuzz targets,
  asan, miri, anything on a player.
* Before 659b652b the merged firmware failed `size --check` without the sound
  card's changes too: room for code 6,757 B at 3e188b5c.

**Host gate of the first hand-over** (before the merge)

`xtask gate --no-dev` at e49d3e30: every step passed, `dev hil smoke` not
run. 249 test binaries, 2,505 tests, 0 failed; 49 fuzz targets for 60 s each
without a crash (`usb_uac` 1,026,432 runs, and 953,127 in 181 s before);
settings matrix 0 errors. All of it with `usb-audio` off in the firmware;
with it on: build, clippy and `check-resident` pass, `size --check` and
`stack --check` fail by the table above. asan and miri: not run.

**Not measured**: everything on the player: the personality at all, streaming
at full speed (USB Audio 1.0), drift over 5 minutes, the analogue output,
the microphone's path over USB, `irq_us` of the real handler (interrupts of
the audio level and below wait for it), the card reader's throughput.

**Lead's device checks**: `UAC-2-device.md`, once RAM-1 has made room.

**Open questions**

* With the radio as the source, is the computer's playback still heard? The
  amplifier's input is the tuner's then (step 12 of the list).

**User checks**

* The sound card's screen in the simulator, and the jack caution's wording.
* Volume keys that move the computer's volume: wanted like this?
* Later, on the player: by ear, on Windows and macOS, in a call.
