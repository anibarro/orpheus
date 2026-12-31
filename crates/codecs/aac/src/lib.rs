//! AAC-LC in MP4 and ADTS (04 §4.1 priority B, WP AU-10).
//!
//! Written from the behaviour ISO/IEC 14496-3 specifies. The code books and
//! band tables come from the VisualOn AAC encoder (Apache-2.0,
//! `LICENSE-VISUALON`); no other decoder's source was used. ffmpeg serves as
//! a black box to compare with in the tests.
//!
//! * Low complexity profile, frames of 1024 samples, mono and stereo:
//!   all window sequences and shapes, pulses, TNS, noise substitution,
//!   mid/side and intensity stereo.
//! * HE-AAC (v1, v2) plays its LC core: half the rate, no replicated band.
//! * Refused: other object types, 960-sample frames, more than two
//!   channels.
//! * One frame is read at a time and nothing of the decoder's state changes
//!   before it is parsed, so a frame that is not all there is simply parsed
//!   again.
//!
//! Output: `i16`, rounded to nearest.

#![warn(missing_docs)]
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

mod channel;
mod config;
mod math;
mod synth;
#[doc(hidden)]
pub mod tables;

use channel::{Band, FILTER, LINES, MAX_BANDS, MAX_FILTERS, Mask, Windows};
use config::Config;
use orpheus_audio::arena::{self, Arena};
use orpheus_audio::bits::BitReader;
use orpheus_audio::mp4::{Mp4Codec, Mp4Track};
use orpheus_audio::probe::{AdtsHeader, Sync, adts_chain};
use orpheus_audio::{
    ByteSource, CodecId, ContainerInfo, DecodeError, Decoder, OpenError, PcmBlock, Plan, SampleKind,
    SeekSource, SeekStep, Step, StreamInfo, Unsupported, View,
};
use orpheus_mp4::{Go, Track};

/// Samples per frame and channel.
const FRAME: u64 = LINES as u64;
/// Bytes to have before a frame of unknown length is tried.
const TYPICAL: usize = 1536;
/// No frame is longer (13 bits in ADTS; two channels need at most 1536
/// bytes, the rest is fill).
const MAX_BYTES: usize = 8192;
/// Frames decoded before a seek's target, for the overlap.
const PREROLL: u64 = 1;

/// Arena bytes for `channels`.
#[must_use]
pub const fn arena_for(channels: usize) -> usize {
    arena::need::<f32>(channels * LINES)
        + arena::need::<f32>(channels * LINES / 2)
        + arena::need::<f32>(math::QUARTER + 1)
        + arena::need::<f32>(LINES + 128)
        + arena::need::<i32>(LINES)
        + arena::need::<Band>(channels * MAX_BANDS)
        + arena::need::<[u8; FILTER]>(channels * MAX_FILTERS)
        + orpheus_mp4::arena_need()
}

/// Where the frames come from. (No heap to put the larger one on.)
#[allow(clippy::large_enum_variant)]
enum Frames<'a> {
    Mp4(Track<'a>),
    Adts(Adts),
}

struct Adts {
    /// Every header must agree with this one.
    first: AdtsHeader,
    /// Where the first frame is.
    start: u64,
    /// The next frame's number.
    frame: u64,
    /// Raw data blocks left in the current ADTS frame, and where it ends.
    blocks: u8,
    crc: bool,
    end: u64,
    /// The read position is where the last good frame ended: a header there
    /// needs no second one to prove it.
    locked: bool,
    /// Walking to this frame.
    walk: Option<u64>,
}

/// An open AAC stream.
pub struct AacDecoder<'a> {
    cfg: Config,
    info: StreamInfo,
    frames: Frames<'a>,
    /// Spectrum, then samples, of each channel.
    lines: &'a mut [f32],
    tail: &'a mut [f32],
    sine: &'a mut [f32],
    /// Long and short slope.
    kbd: &'a mut [f32],
    /// Working space of the filter bank and output.
    out: &'a mut [i32],
    bands: &'a mut [Band],
    filters: &'a mut [[u8; FILTER]],
    used: usize,
    before: [synth::Before; 2],
    /// First and last (exclusive) sample of the stream to hand out.
    from: u64,
    to: u64,
}

