//! Playing time from the first bytes of a stream, where the format puts it
//! there: FLAC `STREAMINFO`, the MPEG Xing/Info/VBRI header (or the
//! bitrate of a constant-rate stream), WAV `fmt `/`data`, AIFF `COMM`, the
//! first WavPack block header, the Monkey's Audio header; for raw AAC (which
//! says nowhere) an estimate from its first frames' size. (Ogg files say it
//! at their end: [`crate::window`].)

#[cfg(feature = "mp4")]
use orpheus_audio::probe::AdtsHeader;
use orpheus_audio::probe::{MpegHeader, Sync, find_mpeg_sync};
use orpheus_audio::{Format, View, next_chunk};

fn be32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn le32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

pub(crate) fn ms(frames: u64, rate: u32) -> Option<u32> {
    (rate != 0).then(|| (frames.saturating_mul(1000) / u64::from(rate)).min(u64::from(u32::MAX)) as u32)
}

/// Milliseconds of audio, from `head` (the bytes at file offset `head_at`,
/// just after any leading ID3v2 tags) and the file length; `None` when
/// they do not tell.
#[must_use]
pub fn duration_ms(format: Format, head: &[u8], head_at: u64, file_len: u64) -> Option<u32> {
    match format {
        Format::Flac => flac(head),
        Format::Mpeg => mpeg(head, file_len.saturating_sub(head_at)),
        Format::Wav => wav(head),
        Format::Aiff => aiff(head),
        // `.aac` files are looked up as MP4 by their extension.
        #[cfg(feature = "mp4")]
        Format::Adts | Format::Mp4 => adts(head, file_len.saturating_sub(head_at)),
        Format::WavPack => wavpack(head),
        Format::Ape => ape(head),
        _ => None,
    }
}

fn flac(h: &[u8]) -> Option<u32> {
    if h.get(..4)? != b"fLaC" || h.get(4)? & 0x7F != 0 {
        return None;
    }
    let si = h.get(8..26)?;
    let rate = (u32::from(si[10]) << 12) | (u32::from(si[11]) << 4) | (u32::from(si[12]) >> 4);
    let total = (u64::from(si[13] & 0x0F) << 32) | u64::from(be32(si, 14)?);
    if total == 0 {
        return None;
    }
    ms(total, rate)
}

fn mpeg(h: &[u8], stream_len: u64) -> Option<u32> {
    let v = View::new(h, &[]);
    let Sync::Found(at) = find_mpeg_sync(&v, true, 3) else { return None };
    let hdr = MpegHeader::parse(h.get(at..at + 4)?.try_into().ok()?)?;
    let side = match (hdr.version, hdr.channels) {
        (1, 1) => 17,
        (1, _) => 32,
        (_, 1) => 9,
        _ => 17,
    };
    // The tag's frames and bytes; 0 (an encoder that wrote to a pipe) says
    // nothing. With a frame CRC, LAME writes it over the side information's
    // end, others behind that.
    let x = at + 4 + side;
    let mut count = (None, None);
    if let Some(x) = [x, x + 2].into_iter().find(|&x| matches!(h.get(x..x + 4), Some(b"Xing" | b"Info"))) {
        let flags = be32(h, x + 4)?;
        if flags & 1 != 0 {
            count = (be32(h, x + 8), be32(h, x + 12).filter(|_| flags & 2 != 0));
        }
    } else if h.get(at + 36..at + 40) == Some(b"VBRI") {
        count = (be32(h, at + 50), be32(h, at + 46));
    }
    if let Some(frames) = count.0.filter(|&n| n != 0) {
        let samples = u64::from(frames) * u64::from(hdr.samples);
        // Joined files, as the decoder has it: much longer than the first
        // one's tag says.
        let rest = stream_len.saturating_sub(at as u64);
        let samples = match count.1.map(u64::from) {
            Some(b) if b != 0 && rest > b + (16 << 10) && rest / 2 >= b => samples.saturating_mul(rest) / b,
            _ => samples,
        };
        return ms(samples, hdr.rate);
    }
    if hdr.bitrate == 0 {
        return None;
    }
    // Constant bitrate: bytes × 8 / kbit/s = ms (trailing tags included;
    // at most 128 + a few hundred bytes).
    let bytes = stream_len.saturating_sub(at as u64);
    Some((bytes.saturating_mul(8) / u64::from(hdr.bitrate)).min(u64::from(u32::MAX)) as u32)
}

