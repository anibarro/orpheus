# REC-FIX: recordings without a reset, and honest about lost sound (2026-12-26)

Branch `wp/rec` from 75a7f869, with 202f3381 merged in. Host-tested and built
for the player; **nothing here has run on a player**.

## Causes

* **The reset** (`rec start fm flac`, seen by the device worker): FLAC in
  stereo needed about 3,100 cycles a frame with memory that never waits, so by
  DSP-96's factor (up to 2.4) about 330 MHz on the player. The capture loop
  waits only for the next half of its ring; with an encoder that slow the half
  was always there, the loop never waited, and neither the writer nor the clock
  governor nor the watchdog's task ran.
* The Recorder's own FLAC (microphone, mono) needed about 110 MHz by the same
  estimate, at a clock floor of 96 MHz (24 in Battery saver): it could reset
  the player too. Not seen, estimated.
* **Lost sound** was counted, but the screen said "Saved" all the same, the log
  had no line for it, and after a split the count began again.

## Done

* **The FLAC encoder** is seven times as fast in stereo, five times in mono.
* **WAV ADPCM** 207 to 112 cycles a frame; it leaves out a search among the
  neighbouring values that gained at most 1 of 32,768. The level meter goes
  over the samples once instead of twice.
* **No recording holds thread mode**: `orpheus_power::pace::Capture` raises the
  clock from the loop after 0.5 s without a wait, and gives thread mode 20 ms
  after 1 s without time for it, then every 0.1 s. What the ring loses in it is
  counted. `regress_no_recording_holds_thread_mode` runs the loop with and without it.
* **The clock** follows the format: `orpheus_rec::load` holds the counted
  cycles and picks the lowest level of which the recording fills at most 60 %.
  Raised at once at the start, given back at the end.
* **Battery saver** (24 MHz, 48 on the USB cable): a format that needs more is
  recorded as WAV, Speex as WAV ADPCM. The tape's songs too.
* **"Saved · Gaps: 2 · name"** at the end, also after "Card full", over all
  files of a split. The log has `rec saved: frames= gaps= dropped= lost=
  ring_peak=` for each file.

## The alarm beside the Recorder and the tape

An alarm or the timer rang silently (screen and backlight only) while the
Recorder was open (its meters are enough) or a tape ran: only the card task's
idle loop sounds it. Found reading the code, older than this work.
`audio::alarm::beside` runs both modes now, with the beeps from a short loop
(88 or 96 frames) that the DAC's DMA repeats; the task exchanges tone and
silence every 100 ms. Volume, tone and rhythm are the idle loop's; the radio
stays connected and is mixed with it in the amplifier; the tuner's volume, the
capture and the clock are not touched. Snooze and stop are the alert screen's
and leave the recording running (`sim/tests/recorder.rs`). With the Monitor
(`voice-rec`) the beeps go into what it plays. The same place ends speech that
still sounds alone when a recording starts: nobody would have stopped its ring.

## Slow cards (B)

The device worker found the old 1.9 GB card standing still for 1.1 s inside a
write about every 768 KB, whatever the size of the writes, and 205 ms for a
single sector.

* The write-behind ring is 66 KiB (was 37): the stream ring's unused rest and
  the arena are one piece while recording, and the capture ring is the PCM
  ring's 12 KiB in SRAM3 (it was 16 KiB of the arena; `voice-rec` keeps that).
* `orpheus_rec::keep` decides what is written beside the sound: header and
  directory entry in turn every 5 s, then the dirty sectors one at a time. The
  volume's "in use" mark is set once (SAFE-SAVE agreed), not at each checkpoint.
* Space is reserved for every recording, 64 KiB first, then doubling.
* Bridged pause every 768 KB, by `orpheus-rec/tests/slow_card.rs` (ms, 44.1 / 48 kHz):

| | WAV | WAV ADPCM | FLAC |
|---|---|---|---|
| Mono | 620 / 570 | 2,710 / 2,490 | 970 / 890 |
| Stereo | 310 / 280 | 1,320 / 1,210 | 480 / 440 |