fn stream_info(cfg: &Config) -> StreamInfo {
    StreamInfo {
        rate: cfg.rate,
        channels: cfg.channels,
        bits: 16,
        sample: SampleKind::I16,
        frames: None,
        delay: 0,
        padding: 0,
        bitrate: 0,
        codec: CodecId::Aac,
    }
}

fn mp4_info(t: &Mp4Track) -> Result<(Config, StreamInfo), Unsupported> {
    let cfg = Config::parse(t.config())?;
    let (delay, play, padding) = t.trim(LINES as u32, cfg.rate);
    let info = StreamInfo { frames: Some(play), delay, padding, bitrate: t.bitrate, ..stream_info(&cfg) };
    Ok((cfg, info))
}

/// An ADTS stream's parameters, from the frames at the front of `src`.
fn adts_info(src: &dyn ByteSource) -> Result<(Config, StreamInfo, AdtsHeader), OpenError> {
    let v = View::of(src);
    let h = match v.array::<7>(0) {
        Some(b) => AdtsHeader::parse(b).ok_or(Unsupported::NotThisFormat)?,
        None if src.at_end() => return Err(Unsupported::NotThisFormat.into()),
        None => return Err(OpenError::NeedData(7)),
    };
    if h.object != 2 {
        return Err(Unsupported::Encoding.into());
    }
    let mut channels = h.channels;
    if channels == 0 {
        // The channels are listed in the frame.
        let n = h.len as usize;
        if v.len() < n && !src.at_end() {
            return Err(OpenError::NeedData(n));
        }
        let mut r = BitReader::new(v.skip(usize::from(h.header)).take(n));
        channels = if r.read(3) == 5 { config::program(&mut r).unwrap_or(0) } else { 0 };
    }
    let cfg = Config::new(h.rate(), h.rate_index, channels)?;
    // The bit rate of the frames in view.
    let (mut at, mut n) = (0usize, 0u32);
    while let Some(f) = v.array::<7>(at).and_then(AdtsHeader::parse) {
        at += f.len as usize;
        n += u32::from(f.blocks);
        if at >= v.len() {
            break;
        }
    }
    let bits = at as u64 * 8 * u64::from(cfg.rate) / (FRAME * u64::from(n.max(1)));
    Ok((cfg, StreamInfo { bitrate: bits as u32, ..stream_info(&cfg) }, h))
}

/// How reading a frame ended.
enum Fail {
    /// The data ends inside it.
    Short,
    Damaged,
}

/// Where to go on.
enum Next {
    /// A frame starts at the read position; its length, if known.
    Frame(Option<usize>),
    Step(Step<'static>),
}

impl AacDecoder<'_> {
    /// Parse the frame at the front of `v` and turn it into samples. Its
    /// length.
    fn frame(&mut self, v: View<'_>) -> Result<usize, Fail> {
        let ch = usize::from(self.cfg.channels);
        let mut r = BitReader::new(v);
        let mut windows = [Windows::default(); 2];
        // Noise is the same however a frame is reached.
        let mut seed = (self.number() as u32).wrapping_mul(0x9E37_79B9) ^ 0x5F37_59DF;
        let parsed = self.elements(&mut r, &mut windows, &mut seed);
        if r.overrun() {
            return Err(Fail::Short);
        }
        let done = parsed.ok_or(Fail::Damaged)?;
        if done < ch {
            // One channel in a stereo stream: play it on both sides.
            windows[1] = windows[0];
            self.lines.copy_within(..LINES, LINES);
        }
        let (kbd, kbd_short) = self.kbd.split_at(LINES);
        let tables = synth::Tables { sine: self.sine, kbd, kbd_short };
        for (((x, tail), w), before) in self
            .lines
            .chunks_exact_mut(LINES)
            .zip(self.tail.chunks_exact_mut(LINES / 2))
            .zip(&windows)
            .zip(&mut self.before)
        {
            synth::frame(x, tail, arena::as_f32(self.out), before, w, &tables);
        }
        Ok(r.byte_pos())
    }

