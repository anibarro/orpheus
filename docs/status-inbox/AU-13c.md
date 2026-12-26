# AU-13c: Speex, pre-record, reserved room, the microphone in the headphones (2026-12-25, branch `wp/uifix`)

On in the simulator. In the firmware behind the feature `voice-rec`, **off**:
it builds and fits, and it has not run on a player. Nothing here was measured
on hardware. Design, deadlines and the choice of Speex: 04 §5.2 "As built
(AU-13c)"; screens: 05 §7.5.

## Done

* **Speex encoder** (`crates/codecs/speex/src/enc.rs`, feature `encode`): 16 kHz
  mono, 12.8 / 20.6 / 27.8 kbit/s, own work from the bit stream our decoder
  reads. `orpheus-rec` puts it into Ogg. Files decode with our decoder and, in a
  test that runs where `ffmpeg` is installed, with libspeex.
* **Pre-record** (0x080B, off): the two seconds before OK or before voice
  activation. The queue also takes the audio while the card is late, and joins
  the files of an automatic split without a gap. What waits in it is stored as
  ADPCM on the way.
* **Reserved room**: `Volume::reserve`, a minute ahead, given back at the close.
* **Monitor** (0x0808, off): −18 dB, fades in, switches itself off when it howls,
  asks first. Without the feature its row is gone (it did nothing).
* **Settings**: both have entries in `effects.toml` and differential tests, 0x0802
  has its new value. Manual: docs/user/recorder.md, marked "simulator only".
* **Fuzz target `rec_session`** (`crates/orpheus-rec/fuzz`): all formats, late and
  failing card, pauses, splits; every file is decoded and every sample accounted
  for. Run for 302 s: 37,380 inputs, no crash.
  Seeds, replay and random scripts run with `cargo test -p orpheus-rec
  --features preroll,voice`.

**Two faults in the file system, fixed** (they are in the default firmware): a
power cut could leave a file's chain pointing at a free cluster, when the file
grew into the next FAT sector or shrank out of a lower one. The next file could
have been given that cluster. `regress_growth_cut_…` and `regress_truncation_cut_…`
fail without the fix. Cost: one more sector write each time a chain crosses into
another FAT sector (every 128 clusters on FAT32, 256 on FAT16).

## Encoder, counted on the host

| Quality | Multiply-adds per 20 ms, worst (mean) | A second | Segmental SNR, two voices: ours / libspeex |
|---|---|---|---|
| Low, 12.8 kbit/s | 197,092 (194,006) | 9.9 M | 3.9, 3.3 / 4.3, 3.7 dB |
| Mid, 20.6 kbit/s | 200,920 (197,831) | 10.0 M | 5.8, 3.7 / 6.0, 4.0 dB |
| High, 27.8 kbit/s | 276,728 (273,321) | 13.8 M | 6.7, 3.5 / 6.8, 3.7 dB |

State 6,464 B. At an assumed 4–7 cycles for each that is 28–67 % of 144 MHz; the
real figure needs the player.

## Bytes

Against integration `a5eacb9e`, whose figures are PG-4's and the lead's:

| Budget | a5eacb9e | here, `voice-rec` off | here, on | on − off |
|---|---|---|---|---|
| Resident image (61,440 B) | 59,296 B | 59,296 B | 59,888 B, 1,552 B free | +592 B |
| `.bss` (147,456 B) | 139,712 B | 139,704 B | 140,312 B | +608 B |
| Stack margin (floor 4,096 B) | 13,388 B | 13,388 B | 12,108 B | −1,280 B |
| Room for code (floor 16,384 B, 32 KB wanted) | 57,518 B | 59,054 B | 38,996 B | −20,058 B |
| Common code pages free (4 must stay) | 7 | 7 | 4 | −3 |
| Slot (2,093,056 B) | 1,810,432 B | 1,818,624 B | 1,843,200 B | +24,576 B |

`size --check`, `check-resident` and `stack --check` pass in both. The
Recorder's screen is in the bank `system` now, in both builds. The encoder, the
session and the monitor are common code: `stack.toml` has them among what may
not reach a bank. The monitor's interrupt handler is resident. The tape's
cluster has 76 B left in its ten lines: 192 B more in `Capture::next` cost 32 KB
of the window, so what only the recorder needs is in `next_heard`.

## Device steps for the lead (build with `--features voice-rec`)

The sound can be the radio near the microphone or a tone from another device;
nothing needs the owner to speak.

