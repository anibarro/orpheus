# DSP-96: 96 kHz files and fast playback in real time (2026-12-26)

Branch `wp/dsp96` from 861cc701, with `wp/device` at 29847454 merged in.
Host-tested and built for the player; **nothing here has run on a player**.

**By which measure.** All "cycles" below are counted: the release code of the
decoders and the DSP runs on an emulated Cortex-M4 (Unicorn), and every
instruction gets the cycles of the core's manual, with memory that never
waits. Also "FLAC decodes in 35 % of the cycles" in commit deb40b73 is meant
so. The profile of a 96 kHz WAV on the player needs 2.1 to 2.4 times as many;
"clock expected" uses that factor. It says nothing about which code lines
collide, which decided much on the player. The player's figures decide.

## Where the time went (96 kHz/24-bit WAV, cycles per input frame)

* Before: 417 in all, of these the half-band filter 278 (arithmetic: 64-bit
  products and a line of samples moved for every one), output, limiter and
  dither 63, the decoder 31. The arithmetic was about 30 % of 192 MHz. The
  loads of code lines were about 20 %, spread over the path;
  `Decimator::process`'s 7 % were such loads.
* The decimator was already first in the chain: level meter, equaliser and the
  rest cost per output sample. No change needed there.
* FLAC and ALAC cost far more than the filter: 739 and 1,050 a frame.
* Time stretch: the equaliser ran **before** it, so at 2× over twice the sound.

## Done

* **Decimator**: the same taps, 32 × 32 high products (`smmla`, made by the
  compiler from plain Rust, checked in the disassembly), two outputs at a time,
  each parity's samples in one run. 278 → 188 cycles, code 2,086 → 1,962 B.
* **FLAC** 739 → 254: unrolled predictors, Rice codes read in runs, CRC-16 by
  fours. **ALAC** 1,050 → 523. **Vorbis** 1,504 → 727 with its output: radix-4
  FFT, codes from one word, residues in pairs. **WavPack** −146, **APE** −360.
* **FLAC frames larger than the 16 KiB ring** are decoded channel by channel.
  They were asked for whole and never fitted: files whose largest frame is over
  about 3 Mbit/s at 96 kHz/24 bits, and those that do not say how large their
  frames are if a frame could be (24 bits; 16 bits in blocks of 4,608).
* `FlacDecoder::metadata` was called for every block only to say that no
  metadata is left. It is called at the start and never again.
* **The equaliser runs behind the time stretch**, once for what is heard. The
  stretch takes 16 bits: a 24-bit source is rounded there, only while its speed
  is not 1×.
* **Refusal at the start** (`orpheus_power::trial`; fw `measure`): above 48 kHz
  or above 1× a track starts at 288 MHz, and its blocks' work is held against
  their sound. 16 ms behind: refused ("Sample rate too high") or slowed down to
  the nearest speed that fits in 90 % ("Too fast, now 1.5×"), for the rest of
  the track. In the model of the ring no sound is lost before that, for loads
  from 115 % to 400 %. After a second that keeps up the clock goes to the level
  measured. Card reads, chores, seeks and pauses do not count.
* Before, the player played on until eight halves were lost, ended the track
  and showed nothing.
* A repeated folder of files that are all given up stops (it went round for
  ever).

## Model, before and after

The tables are in 04 §4.3: 96 kHz flat, WAV 417 → 327, FLAC 1,030 → 542, ALAC
1,340 → 813. Against the goals:

| Goal | By the model |
|---|---|
| 96 kHz flat at 192 MHz or less | WAV and FLAC yes; ALAC 164–187 MHz, too close to promise |
| 96 kHz with equaliser, bass, crossfeed at 288 MHz or less | WAV, FLAC and ALAC yes |
| WavPack, APE at 96 kHz | WavPack fast and normal flat at 288 MHz; -hh and every APE no: refused |
| 176.4/192 kHz | WAV yes; FLAC flat at 82–93 % of 288 MHz, not with the equaliser; the rest no |
| 1.5× with the equaliser | MP3, FLAC and Vorbis yes (Vorbis 61–69 % of 288 MHz) |
| 2× flat | all three yes |
| 2× with the equaliser | MP3 and FLAC yes; Vorbis 73–84 %, may fall back to 1.5× |

Filter quality is unchanged, for the taps are the same (04 §3.2). One weakness
was there before: at 88.2 kHz the pass band ends at 18.7 kHz (20 kHz: −0.2 dB,
its image at −32.6 dB). A filter that is clean to 20 kHz costs 60 % more.

## Checks

* Passed: fmt (root, `fw/`), both clippies, `xtask test host`, `test codecs`,
  `test golden`, `cargo test -p xtask`, `settings-matrix --check`,
  `site --check`, the player's build, `size --check`, `stack --check` (margin
  13,100 B).
* **`check-resident` fails** for one reason: `hot.toml`'s pattern
  `orpheus_codec_vorbis::math::cs` matches nothing any more (below).
* Fuzzing, 90 s each: `flac`, `vorbis`, `wavpack`, `ape`, `decode_any`, no finding (ALAC only
  through `decode_any`).
* Not run: the whole gate, `bank-run`, coverage, Miri, anything on a player. Without the
  feature `speed` the firmware was only type-checked (passes).
