# UAC-0 — for the worker with the player: is a USB sound card possible?

Built, **nothing measured**. The image `fw/bringup/uac` runs from RAM: it
writes nothing to NOR and nothing to the card, so no backup check is needed
for it. It answers U-USB-12 (isochronous FIFOs with the Actions DMA,
feedback endpoint), U-USB-15 (frame counter), U-AUD-14 (DAC and ADC at
once) and U-USB-16 (two interrupt endpoints on one FIFO). Write the raw
numbers into `docs/plan/01-hardware.md` §9 whatever they are; the rest of
M16 stays behind the firmware feature `usb-audio` (off) until then.

## Before

* **Nothing in the headphone jack that shares ground with the computer**
  (07 §7): headphones or nothing. The image is silent (DAC volume 0) unless
  you give `tone on` (−30 dB).
* The microphone is live: `arecord` below records the room. Write captures
  to your scratch directory and delete them.
* The battery is not charged while the image runs. It reboots into the
  installed firmware by itself after 15 minutes without a command or a
  stream; a hang ends in the watchdog (≈ 6 s) and the installed firmware.
* PipeWire opens every new sound card. Keep it off this one, or `aplay`
  says "Device or resource busy" (host side, reversible, gone on unplug):

      pactl list short cards | grep -i ym03
      pactl set-card-profile <that name> off

* `iso_probe.py` needs `python3-libusb1` (present on the workstation) and the
  udev rule in `tools/udev/`. It takes the audio interfaces from the kernel
  while it runs: not together with `aplay`/`arecord`.
* One command to the player at a time. `dev cmd` during a running stream is
  intended (control requests beside the stream are part of the test).

## Start and stop

    cargo xtask dev ram uac                 # via ADFU/ymon; "started"
    lsusb -d 1209:0001                      # "YM03 bring-up (uac)"
    cargo xtask dev cmd status --wait 0
    …
    cargo xtask dev reboot                  # back to the installed firmware

`dev cmd X` below stands for `cargo xtask dev cmd 'X' --wait 0`.

## Steps

**1. Enumeration.**

    lsusb -v -d 1209:0001 2>/dev/null | grep -A9 -i 'iso\|bInterval' | head -60
    cat /proc/asound/cards; cat /proc/asound/card*/stream0 | grep -A25 -i ym03
    dmesg | tail -20                        # if you may read it

Expected: high speed, four interfaces, a card with playback `S16_LE`, 2
channels, 44100/48000, `EP 1 OUT (ASYNC)`, sync endpoint `0x81`, and capture
1 channel, `EP 2 IN (ASYNC)`. If ALSA does not bind but `lsusb -v` is right,
go on with `iso_probe.py`.

**2. Frame counter (U-USB-15).** No stream open.

    dev cmd 'sof run'; sleep 1; dev cmd sof

| Reading | Meaning |
|---|---|
| `bits=00003fff` or so, `changes` ≈ 2000, `dt_min`/`dt_max` ≈ 125 ± 5 | b13:11 count microframes: best case |
| `bits=000007ff`, `changes` ≈ 250, `dt` ≈ 1000 ± 5, `frames` = 250 ± 1 | frames only: enough (the feedback is measured over many frames) |
| `changes` far from both, `frames` ≠ 250 ± 1 | not usable: the resampler fallback |

**3. DAC and ADC at once (U-AUD-14).** No stream open.

    dev cmd zero; sleep 20; dev cmd status

Expected in the `duplex` line: `dac_hz`, `dac_cnt_hz` and `adc_hz` all within
47990…48010 and within 1 Hz of each other (one PLL), `dac_er=0`, `adc_er=0`,
`jumps=0`. Then the other family, which is one command for both converters:

    dev cmd 'rate 44100'; sleep 1; dev cmd zero; sleep 20; dev cmd status

Expected 44099…44101 three times. `adc_hz=0` or `adc_er` growing: the two do
not run together this way; note `dev cmd regs` as well.

Two rates at once (capture at 16 kHz while music plays; and the two PLL
families together, which the settings would otherwise have to forbid):

    dev cmd 'rate 48000'; dev cmd 'arate 16000'; sleep 1; dev cmd zero; sleep 20; dev cmd status
    dev cmd 'rate 44100'; dev cmd 'arate 48000'; sleep 1; dev cmd zero; sleep 20; dev cmd status
    dev cmd 'arate 0'                       # the DAC's rate again

Expected `dac_hz`/`adc_hz` 48000/16000 and 44100/48000 (± 30 ppm each).

**4. Isochronous OUT and feedback (U-USB-12).** Back to 48 kHz, ramp check on.

    dev cmd 'rate 48000'; dev cmd 'check on'; dev cmd zero
    python3 tools/uac/iso_probe.py out --seconds 20
    dev cmd status

| Field | Expected |
|---|---|
| `out pkts` | ≈ 20000 (one a ms); `fail=0 odd=0 bad=0`, `zero` ≤ a few |
| `gap_min/gap_max` | ≈ 1000 ± 130 µs; a maximum ≥ 2000 means a packet missed |
| `dma_us` | what one packet's DMA costs in the interrupt: **write it down** |
| `fb pkts` | ≈ 20000, `fail=0`; probe: feedback `{4: ≈20000}`, value ≈ `0x60000` ± `0x40` |
| `fill` | stays near 512 (`min`/`max` within ± 60), `xruns=0` |
| `iso` | `seq_err=0 abort=0` |

