# orpheus-codec-ape

Monkey's Audio decoder for Orpheus (04-audio §4.1, priority B, WP AU-11).
The range decoder, predictors, frame layout and checksum follow the Monkey's
Audio SDK 13.73 by Matthew T. Ashland (3-clause BSD, `LICENSE-MONKEYS-AUDIO`),
written anew in Rust; streaming, seeking and recovery are Orpheus's own.

Plays: files of version 3.99 and later at Fast, Normal and High; mono and
stereo; 8, 16 and 24 bits; bit-exact against `mac -d`.

Refused: Extra High and Insane (`Unsupported::Compression`), versions before
3.99, floats, 32 bits, more than two channels.

Memory: `arena_for(frames)`: about 9 KiB and 4 bytes per frame of the seek
table (at most 16 KiB). No frame is ever buffered.

A seek decodes from the start of its frame (1.7 s of audio at Fast, 6.7 s at
Normal and High, at 44.1 kHz): the format has no other entry points.

Tests: `cargo test -p orpheus-codec-ape`; conformance
`cargo xtask test codecs --filter ape/`; fuzz target `ape`.
