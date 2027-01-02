//! Block headers and the metadata pieces in a block.

use orpheus_audio::{ByteSource, CodecId, MAX_PEEK, OpenError, SampleKind, StreamInfo, Unsupported, View};

use crate::words::flag;

/// Bytes of a block header.
pub(crate) const HEADER: usize = 32;

/// Metadata ids (without the size bits).
pub(crate) mod id {
    pub const TERMS: u8 = 2;
    pub const WEIGHTS: u8 = 3;
    pub const HISTORY: u8 = 4;
    pub const ENTROPY: u8 = 5;
    pub const PROFILE: u8 = 6;
    pub const FLOAT: u8 = 8;
    pub const INT32: u8 = 9;
    pub const BITS: u8 = 0xA;
    pub const CHANNELS: u8 = 0xD;
    pub const RATE: u8 = 0x27;
}

/// Flag bits all blocks of a playable stream share: sample size, mono,
/// hybrid, float, first/last of a channel group, rate, DSD.
pub(crate) const LIKE: u32 = flag::BYTES_STORED
    | flag::MONO
    | flag::HYBRID
    | flag::FLOAT
    | flag::INITIAL
    | flag::FINAL
    | 0xF << 23
    | flag::DSD;

static RATES: [u32; 15] =
    [6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 192_000];

/// A block header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Block {
    /// Bytes after the header.
    pub bytes: u32,
    pub version: u16,
    /// Frames of the whole stream, if known (meaningful in the first block).
    pub total: Option<u64>,
    /// First frame.
    pub first: u64,
    pub samples: u32,
    pub flags: u32,
    pub crc: u32,
}

impl Block {
    /// The header at the start of `v`, if it is one (the library's checks).
    pub fn parse(v: &View<'_>) -> Option<Self> {
        if v.byte(0) != b'w' {
            return None;
        }
        let h: [u8; HEADER] = v.array(0)?;
        let w = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let (size, version) = (w(4), u16::from_le_bytes([h[8], h[9]]));
        let total = w(12);
        let b = Self {
            bytes: size.checked_sub(HEADER as u32 - 8)?,
            version,
            total: (total != u32::MAX)
                .then(|| (u64::from(total) + (u64::from(h[11]) << 32)).saturating_sub(u64::from(h[11]))),
            first: u64::from(w(16)) + (u64::from(h[10]) << 32),
            samples: w(20),
            flags: w(24),
            crc: w(28),
        };
        (h[..4] == *b"wvpk"
            && size & 1 == 0
            && size < 1 << 20
            && (0x402..=0x410).contains(&version)
            && b.samples < 0x3_0000
            && b.flags & flag::MONO_DATA != flag::MONO_DATA)
            .then_some(b)
    }
}

/// The header of a metadata piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Meta {
    pub id: u8,
    /// Bytes of this header (2 or 4).
    pub head: u32,
    /// Bytes after it, padding included.
    pub size: u32,
    /// 1 if the last byte is padding.
    pub odd: u32,
}

impl Meta {
    pub fn parse(v: &View<'_>) -> Option<Self> {
        let [b, n] = v.array(0)?;
        let mut size = u32::from(n) * 2;
        let mut head = 2;
        if b & 0x80 != 0 {
            size += u32::from(v.u16_le(2)?) << 9;
            head = 4;
        }
        Some(Self { id: b & 0x3F, head, size, odd: u32::from(b & 0x40 != 0 && size > 0) })
    }
}

/// The first block with samples: its offset, header and what it says about
/// the stream.
pub(crate) fn parse(src: &dyn ByteSource) -> Result<(Block, StreamInfo), OpenError> {
    let v = View::of(src);
    let more = |n: usize, or: Unsupported| -> OpenError {
        if src.at_end() || n > MAX_PEEK { or.into() } else { OpenError::NeedData(n) }
    };
    if v.len() < HEADER {
        return Err(more(HEADER, Unsupported::BadHeader));
    }
    let first = match Block::parse(&v) {
        Some(b) => b,
        None if v.starts_with_at(0, b"wvpk") => return Err(Unsupported::BadHeader.into()),
        None => return Err(Unsupported::NotThisFormat.into()),
    };
    // Blocks without samples may precede the audio (a long RIFF header).
    let (mut at, mut b) = (0usize, first);
    while b.samples == 0 {
        at += HEADER + b.bytes as usize;
        let Some(h) = v.range(at, HEADER) else { return Err(more(at + HEADER, Unsupported::BadHeader)) };
        b = Block::parse(&h).ok_or(Unsupported::BadHeader)?;
    }
    if b.flags & flag::DSD != 0 {
        return Err(Unsupported::Encoding.into());
    }
    let whole = b.flags & (flag::INITIAL | flag::FINAL) == flag::INITIAL | flag::FINAL;
    let code = (b.flags >> 23 & 0xF) as usize;
    // The channel count of a multichannel file and an unusual rate are in
    // the first block's metadata.
    let mut channels = if b.flags & flag::MONO != 0 { 1 } else { 2 };
    let mut rate = RATES.get(code).copied().unwrap_or(44_100);
    if !whole || code == 15 {
        let end = at + HEADER + b.bytes as usize;
        let mut p = at + HEADER;
        while p + 2 <= end {
            let Some(m) = Meta::parse(&v.skip(p)) else {
                return Err(more(p + 4, Unsupported::BadHeader));
            };
            let d = p + m.head as usize;
            let next = d + m.size as usize;
            if m.id == id::BITS {
                break;
            }
            if matches!(m.id, id::CHANNELS | id::RATE) {
                let Some(x) = v.range(d, (m.size - m.odd) as usize) else {
                    return Err(more(next, Unsupported::BadHeader));
                };
                if m.id == id::RATE && x.len() >= 3 {
                    rate = u32::from_le_bytes([x.byte(0), x.byte(1), x.byte(2), x.byte(3) & 0x7F]);
                } else if m.id == id::CHANNELS && !whole {
                    channels = match x.len() {
                        6 | 7 if x.byte(2) & 0xF != 0 => u8::MAX,
                        6 | 7 => x.byte(0).saturating_add(1),
                        _ => x.byte(0),
                    };
                }
            }
            p = next;
        }
    }
    if !whole {
        return Err(Unsupported::Channels(channels.max(3)).into());
    }
    if rate == 0 {
        return Err(Unsupported::Rate(rate).into());
    }
    let bits = ((b.flags & flag::BYTES_STORED) as u8 + 1) * 8;
    let info = StreamInfo {
        rate,
        channels,
        bits,
        sample: if bits > 16 { SampleKind::I32 } else { SampleKind::I16 },
        frames: first.total.or(b.total),
        delay: 0,
        padding: 0,
        bitrate: 0,
        codec: CodecId::WavPack,
    };
    Ok((b, info))
}