* **The tape's stage** is 48 KiB (was 16): the stream ring's memory is the tape's
  too, its futures' slots are 384 B smaller. It bridges 240 ms (30 before;
  `what_the_stage_bridges`), so a card at the specification's 250 ms can still
  leave a hole. ADPCM in the tape's ring file would bridge four times that; it
  would be one more loss in every song: not done.
* Every power cut of a recording on FAT12, FAT16, FAT32 and exFAT:
  `regress_every_cut_of_a_recording`. The file is there up to its last entry.
* **FAT32's free space after a cut**: FSINFO's count stayed too high for good, as
  no mount looked at the mark. Now it does, and the idle loop counts again, 16
  sectors a pass; the count is wrong until then, nobody waits for it, and the
  mark stays on the card until it is right (`orpheus-fs/tests/recount.rs`; agreed
  with SAFE-SAVE). A card with a mark from elsewhere is counted too. A 32 GB card
  with clusters of 32 KB has 8,000 such sectors. A card given to a computer before
  the count is through still has the mark: the computer may offer a repair.

## Measured

Cycles a frame of `Session::feed`, release code on an emulated Cortex-M4 whose
memory never waits (the method of DSP-96), 44.1 kHz, the dearest of music, hiss
and noise, without low-cut and automatic gain:

| | Before | Now |
|---|---|---|
| FLAC level 1, stereo | 3,109 | 440 |
| FLAC level 1, mono | 1,012 | 195 |
| WAV ADPCM, stereo / mono | 398 / 207 | 221 / 112 |
| WAV, stereo / mono | 120 / 66 | 76 / 38 |

FLAC files: music within 0.3 % of the size before, stereo hiss 1.2 % larger.
ffmpeg decoded 24 files of the new encoder to exactly the samples that went in.

Firmware of b08fdf04 (default features, next-image b0169fb2 merged in): resident
60,092 B, `.bss` 140,872 B, 111 code and 48 rodata pages, stack margin 11,348 B
(budget 4,096 B); within the budgets, none of which was changed.

## Checks (b08fdf04)

Host tests 336 groups, clippy of the workspace and of the firmware (default and
all features), golden, settings matrix, site, firmware build, size,
check-resident, stack, fmt: pass. Not run: the full gate, fuzzing, coverage,
anything on a player.

## Open

* **The old card's 1.1 s** stay a gap in every WAV (it needs 98 KB in mono,
  twice that in stereo) and in FLAC; WAV ADPCM bridges them. Newer cards should not have them: none was measured.
* With 250 ms for **every** single sector written (worse than the old card) WAV
  and FLAC in stereo have gaps: `orpheus-fs` writes both copies of the FAT in
  one step. Splitting that step would help; not done.
* The factor 2.4 is from the decoders. If the player needs more for the
  encoders, `load.rs`'s table is the one place to correct.
* The tape's extraction was 0.61 times real time (2026-11-28), most of it the
  encoder; expected above 1 now, not measured.

## For the player

0. First of all: does the ADC's DMA write to SRAM3 (01 §9, U-DMA-3)?
   `rec start mic wav 10`, then `rec raw`: `ring=` 0x304000, words that change; the
   file is not silent. If it is, stop here: the commit that moves the ring is one
   of its own and can be taken back.
1. `rec start fm flac` for 3 minutes, FM playing: no reset, `rec status`, the
   clock level (`gov`), then the `rec saved:` line in the log.
2. The same with `rec start mic flac`, and once in Battery saver: the reply
   names the format recorded instead, the file is a WAV.
3. `rec start fm wav 60`, `rec start mic wav 180` and the same with `adpcm`: gaps,
   lost frames and `ring_peak=` of the log line, against the pauses of the card.
   From the Recorder app the note at the end shows them.
4. A tape of 20 minutes with FLAC (`stage=49152`; before, 17.4 s were lost in the
   first 85 s): `tape steps`, "extract" was 37.9 ms a step.
5. The timer at its shortest beside `rec start fm wav`, then beside a tape and
   beside the Recorder's meters: `rec status` shows `alarm=2` and `alarm=1` in
   turn and a changing `dac_left=`; the volume register in `dac=` as before;
   after OK `alarm=0`, `dac_left=` stands still and music plays normally; the
   recording has no gap at that moment and its level is unchanged. Not known
   before that: whether the DAC's start disturbs the running ADC, and how loud
   the beeps are beside the radio at a low volume.

