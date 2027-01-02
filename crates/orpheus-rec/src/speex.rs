//! Speex in Ogg for long voice recordings (AU-13c, 04 §5.2): 16 kHz mono,
//! 12.8, 20.6 or 27.8 kbit/s — an hour of talk is 6–13 MB. The encoder is
//! this project's own (`orpheus_codec_speex::enc`); this module puts its
//! packets into Ogg pages (RFC 3533 and the Speex manual's mapping: header
//! packet, comment packet, then audio with granule positions in samples).
//!
//! A page is handed out when it is full ([`PAGE_PACKETS`] frames, half a
//! second) and the next frame comes, so the last one, which carries the
//! end-of-stream flag, is always still here at the end. A file cut by a
//! power loss ends after its last whole page and plays.
//!
//! Everything large (the encoder's state, the page) lives in the block
//! buffer the caller gives.

use orpheus_codec_speex::enc::{self, FRAME, LOOKAHEAD, MAX_PACKET, Rate, State};
use orpheus_ogg::crc_update;

use crate::encoder::RATE_VOICE;

const _: () = assert!(RATE_VOICE == 16_000 && FRAME == 320);

/// Frames per page.
pub const PAGE_PACKETS: usize = 25;
/// Largest page.
pub const MAX_PAGE: usize = PAGE_HEADER + PAGE_PACKETS + PAGE_PACKETS * MAX_PACKET;
const PAGE_HEADER: usize = 27;
/// Vendor string and no comments.
const COMMENT: [u8; 15] = *b"\x07\0\0\0orpheus\0\0\0\0";
/// Both header pages.
pub const HEADER_LEN: usize = 2 * (PAGE_HEADER + 1) + 80 + COMMENT.len();
/// Block buffer (samples): one frame, the state (and its alignment), the
/// packets of a page.
pub const BUF_SAMPLES: usize = FRAME + 2 + size_of::<State>() / 2 + PAGE_PACKETS * MAX_PACKET / 2;
/// The stream's serial number: one stream per file.
const SERIAL: u32 = 0x4F52_5043;

const BOS: u8 = 2;
const EOS: u8 = 4;

/// The rate for Settings › Recording › Quality.
#[must_use]
pub const fn rate(level: u8) -> Rate {
    match level {
        0 => Rate::Low,
        1 => Rate::Mid,
        _ => Rate::High,
    }
}

/// Bytes per second of the file.
#[must_use]
pub const fn bytes_per_second(level: u8) -> u32 {
    // 50 packets with their lacing values, two page headers.
    (50 * (rate(level).packet() + 1) + 50 / PAGE_PACKETS * PAGE_HEADER) as u32
}

/// What the stream needs besides the block buffer.
#[derive(Clone, Copy, Debug)]
pub struct SpeexEncoder {
    rate: Rate,
    /// Packets encoded, those of them in the page being filled, and the
    /// next page's number.
    packets: u64,
    in_page: usize,
    page: u32,
}

/// One page into `out`: `body` cut into packets of `packet` bytes.
fn write_page(out: &mut [u8], flags: u8, granule: u64, page: u32, packet: usize, body: &[u8]) -> usize {
    let n = body.len() / packet.max(1);
    let len = PAGE_HEADER + n + body.len();
    let Some(out) = out.get_mut(..len) else { return 0 };
    out[..4].copy_from_slice(b"OggS");
    out[4] = 0;
    out[5] = flags;
    out[6..14].copy_from_slice(&granule.to_le_bytes());
    out[14..18].copy_from_slice(&SERIAL.to_le_bytes());
    out[18..22].copy_from_slice(&page.to_le_bytes());
    out[22..26].fill(0);
    out[26] = n as u8;
    out[PAGE_HEADER..PAGE_HEADER + n].fill(packet as u8);
    out[PAGE_HEADER + n..].copy_from_slice(body);
    let crc = crc_update(0, out);
    out[22..26].copy_from_slice(&crc.to_le_bytes());
    len
}

/// The block buffer's parts: a frame of samples, the state, the packets.
fn parts(buf: &mut [i16]) -> Option<(&mut [i16], &mut State, &mut [u8])> {
    let (frame, rest) = buf.split_at_mut_checked(FRAME)?;
    let (rest, page) = rest.split_at_mut_checked(2 + size_of::<State>() / 2)?;
    let (_, state, _) = bytemuck::pod_align_to_mut::<i16, State>(rest);
    Some((frame, state.first_mut()?, bytemuck::cast_slice_mut(page)))
}

impl SpeexEncoder {
    #[must_use]
    pub fn new(level: u8, buf: &mut [i16]) -> Self {
        if let Some((_, st, _)) = parts(buf) {
            st.init();
        }
        SpeexEncoder { rate: rate(level), packets: 0, in_page: 0, page: 2 }
    }

    /// The two header pages: the same throughout.
    pub fn header(&self, out: &mut [u8]) -> usize {
        let a = write_page(out, BOS, 0, 0, 80, &enc::header(self.rate));
        a + out.get_mut(a..).map_or(0, |o| write_page(o, 0, 0, 1, COMMENT.len(), &COMMENT))
    }

    /// Granule position after `packets` packets: samples less the delay.
    fn granule(&self) -> u64 {
        (self.packets * FRAME as u64).saturating_sub(u64::from(LOOKAHEAD))
    }

    fn put_page(&mut self, out: &mut [u8], flags: u8, granule: u64, packets: &[u8]) -> usize {
        let body = packets.get(..self.in_page * self.rate.packet()).unwrap_or(&[]);
        let n = write_page(out, flags, granule, self.page, self.rate.packet(), body);
        self.page += 1;
        self.in_page = 0;
        n
    }

    /// Encode the frame of `fill` samples in `buf`; a page that was full is
    /// written to `out` first.
    pub fn encode(&mut self, buf: &mut [i16], fill: usize, out: &mut [u8]) -> usize {
        let Some((frame, st, packets)) = parts(buf) else { return 0 };
        let mut n = 0;
        if self.in_page == PAGE_PACKETS {
            n = self.put_page(out, 0, self.granule(), packets);
        }
        let at = self.in_page * self.rate.packet();
        let pcm = frame.get(..fill).unwrap_or(&[]);
        st.encode(self.rate, pcm, packets.get_mut(at..).unwrap_or(&mut []));
        self.in_page += 1;
        self.packets += 1;
        n
    }

    /// The last page, for a recording of `frames` samples: whatever the
    /// encoder's delay still holds back is pushed out with silence, and the
    /// granule position says where the sound ends. Up to two pages.
    pub fn finish(&mut self, buf: &mut [i16], frames: u64, out: &mut [u8]) -> usize {
        let mut n = 0;
        while self.packets == 0 || self.granule() < frames {
            n += self.encode(buf, 0, out.get_mut(n..).unwrap_or(&mut []));
        }
        let Some((_, _, packets)) = parts(buf) else { return n };
        n + self.put_page(out.get_mut(n..).unwrap_or(&mut []), EOS, frames, packets)
    }

    /// The most [`Self::finish`] writes.
    #[must_use]
    pub fn max_finish(&self) -> usize {
        MAX_PAGE + PAGE_HEADER + 2 * (1 + MAX_PACKET)
    }
}
