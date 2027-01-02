# UAC-2/3/4 — for the worker with the player: the sound card in the firmware

Built and simulated, **never run on a player**. It needs a firmware with the
feature `usb-audio`, which is over budget today (`docs/STATUS.md`, 2026-12-25, UAC, has the bytes);
run this once RAM-1 has made room. Rules as for any firmware install
(CLAUDE.md 1, 2, 4, 7).

## Before

* **Headphones or nothing in the jack** (07 §7): USB is connected throughout.
* The microphone is live. `alsa_test.py` deletes what it records unless `--keep`.
* PipeWire opens every new card: `pactl list short cards | grep -i ym03`,
  then `pactl set-card-profile <name> off`. Give it back (`… on` as it was)
  for step 6.
* `dev cmd X` stands for `cargo xtask dev cmd 'X' --wait 0`. One client of
  the player at a time.

## Commands

* `usb audio [1] [stereo] [fm|loop] [monitor]`: offer the card (without words:
  USB Audio 2.0, mono microphone). Music stops. `usb dev` ends it.
* `usb audio stats`: `play= capture=` rates (0: closed), packets `out= in=
  fb=`, `odd=` wrong length, `fail=` DMA, `irq_us=` longest interrupt, gaps
  `dry= full= skipped=`, `fill=` (384 aimed at), `hs=`, `ppm=` feedback
  against nominal, `vol=` DAC code (191 = 0 dB, 0 = muted).
* `usb audio key up|down|mute|play|next|prev`.

## Steps

**1. Card reader first** (nothing may have changed): `xtask dev usb-bench` as
in 06 §2.4 with this image and with the default one; same numbers ± noise.

**2. Enumeration.** `dev cmd 'usb audio'`, then

    lsusb -v -d 1209:0001 | grep -A9 -i 'iso\|bInterval'
    python3 tools/uac/alsa_test.py info

Expected: 480M, card "YM03 sound card", playback 2 channels `S16_LE` and
`S32_LE` at 44100/48000 (`0x01` ASYNC, sync `0x81`), capture 1 channel at
16000/48000, controls: two volumes, two switches, clock selector; a HID
input device with volume and media keys. No errors in `dmesg`. The screen
says "Ready". `dev log`: `uac: on`.

**3. Formats.** `python3 tools/uac/alsa_test.py formats` → `passed`. Then
`dev cmd 'usb audio stats'`: `odd=0 fail=0`, `irq_us` below 200 (UAC-0
measured 49 without conversion; above 500 the packets of the other
direction are late: report it), `dry=0 full=0`.

**4. Loopback.** `dev cmd 'usb audio loop'`, then `alsa_test.py loop` and
`alsa_test.py loop --rate 44100` → peak 0.5, no clicks. (In RAM: proves USB
both ways and the ring, not the analogue output.) Since AU-6 the DAC's half
interrupt clears what was played; it is off while the card runs. Were it on,
this step would show holes of 10 ms and more. Then leave the card and play a
song: it starts, and `status` counts no underrun (the interrupt is back).

**5. Volume.** `alsa_test.py volume` → `passed`. Listen: no zipper or click.

**6. Keys.** PipeWire's profile on. `alsa_test.py keys`; then by hand on the
player: volume keys with the screen on and off move the desktop's volume
**and** the player's volume bar; OK toggles a media player; Up/Down on the
card's screen change `vol=` only.

