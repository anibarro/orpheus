# orpheus-codec-alac

Apple Lossless decoder for Orpheus (04-audio §4.5, WP AU-10), after Apple's
reference decoder (Apache-2.0, `LICENSE-APPLE-ALAC`).

* 16, 20 and 24 bits, mono and stereo, frames of up to 4096 samples (all
  known encoders). Refused: 32 bits, more channels, longer frames.
* One `i32` per sample and channel (32 KiB for stereo). The low bits that
  24-bit streams code apart stay in the same word below the predicted ones
  instead of in a buffer of their own.
* A 24-bit stereo frame may be larger than the firmware's 16 KiB ring: the
  entropy decoder and the predictor stop and go on after any sample, 256 at
  a time, and nothing is copied out of the ring.

`cargo xtask test codecs` requires bit-exact output against ffmpeg over its
encoder's files and generated streams (`conformance/src/alacgen.rs`: any
predictor order and shift, the double pass, 20 bits, short frames). Fuzz
target: `mp4`.
