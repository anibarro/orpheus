### 2026-12-25 — UAC-0 on the player: a USB sound card is possible (worker, player)

Image `fw/bringup/uac` from `53637c2d`, run from RAM (nothing written to NOR
or card), on the workstation's port 3-4 at high speed. The workstation was
under heavy load throughout (load average 76–91), which probably explains the
host's own pauses below. The player had no card in and the contents of the
headphone jack were unknown; `tone off` throughout. The microphone was not
recorded.

| Question | Verdict |
|---|---|
| U-USB-12 isochronous OUT, feedback, IN | **Yes**, all three at once. One DMA per packet (chaining does not work) |
| U-USB-15 frame counter | **Yes**, microframes |
| U-AUD-14 DAC and ADC together | **Yes**, also at different rates |
| U-USB-16 two interrupt endpoints on one FIFO | **No** |

**1. Enumeration.** High speed; ALSA card `bringupuac`: playback `S16_LE`, 2
channels, 44100/48000, `0x01` ASYNC, sync endpoint `0x81`; capture 1 channel,
`0x82` ASYNC; `Implicit Feedback Mode: No`.

**2. `sof run`**, twice: `bits=00003fff` / `000039ff`, `changes=2000
us=250000 dt_min=119 dt_max=126 frames=250`.

**3. DAC and ADC**, 20 s each, `dac_er=0 adc_er=0 jumps=0` every time:

| rate / arate | dac_hz | dac_cnt_hz | adc_hz |
|---|---|---|---|
| 48000 / same | 48001.7 | 48001.7 | 48001.5 |
| 44100 / same | 44099.5 | 44099.5 | 44099.3 |
| 48000 / 16000 | 48001.8 | 48001.8 | 16000.6 |
| 44100 / 48000 | 44099.4 | 44099.5 | 48001.7 |

`dac_full` counts 1–4 per 20 s (67 in 60 s of duplex): the FIFO was full when
sampled, not an error.

**4. OUT and feedback** (`iso_probe.py out --seconds 20`, 48 kHz):

| Run | out pkts | fail / odd / zero | bad while streaming (17.5 s) / at the end | gap µs | fill | xruns | fb pkts (fail) |
|---|---|---|---|---|---|---|---|
| feedback 1 | 20010 | 0/0/0 | not sampled / 2 | 987–7000 | 224–512 | 0 | 19472 (0) |
| feedback 2 | 20005 | 0/0/0 | 0 / 0 | 483–1519 | 424–512 | 0 | not kept |
| feedback 3 | 19939 | 0/0/0 | 0 / 0 | 602–74998 | −3040–512 | 1 | 19566 (0) |
| feedback 4 | 20005 | 0/0/0 | 0 / 0 | 602–1400 | 336–512 | 0 | 19898 (0) |
| none 1 | 20006 | 0/0/0 | not sampled / 0 | 987–1008 | −180–512 | 1 | 19726 (0) |
| none 2 | 20012 | 0/0/0 | 0 / 1 | 980–1022 | 440–472 | 0 | 19930 (0) |
| none 3 | 20001 | 0/0/0 | 0 / 0 | 616–1386 | 188–232 | 0 | 19897 (0) |

* `dma_us=14`, `irq_max_us=49`, `seq_err=0 abort=0` in every run.
* The 75 ms gap: the ramp went on unbroken across it, so nothing was lost;
  the host sent nothing for longer than its 64 ms queue.
* `bad` was 0 in every sample taken while a stream ran. The 1 or 2 at the end
  of three runs (one of them step 7's control run) came in the last seconds,
  when the probe cancels its transfers [inferred, not proven].
* Without feedback the fill falls by ≈ 32 frames in 20 s: 1.6 frames/s, 33
  ppm, as the DAC's 48,001.8 Hz says. The 5-minute drift run was not done.
* Settled feedback values `0x60000`–`0x60020`; up to `0x60f5c` while it fills
  up after a start or a gap.

**5. IN** (20 s): 20,011 packets, 960,584 samples, `fail=0`, ramp breaks 0,
gaps 987–1,435 µs, lengths 47/48/49/50 = 316/19507/4/184. **50 was not
expected**: the image allows nominal + 2 when it catches up.
The probe's "48040 Hz" counts the first transfer's 768 samples outside its
time; without them 48,002 Hz.

**6. Everything at once.** Ramps both ways, 60 s: OUT 60,008 and IN 60,009
packets, 0 failed, 0 ramp breaks, feedback 59,541; one xrun in the first 30 s
(fill 52, longest IN gap 12.7 ms) and none after. ALSA, `in loop`, 997 Hz at
−6 dBFS, `aplay` 30 s with `arecord` 25 s:

| Rate | xruns | OUT lengths | fill | loop: peak, largest residual of a sine predictor |
|---|---|---|---|---|
| 48000 | 0 | 48: 29865, 49: 132 | 424–512 | 0.501, 5 LSB (1.13 M samples: no click) |
| 44100 | 0 | 44: 26674, 45: 3321 | 164–514 | 0.501, 5 LSB (1.04 M samples: no click) |

The loop reads the DAC's ring in RAM: it proves USB both ways, not the
analogue output. `in mic` with `arecord` was left out on purpose.

**7. One DMA over many packets: does not work.** At 48 kHz, 10 s: `done=7113
fail=1 bad=2397080 us_max=50008` (≈ 1,250 expected); the same at 44.1 kHz
(7045 / 2 / 2374164). The DMA ends early with wrong data.

**8. Two interrupt endpoints on one FIFO: no.** Alone: 11 reports on `0x83`,
444 on `0x84`, 227 wrong, device `dropped=30`. Beside `aplay` and `arecord`:
2 / 453, 227 wrong, `dropped=192`; the streams were not disturbed (`xruns=0`).

**9. Full speed.** `fs on`: 12M, the audio class bound, `hs=0`; `fs off`:
480M, `hs=1`. No stream at full speed.

**10.** PipeWire's card profile put back, WAV files deleted, `dev reboot`;
the installed firmware answered 12 s after it started.

**Tool fixed**: `tools/uac/iso_probe.py` could hang for ever at its end (a
transfer that completed while the others were cancelled was submitted again)
or stop with `LIBUSB_ERROR_NOT_FOUND`. A host script without a test harness:
checked by the runs above, no `regress_` test.

**Consequences** (table in `UAC-0-device.md`): the firmware feature
`usb-audio` can be turned on for the device runs of UAC-2…4; explicit
feedback stays; one interrupt endpoint only, so volume notifications or media
keys, not both (a decision for 06 §2.7); no need to exclude capture and
playback rates in the settings.