## The lost halves of a recording (2026-12-30)

* **Seen on the player** (1a2c24e8, four FM recordings in WAV): one half of the
  capture ring, 35 ms, lost near the beginning of each, the ring to the card
  far from full. `rec: late 59 lost=1536 turn=0 loads=308 erases=0
  writer=52/room`. b0169fb2 lost none.
* **Cause**: 70492a91 brought room found ahead into the recorder. The writer
  went from one step of it to the next, and as the card's table is in the
  cache nothing in it waits: up to 256 clusters in one stretch on FAT16
  (`tests/room.rs`). The capture runs on the same executor. The shorter halves
  (46 to 35 ms, same merge) made less of that bearable.
* **Fix**: at most 8 clusters a step, the capture's turn after each; the tape's
  ring and its songs too.
* **The places matter as much**: by the per-step check 8 clusters loaded 24
  code lines in 1a2c24e8 and 142 in the link after merging 5ef07040, where the
  allocation's functions evict each other. New run `rec-room`, budget 60.
  **Over it until PG-4's cluster `make-entry` holds these functions**; a trial
  with all of them on four lines gave 8.
* The 5 to 7 halves in 10 s of 4aa149d8: the same loop with the same places (147
  loads for 64 clusters in both images), so the same cause is likely; that image
  had no `rec: late` line, so it is not proven for each of them.
* **An erase of the NOR** (settings, Authenticator) had no part in it
  (`erases=0`). It could have cost a half too: it now waits until one was just
  taken. Erases happen in a recording only when a changed setting finds its
  sector full, or in the Authenticator.
* **A slow card**: the recorder's writer and the tape's loop give thread mode
  its turn although a write is always due (a watchdog reset was possible).
* `tape status` has ` dir=`: where the songs go (feature `tape-test`, the release otherwise, and `card-trace`: `/.orpheus/test/radio`).

For the player: `rec start fm wav 10` three times and `100` once: `lost_frames`
0 where `dropped_frames` is 0, no `rec: late` with `writer=…/room`.

## Small writes among the sound (2026-12-31)

* **Seen on the player** (ac26c5d4, the old card): three WAV recordings of 10 s
  lost 6.9, 4.4 and 1.5 s, the writer's longest stops 2.3, 1.8 and 1.2 s.
* **Two causes**, from the traces that were there. (1) The recorder's own small
  writes: by the model 7 between 5.0 and 7.5 s after the start (header, entry
  twice, two sectors of the card's table in two copies), 0.2 s each and as long
  for each of 5 ways back.
  (2) The card's stops of 1.1 s inside the sound, with no other write before
  them, in some 4 MiB blocks of the card; the cause is not known (01 §9).
* **Fixed here, (1) only**: room, entry and table before the capture starts;
  room again only when half is used up; no second writing of a header that does
  not change. Model of a card with 206 ms a jump: 391 to 0 ms lost in 12 s,
  2,795 to 417 in 100 s. No more RAM but the 20 B of the five numbers, in
  SRAM3 (4 B left there).
* **The pieces stay at 16 KiB and less**: the bench showed the stops for any
  size, and a larger one gives the ring its room back later.
* **Not changed**: the voice recorder (`voice-rec`, off in the release) starts
  as before, with the rarer room only.

* **Against (2) only less data helps.** What the ring bridges at 44.1 kHz stereo
  (`tests/slow_card.rs`): WAV 0.31 s, FLAC 0.48 (packed to 62 %), ADPCM 1.32 s;
  mono WAV 0.62, FLAC 0.97, ADPCM 2.71 s. At 48 kHz stereo ADPCM 1.21 s, just
  over the card's longest stop (1.19 s). The note after a recording with gaps
  says "try ADPCM" already (TAPE-2); the manual and the CHANGELOG say so now.
* **Not merged**: a start at a wholly free 4 MiB block (`wp/rec-place`), for a
  comparison on the player later. The HAL has no erase.

For the player: `rec start fm wav 10` three times and `100` once with
`/.orpheus/test/rec` emptied before, the old and the new image on one day, and
`rec status` after each.