    /// The elements of a raw data block; how many channels it had.
    fn elements(&mut self, r: &mut BitReader<'_>, w: &mut [Windows; 2], seed: &mut u32) -> Option<usize> {
        let ch = usize::from(self.cfg.channels);
        let rate = self.cfg.rate_index;
        let mut done = 0;
        loop {
            if r.overrun() {
                return None;
            }
            match r.read(3) {
                // Single channel, low-frequency channel.
                0 | 3 => {
                    r.read(4);
                    if done >= ch {
                        return None;
                    }
                    let x = self.lines.get_mut(done * LINES..)?.get_mut(..LINES)?;
                    let bands = self.bands.get_mut(done * MAX_BANDS..)?.get_mut(..MAX_BANDS)?;
                    let filters = self.filters.get_mut(done * MAX_FILTERS..)?.get_mut(..MAX_FILTERS)?;
                    *w.get_mut(done)? = channel::read(r, None, rate, bands, filters, x, seed)?;
                    channel::shape(filters, x);
                    done += 1;
                }
                1 => {
                    r.read(4);
                    if done > 0 || ch < 2 {
                        return None;
                    }
                    let common = if r.bit() { Some(Windows::parse(r, rate)?) } else { None };
                    let mask = match &common {
                        Some(w) => Mask::parse(r, w)?,
                        None => Mask::None,
                    };
                    let (x0, x1) = self.lines.split_at_mut_checked(LINES)?;
                    let (b0, b1) = self.bands.split_at_mut_checked(MAX_BANDS)?;
                    let (f0, f1) = self.filters.split_at_mut_checked(MAX_FILTERS)?;
                    w[0] = channel::read(r, common, rate, b0, f0, x0, seed)?;
                    w[1] = channel::read(r, common, rate, b1, f1, x1, seed)?;
                    if let Some(w) = common {
                        channel::stereo(&w, &mask, (b0, b1), (x0, x1));
                    }
                    channel::shape(f0, x0);
                    channel::shape(f1, x1);
                    done = 2;
                }
                // Data.
                4 => {
                    r.read(4);
                    let align = r.bit();
                    let mut n = r.read(8);
                    if n == 255 {
                        n += r.read(8);
                    }
                    if align {
                        r.align();
                    }
                    r.skip(8 * n as usize);
                }
                5 => {
                    config::program(r)?;
                }
                // Fill (and SBR data).
                6 => {
                    let mut n = r.read(4);
                    if n == 15 {
                        n = n + r.read(8) - 1;
                    }
                    r.skip(8 * n as usize);
                }
                7 => {
                    r.align();
                    return (done > 0).then_some(done);
                }
                // A coupling channel: not decoded.
                _ => return None,
            }
        }
    }

    /// The number of the next frame.
    fn number(&self) -> u64 {
        match &self.frames {
            Frames::Mp4(t) => u64::from(t.sample()),
            Frames::Adts(a) => a.frame,
        }
    }

    /// Find the next frame.
    fn next(&mut self, src: &mut dyn ByteSource) -> Next {
        match &mut self.frames {
            Frames::Mp4(t) => match t.next(src) {
                Go::Ready(n) => Next::Frame(n.map(|n| n as usize)),
                Go::NeedData(n) => Next::Step(Step::NeedData(n)),
                Go::Goto(p) => Next::Step(Step::Goto(p)),
                Go::End => Next::Step(Step::EndOfStream),
            },
            Frames::Adts(a) => match a.next(src) {
                Ok(n) => Next::Frame(Some(n)),
                Err(s) => Next::Step(s),
            },
        }
    }

    /// Interleave the samples `at..to` of the frame into `out`.
    fn emit(&mut self, at: usize, to: usize) -> usize {
        let ch = usize::from(self.cfg.channels);
        let out = arena::as_i16(self.out);
        for (c, x) in self.lines.chunks_exact(LINES).enumerate() {
            let x = x.get(at..to).unwrap_or_default();
            for (o, &v) in out.iter_mut().skip(c).step_by(ch).zip(x) {
                // Saturating; not-a-number is 0.
                *o = (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i16;
            }
        }
        (to - at) * ch
    }

    /// Forget the previous frame.
    fn reset(&mut self) {
        self.tail.fill(0.0);
        self.before = [synth::Before::default(); 2];
    }
}

impl Adts {
    /// The next raw data block: its greatest length. Junk is skipped.
    fn next(&mut self, src: &mut dyn ByteSource) -> Result<usize, Step<'static>> {
        if self.blocks > 0 {
            return Ok((self.end.saturating_sub(src.position())) as usize);
        }
        let h = self.header(src)?;
        let n = h.len as usize;
        if src.available() < n && !src.at_end() {
            return Err(Step::NeedData(n));
        }
        self.end = src.position() + u64::from(h.len);
        src.consume(usize::from(h.header));
        self.blocks = h.blocks;
        self.crc = h.crc;
        Ok(n - usize::from(h.header))
    }