**7. Microphone.** `dev cmd 'usb audio'`, `alsa_test.py mic` in a quiet room:
the noise floor in dBFS (04 §5.2 has the Recorder's to compare). `usb audio
monitor`: the microphone in the headphones, no echo of itself, no clicks.
The red microphone stands beside the battery on every screen while `arecord`
runs, in the corner of the Charging screen; a dark screen comes on when it
starts and stays on past the backlight timeout. `ui` the screen off: the
recording is digital silence from then on, without a gap in time, and sound
again with the screen on. `usb audio nomic`: no capture device at all.

**8. Drift.** `alsa_test.py drift --minutes 5`, later 60: no gaps beyond
the workstation's own pauses, `fill` steady, `ppm` near +33 (UAC-0).

**9. Host pauses.** While `aplay` plays a tone: `kill -STOP` it for 0.1 s and
`-CONT`: `dry=` counts 1, a soft gap, no click, the tone goes on.

**10. Full speed (USB Audio 1.0), not measured by UAC-0.** `dev cmd 'usb
audio 1'`: `lsusb -t` 12M; `alsa_test.py formats` (24 bit is `S24_3LE`) and
`loop`. If nothing streams: the 9-byte endpoint descriptors, the 3-byte
10.14 feedback and FORCE_FS are the suspects; the version setting is then
hidden until it works.

**11. Ends.** Suspend and resume the workstation's port (`power/control`),
unplug and replug, `usb dev`, then music from the card at 44.1 kHz: right
speed and volume, `dev log` has `uac: off`. Then `usb msc`: the card comes
back.

**12. Radio.** `fm on` and a station, `usb audio fm`, record: the station.
Does the computer's playback still reach the headphones while the radio is
the source (the amplifier's input is switched to the tuner)? Write down which
of the two is heard.

**13. While streaming**: Settings and Files open quickly, screen off, charging
goes on, `pcm`/watchdog lines in `dev log`: none.

**14. One output** (06 §2.7's table). While `aplay` plays: start a track from
Files, the radio, a recording, a book read aloud, each: the computer sees the
card unplugged, `dev log` has `uac: off`, the thing started sounds at the
player's volume within about a second. The other way round, `usb audio` during
each: it ends (a recording is saved and plays), the book waits. A timer's
alert while `aplay` plays: the beeps alone, at the player's volume, then the
tone again, no gap counted.

**15. The screen reader over the stream** (owner, 2026-12-25). Reader on
(Back + Menu for 2 s), `aplay` a tone at 48 kHz, then 44.1: move through the card's
screen, its menu, Back's question. `usb audio stats` before and after: `dry=
full=` unchanged, `irq_us=` still below 200; `ui speech`: `late=` stays (each
one is a gap in the voice). Once with the computer's volume at 0 dB, once at
−40 dB, once muted: the voice always at the player's volume, no click where it
starts and ends. Record with `arecord` meanwhile from the microphone in a
quiet room and from `usb audio loop`: no voice in it (headphones, not a
speaker). With `usb audio fm`: is the voice heard at all (step 12)?

**16. The microphone, said** (reader on). `arecord` from Home, with the keys
locked, with the screen dark: "A computer is recording the microphone" each
time, within half a second; the recording begins with silence and the voice
in the room follows. Stop it: the second sentence after a second. Then
`for i in $(seq 60); do arecord -d 1 …; sleep 2; done`: a few sentences, not
sixty. Reader off: none, the red icon as before.

**17. Card work under the stream** (UAC-B: the USB interrupt is above the card
task while packets come). `aplay` a tone for a minute each while: Files opens
a folder of some hundred files; a large playlist is prepared; Books
prepares an EPUB for the first time (it does so beside the sound card now);
the screen reader speaks. `usb audio stats` before and after: `dry= full=
skipped=` unchanged, `irq_us=` still below 200. Leave the card in the middle
of the EPUB's preparation: `uac: off` within about a second, the book is
prepared to the end afterwards and opens. Then play a song: no underrun (the
interrupt's level is back).

**18. Page mapping with five regions** (once the overlay is joined). `dev
prof` STATS for 60 s with the sound card streaming and the UI in use (Home,
Files, the card's menu, the screen reader on): remap faults, loads and `cpu=`
against the same minute without the sound card. Expected: the same loads, up
to 46 % more remaps. Report both.

**19. A start that fails** (once the overlay is joined): with a slot whose
overlay page is damaged the screen says "Could not start", the computer sees
no sound card, the player goes on. Only on a slot that is not the running
one's fallback.

**20. How long the packets hold the other deadlines off** (UAC-B: same level as
the time driver, the DMA interrupts and the Bluetooth link's). Full duplex,
48 kHz, 24 bit, monitor on and the screen reader speaking, 5 minutes; then
44.1 kHz. `irq_us=` of `usb audio stats` is the longest `on_packet` since
the start, by the 1 µs timer, for one FIFO: playback, feedback and capture
may follow each other in one interrupt, so count up to three times that
(a DMA that fails waits 300 µs more). Report it beside half of the DAC's ring:
512 frames, 10.7 ms at 48 kHz, 11.6 ms at 44.1. The DAC's own half interrupt is
off while the sound card runs (step 4), and the ADC's ring is
polled, so what waits is the time driver and Bluetooth's DMA: `dev log` without lost Bluetooth bytes with a
headset connected.

Open for the owner: analogue sound (by ear), Windows and macOS, a call.
