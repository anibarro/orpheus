//! Decoder selection (04 §2.1): an enum over the codecs this build
//! contains, chosen from the probed [`Format`], with one `match` per call.
//! Cargo features select the codecs (`wav`, `mp3`, `flac`, `vorbis`,
//! `opus`, `speex`, `aac`, `alac`, `wavpack`, `ape`).

#![warn(missing_docs)]
#![no_std]
#![forbid(unsafe_code)]

use orpheus_audio::{
    ByteSource, ContainerInfo, DecodeError, Decoder, Format, OggCodec, OpenError, Plan, SeekSource, SeekStep,
    Step, StreamInfo, Unsupported,
};

#[cfg(feature = "mp4")]
use orpheus_audio::mp4::Mp4Codec;

pub mod ahead;

#[cfg(feature = "aac")]
pub use orpheus_codec_aac::AacDecoder;
/// The code books, for the stream generator of the tests.
#[cfg(feature = "aac")]
#[doc(hidden)]
pub use orpheus_codec_aac::tables as aac_tables;
#[cfg(feature = "alac")]
pub use orpheus_codec_alac::AlacDecoder;
#[cfg(feature = "ape")]
pub use orpheus_codec_ape::ApeDecoder;
#[cfg(feature = "flac")]
pub use orpheus_codec_flac::FlacDecoder;
#[cfg(feature = "mp3")]
pub use orpheus_codec_mp3::Mp3Decoder;
#[cfg(feature = "opus")]
pub use orpheus_codec_opus::{OpusDecoder, arena_for as opus_arena};
#[cfg(feature = "speex")]
pub use orpheus_codec_speex::SpeexDecoder;
#[cfg(feature = "vorbis")]
pub use orpheus_codec_vorbis::VorbisDecoder;
#[cfg(feature = "wav")]
pub use orpheus_codec_wav::WavDecoder;
#[cfg(feature = "wavpack")]
pub use orpheus_codec_wavpack::WavPackDecoder;
/// The MP4 container: [`mp4::Head`] finds the audio track before `inspect`
/// ([`ContainerInfo::mp4`]).
#[cfg(feature = "mp4")]
pub use orpheus_mp4 as mp4;