    /// Go to the next header.
    fn header(&mut self, src: &mut dyn ByteSource) -> Result<AdtsHeader, Step<'static>> {
        loop {
            let v = View::of(src);
            let Some(b) = v.array::<7>(0) else {
                return Err(if src.at_end() { Step::EndOfStream } else { Step::NeedData(7) });
            };
            if let Some(h) = AdtsHeader::parse(b)
                && self.first.compatible(&h)
            {
                if self.locked {
                    return Ok(h);
                }
                match adts_chain(&v, src.at_end(), 2) {
                    Sync::Found(_) => {
                        self.locked = true;
                        return Ok(h);
                    }
                    Sync::NeedData(n) => return Err(Step::NeedData(n)),
                    Sync::None => {}
                }
            }
            self.locked = false;
            // The next byte that can start one.
            let n = (1..v.len()).find(|&i| v.array::<1>(i) == Some([0xFF])).unwrap_or(v.len());
            src.consume(n);
        }
    }

    /// A block of `len` bytes was decoded (`None`: it did not decode).
    fn done(&mut self, src: &mut dyn ByteSource, len: Option<usize>) {
        self.frame += 1;
        self.blocks = self.blocks.saturating_sub(1);
        match len {
            Some(n) if self.blocks > 0 => src.consume(n + if self.crc { 2 } else { 0 }),
            _ => {
                // The rest of the frame counts as played.
                self.frame += u64::from(self.blocks);
                self.blocks = 0;
                self.locked &= len.is_some();
                let left = self.end.saturating_sub(src.position());
                src.consume(src.available().min(left as usize));
            }
        }
    }
}

