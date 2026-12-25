use nanoaudio_core::{Error as CodecError, codec::Encoder};
use nanoaudio_sbc::{SbcAllocation, SbcChannelMode, SbcEncoder, SbcParameters};

use super::{MAX_FRAMES_PER_PACKET, MEDIA_HEADER_SIZE, RTP_HEADER_SIZE, RtpStream};

const FRAGMENTED: u8 = 0x80;
const FIRST_FRAGMENT: u8 = 0x40;
const LAST_FRAGMENT: u8 = 0x20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SbcConfiguration {
    parameters: SbcParameters,
    codec_information: [u8; 4],
    media_mtu: usize,
}

impl SbcConfiguration {
    /// Select one configuration from the peer's four SBC codec information
    /// octets. `media_mtu` covers the RTP and SBC headers. The chosen bitpool
    /// is fixed for the stream and can exceed `preferred_bitpool` if the
    /// peer requires a higher minimum. The PCM format must match exactly.
    #[must_use]
    pub const fn select(
        capabilities: [u8; 4],
        sample_rate: u32,
        channels: u8,
        preferred_bitpool: u8,
        media_mtu: usize,
    ) -> Option<Self> {
        let [formats, framing, min_bitpool, max_bitpool] = capabilities;
        if min_bitpool < 2 || max_bitpool > 250 || min_bitpool > max_bitpool {
            return None;
        }
        let Some(rate_mask) = rate_mask(sample_rate) else { return None };
        if formats & rate_mask == 0 {
            return None;
        }
        let (allocation_mask, allocation) = if framing & 1 != 0 {
            (1, SbcAllocation::Loudness)
        } else if framing & 2 != 0 {
            (2, SbcAllocation::Snr)
        } else {
            return None;
        };
        let modes = [
            (1, SbcChannelMode::JointStereo),
            (2, SbcChannelMode::Stereo),
            (4, SbcChannelMode::DualChannel),
            (8, SbcChannelMode::Mono),
        ];
        let subband_options = [(4, 8), (8, 4)];
        let block_options = [(16, 16), (32, 12), (64, 8), (128, 4)];
        let Some(available) = media_mtu.checked_sub(MEDIA_HEADER_SIZE) else { return None };
        let max_bytes_per_second = if channels == 1 { 40_000 } else { 64_000 };
        let target_bitpool = if preferred_bitpool < min_bitpool {
            min_bitpool
        } else if preferred_bitpool > max_bitpool {
            max_bitpool
        } else {
            preferred_bitpool
        };
        let mut mode = 0;
        while mode < modes.len() {
            let (mode_mask, channel_mode) = modes[mode];
            mode += 1;
            if formats & mode_mask == 0 || channel_mode.channels() != channels {
                continue;
            }
            let pools = if matches!(channel_mode, SbcChannelMode::DualChannel) { 2 } else { 1 };
            let mut subband = 0;
            while subband < subband_options.len() {
                let (subband_mask, subbands) = subband_options[subband];
                subband += 1;
                if framing & subband_mask == 0 {
                    continue;
                }
                let overhead = 4 + subbands as usize * channels as usize / 2;
                let joint_bits =
                    if matches!(channel_mode, SbcChannelMode::JointStereo) { subbands as usize } else { 0 };
                let mut block = 0;
                while block < block_options.len() {
                    let (block_mask, blocks) = block_options[block];
                    block += 1;
                    if framing & block_mask == 0 {
                        continue;
                    }
                    // Invert the SBC frame length formula (A2DP B.9).
                    // An integer byte budget also bounds the rounded-up
                    // audio data, including the joint-stereo flags.
                    let samples = blocks as usize * subbands as usize;
                    let bitrate_limit = max_bytes_per_second * samples / sample_rate as usize;
                    let frame_limit = if available < bitrate_limit { available } else { bitrate_limit };
                    let audio_bits = (frame_limit.saturating_sub(overhead) * 8).saturating_sub(joint_bits);
                    let fit = audio_bits / (blocks as usize * pools);
                    let mut parameters = SbcParameters {
                        sample_rate,
                        channel_mode,
                        allocation,
                        blocks,
                        subbands,
                        bitpool: target_bitpool,
                    };
                    let codec_limit = parameters.maximum_bitpool();
                    let maximum = if fit < codec_limit { fit } else { codec_limit };
                    if maximum < min_bitpool as usize {
                        continue;
                    }
                    let bitpool =
                        if (target_bitpool as usize) < maximum { target_bitpool } else { maximum as u8 };
                    parameters.bitpool = bitpool;
                    return Some(Self {
                        parameters,
                        codec_information: [
                            rate_mask | mode_mask,
                            block_mask | subband_mask | allocation_mask,
                            bitpool,
                            bitpool,
                        ],
                        media_mtu,
                    });
                }
            }
        }
        None
    }