#[cfg(feature = "mp4")]
fn adts(h: &[u8], stream_len: u64) -> Option<u32> {
    let v = View::new(h, &[]);
    let first = AdtsHeader::parse(v.array(0)?)?;
    let (mut at, mut blocks) = (0usize, 0u64);
    while let Some(f) = v.array(at).and_then(AdtsHeader::parse).filter(|f| first.compatible(f)) {
        at += f.len as usize;
        blocks += u64::from(f.blocks);
    }
    // One frame proves nothing.
    if blocks < 2 {
        return None;
    }
    ms(stream_len.saturating_mul(1024 * blocks) / at as u64, first.rate())
}

fn wav(h: &[u8]) -> Option<u32> {
    if h.get(..4)? != b"RIFF" || h.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut off = 12;
    let mut byte_rate = None;
    while off + 8 <= h.len() {
        let id = &h[off..off + 4];
        let size = le32(h, off + 4)?;
        if id == b"fmt " {
            byte_rate = le32(h, off + 16);
        } else if id == b"data" {
            let br = byte_rate?;
            return (br != 0)
                .then(|| (u64::from(size) * 1000 / u64::from(br)).min(u64::from(u32::MAX)) as u32);
        }
        off = next_chunk(off + 8, size);
    }
    None
}

/// 80-bit IEEE extended (big endian) → integer (sample rates).
fn ext80(b: &[u8]) -> Option<u32> {
    let exp = i32::from(u16::from_be_bytes([b[0], b[1]]) & 0x7FFF) - 16383;
    let mant = u64::from_be_bytes(b.get(2..10)?.try_into().ok()?);
    if !(0..32).contains(&exp) {
        return None;
    }
    Some((mant >> (63 - exp)) as u32)
}

fn aiff(h: &[u8]) -> Option<u32> {
    if h.get(..4)? != b"FORM" || !matches!(h.get(8..12)?, b"AIFF" | b"AIFC") {
        return None;
    }
    let mut off = 12;
    while off + 8 <= h.len() {
        let id = &h[off..off + 4];
        let size = be32(h, off + 4)?;
        if id == b"COMM" {
            let c = h.get(off + 8..off + 8 + 18)?;
            let frames = be32(c, 2)?;
            return ms(u64::from(frames), ext80(&c[8..18])?);
        }
        off = next_chunk(off + 8, size);
    }
    None
}

/// Total frames and the rate's code; an unusual rate (code 15) is in the
/// first block's metadata, id 0x27.
fn wavpack(h: &[u8]) -> Option<u32> {
    const RATES: [u32; 15] = [
        6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000,
        192_000,
    ];
    let total = le32(h, 12)?;
    if h.get(..4)? != b"wvpk" || total == u32::MAX {
        return None;
    }
    let high = u64::from(*h.get(11)?);
    let frames = (u64::from(total) + (high << 32)).saturating_sub(high);
    let code = (le32(h, 24)? >> 23 & 15) as usize;
    if let Some(&rate) = RATES.get(code) {
        return ms(frames, rate);
    }
    let mut o = 32;
    while let Some(&[id, n]) = h.get(o..o + 2).and_then(|b| b.first_chunk()) {
        let (mut head, mut size) = (2, usize::from(n) * 2);
        if id & 0x80 != 0 {
            size += usize::from(*h.get(o + 2)?) << 9 | usize::from(*h.get(o + 3)?) << 17;
            head = 4;
        }
        if id & 0x3F == 0x27 {
            return ms(frames, le32(h, o + head)? & if id & 0x40 != 0 { 0xFF_FFFF } else { 0x7FFF_FFFF });
        }
        o += head + size;
    }
    None
}