impl<'a> Decoder<'a> for AacDecoder<'a> {
    const ARENA_MIN: usize = arena_for(1);

    fn inspect(src: &dyn ByteSource, hint: &ContainerInfo) -> Result<Plan, OpenError> {
        let (cfg, info) = match hint.mp4 {
            Some(t) if t.codec == Mp4Codec::Aac => mp4_info(t)?,
            Some(_) => return Err(Unsupported::NotThisFormat.into()),
            None => {
                let (c, i, _) = adts_info(src)?;
                (c, i)
            }
        };
        Ok(Plan { info, arena: arena_for(usize::from(cfg.channels)) })
    }

    fn open(
        src: &mut dyn ByteSource,
        arena: &'a mut [u8],
        hint: &ContainerInfo,
    ) -> Result<(Self, StreamInfo), OpenError> {
        let mut ar = Arena::new(arena);
        let (cfg, info, frames) = match hint.mp4 {
            Some(t) if t.codec == Mp4Codec::Aac => {
                let (cfg, info) = mp4_info(t)?;
                (cfg, info, Frames::Mp4(Track::new(t, hint.mp4_start, &mut ar)?))
            }
            Some(_) => return Err(Unsupported::NotThisFormat.into()),
            None => {
                let (cfg, info, first) = adts_info(src)?;
                let start = src.position();
                let adts =
                    Adts { first, start, frame: 0, blocks: 0, crc: false, end: 0, locked: false, walk: None };
                (cfg, info, Frames::Adts(adts))
            }
        };
        let ch = usize::from(cfg.channels);
        let lines = ar.slice::<f32>(ch * LINES)?;
        let tail = ar.slice::<f32>(ch * LINES / 2)?;
        let sine = ar.slice::<f32>(math::QUARTER + 1)?;
        math::fill_sine(sine);
        let kbd = ar.slice::<f32>(LINES + 128)?;
        let (long, short) = kbd.split_at_mut(LINES);
        math::fill_kbd(long, 4.0);
        math::fill_kbd(short, 6.0);
        let out = ar.slice::<i32>(LINES)?;
        let bands = ar.slice::<Band>(ch * MAX_BANDS)?;
        let filters = ar.slice::<[u8; FILTER]>(ch * MAX_FILTERS)?;
        let from = u64::from(info.delay);
        let d = AacDecoder {
            cfg,
            info,
            frames,
            lines,
            tail,
            sine,
            kbd,
            out,
            bands,
            filters,
            used: ar.used(),
            before: [synth::Before::default(); 2],
            from,
            to: info.frames.map_or(u64::MAX, |n| from + n),
        };
        Ok((d, info))
    }

    // A function of its own (see the other codecs): one contiguous run
    // that `hot.toml` packs.
    #[inline(never)]
    fn decode(&mut self, src: &mut dyn ByteSource) -> Result<Step<'_>, DecodeError> {
        loop {
            let base = self.number() * FRAME;
            if base >= self.to {
                return Ok(Step::EndOfStream);
            }
            let known = match self.next(src) {
                Next::Frame(n) => n.map(|n| n.min(MAX_BYTES)),
                Next::Step(s) => return Ok(s),
            };
            let have = src.available();
            if have < known.unwrap_or(TYPICAL) && !src.at_end() {
                return Ok(Step::NeedData(known.unwrap_or(TYPICAL)));
            }
            let len = match self.frame(View::of(src).take(known.unwrap_or(MAX_BYTES))) {
                Ok(n) => Some(n),
                Err(Fail::Short) if known.is_none() && have < MAX_BYTES && !src.at_end() => {
                    return Ok(Step::NeedData((have + TYPICAL).min(MAX_BYTES)));
                }
                Err(_) => None,
            };
            match &mut self.frames {
                Frames::Mp4(t) => {
                    if let Some(n) = len {
                        src.consume(n);
                    }
                    t.done(src, len.map(|n| n as u32));
                }
                Frames::Adts(a) => a.done(src, len),
            }
            if len.is_none() {
                return Err(DecodeError::Corrupt);
            }
            let at = self.from.saturating_sub(base).min(FRAME) as usize;
            let to = self.to.saturating_sub(base).min(FRAME) as usize;
            if at < to {
                let n = self.emit(at, to);
                return Ok(Step::Pcm(PcmBlock::I16(
                    arena::as_i16(self.out).get_mut(..n).unwrap_or_default(),
                )));
            }
        }
    }

    fn seek(&mut self, src: &mut dyn SeekSource, frame: u64) -> Result<SeekStep, DecodeError> {
        let target = self.info.frames.map_or(frame, |t| frame.min(t));
        let from = u64::from(self.info.delay) + target;
        let first = (from / FRAME).saturating_sub(PREROLL);
        match &mut self.frames {
            // The next `decode` goes there.
            Frames::Mp4(t) => t.seek(first.min(u64::from(u32::MAX)) as u32),
            Frames::Adts(a) => {
                // From header to header, from here or from the start.
                if a.walk != Some(first) {
                    a.walk = None;
                    if a.frame > first || a.blocks > 0 {
                        src.seek(a.start)?;
                        (a.frame, a.blocks, a.locked) = (0, 0, false);
                    }
                    a.walk = Some(first);
                }
                while a.frame < first {
                    let h = match a.header(src) {
                        Ok(h) => h,
                        Err(Step::NeedData(n)) => return Ok(SeekStep::NeedData(n)),
                        Err(_) => break,
                    };
                    let n = h.len as usize;
                    if src.available() < n && !src.at_end() {
                        return Ok(SeekStep::NeedData(n));
                    }
                    if a.frame + u64::from(h.blocks) > first {
                        // The target is inside: decoded from its start.
                        break;
                    }
                    src.consume(n.min(src.available()));
                    a.frame += u64::from(h.blocks);
                }
                a.walk = None;
            }
        }
        self.from = from;
        self.reset();
        Ok(SeekStep::Done(target))
    }

    fn arena_used(&self) -> usize {
        self.used
    }
}