/// One open decoder of any built codec.
///
/// The Ogg decoders carry their page reader (a lacing table, about 300
/// bytes; Vorbis keeps two) in the value; the enum lives in the decode
/// task's state and is not moved per frame, so the size difference between
/// variants does not matter.
#[allow(clippy::large_enum_variant)]
pub enum AnyDecoder<'a> {
    #[cfg(feature = "wav")]
    /// WAV.
    Wav(WavDecoder<'a>),
    #[cfg(feature = "mp3")]
    /// MP3.
    Mp3(Mp3Decoder<'a>),
    #[cfg(feature = "flac")]
    /// FLAC.
    Flac(FlacDecoder<'a>),
    #[cfg(feature = "vorbis")]
    /// Ogg Vorbis.
    Vorbis(VorbisDecoder<'a>),
    #[cfg(feature = "opus")]
    /// Ogg Opus.
    Opus(OpusDecoder<'a>),
    #[cfg(feature = "speex")]
    /// Ogg Speex.
    Speex(SpeexDecoder<'a>),
    #[cfg(feature = "aac")]
    /// AAC-LC in MP4 or ADTS.
    Aac(AacDecoder<'a>),
    #[cfg(feature = "alac")]
    /// ALAC in MP4.
    Alac(AlacDecoder<'a>),
    #[cfg(feature = "wavpack")]
    /// WavPack.
    WavPack(WavPackDecoder<'a>),
    #[cfg(feature = "ape")]
    /// Monkey's Audio.
    Ape(ApeDecoder<'a>),
}

#[cfg(not(any(
    feature = "wav",
    feature = "mp3",
    feature = "flac",
    feature = "vorbis",
    feature = "opus",
    feature = "speex",
    feature = "aac",
    feature = "alac",
    feature = "wavpack",
    feature = "ape"
)))]
compile_error!("enable at least one codec feature");

macro_rules! each {
    ($self:expr, $d:ident => $e:expr) => {
        match $self {
            #[cfg(feature = "wav")]
            AnyDecoder::Wav($d) => $e,
            #[cfg(feature = "mp3")]
            AnyDecoder::Mp3($d) => $e,
            #[cfg(feature = "flac")]
            AnyDecoder::Flac($d) => $e,
            #[cfg(feature = "vorbis")]
            AnyDecoder::Vorbis($d) => $e,
            #[cfg(feature = "opus")]
            AnyDecoder::Opus($d) => $e,
            #[cfg(feature = "speex")]
            AnyDecoder::Speex($d) => $e,
            #[cfg(feature = "aac")]
            AnyDecoder::Aac($d) => $e,
            #[cfg(feature = "alac")]
            AnyDecoder::Alac($d) => $e,
            #[cfg(feature = "wavpack")]
            AnyDecoder::WavPack($d) => $e,
            #[cfg(feature = "ape")]
            AnyDecoder::Ape($d) => $e,
        }
    };
}

fn unsupported() -> OpenError {
    OpenError::Unsupported(Unsupported::NotThisFormat)
}

/// Inspect the stream with the decoder for `format`.
pub fn inspect(format: Format, src: &dyn ByteSource, hint: &ContainerInfo) -> Result<Plan, OpenError> {
    match format {
        #[cfg(feature = "wav")]
        Format::Wav | Format::Aiff | Format::Au => WavDecoder::inspect(src, hint),
        #[cfg(feature = "mp3")]
        Format::Mpeg => Mp3Decoder::inspect(src, hint),
        #[cfg(feature = "flac")]
        Format::Flac => FlacDecoder::inspect(src, hint),
        #[cfg(feature = "vorbis")]
        Format::Ogg(OggCodec::Vorbis) => VorbisDecoder::inspect(src, hint),
        #[cfg(feature = "opus")]
        Format::Ogg(OggCodec::Opus) => OpusDecoder::inspect(src, hint),
        #[cfg(feature = "speex")]
        Format::Ogg(OggCodec::Speex) => SpeexDecoder::inspect(src, hint),
        #[cfg(feature = "aac")]
        Format::Adts => AacDecoder::inspect(src, hint),
        #[cfg(feature = "aac")]
        Format::Mp4 if is_mp4(hint, Mp4Codec::Aac) => AacDecoder::inspect(src, hint),
        #[cfg(feature = "alac")]
        Format::Mp4 if is_mp4(hint, Mp4Codec::Alac) => AlacDecoder::inspect(src, hint),
        #[cfg(feature = "wavpack")]
        Format::WavPack => WavPackDecoder::inspect(src, hint),
        #[cfg(feature = "ape")]
        Format::Ape => ApeDecoder::inspect(src, hint),
        _ => {
            let _ = (src, hint);
            Err(unsupported())
        }
    }
}

/// Open the decoder for `format` in `arena`.
pub fn open<'a>(
    format: Format,
    src: &mut dyn ByteSource,
    arena: &'a mut [u8],
    hint: &ContainerInfo,
) -> Result<(AnyDecoder<'a>, StreamInfo), OpenError> {
    // One function per codec (not inlined here): the firmware packs the
    // ones a gapless join opens (MP3, FLAC, WAV) together with the join's
    // other code (`hot.toml`), without the Ogg codecs' set-up.
    match format {
        #[cfg(feature = "wav")]
        Format::Wav | Format::Aiff | Format::Au => open_wav(src, arena, hint),
        #[cfg(feature = "mp3")]
        Format::Mpeg => open_mp3(src, arena, hint),
        #[cfg(feature = "flac")]
        Format::Flac => open_flac(src, arena, hint),
        #[cfg(feature = "vorbis")]
        Format::Ogg(OggCodec::Vorbis) => open_vorbis(src, arena, hint),
        #[cfg(feature = "opus")]
        Format::Ogg(OggCodec::Opus) => open_opus(src, arena, hint),
        #[cfg(feature = "speex")]
        Format::Ogg(OggCodec::Speex) => open_speex(src, arena, hint),
        #[cfg(feature = "aac")]
        Format::Adts => open_aac(src, arena, hint),
        #[cfg(feature = "aac")]
        Format::Mp4 if is_mp4(hint, Mp4Codec::Aac) => open_aac(src, arena, hint),
        #[cfg(feature = "alac")]
        Format::Mp4 if is_mp4(hint, Mp4Codec::Alac) => open_alac(src, arena, hint),
        #[cfg(feature = "wavpack")]
        Format::WavPack => open_wavpack(src, arena, hint),
        #[cfg(feature = "ape")]
        Format::Ape => open_ape(src, arena, hint),
        _ => {
            let _ = (src, arena, hint);
            Err(unsupported())
        }
    }
}

type Opened<'a> = Result<(AnyDecoder<'a>, StreamInfo), OpenError>;

#[cfg(feature = "wav")]
#[inline(never)]
fn open_wav<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    WavDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Wav(d), i))
}

