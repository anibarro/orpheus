# orpheus-codec-aac

AAC-LC decoder (MP4 and ADTS) for Orpheus (04-audio §4.5, WP AU-10).

## Sources

Written from the behaviour ISO/IEC 14496-3 specifies. Code books and band
offsets are those of the VisualOn AAC encoder's `aac_rom.c` (Apache-2.0,
`LICENSE-VISUALON`), rearranged for decoding: every book is canonical, so it
is one word per code length plus its symbols in code order. No source of
another decoder was read; ffmpeg is used as a program to compare with.

## What it does

* Low complexity, 1024-sample frames, mono and stereo, 8–96 kHz: all window
  sequences and both shapes, grouping, pulses, TNS, noise substitution,
  mid/side, intensity.
* HE-AAC and HE-AACv2 play their LC core (half the rate, no replicated
  band; v2 in mono).
* Refused: Main, SSR, LTP, 960-sample frames, more than two channels.
  A coupling channel makes its frame undecodable.

Intensity bands with the mask "all bands" are phase-inverted like bands
with their own mask bit. The specification's formula inverts for the
per-band mask only, but the encoder that writes the combination (ffmpeg)
means it, and plays it, this way.

## Memory

| Part | Bytes (stereo) |
|---|---|
| Spectrum, then samples: 1024 `f32` per channel | 8192 |
| Overlap: 512 `f32` per channel (half a DCT-IV, unfolded when needed) | 4096 |
| Quarter-wave sine table (twiddles, FFT, sine windows) | 8196 |
| Kaiser–Bessel windows, long and short | 4608 |
| Working space and output | 4096 |
| Bands, TNS filters | 1216 |
| MP4 table windows | about 3100 |

## Tests

`cargo xtask test codecs` compares with ffmpeg: its own encoder's files, and
streams from `conformance/src/aacgen.rs`, which use all of the syntax at
random. `tests/tools.rs` checks what ffmpeg cannot confirm (noise levels and
correlation) and the packagings. Fuzz targets: `aac`, `mp4`.