Then once with `--no-feedback`: `fill` drifts by the difference of the two
clocks (tens of ppm: a few frames in 20 s); the drift over 5 minutes is the
clock offset, worth recording.

If the probe reads **no feedback or no IN data** although `fb pkts`/`in pkts`
count or stand still, try the transactions field, then reopen the stream:

    dev cmd 'hbw 1'        # then 'hbw 2'; 'hbw 0' is the start value

If `out pkts=0` while the probe sends without errors: `dev cmd regs` during
the stream (does `gisr1` b1:0 ever show?), then step 7.

**5. Isochronous IN (U-USB-12).**

    dev cmd 'in ramp'; dev cmd zero
    python3 tools/uac/iso_probe.py in --seconds 20
    dev cmd status

Expected: probe `ramp breaks 0`, no errors, lengths 47/48/49 only (mostly
48), 48000 ± 20 Hz; device `in fail=0`. A handful of zero-length packets
(`{0: n}`) at the very start is normal; later ones are lost intervals.

**6. Everything at once, through ALSA.**

    python3 tools/uac/iso_probe.py duplex --seconds 60     # ramps both ways
    dev cmd 'check off'; dev cmd 'in loop'
    C=$(awk -F'[][ ]+' '/YM03/{print $2; exit}' /proc/asound/cards)
    S=/tmp/claude-1000/s/975281952132/scratchpad/uac
    sox -n -r 48000 -c 2 -b 16 $S/tone.wav synth 30 sine 997 gain -6
    aplay -D hw:$C,0 $S/tone.wav & arecord -D hw:$C,0 -f S16_LE -r 48000 -c 1 -d 25 $S/loop.wav; wait
    dev cmd status
    sox $S/loop.wav -n stat                 # a clean 997 Hz tone, peak ≈ 0.5
    dev cmd 'in mic'; arecord -D hw:$C,0 -f S16_LE -r 48000 -c 1 -d 5 $S/mic.wav
    dev cmd zero; aplay -D hw:$C,0 $S/tone.wav; dev cmd status

(`speaker-test -D hw:$C,0 -c 2 -r 48000 -F S16_LE -t sine -l 1` if `sox` is
missing.) Expected: no "underrun"/"overrun" from the ALSA tools, `xruns=0`,
`fill` centred. Then once at 44100 (`-r 44100`; ALSA sets the clock itself:
`run rate=44100`), expected packet lengths 44 and 45 in the ratio 9 : 1.
Optional, with headphones in: `dev cmd 'tone on'` and `aplay` the tone (user
check, not needed for the answer).

**7. One DMA over many packets** (would save 1,000 interrupts a second):

    dev cmd 'check off'; dev cmd 'chain on'; dev cmd zero
    python3 tools/uac/iso_probe.py out --seconds 10 --no-feedback
    dev cmd status; dev cmd 'chain off'

`chain done` ≈ 1250, `fail=0 bad=0` (at most 1), `us_max` ≈ 8000: the
controller packs isochronous packets behind one another. `fail` counting: one
DMA per packet it stays. (`fill`/`xruns` mean nothing here.)

**8. Two interrupt endpoints on one FIFO (U-USB-16).**

    dev cmd 'share on'; python3 tools/uac/iso_probe.py share --seconds 10
    dev cmd status; dev cmd 'share off'

Expected: ≈ 200–250 on each endpoint, `wrong 0, gaps 0`, `dropped=0`. This
decides whether the sound card has the volume notifications **and** the
media keys at the same time as playback and capture; if not, only the keys.
Repeat it while `iso_probe.py`'s `duplex` is not running; then with `aplay`
running in the background.

**9. Full speed** (for the USB Audio 1.0 variant):

    dev cmd 'fs on'; sleep 2; lsusb -t | grep -B2 -i audio     # "12M"
    dev cmd status                                             # hs=0
    dev cmd 'fs off'; sleep 2; dev cmd status                  # hs=1

Only the enumeration counts (this image's descriptors are for high speed).

**10. End:** `cargo xtask dev reboot`, `cargo xtask dev info` answers from the
installed firmware; delete the WAV files.

## What the answers decide

| Result | Consequence |
|---|---|
| Steps 2, 3, 4, 5 as expected | turn on the firmware feature `usb-audio`; UAC-2…UAC-4 device runs |
| Feedback never read, OUT fine | resampler fallback: personality without the feedback endpoint (`orpheus_usb::uac`, adaptive), which also frees a FIFO |
| OUT works, IN does not (or the reverse) | a one-way card |
| Neither works | M16 ends here: the controller cannot; say so in 06 §1 |
| Step 3 fails | capture and playback exclude each other in the settings |

Commands of the image: `status`, `zero`, `rate 44100|48000`, `arate HZ|0`, `in
mic|ramp|loop`, `check on|off`, `hbw 0…3`, `chain on|off`, `share on|off`,
`sof run`, `sof`, `tone on|off`, `fs on|off`, `regs`. `hbw` and `chain` count from the
next time the host opens the stream. `xtask dev log`, `dev mem` and `dev
stats` work as with the firmware.
