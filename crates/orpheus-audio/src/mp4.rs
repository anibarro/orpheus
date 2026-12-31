//! What an MP4 file's `moov` says about its audio track (AU-10).
//!
//! `orpheus-mp4` fills it in before the decoder opens (the pipeline hands
//! it over in [`crate::ContainerInfo::mp4`]). Only where the sample tables
//! are, never the tables themselves: they can be larger than the RAM.

use crate::stream::Gapless;

/// One sample table: file offset of its first entry and the entry count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Table {
    pub pos: u64,
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mp4Codec {
    /// `config` is the AudioSpecificConfig (ISO 14496-3 §1.6).
    #[default]
    Aac,
    /// `config` is the ALACSpecificConfig ("magic cookie", 24 bytes).
    Alac,
}

/// Bytes of codec configuration kept (an AudioSpecificConfig with a
/// program config element is the longest that is played).
pub const CONFIG_MAX: usize = 40;

/// The audio track of an MP4 file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mp4Track {
    pub codec: Mp4Codec,
    pub config: [u8; CONFIG_MAX],
    pub config_len: u8,
    /// Average bit rate the codec configuration states (0: none).
    pub bitrate: u32,
    /// Ticks per second of the track (`mdhd`).
    pub timescale: u32,
    /// Playing time of all samples in ticks (`stts`).
    pub ticks: u64,
    /// Samples (codec frames).
    pub samples: u32,
    /// The size every sample has (0: `stsz` lists them).
    pub fixed_size: u32,
    /// Samples per chunk, sample sizes, chunk offsets.
    pub stsc: Table,
    pub stsz: Table,
    pub stco: Table,
    /// `stco` holds 64-bit offsets (`co64`).
    pub co64: bool,
    /// Where the media data ends, when `moov` follows it.
    pub media_end: Option<u64>,
    /// Edit list: first tick played, and ticks played (0: to the end).
    pub edit: Option<(u64, u64)>,
    /// `iTunSMPB`: delay and padding, and the playable frames between.
    pub smpb: Option<(Gapless, u64)>,
}

/// A run of chunks with the same number of samples (one `stsc` entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Run {
    /// Entries read so far (this run is entry `read − 1`).
    pub read: u32,
    /// The first chunk after it (0-based).
    pub end: u32,
    /// Samples per chunk.
    pub per: u32,
    /// Samples before it.
    pub before: u64,
    pub start: u32,
}

/// What of the tables is being read before the next sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Want {
    /// `stsc`, up to the run of this sample (a seek).
    Find(u32),
    /// The chunks' sample counts (`stsc`), `n` of them so far.
    Counts(u32),
    /// The chunks' offsets.
    Offsets(u32),
    /// The sizes of the samples before the next one in its chunk: samples
    /// still to add, bytes so far.
    Skip(u32, u64),
    /// The sizes of the next samples, `n` of them so far.
    Sizes(u32),
    #[default]
    Nothing,
}

/// Where a track is read (`orpheus_mp4::Track` moves it), without the two
/// windows of its tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// The first chunk of the window, and how many it has.
    pub first: u32,
    pub have: u32,
    pub run: Run,
    /// The current chunk, the samples of it already done, and the next
    /// sample's number.
    pub chunk: u32,
    pub done: u32,
    pub sample: u32,
    /// File offset of the next sample.
    pub at: u64,
    pub want: Want,
    /// The first sample of the window of sizes, and how many it has.
    pub size_first: u32,
    pub size_have: u32,
    /// The sizes are used (at the start, after a seek, after damage).
    pub strict: bool,
    /// A frame of this window of sizes was not as long as its entry.
    pub odd: bool,
    pub ended: bool,
}

/// Chunks and sample sizes known before the decoder opens: some seconds of
/// chunks, and sizes enough to trust the frames after them.
pub const START_CHUNKS: usize = 8;
pub const START_SIZES: usize = 32;

/// The front of a track's tables, read ahead: with it the decoder of the
/// next song starts at its sound, without going to the tables first
/// (measured on the player, 2026-12-30: 67 ms of a join, 30 ms were left).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mp4Start {
    pub cur: Cursor,
    /// Offset and sample count of the first chunks.
    pub chunks: [[u32; 2]; START_CHUNKS],
    pub sizes: [u32; START_SIZES],
}