/// Files of version 3.98 and later (earlier ones do not play).
fn ape(h: &[u8]) -> Option<u32> {
    if h.get(..4)? != b"MAC " || u16::from_le_bytes([*h.get(4)?, *h.get(5)?]) < 3980 {
        return None;
    }
    let p = h.get(le32(h, 8)? as usize..)?;
    let (per_frame, last, frames) = (le32(p, 4)?, le32(p, 8)?, le32(p, 12)?);
    ms(u64::from(frames.checked_sub(1)?) * u64::from(per_frame) + u64::from(last), le32(p, 20)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn flac_streaminfo() {
        let mut h = Vec::from(*b"fLaC");
        h.extend_from_slice(&[0x80, 0, 0, 34]);
        let mut si = [0u8; 34];
        // 44100 Hz, 2 ch, 16 bit, 441000 samples = 10 s.
        let rate = 44100u32;
        si[10] = (rate >> 12) as u8;
        si[11] = (rate >> 4) as u8;
        si[12] = ((rate & 0xF) << 4) as u8 | (1 << 1);
        si[13] = 0xF0;
        si[14..18].copy_from_slice(&441_000u32.to_be_bytes());
        h.extend_from_slice(&si);
        assert_eq!(duration_ms(Format::Flac, &h, 0, 1 << 20), Some(10_000));
    }

    #[test]
    fn mpeg_cbr_and_xing() {
        // MPEG-1 layer III 128 kbit/s 44.1 kHz stereo: 417-byte frames.
        let hdr = [0xFF, 0xFB, 0x90, 0x00];
        let mut s = Vec::new();
        for _ in 0..4 {
            s.extend_from_slice(&hdr);
            s.resize(s.len() + 413, 0);
        }
        // 1,600,000 bytes at 128 kbit/s = 100 s.
        assert_eq!(duration_ms(Format::Mpeg, &s, 0, 1_600_000), Some(100_000));
        let mut x = s.clone();
        x[4 + 32..4 + 36].copy_from_slice(b"Xing");
        x[4 + 36..4 + 40].copy_from_slice(&1u32.to_be_bytes());
        x[4 + 40..4 + 44].copy_from_slice(&3828u32.to_be_bytes());
        // 3828 frames × 1152 / 44100 = 99.99 s.
        assert_eq!(duration_ms(Format::Mpeg, &x, 0, 1_600_000), Some(99_996));
    }

    /// VER-2, 2026-12-26: the library showed 0:00 for a file whose Info tag
    /// counts 0 frames (the player played it), took a file with checksums
    /// for one of constant rate, and joined files for the first of them.
    #[test]
    fn regress_mpeg_lengths_the_decoder_knew_better() {
        let frame = |at: usize, name: &[u8], count: [u32; 2]| {
            let mut f = std::vec![0u8; 417 * 4];
            f.chunks_mut(417).for_each(|f| f[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]));
            f[at..at + 4].copy_from_slice(name);
            f[at + 7] = 3;
            f[at + 8..at + 12].copy_from_slice(&count[0].to_be_bytes());
            f[at + 12..at + 16].copy_from_slice(&count[1].to_be_bytes());
            f
        };
        let len = |f: &[u8], n: u64| duration_ms(Format::Mpeg, f, 0, n);
        // By its bitrate.
        assert_eq!(len(&frame(36, b"Info", [0, 0]), 1_600_000), Some(100_000));
        for at in [36, 38] {
            let f = frame(at, b"Xing", [3828, 800_000]);
            assert_eq!(len(&f, 800_000), Some(99_996), "{at}");
            // A tag with a cover behind it is not sound ...
            assert_eq!(len(&f, 1_500_000), Some(99_996), "{at}");
            // ... three files are.
            assert_eq!(len(&f, 2_400_000), Some(299_990), "{at}");
        }
        let mut v = frame(36, b"VBRI", [0, 0]);
        v[46..50].copy_from_slice(&800_000u32.to_be_bytes());
        v[50..54].copy_from_slice(&3828u32.to_be_bytes());
        assert_eq!(len(&v, 800_000), Some(99_996));
        assert_eq!(len(&v, 1_600_000), Some(199_993));
        // Cut in the middle of the tag: nothing is made up.
        assert_eq!(len(&frame(36, b"Info", [3828, 9])[..42], 1_600_000), None);
    }

    #[cfg(feature = "mp4")]
    #[test]
    fn adts_estimate() {
        // 44.1 kHz stereo, frames of 400 and 336 bytes: 368 on average.
        let mut s = Vec::new();
        for n in [400usize, 336, 400, 336] {
            let l = n as u32;
            s.extend([0xFF, 0xF1, 0x50, 0x80 | (l >> 11) as u8, (l >> 3) as u8, (l << 5) as u8 | 0x1F, 0xFC]);
            s.resize(s.len() + n - 7, 0);
        }
        // 4307 frames × 1024 / 44100 = 100 s.
        let d = duration_ms(Format::Mp4, &s, 0, 368 * 4307).unwrap();
        assert!((99_900..100_100).contains(&d), "{d}");
        assert_eq!(duration_ms(Format::Adts, &s[..300], 0, 1 << 20), None);
        assert_eq!(duration_ms(Format::Mp4, b"\0\0\0\x18ftypM4A ", 0, 1 << 20), None);
    }

    #[test]
    fn wav_and_aiff() {
        let mut w = Vec::from(*b"RIFF\0\0\0\0WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&[1, 0, 2, 0]);
        w.extend_from_slice(&44100u32.to_le_bytes());
        w.extend_from_slice(&176_400u32.to_le_bytes());
        w.extend_from_slice(&[4, 0, 16, 0]);
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(176_400u32 * 3).to_le_bytes());
        assert_eq!(duration_ms(Format::Wav, &w, 0, 1 << 22), Some(3000));
        let mut a = Vec::from(*b"FORM\0\0\0\0AIFFCOMM");
        a.extend_from_slice(&18u32.to_be_bytes());
        a.extend_from_slice(&[0, 2]);
        a.extend_from_slice(&88_200u32.to_be_bytes());
        a.extend_from_slice(&[0, 16]);
        // 44100 as 80-bit extended.
        a.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        assert_eq!(duration_ms(Format::Aiff, &a, 0, 1 << 22), Some(2000));
    }

    /// VER-2, 2026-12-26: a chunk that says it has 4,294,967,288 bytes led
    /// back to itself where addresses have 32 bits: the library's scan never
    /// got past such a WAV or AIFF file (`orpheus_audio::next_chunk`).
    #[test]
    fn regress_a_chunk_of_4_gib_was_walked_in_circles() {
        for size in [0xFFFF_FFF8u32, 0xFFFF_FFF7, 0xFFFF_FFEC, u32::MAX] {
            let mut w = Vec::from(*b"RIFF\0\0\0\0WAVELIST");
            w.extend_from_slice(&size.to_le_bytes());
            w.extend_from_slice(b"fmt \x10\0\0\0");
            w.resize(200, 0);
            assert_eq!(duration_ms(Format::Wav, &w, 0, 1 << 22), None);
            let mut a = Vec::from(*b"FORM\0\0\0\0AIFFANNO");
            a.extend_from_slice(&size.to_be_bytes());
            a.resize(200, 0);
            assert_eq!(duration_ms(Format::Aiff, &a, 0, 1 << 22), None);
            // What the walk goes on at, on a machine of any size.
            assert_eq!(next_chunk(20, size), 0xFFFF_FF00);
        }
    }

    #[test]
    fn wavpack_and_ape() {
        let wv = include_bytes!("../../codecs/wavpack/tests/data/sine_44100_2.wv");
        assert_eq!(duration_ms(Format::WavPack, wv, 0, 1 << 20), Some(300));
        assert_eq!(duration_ms(Format::WavPack, &wv[..20], 0, 1 << 20), None);
        // The rate in a metadata piece of its own.
        let mut odd = Vec::from(&wv[..32]);
        odd[26] |= 0x80;
        odd[27] |= 0x07;
        assert_eq!(duration_ms(Format::WavPack, &odd, 0, 1 << 20), None);
        odd.extend_from_slice(&[0x21, 1, 0, 0, 0x67, 2, 0x58, 0xAC, 0, 0]);
        assert_eq!(duration_ms(Format::WavPack, &odd, 0, 1 << 20), Some(299));
        let ape = include_bytes!("../../codecs/ape/tests/data/fast_8000_1.ape");
        assert_eq!(duration_ms(Format::Ape, ape, 0, 1 << 20), Some(9500));
        assert_eq!(duration_ms(Format::Ape, &ape[..70], 0, 1 << 20), None);
    }

    /// Every beginning of every header, and every byte of it at the values
    /// that hurt: no more than an answer.
    #[test]
    fn cut_and_damaged_headers() {
        let riff = |kind: &[u8; 4]| {
            let mut w = Vec::from(*b"RIFF\0\0\0\0WAVELIST\x03\0\0\0abc\0fmt \x10\0\0\0");
            w[8..12].copy_from_slice(kind);
            w.extend_from_slice(&[1, 0, 2, 0, 0x44, 0xAC, 0, 0, 0x10, 0xB1, 2, 0, 4, 0, 16, 0]);
            w.extend_from_slice(b"data\x40\xC4\x0A\0");
            w
        };
        let mut a =
            Vec::from(*b"FORM\0\0\0\0AIFCANNO\0\0\0\x03abc\0COMM\0\0\0\x12\0\x02\0\x01\x58\x88\0\x10");
        a.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        let wv = include_bytes!("../../codecs/wavpack/tests/data/sine_44100_2.wv");
        let ape = include_bytes!("../../codecs/ape/tests/data/fast_8000_1.ape");
        let flac = include_bytes!("../../codecs/flac/tests/data/sine_44100_2.flac");
        for (format, h, ms) in [
            (Format::Wav, &riff(b"WAVE")[..], Some(4000)),
            (Format::Aiff, &a, Some(2000)),
            (Format::WavPack, &wv[..200], Some(300)),
            (Format::Ape, &ape[..200], Some(9500)),
            (Format::Flac, &flac[..60], Some(150)),
        ] {
            assert_eq!(duration_ms(format, h, 0, 1 << 20), ms, "{format:?}");
            for n in 0..h.len() {
                let got = duration_ms(format, &h[..n], 0, 1 << 20);
                assert!(got.is_none() || got == ms, "{format:?} {n}: {got:?}");
                for v in [0, 1, 0x7F, 0x80, 0xFF] {
                    let mut d = Vec::from(h);
                    d[n] = v;
                    let _ = duration_ms(format, &d, 0, 1 << 20);
                }
            }
        }
        // Another file under the name; a rate of 0 or beyond all rates.
        assert_eq!(duration_ms(Format::Wav, &riff(b"AVI "), 0, 1 << 20), None);
        let mut w = riff(b"WAVE");
        w[40..44].fill(0);
        assert_eq!(duration_ms(Format::Wav, &w, 0, 1 << 20), None);
        for exp in [[0, 0], [0x40, 0x1F], [0x7F, 0xFF]] {
            let k = a.len() - 10;
            a[k..k + 2].copy_from_slice(&exp);
            assert_eq!(duration_ms(Format::Aiff, &a, 0, 1 << 20), None);
        }
        assert_eq!(duration_ms(Format::Ogg(orpheus_audio::OggCodec::Vorbis), b"OggS", 0, 1 << 20), None);
    }

    /// The tag stands behind the side information, whose length goes by
    /// version and channels.
    #[test]
    fn mpeg_tag_positions() {
        // (header, bytes of a frame, side information, samples, rate)
        for (hdr, size, side, samples, rate) in [
            ([0xFFu8, 0xFB, 0x90, 0x00], 417, 32, 1152u32, 44_100u32),
            ([0xFF, 0xFB, 0x90, 0xC0], 417, 17, 1152, 44_100),
            ([0xFF, 0xF3, 0x90, 0x00], 261, 17, 576, 22_050),
            ([0xFF, 0xF3, 0x90, 0xC0], 261, 9, 576, 22_050),
        ] {
            let mut s = Vec::new();
            for _ in 0..4 {
                s.extend_from_slice(&hdr);
                s.resize(s.len() + size - 4, 0);
            }
            let ms = (1000u64 * u64::from(samples) * 1000 / u64::from(rate)) as u32;
            let mut x = s.clone();
            x[4 + side..8 + side].copy_from_slice(b"Info");
            x[8 + side..12 + side].copy_from_slice(&1u32.to_be_bytes());
            x[12 + side..16 + side].copy_from_slice(&1000u32.to_be_bytes());
            assert_eq!(duration_ms(Format::Mpeg, &x, 0, 100_000), Some(ms), "{hdr:x?}");
            // A tag that counts nothing leaves the bitrate.
            x[11 + side] = 0;
            assert_eq!(
                duration_ms(Format::Mpeg, &x, 0, 100_000),
                duration_ms(Format::Mpeg, &s, 0, 100_000),
                "{hdr:x?}"
            );
        }
    }

    #[test]
    fn unknown_totals() {
        let mut f = Vec::from(&include_bytes!("../../codecs/flac/tests/data/sine_44100_2.flac")[..60]);
        f[21] &= 0xF0;
        f[22..26].fill(0);
        assert_eq!(duration_ms(Format::Flac, &f, 0, 1 << 20), None);
        let mut w = Vec::from(&include_bytes!("../../codecs/wavpack/tests/data/sine_44100_2.wv")[..60]);
        w[12..16].fill(0xFF);
        assert_eq!(duration_ms(Format::WavPack, &w, 0, 1 << 20), None);
    }
}