1. `rec start mic wav 20`, then `rec status`: as without the feature. Then
   `adpcm` and `flac`.
2. `rec start mic speex 60`: `lost_frames=0`, `drops=0`; the file decodes and is
   60 s ± 0.1 %. Read the CPU load meanwhile. This decides whether High is
   possible. Repeat with Battery saver on (it may lose audio; it must say so).
3. `rec start mic wav 20 pre` (the word `pre` switches pre-record on for a
   developer recording). Then in the app: Pre-record on, wait 5 s, a click near
   the player, OK a second later: the click is about a second into the file.
4. Voice activation −40 dB with pre-record: the start of the tone is in the file.
5. Auto split at 15 min with a steady tone and pre-record: no gap or click at the
   joint.
6. A card stall during a recording (a slow card): `drops=0` up to about two
   seconds with pre-record.
7. Card throughput before and after (PLAN §1): `Volume::reserve` runs between the
   writes, and the FAT writes changed for every file.
8. Monitor, **volume at the lowest step, headphones not on a head and away from the
   player**: `rec start mic wav 20 mon`; then sound, no clicks at the DAC's half
   ring, a click when it starts or stops. Bring the headphones to the
   microphone: it must cut within about half a second.
9. After a recording with pre-record: music plays, the card reader works (the
   stream ring's memory came back).

## User checks wanted

* Speex at Low, Mid and High of the same speech: is Low good enough for notes?
* The two seconds before OK: is their sound acceptable beside the rest?
* The monitor's loudness (−18 dB), and whether it howls at normal use.

## Open

* The queue's clock: the pre-roll is the two seconds before the file *is made*, so
  the start is earlier than OK by two seconds less the time to create the file.
* exFAT: for a fragmented file the chain may reach the card before the bitmap; by
  reading only, not reproduced.
* After a power cut, reserved clusters stay with the file (FAT) or stay marked as
  used (exFAT) until the card is checked.
* A recording of no audio at all with a mark reads as 33 samples of noise (an empty
  data chunk is taken for one a power cut left open).
* In Japanese the "−2 s" beside "Ready" does not fit; the menu shows the setting.
* The monitor's own words ("Monitor?", "Monitor howled", …) are in English in every
  language, as other new strings.
* The device suite's expected frames of Settings › Recording and the Recorder's
  menu come from the simulator, which has the feature's rows. Only the length of
  the scroll bar differs; it is masked. Take the masks out when `voice-rec` is on.
* Split on mark, rename and the 2 GiB split are not built. MP3 stays out.

## 2026-12-26: files before 2 GiB, small things

Host and simulator only; the firmware is built and checked, not run.

* **No file reaches 2 GiB** (all builds): the recording goes on in the next file
  with the next sample; the capture does not stop, also at the Auto split time,
  where the default build had a gap before. In the simulator a recording in
  many files has exactly the samples of the same one in a single file. What
  happened before, by reading: on FAT32 a card error at 4 GiB, without the last
  header; on exFAT a file longer than a WAV header can say. If the card needs
  longer for the change of files than the write-behind ring holds, the gap is
  counted and marked as with any late card: to be measured.
* An empty recording with a mark played the mark as 33 samples of noise: fixed.
* The monitor's messages and Pre-record in the Russian and Japanese test packs;
  "−2 s" is a string of its own and always whole ("Ready" gives way).
* Pre-recorded seconds in full quality do **not** fit: 64 KB at 16 kHz and
  192 KB at 48 kHz, where queue and ring have about 59 KB. The manual says so.

| Budget | `561f5d89` | here, `voice-rec` off | on |
|---|---|---|---|
| Resident image | 59,400 B | 59,400 B | 59,976 B |
| `.bss` | 139,752 B | 139,808 B | 140,616 B |
| Stack margin (floor 4,096 B) | 13,380 B | 13,012 B | 11,356 B |
| Room for code (floor 16,384 B) | 48,678 B | 41,224 B | 25,292 B |
| Common code pages free (4 must stay) | 5 | 5 | **3: `size --check` fails** |
| Slot (2,093,056 B) | 1,818,624 B | 1,826,816 B | 1,867,776 B |

`voice-rec` therefore needs one common page (8 KB) from somewhere before it can
be switched on.

Device step: `rec start mic wav 0` cannot reach 2 GiB in a session; record with
Auto split 15 min across one split: `drops=0`, and the two files joined have
no gap. Watch `ring_peak` in `rec saved … why=split`.