#[cfg(feature = "mp3")]
#[inline(never)]
fn open_mp3<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    Mp3Decoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Mp3(d), i))
}

#[cfg(feature = "flac")]
#[inline(never)]
fn open_flac<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    FlacDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Flac(d), i))
}

#[cfg(feature = "vorbis")]
#[inline(never)]
fn open_vorbis<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    VorbisDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Vorbis(d), i))
}

#[cfg(feature = "opus")]
#[inline(never)]
fn open_opus<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    OpusDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Opus(d), i))
}

#[cfg(feature = "speex")]
#[inline(never)]
fn open_speex<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    SpeexDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Speex(d), i))
}

#[cfg(feature = "aac")]
#[inline(never)]
fn open_aac<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    AacDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Aac(d), i))
}

#[cfg(feature = "alac")]
#[inline(never)]
fn open_alac<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    AlacDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Alac(d), i))
}

/// The MP4 file's audio track is in this codec.
#[cfg(feature = "mp4")]
fn is_mp4(hint: &ContainerInfo, codec: Mp4Codec) -> bool {
    hint.mp4.is_some_and(|t| t.codec == codec)
}

#[cfg(feature = "wavpack")]
#[inline(never)]
fn open_wavpack<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    WavPackDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::WavPack(d), i))
}

#[cfg(feature = "ape")]
#[inline(never)]
fn open_ape<'a>(src: &mut dyn ByteSource, arena: &'a mut [u8], hint: &ContainerInfo) -> Opened<'a> {
    ApeDecoder::open(src, arena, hint).map(|(d, i)| (AnyDecoder::Ape(d), i))
}

impl AnyDecoder<'_> {
    /// Decode the next frame ([`Decoder::decode`]).
    pub fn decode(&mut self, src: &mut dyn ByteSource) -> Result<Step<'_>, DecodeError> {
        each!(self, d => d.decode(src))
    }

    /// Frames decoded and not handed out yet ([`Decoder::ready`]).
    #[inline(always)]
    #[must_use]
    pub fn ready(&self) -> usize {
        each!(self, d => d.ready())
    }

    /// Reposition to sample frame `frame` ([`Decoder::seek`]).
    pub fn seek(&mut self, src: &mut dyn SeekSource, frame: u64) -> Result<SeekStep, DecodeError> {
        each!(self, d => d.seek(src, frame))
    }

    /// Arena bytes in use ([`Decoder::arena_used`]).
    #[must_use]
    pub fn arena_used(&self) -> usize {
        each!(self, d => d.arena_used())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The firmware keeps an open decoder in its audio task: no decoder
    /// added later may make that larger than Vorbis and MP3 already do.
    #[test]
    #[cfg(all(feature = "mp3", feature = "vorbis", feature = "aac", feature = "alac"))]
    fn state_is_in_the_arena() {
        let base = size_of::<Mp3Decoder<'_>>().max(size_of::<VorbisDecoder<'_>>());
        for (name, n) in [("aac", size_of::<AacDecoder<'_>>()), ("alac", size_of::<AlacDecoder<'_>>())] {
            assert!(n <= base, "{name}: {n} bytes, others {base}");
        }
    }
}