impl Default for Mp4Track {
    fn default() -> Self {
        Self {
            codec: Mp4Codec::Aac,
            config: [0; CONFIG_MAX],
            config_len: 0,
            bitrate: 0,
            timescale: 0,
            ticks: 0,
            samples: 0,
            fixed_size: 0,
            stsc: Table::default(),
            stsz: Table::default(),
            stco: Table::default(),
            co64: false,
            media_end: None,
            edit: None,
            smpb: None,
        }
    }
}

impl Mp4Track {
    #[must_use]
    pub fn config(&self) -> &[u8] {
        self.config.get(..usize::from(self.config_len)).unwrap_or_default()
    }

    /// Codec frames to drop at the start, codec frames to play, and frames
    /// left over at the end, for a codec of `frame_len` frames per sample
    /// at `rate`. `iTunSMPB` first (it is exact), then the edit list, then
    /// the samples' own playing time (a short last sample).
    #[must_use]
    pub fn trim(&self, frame_len: u32, rate: u32) -> (u32, u64, u32) {
        let raw = u64::from(self.samples) * u64::from(frame_len);
        if let Some((g, valid)) = self.smpb {
            let sum = u64::from(g.delay) + u64::from(g.padding) + valid;
            // HE-AAC states its numbers at the SBR rate, twice the core's.
            let halve = sum > raw && sum.div_ceil(2) <= raw;
            let k = if halve { 2 } else { 1 };
            let (delay, valid) = (u64::from(g.delay) / k, valid / k);
            if valid > 0 && delay + valid <= raw {
                return (delay as u32, valid, (raw - delay - valid).min(u64::from(u32::MAX)) as u32);
            }
        }
        let scale = |t: u64| {
            (u128::from(t) * u128::from(rate) / u128::from(self.timescale.max(1))).min(u128::from(u64::MAX))
                as u64
        };
        let ticks = scale(self.ticks);
        let all = if ticks == 0 { raw } else { ticks.min(raw) };
        let (mut delay, mut play) = (0, all);
        if let Some((start, len)) = self.edit {
            let start = scale(start);
            if start < all && u32::try_from(start).is_ok() {
                delay = start;
                play = all - start;
                let len = scale(len);
                // Edit lengths are in ticks of the movie (often 1 ms):
                // within 2 ms of the samples' own end they say nothing.
                if len > 0 && len + u64::from(rate / 500) < play {
                    play = len;
                }
            }
        }
        (delay as u32, play, (raw - delay - play).min(u64::from(u32::MAX)) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims() {
        let t = Mp4Track { timescale: 44_100, ticks: 10 * 1024, samples: 10, ..Mp4Track::default() };
        assert_eq!(t.trim(1024, 44_100), (0, 10_240, 0));
        // A short last sample, the encoder's delay as an edit.
        let e = Mp4Track { ticks: 10_000, edit: Some((1024, 0)), ..t };
        assert_eq!(e.trim(1024, 44_100), (1024, 8976, 240));
        // An edit length 1 ms short of the samples: the samples' length.
        let r = Mp4Track { edit: Some((1024, 8976 - 44)), ..e };
        assert_eq!(r.trim(1024, 44_100), (1024, 8976, 240));
        let c = Mp4Track { edit: Some((1024, 4410)), ..e };
        assert_eq!(c.trim(1024, 44_100), (1024, 4410, 10_240 - 1024 - 4410));
        // iTunSMPB wins; HE-AAC's is at twice the core rate.
        let g = Gapless { delay: 2112, padding: 128 };
        let s = Mp4Track { smpb: Some((g, 8000)), ..e };
        assert_eq!(s.trim(1024, 44_100), (2112, 8000, 128));
        let h = Mp4Track { smpb: Some((g, 20_480 - 2240)), ..e };
        assert_eq!(h.trim(1024, 22_050), (1056, 9120, 64));
        // Nonsense in the tag: ignored.
        let b = Mp4Track { smpb: Some((g, 1 << 40)), ..e };
        assert_eq!(b.trim(1024, 44_100), (1024, 8976, 240));
        // HE-AAC: ticks at the output rate.
        let he = Mp4Track { timescale: 44_100, ticks: 20_480, samples: 10, ..Mp4Track::default() };
        assert_eq!(he.trim(1024, 22_050), (0, 10_240, 0));
    }
}
