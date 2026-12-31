//! The file header: descriptor and stream parameters.

use orpheus_audio::{ByteSource, CodecId, OpenError, SampleKind, StreamInfo, Unsupported, View};

/// What the header says.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Head {
    pub info: StreamInfo,
    /// Taps of the long filter (0: none).
    pub taps: usize,
    /// Sample frames in each APE frame but the last, and in the last.
    pub frame_len: u32,
    pub last_len: u32,
    pub frames: u32,
    /// Offsets from the header's start: seek table, audio, its end.
    pub table: u32,
    pub table_len: u32,
    pub audio: u64,
    pub end: u64,
    /// The file may have been written by a version that adds predictions up
    /// differently (`predict::Sums`).
    pub sums_open: bool,
}

impl Head {
    /// Sample frames before APE frame `k`.
    pub fn start_of(&self, k: u32) -> u64 {
        u64::from(k) * u64::from(self.frame_len)
    }

    pub fn len_of(&self, k: u32) -> u32 {
        if k + 1 < self.frames { self.frame_len } else { self.last_len }
    }
}

/// Bytes of the descriptor and header read.
const DESCRIPTOR: usize = 52;
const PARAMETERS: usize = 24;
/// The compression level that needs more memory and time than there is.
const EXTRA_HIGH: u16 = 4000;

pub(crate) fn parse(src: &dyn ByteSource) -> Result<Head, OpenError> {
    let v = View::of(src);
    let more = |n: usize| -> OpenError {
        if src.at_end() { Unsupported::BadHeader.into() } else { OpenError::NeedData(n) }
    };
    let bad = || OpenError::from(Unsupported::BadHeader);
    let Some(version) = v.u16_le(4) else { return Err(more(DESCRIPTOR + PARAMETERS)) };
    if !v.starts_with_at(0, b"MAC ") {
        return Err(Unsupported::NotThisFormat.into());
    }
    if version < 3980 {
        // The old header; its level is told all the same.
        return Err(match v.u16_le(6) {
            Some(l @ EXTRA_HIGH..) => Unsupported::Compression(l).into(),
            _ => Unsupported::Encoding.into(),
        });
    }
    if v.len() < DESCRIPTOR {
        return Err(more(DESCRIPTOR + PARAMETERS));
    }
    let d = |i: usize| v.u32_le(8 + 4 * i).unwrap_or(0);
    let (own, params, table_len, wav, low, high) = (d(0), d(1), d(2), d(3), d(4), d(5));
    if !(DESCRIPTOR as u32..=4096).contains(&own) || !(PARAMETERS as u32..=4096).contains(&params) {
        return Err(bad());
    }
    let Some(h) = v.range(own as usize, PARAMETERS) else {
        return Err(more(own as usize + PARAMETERS));
    };
    let half = |i: usize| h.u16_le(i).unwrap_or(0);
    let word = |i: usize| h.u32_le(i).unwrap_or(0);
    let (level, flags) = (half(0), half(2));
    let (frame_len, last_len, frames) = (word(4), word(8), word(12));
    let (bits, channels, rate) = (half(16), half(18), word(20));
    let taps = match level {
        1000 => 0,
        2000 => 16,
        3000 => 64,
        EXTRA_HIGH.. => return Err(Unsupported::Compression(level).into()),
        _ => return Err(bad()),
    };
    // 3.98's entropy coder is another one.
    if version < 3990 || flags & 1 << 12 != 0 {
        return Err(Unsupported::Encoding.into());
    }
    if !(1..=2).contains(&channels) {
        return Err(Unsupported::Channels(u8::try_from(channels).unwrap_or(u8::MAX)).into());
    }
    if !matches!(bits, 8 | 16 | 24) {
        return Err(Unsupported::BitDepth(bits.min(255) as u8).into());
    }
    if rate == 0 {
        return Err(Unsupported::Rate(rate).into());
    }
    if !(1..=1_000_000).contains(&frame_len) || last_len > frame_len || last_len == 0 && frames > 0 {
        return Err(bad());
    }
    let table = own + params;
    let audio = u64::from(table) + u64::from(table_len) + u64::from(wav);
    let mut head = Head {
        info: StreamInfo {
            rate,
            channels: channels as u8,
            bits: bits as u8,
            sample: if bits > 16 { SampleKind::I32 } else { SampleKind::I16 },
            frames: None,
            delay: 0,
            padding: 0,
            bitrate: 0,
            codec: CodecId::Ape,
        },
        taps,
        frame_len,
        last_len,
        frames,
        table,
        table_len,
        audio,
        // (A damaged size may be any: `end` lies anywhere then, and the frames
        // are lost, not more.)
        end: audio.wrapping_add(u64::from(high) << 32 | u64::from(low)),
        // Versions from 13.17 on leave their number here.
        sums_open: bits == 24 && v.u16_le(6) == Some(0),
    };
    head.info.frames = Some(if frames == 0 { 0 } else { head.start_of(frames - 1) + u64::from(last_len) });
    Ok(head)
}
