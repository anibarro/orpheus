//! A2DP media packets for a source with an SBC encoder.
//!
//! The wire format and frame length follow A2DP v1.4.1 sections 4.3.3,
//! 4.3.4 and B.9. The RTP header follows RFC 3550 section 5.1.

use nanoaudio_sbc::SbcParameters;

mod source;
pub(crate) use source::rate_mask;
pub use source::{EncodedPacket, SbcConfiguration, SbcSource, SourceError};

const RTP_HEADER_SIZE: usize = 12;
const MEDIA_HEADER_SIZE: usize = RTP_HEADER_SIZE + 1;
pub const MAX_FRAMES_PER_PACKET: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketError {
    InvalidFrameCount,
    InvalidFrame,
    FormatChanged,
    OutputTooSmall,
}

/// Emits whole SBC frames without content protection or fragmentation.
/// The caller owns codec negotiation and chooses batches that fit the MTU.
pub struct SbcPacketizer {
    rtp: RtpStream,
    format: Option<u8>,
}

struct RtpStream {
    sequence: u16,
    timestamp: u32,
    ssrc: u32,
}

impl RtpStream {
    const fn new(sequence: u16, timestamp: u32, ssrc: u32) -> Self {
        Self { sequence, timestamp, ssrc }
    }

    fn write_header(&mut self, packet: &mut [u8], frames: usize, samples: usize) {
        packet[..2].copy_from_slice(&[0x80, 96]);
        packet[2..4].copy_from_slice(&self.sequence.to_be_bytes());
        packet[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
        packet[8..RTP_HEADER_SIZE].copy_from_slice(&self.ssrc.to_be_bytes());
        packet[RTP_HEADER_SIZE] = frames as u8;
        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(samples as u32);
    }
}

impl SbcPacketizer {
    /// Start a stream with caller-chosen RTP identifiers and clock origin.
    pub const fn new(sequence: u16, timestamp: u32, ssrc: u32) -> Self {
        Self { rtp: RtpStream::new(sequence, timestamp, ssrc), format: None }
    }

    /// Write one media packet with dynamic RTP payload type 96.
    /// Pass an output slice no larger than the negotiated media MTU.
    /// Each input slice is one complete encoder output frame. Failed writes
    /// leave both the output buffer and the RTP counters available for retry.
    pub fn packetize(&mut self, frames: &[&[u8]], output: &mut [u8]) -> Result<usize, PacketError> {
        if !(1..=MAX_FRAMES_PER_PACKET).contains(&frames.len()) {
            return Err(PacketError::InvalidFrameCount);
        }

        let mut format = self.format;
        let mut size = MEDIA_HEADER_SIZE;
        let mut samples = 0;
        for frame in frames {
            let parameters = SbcParameters::parse(frame).map_err(|_| PacketError::InvalidFrame)?;
            if parameters.is_msbc() || parameters.bitpool > 250 || parameters.frame_length() != frame.len() {
                return Err(PacketError::InvalidFrame);
            }
            let frame_format = frame[1];
            if *format.get_or_insert(frame_format) != frame_format {
                return Err(PacketError::FormatChanged);
            }
            size += frame.len();
            samples += parameters.samples_per_channel();
        }

        let packet = output.get_mut(..size).ok_or(PacketError::OutputTooSmall)?;
        self.rtp.write_header(packet, frames.len(), samples);
        let mut offset = MEDIA_HEADER_SIZE;
        for frame in frames {
            packet[offset..offset + frame.len()].copy_from_slice(frame);
            offset += frame.len();
        }

        self.format = format;
        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // First frame from FFmpeg's SBC encoder on 48 kHz stereo silence at 64 kb/s.
    const SILENCE: [u8; 21] =
        [0x9c, 0xfd, 4, 0x4c, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55];

    #[test]
    fn packet_header_counts_frames_and_samples_per_channel() {
        let mut stream = SbcPacketizer::new(u16::MAX, u32::MAX - 127, 0x0102_0304);
        let mut output = [0; MEDIA_HEADER_SIZE + SILENCE.len() * 2];
        let end = stream.packetize(&[&SILENCE, &SILENCE], &mut output).unwrap();
        assert_eq!(end, output.len());
        assert_eq!(&output[..MEDIA_HEADER_SIZE], &[0x80, 96, 255, 255, 255, 255, 255, 128, 1, 2, 3, 4, 2]);
        assert_eq!(&output[MEDIA_HEADER_SIZE..MEDIA_HEADER_SIZE + SILENCE.len()], &SILENCE);
        assert_eq!(&output[MEDIA_HEADER_SIZE + SILENCE.len()..], &SILENCE);

        let end = stream.packetize(&[&SILENCE], &mut output).unwrap();
        assert_eq!(end, MEDIA_HEADER_SIZE + SILENCE.len());
        assert_eq!(&output[..MEDIA_HEADER_SIZE], &[0x80, 96, 0, 0, 0, 0, 0, 128, 1, 2, 3, 4, 1]);
    }

    #[test]
    fn malformed_and_oversized_batches_leave_output_and_clock_intact() {
        let mut stream = SbcPacketizer::new(7, 11, 13);
        let mut output = [0xff; MEDIA_HEADER_SIZE + SILENCE.len()];
        assert_eq!(stream.packetize(&[&SILENCE, &SILENCE], &mut output), Err(PacketError::OutputTooSmall));
        assert_eq!(stream.packetize(&[&SILENCE[..20]], &mut output), Err(PacketError::InvalidFrame));
        assert_eq!(
            stream.packetize(&[SILENCE.as_slice(); 16], &mut output),
            Err(PacketError::InvalidFrameCount)
        );
        assert_eq!(output, [0xff; MEDIA_HEADER_SIZE + SILENCE.len()]);

        stream.packetize(&[&SILENCE], &mut output).unwrap();
        assert_eq!(&output[..MEDIA_HEADER_SIZE], &[0x80, 96, 0, 7, 0, 0, 0, 11, 0, 0, 0, 13, 1]);
        let mut changed_format = SILENCE;
        changed_format[1] ^= 0x40;
        assert_eq!(stream.packetize(&[&changed_format], &mut output), Err(PacketError::FormatChanged));
    }
}