* Resident 59,368 B (60,360 at aa006dd9: no new resident code), bss 139,912 B,
  room for paged code 43,936 B.
* New golden images: `rate_too_high`, `speed_too_fast`, `speed_too_fast_menu`
  (18 files); no older one changed.
* New tests: decimator against the exact filter (response, images, noise, full
  scale, any split), the chain in two parts against the chain in one, the trial
  in a model of the ring, FLAC frames above the ring and damaged ones.

## For `hot.toml` (not edited here)

* `vorbis-frame`: the pattern `orpheus_codec_vorbis::math::cs` matches nothing
  any more, and `check-resident` fails for it until it is gone. New in every
  block, outside the cluster now: `math::fft` 948 B, `math::dct4` 552,
  `setup::Book>::add_pairs` 438, `bits::Bits>::refill` 274, `audio::two` 164,
  `audio::run` 132 (2,508 B in all; the cluster then has about 13.3 KB).
* `flac-frame`: 7,566 B (decode 1,670, channel 1,578, sync 1,316, residual
  1,302, lpc 828, warmup 342, finish 304, fixed 162, crc_of 56), and 1,004 B
  of shared bit reader and CRC. `metadata` (766 B) no longer belongs to it.
  `FlacDecoder>::parts` (538 B) does: it runs for frames above 14 KiB. With it
  8,104 B, 8 lines.
* Decimator: 1,962 B of code (process 474, take 508, make 430, filter 346;
  reset 204 only at a start) and 112 B of tables, 124 B less than at 861cc701.
* Time stretch, feeder: 4,888 B (run 4,060, ready 432, block 396) of 5,120.
  `Chain::to16` (464 B, once per piece while stretching) is new and has no
  place yet. The inner loops in `orpheus_dsp::stretch` are unchanged.
* The playback loop (2026-12-26, for `play-block`): `play_block` 3,164 B
  (3,292), `play_file` 5,076 (5,504), `after_block` 1,096 (1,120), 580 B less
  together. An ordinary track (up to 48 kHz, at 1×) looks at one byte a block
  (`TRYING`) and stores one time. Per block while that is set, which is above
  1× and in the first second of a file above 48 kHz: `measure`, 1,000 B. Once a
  track: `track_starts` 1,044 B, `try_out` 140. Rare: `slow_down` 268,
  `refused` 100, `slower` 96, `damaged` 56.

## Checks wanted on the player

1. 96 kHz/24-bit WAV, FLAC and ALAC, flat and with equaliser, bass and
   crossfeed: lost halves, the clock the governor settles at (goal: 192 MHz
   flat, 288 MHz with sound settings), `dev prof` of one of them.
2. A loud 96 kHz/24-bit FLAC (3 Mbit/s or more): plays, no lost halves. Its
   channels are waited for one by one, so the card has less time.
3. WavPack fast, normal and -hh, APE Fast and High at 96 kHz; WAV and FLAC at
   192 kHz: plays clean, or is refused with the notice and without broken
   sound. How long after the start does the notice come?
4. A file that plays today must not be refused: start 96 kHz files ten times
   each, also right after a start of the player, while browsing, with album
   art, and from a slow card.
5. 1.5× and 2×, flat and with the equaliser, MP3, FLAC, Vorbis: lost halves;
   with a fallback, the lost halves before it and the speed it takes.
6. Change the equaliser and the speed while such a track plays; seek often at
   2×: no notice without need.
7. Battery saver with a 96 kHz file: the clock cannot rise, so the file is
   refused at once.

## Not done, open

* Nothing measured on a player.
* 2× Vorbis with the equaliser is not promised. The next savings would be in
  the equaliser itself (296 cycles a frame for five bands, 64-bit sums) and
  cost precision or code.
* WavPack -hh needs about 20 % less for 96 kHz; not found without a second set
  of loops. APE would need half.
* The first of the two filter stages for 192 kHz works in blocks of 16 frames;
  256 B more memory would save about 50 of 584 cycles.
* FLAC with blocks above 4,608 at 24 bits can still have a channel larger than
  the ring; it is refused as before.
* The limits 16 ms, 90 % and 1 s of the trial are from the model of the ring,
  not from the player.

## User checks

* Play a 96 kHz file and a song at 1.5× with the equaliser on: clean sound.
* A file that is too much for the player: is the notice clear?

## After the first run on the player (2026-12-26, image 5cec0ca5)

* WAV at 96 kHz stayed at 288 MHz with 56 % idle. Above 48 kHz the step to
  192 MHz is now taken at up to 70 % of it (idle at 288 MHz of about 54 % and
  more). One half lost at 192 takes the track back to 288 for its rest; that is
  stricter than the rule for other tracks (two within 10 s). A chance loss
  therefore costs power, not sound.
* Vorbis at 2× with the equaliser lost 18 halves in 8 s and did not slow down:
  the count took whole halves only. Now four losses at the full clock slow a
  track above 1× down to the next speed its measured load allows; losses less
  than 250 ms apart are one event, so one stall or a start does not. A loss
  within 500 ms after a chore's card work does not count, as before.

Host tests only. To prove on the player: WAV 96 flat and with the equaliser for
60 s, screen on and a list scrolling (level, idle, losses); Vorbis 2× flat and
with the equaliser (the notice, the speed after it, losses after it).