    /// Prefer a whole frame. Fall back to the negotiated minimum for a
    /// fragmented frame so it uses as few packets as the stream permits.
    pub(crate) const fn select_media(
        capabilities: [u8; 4],
        sample_rate: u32,
        channels: u8,
        preferred_bitpool: u8,
        media_mtu: usize,
    ) -> Option<Self> {
        if let Some(configuration) =
            Self::select(capabilities, sample_rate, channels, preferred_bitpool, media_mtu)
        {
            return Some(configuration);
        }
        let available = media_mtu.saturating_sub(MEDIA_HEADER_SIZE);
        let frame_limit = available.saturating_mul(MAX_FRAMES_PER_PACKET).saturating_add(MEDIA_HEADER_SIZE);
        let Some(mut configuration) =
            Self::select(capabilities, sample_rate, channels, capabilities[2], frame_limit)
        else {
            return None;
        };
        configuration.media_mtu = media_mtu;
        Some(configuration)
    }

    #[must_use]
    pub const fn parameters(self) -> SbcParameters {
        self.parameters
    }

    /// SBC codec information for AVDTP Set Configuration.
    #[must_use]
    pub const fn codec_information(self) -> [u8; 4] {
        self.codec_information
    }
}

pub(crate) const fn rate_mask(sample_rate: u32) -> Option<u8> {
    match sample_rate {
        16_000 => Some(0x80),
        32_000 => Some(0x40),
        44_100 => Some(0x20),
        48_000 => Some(0x10),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceError {
    OutputTooSmall,
    Codec(CodecError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodedPacket {
    /// Number of 16-bit input samples consumed, counting all channels.
    pub consumed: usize,
    /// Number of bytes in the complete media packet.
    pub bytes: usize,
}

/// Encodes interleaved 16-bit PCM directly into the outgoing packet buffer.
pub struct SbcSource {
    encoder: SbcEncoder,
    rtp: RtpStream,
    media_mtu: usize,
}

impl SbcSource {
    pub fn new(
        configuration: SbcConfiguration,
        sequence: u16,
        timestamp: u32,
        ssrc: u32,
    ) -> Result<Self, CodecError> {
        let encoder = SbcEncoder::new(configuration.parameters())?;
        Ok(Self {
            encoder,
            rtp: RtpStream::new(sequence, timestamp, ssrc),
            media_mtu: configuration.media_mtu,
        })
    }

    /// Replace the encoder on an open media channel while retaining its
    /// RTP clock, sequence and synchronization source.
    pub(crate) fn reconfigure(&mut self, configuration: SbcConfiguration) -> Result<(), CodecError> {
        self.encoder = SbcEncoder::new(configuration.parameters())?;
        self.media_mtu = configuration.media_mtu;
        Ok(())
    }

    /// Reclaim unsent sequence numbers and advance the sample clock for
    /// frames lost before encoding. Clear the analysis filter at the gap.
    pub(crate) fn discontinuity(&mut self, unsent_packets: usize, skipped_frames: u32) {
        self.rtp.sequence = self.rtp.sequence.wrapping_sub(unsent_packets as u16);
        self.rtp.timestamp = self.rtp.timestamp.wrapping_add(skipped_frames);
        self.encoder.reset();
    }

    /// Encode up to 15 frames that fit `output`, capped by the media MTU.
    /// An incomplete input frame leaves the encoder and output untouched.
    pub fn encode(&mut self, pcm: &[i16], output: &mut [u8]) -> Result<Option<EncodedPacket>, SourceError> {
        self.encode_packet(pcm, output, false)
    }

    /// Stage up to one oversized frame for in-place fragmentation.
    pub(crate) fn encode_media(
        &mut self,
        pcm: &[i16],
        output: &mut [u8],
    ) -> Result<Option<EncodedPacket>, SourceError> {
        self.encode_packet(pcm, output, true)
    }

    pub(crate) const fn media_mtu(&self) -> usize {
        self.media_mtu
    }

    pub(crate) fn update_media_mtu(&mut self, mtu: usize) -> bool {
        let payload = mtu.saturating_sub(MEDIA_HEADER_SIZE);
        if self.encoder.parameters().frame_length() > payload.saturating_mul(MAX_FRAMES_PER_PACKET) {
            return false;
        }
        self.media_mtu = mtu;
        true
    }

    /// Slide the header into the consumed prefix, preserving the timestamp.
    /// Reserve just this fragment's sequence number so an unsent fragment
    /// can still use the ordinary discard and retry path.
    pub(crate) fn advance_fragment(&mut self, packet: &mut [u8], offset: usize) -> usize {
        let next = offset + self.media_mtu - MEDIA_HEADER_SIZE;
        let mut header = *packet[offset..].first_chunk::<MEDIA_HEADER_SIZE>().unwrap();
        let remaining = (header[RTP_HEADER_SIZE] & 0x0f) - 1;
        let last = if remaining == 1 { LAST_FRAGMENT } else { 0 };
        header[RTP_HEADER_SIZE] = FRAGMENTED | last | remaining;
        header[2..4].copy_from_slice(&self.rtp.sequence.to_be_bytes());
        packet[next..next + MEDIA_HEADER_SIZE].copy_from_slice(&header);
        self.rtp.sequence = self.rtp.sequence.wrapping_add(1);
        next
    }

    fn encode_packet(
        &mut self,
        pcm: &[i16],
        output: &mut [u8],
        allow_fragments: bool,
    ) -> Result<Option<EncodedPacket>, SourceError> {
        let parameters = self.encoder.parameters();
        let frame_samples = parameters.frame_samples();
        if pcm.len() < frame_samples {
            return Ok(None);
        }
        let frame_size = parameters.frame_length();
        let mtu =
            if allow_fragments { self.media_mtu.max(MEDIA_HEADER_SIZE + frame_size) } else { self.media_mtu };
        let fit = output.len().min(mtu).saturating_sub(MEDIA_HEADER_SIZE) / frame_size;
        let frames = fit.min(pcm.len() / frame_samples).min(MAX_FRAMES_PER_PACKET);
        if frames == 0 {
            return Err(SourceError::OutputTooSmall);
        }
        let bytes = MEDIA_HEADER_SIZE + frames * frame_size;
        let consumed = frames * frame_samples;
        let progress = self
            .encoder
            .encode(&pcm[..consumed], &mut output[MEDIA_HEADER_SIZE..bytes])
            .map_err(SourceError::Codec)?;
        debug_assert_eq!(progress.consumed, consumed);
        debug_assert_eq!(progress.produced, bytes - MEDIA_HEADER_SIZE);
        self.rtp.write_header(output, frames, frames * parameters.samples_per_channel());
        if allow_fragments && bytes > self.media_mtu {
            let count = frame_size.div_ceil(self.media_mtu - MEDIA_HEADER_SIZE);
            output[RTP_HEADER_SIZE] = FRAGMENTED | FIRST_FRAGMENT | count as u8;
        }
        Ok(Some(EncodedPacket { consumed, bytes }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_OFFER: [u8; 4] = [0xff, 0xff, 2, 250];

    #[test]
    fn selection_obeys_peer_format_mtu_and_bitrate() {
        let config = SbcConfiguration::select(FULL_OFFER, 44_100, 2, 53, 132).unwrap();
        assert_eq!(config.codec_information(), [0x21, 0x15, 53, 53]);
        assert_eq!(config.parameters().frame_length(), 119);

        let config = SbcConfiguration::select(FULL_OFFER, 44_100, 2, 53, 131).unwrap();
        assert_eq!(config.codec_information(), [0x21, 0x15, 52, 52]);
        let config = SbcConfiguration::select([0x14, 0x88 | 2, 10, 24], 48_000, 2, 8, 128).unwrap();
        assert_eq!(config.codec_information(), [0x14, 0x8a, 10, 10]);

        let config = SbcConfiguration::select(FULL_OFFER, 48_000, 1, 250, 672).unwrap();
        assert_eq!(config.codec_information(), [0x18, 0x15, 49, 49]);
        assert_eq!(config.parameters().frame_length(), 106);
        assert_eq!(SbcConfiguration::select([0x21, 0x15, 53, 52], 44_100, 2, 53, 672), None);
        assert_eq!(SbcConfiguration::select([0x21, 0x15, 53, 53], 44_100, 2, 53, 131), None);
        assert_eq!(SbcConfiguration::select([0x21, 0x15, 2, 53], 48_000, 2, 53, 672), None);
    }

    #[test]
    fn bitpool_budget_matches_rounded_frame_lengths_in_all_channel_modes() {
        for (rate, rate_mask) in [(16_000, 0x80), (32_000, 0x40), (44_100, 0x20), (48_000, 0x10)] {
            for (mode, mode_mask) in [
                (SbcChannelMode::Mono, 8),
                (SbcChannelMode::DualChannel, 4),
                (SbcChannelMode::Stereo, 2),
                (SbcChannelMode::JointStereo, 1),
            ] {
                let channels = mode.channels();
                let bitrate = if channels == 1 { 320_000 } else { 512_000 };
                for (subbands, band_mask) in [(4, 8), (8, 4)] {
                    for (blocks, block_mask) in [(4, 128), (8, 64), (12, 32), (16, 16)] {
                        let mut parameters = SbcParameters {
                            sample_rate: rate,
                            channel_mode: mode,
                            allocation: SbcAllocation::Loudness,
                            blocks,
                            subbands,
                            bitpool: 2,
                        };
                        let offer = [rate_mask | mode_mask, band_mask | block_mask | 1, 2, 250];
                        for mtu in (13..=140).chain([256, 672]) {
                            let cap = parameters.maximum_bitpool().min(250) as u8;
                            let expected = (2..=cap).rev().find(|&bitpool| {
                                parameters.bitpool = bitpool;
                                let bytes = parameters.frame_length();
                                MEDIA_HEADER_SIZE + bytes <= mtu
                                    && bytes * 8 * rate as usize <= bitrate * parameters.samples_per_channel()
                            });
                            let selected = SbcConfiguration::select(offer, rate, channels, 255, mtu);
                            assert_eq!(selected.map(|config| config.parameters().bitpool), expected);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn source_advances_through_complete_frames_and_preserves_retries() {
        let config = SbcConfiguration::select(FULL_OFFER, 48_000, 2, 51, 245).unwrap();
        let mut source = SbcSource::new(config, 20, 50, 100).unwrap();
        let mut output = [0xff; 512];
        let input = [0; 2048];
        assert_eq!(source.encode(&input[..255], &mut output), Ok(None));
        assert_eq!(source.encode(&input, &mut output[..127]), Err(SourceError::OutputTooSmall));
        assert_eq!(output, [0xff; 512]);

        let progress = source.encode(&input, &mut output).unwrap().unwrap();
        assert_eq!(progress, EncodedPacket { consumed: 512, bytes: 243 });
        assert_eq!(&output[..MEDIA_HEADER_SIZE], &[0x80, 96, 0, 20, 0, 0, 0, 50, 0, 0, 0, 100, 2]);
        for frame in output[MEDIA_HEADER_SIZE..progress.bytes].as_chunks::<115>().0 {
            assert_eq!(SbcParameters::parse(frame), Ok(config.parameters()));
        }
        source.encode(&input[512..], &mut output[..128]).unwrap().unwrap();
        assert_eq!(&output[..MEDIA_HEADER_SIZE], &[0x80, 96, 0, 21, 0, 0, 1, 50, 0, 0, 0, 100, 1]);
    }
}
