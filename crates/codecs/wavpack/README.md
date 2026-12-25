# orpheus-codec-wavpack

WavPack decoder for Orpheus (04-audio §4.1, priority B, WP AU-11). The
entropy decoder, decorrelation and sample fix-ups follow the WavPack 5.8.1
library by David Bryant (BSD-3-Clause, `LICENSE-WAVPACK`), written anew in
Rust; block parsing, streaming, seeking and recovery are Orpheus's own.

Plays: lossless files of every mode and hybrid (lossy) files without their
`.wvc`; mono, stereo, joint and false stereo; 8–24-bit integers bit-exact
against `wvunpack`; 32-bit integers and floats at 24-bit precision (the
extension stream below that is not read).

Refused: more than two channels, DSD, streams older than version 4.02.

A header that is preceded by more than the stream ring of original-file
header data (a separate block without samples, written when the WAV file has
over 16 KiB of chunks before its audio) cannot be opened on the player.

Memory: one arena of `ARENA` bytes for any stream (passes, one part of 512
frames). No block is ever buffered.

Tests: `cargo test -p orpheus-codec-wavpack`; conformance
`cargo xtask test codecs --filter wavpack/`; fuzz target `wavpack`.
