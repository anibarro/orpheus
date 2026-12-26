# VER-2, first part: the decoders and their containers (2026-12-26)

Branch `wp/cover` from 1b513d92, with `wp/dsp96` at 59301f24 merged in. Host
work; **nothing here has run on a player**.

## Coverage

Sources without their tests; before (59301f24) and after, in percent, measured
with the tests of the codec crates and the conformance crate.

| Crate | Lines | Regions | Branches |
|---|---|---|---|
| mp3 | 89.4 → 99.4 | 89.9 → 99.9 | 80.9 → 98.3 |
| alac | 93.1 → 99.4 | 93.4 → 98.8 | 77.7 → 96.3 |
| flac | 91.0 → 98.8 | 91.1 → 99.9 | 78.9 → 99.6 |
| speex | 88.0 → 97.7 | 89.4 → 99.2 | 80.4 → 100 |
| wav | 94.4 → 99.9 | 91.1 → 100 | 84.4 → 100 |
| vorbis | 95.4 → 98.8 | 92.4 → 98.8 | 81.6 → 96.0 |
| wavpack | 95.8 → 99.5 | 94.9 → 99.9 | 90.3 → 99.7 |
| ogg | 89.5 → 99.2 | 90.4 → 99.7 | 85.6 → 99.5 |
| mp4 | 93.7 → 99.3 | 93.6 → 99.4 | 87.1 → 99.2 |
| ape | 98.3 → 98.9 | 98.5 → 99.5 | 95.6 → 97.8 |
| opus (container only) | 96.9 → 97.4 | 97.0 → 97.5 | 90.1 → 91.4 |
| aac (not worked on) | 97.0 → 97.6 | 94.9 → 95.9 | 83.9 → 85.8 |

## Tests

106, most with streams written by the test from the format's specification and
compared with a second decoder in `f64` or with the bytes put in. Common to all
decoders (`conformance/tests/recovery.rs`): a seek after a failed one, the
sound after damaged data, seeks behind a cut, arenas of every size below the
plan.

## Bugs fixed

Thirteen, a row each in `docs/regressions.md`, each with its `regress_` test.
None could hang or reset the player, and none read outside a buffer (safe Rust
throughout). What they cost was sound:

* MP3: an Info tag that counts 0 frames: nothing played. Info tag not found with
  frame CRCs: the header frame played, delay and padding not cut. An APEv2 tag
  inside the stream (joined files): as much sound lost as the tag is long; a tag
  header across the ring's end searched for frames. Intensity bit set in mono
  or plain stereo: silence, or one channel over the other.
* MP3, AAC in ADTS: after a failed seek the next one landed in the old place.
* FLAC: a wrong SEEKTABLE was believed; a seek into a damaged frame cut the
  start of the next.
* ALAC: a damaged element decoded as noise.
* Speex: silence to the end after a comfort-noise frame with a folded high band
  (NaN); a frame lost behind an empty high layer; the headers of a joined
  stream played as noise.
* WavPack, Monkey's Audio, WAV/AIFF/AU of unknown length: a seek behind the end
  of a cut file was a source error, and the track was given up.

Did a real file meet one? All 1,983 files of the corpora were decoded from the
start with the code before and after: 1,981 give the same samples, and the two
others are MP3s made by the fuzzer (Info tag with 0 frames), which were silent.
So no encoder's file here did. Seeks are not part of that comparison.

## Size and speed

Bytes of the per-block code in the firmware, before → after: mp3-frame 9,034 →
8,868, flac-frame 6,242 → 6,254, vorbis-frame 10,820 → 10,776, wavpack-frame
6,248 → 6,234, alac-frame 9,528 → 9,478, wav-frame 6,786 → 6,522, opus-frame
3,658 → 3,622, ape-frame 5,532 as before.

Cycles a frame, decoding only, counted on the emulated Cortex-M4 of DSP-96
(memory never waits; the player's figures decide), before → after:

| File | Before | After |
|---|---|---|
| MP3, VBR q2, 44.1 kHz | 485.1 | 485.0 |
| Vorbis q6, 48 kHz | 644.5 | 636.1 |
| FLAC, blocks of 4,608 | 236.9 | 230.4 |
| ALAC 16 bit / 24 bit, 96 kHz | 495.1 / 526.0 | 496.1 / 526.1 |
| WavPack / hybrid 2.2 bit | 537.9 / 875.9 | 537.9 / 875.9 |
| WAV 16 bit / 24 bit | 19.1 / 32.1 | 19.1 / 32.0 |
| Speex wide band q10 | 1,181.5 | 1,166.2 |
| Monkey's Audio fast, 16 bit | 552.8 | 552.8 |
| A-law / µ-law WAV, 8 kHz mono | 30.4 / 26.5 | 34.3 / 32.5 |

Slower: only A-law and µ-law, by 4 to 6 cycles a sample. The 16-bit ALAC
file: 0.2 %. The measurement found two clean-ups that cost time although the
code was smaller (WavPack 3 %, ALAC 24 bit 1 %); both are undone, and so are
two in Vorbis that would have made its cluster 126 B larger, with 72 B free.
Not counted: Opus (source as before) and Monkey's Audio at 24 bit.

## Not covered, and why

Exclusions (`coverage-exclusions.toml`, pending the owner):
`orpheus_codec_speex::modes::split` and `::sm`, which only the compiler runs.

Cannot be reached; single arms in functions that are otherwise covered, so not
in that file:

* flac `predict`: `get_mut(i - N..=i)` with `i` from `N` to the length.
* alac `frame()`: the `?`s on slices whose sizes the arena plan set; `adapt`'s
  three `else` returns likewise.
* mp3: `spill.get_mut` in `transpose_band_split` (the last band ends inside).
* ogg `ranges`: `commit`'s missing page (a packet without a further header began
  on the current one); `?` in `peek_packets` (the header was just parsed).
* mp4 `track`: `?` on the run just set; the arm `Want::Nothing`; the ends of
  `Want::Counts` without a run (`window` is only for a chunk there is).
* wavpack `Pass::run`: `get_mut(c..)` with `c` below the channels.
* ape: `table.get_mut` (the table has an entry for every stride); `first_chunk_mut`
  of a fixed array; `ended` with data left; `?` of the second quotient (reads
  zeros behind the end).
* vorbis: indices the set-up checked (`mappings`, `floors`, `residues`, `off <
  MAX_X`, class book of 1 to 64 dimensions, `x1 > x0` as positions are sorted
  and differ), the tree of a book that was checked full, the first packet in
  `open` (looked at before), `setup` missing in `audio_packet` (set before the
  phase changes).

Could be reached and is not tested: an MP3 above 4 GiB (index entry left out),
side information longer than its frame, an intensity band whose first value of a
pair is 0 and the second is not; aac's and opus' remaining arms.

## Seen, not changed

* Vorbis: page sequence numbers are not looked at. A page missing between two
  that continue one packet gives one packet of noise.
* An MP3 joined from two ends where the first one's frame count says.
* Mono 24-bit FLAC in verbatim blocks of 8,192 samples needs more than a 16 KiB
  ring.
* `cargo xtask cover --help` still runs everything (`cover.rs` is not this
  package's).

## Not done

* dsp, meta, midi, library, index, books, update, otp: the next groups.
* The notices "Too fast, now …" through `player_changed`: waits for the merge of
  `integration-2026-12`.

## For the player

No new user check. Lead: one MP3, FLAC, Vorbis and WavPack track each at the
usual clock, with the DSP-96 round.
