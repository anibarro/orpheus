//! `Decoder::ready`: the playback loop puts the stream ring's refill where
//! the decoder still holds sound (`orpheus_audio::refill`). `drive::step`
//! checks on every file of this crate that what is said to be ready comes
//! without a byte of the source.

use orpheus_codec_conformance::alacgen;
use orpheus_codec_conformance::drive::{Cfg, decode_file};

const FLAC: &[u8] = include_bytes!("../../flac/tests/data/sine_44100_2.flac");
const MP3: &[u8] = include_bytes!("../../mp3/tests/data/sine1k_44100_1.mp3");
const WAVPACK: &[u8] = include_bytes!("../../wavpack/tests/data/sine_44100_2.wv");

fn held(file: &[u8], ext: &str) -> usize {
    decode_file(file, &Cfg::device(64 * 1024), Some(ext)).unwrap().held
}

/// A block less the first 256 frames for the two that decode one whole;
/// nothing for a decoder that hands out all it makes.
#[test]
fn a_block_decoded_whole_is_said_to_be_ready() {
    let block = usize::from(u16::from_be_bytes([FLAC[10], FLAC[11]]));
    assert!(block > 256);
    assert_eq!(held(FLAC, "flac"), block - 256);
    let (_, m4a, _) = alacgen::corpus()
        .into_iter()
        .find(|(n, _, _)| n.contains("16_2_4096"))
        .expect("an ALAC file of 4,096");
    assert_eq!(held(&m4a, "m4a"), 4_096 - 256);
    assert_eq!((held(MP3, "mp3"), held(WAVPACK, "wv")), (0, 0));
}
