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
* The screen reader is silent while it is one.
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

**What `usb-audio` needs** (`xtask build --features usb-audio`)

| | off | on | budget | short |
|---|---|---|---|---|
| resident | 61,340 B | 65,396 B | 61,440 B | **3,956 B** |
| .bss + .uninit | 146,944 B | 147,004 B | 147,456 B | fits (452 B left) |
| stack margin | 4,112 B | −284 B | 4,096 B | **4,380 B** |
| code / rodata pages | 127 / 62 | 128 / 63 | 128 / 64 | fits |
| room for code | 42,653 B | 21,228 B | 16,384 B | fits |

So about 4.4 KB of SRAM0 are missing, all of it the packet handler: the
interrupt's code has to be resident (4,056 B) and stacks 300 B more. It is
free of panics on purpose: with one, 12 KB of panic text become resident
and the image does not link. Such an image must not be installed: the
stack bound is negative.

When the feature is switched on in the firmware: `usb-audio` in the default
features, `set:uacbuilt=0` out of `tests/suite/journeys.toml` (the player's
suite expects no sound card row until then) with its frames renewed, and the
"not in the released firmware" line out of the manual page.

**Host gate**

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
* A call with the screen off is not possible with the player's microphone
  (silence is sent, below). Wanted like this?

**User checks**

* The sound card's screen in the simulator, and the jack caution's wording.
* Volume keys that move the computer's volume: wanted like this?
* Later, on the player: by ear, on Windows and macOS, in a call.
