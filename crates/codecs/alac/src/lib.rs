//! Apple Lossless (ALAC) in MP4 (04 §4.1 priority B, WP AU-10).
//!
//! After Apple's reference decoder (`github.com/macosforge/alac`, Copyright
//! 2011 Apple Inc., Apache-2.0: `LICENSE-APPLE-ALAC`): the frame syntax of
//! `ALACDecoder.cpp`, the entropy coder of `ag_dec.c`, the predictor of
//! `dp_dec.c`, the stereo matrix of `matrix_dec.c`. Changed: written in
//! Rust, every stage able to stop and go on, one buffer per channel.
//!
//! * 16, 20 and 24 bits per sample, mono and stereo, frames of up to
//!   [`MAX_FRAME`] samples (what every known encoder writes is 4096).
//! * A frame may be larger than the stream ring (24-bit stereo: up to
//!   24 KiB): it is read piece by piece, never buffered.
//! * One `i32` per sample: the reference's separate "shift buffer" (the low
//!   8 bits of 24-bit audio, coded apart) lives in the low bits of the same
//!   word while the predictor runs above them.
//!
//! Refused: 32-bit samples, more than two channels, longer frames.
//!
//! Output: `i16` for 16-bit streams, left-justified `i32` above.

#![warn(missing_docs)]
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

mod frame;

use frame::{Predictor, Residual, Rice};
use orpheus_audio::arena::{self, Arena};
use orpheus_audio::bits::BitReader;
use orpheus_audio::mp4::{Mp4Codec, Mp4Track};
use orpheus_audio::{
    ByteSource, CodecId, ContainerInfo, DecodeError, Decoder, OpenError, PcmBlock, Plan, SampleKind,
    SeekSource, SeekStep, Step, StreamInfo, Unsupported, View,
};
use orpheus_mp4::{Go, Track};

/// Longest frame accepted (04 §4.1: 40 KiB of arena).
pub const MAX_FRAME: u32 = 4096;
/// Interleaving buffer, in `i32` words (1 KiB).
const OUT_WORDS: usize = 256;
/// Samples decoded per piece of a frame.
const PIECE: usize = 256;
/// Bytes that hold any piece: 256 codes of 9 + 25 bits, each followed by a
/// run of 9 + 16.
const PIECE_BYTES: usize = 2048;
/// Bytes that hold any element header (two channels of 32 coefficients).
const HEADER_BYTES: usize = 160;

/// Arena bytes for a stream.
#[must_use]
pub const fn arena_for(channels: usize, frame: usize) -> usize {
    arena::need::<i32>(channels * frame) + arena::need::<i32>(OUT_WORDS) + orpheus_mp4::arena_need()
}

/// The ALACSpecificConfig.
#[derive(Debug, Clone, Copy)]
struct Config {
    frame: u32,
    depth: u32,
    channels: usize,
    rice: Rice,
}

fn config(t: &Mp4Track) -> Result<(Config, StreamInfo), Unsupported> {
    let c = View::new(t.config(), &[]);
    // (A short one, which the container's reader refuses, has rate 0.)
    let frame = c.u32_be(0).unwrap_or(0);
    let [version, depth, pb, mb, kb, channels] = c.array::<6>(4).unwrap_or_default();
    let rate = c.u32_be(20).unwrap_or(0);
    if version != 0 {
        return Err(Unsupported::Encoding);
    }
    if !matches!(depth, 16 | 20 | 24) {
        return Err(Unsupported::BitDepth(depth));
    }
    if !matches!(channels, 1 | 2) {
        return Err(Unsupported::Channels(channels));
    }
    if frame > MAX_FRAME {
        return Err(Unsupported::FrameTooLarge);
    }
    if frame < 16 || rate == 0 || !(1..=16).contains(&kb) {
        return Err(Unsupported::BadHeader);
    }
    let (delay, play, padding) = t.trim(frame, rate);
    let info = StreamInfo {
        rate,
        channels,
        bits: depth,
        sample: if depth > 16 { SampleKind::I32 } else { SampleKind::I16 },
        frames: Some(play),
        delay,
        padding: if play + u64::from(delay) >= u64::from(t.samples.saturating_sub(1)) * u64::from(frame) {
            // The last frame is shorter, not trimmed.
            0
        } else {
            padding
        },
        bitrate: t.bitrate,
        codec: CodecId::Alac,
    };
    let rice = Rice { mb: u32::from(mb), pb: u32::from(pb), kb: u32::from(kb) };
    Ok((Config { frame, depth: u32::from(depth), channels: usize::from(channels), rice }, info))
}

/// Where a frame's decoding stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Before the next frame.
    Idle,
    /// Before an element.
    Element,
    /// The low bits of all samples, coded apart: how many are read.
    Low(u32),
    /// Channel of the element, samples of it done.
    Coded(u8, u32),
    /// Plain samples of all the element's channels: frames done.
    Plain(u32),
    /// Decoded: being handed out.
    Ready,
}

/// The element being decoded.
#[derive(Debug, Clone, Copy, Default)]
struct Element {
    /// Its first channel and how many it has.
    at: usize,
    channels: usize,
    /// Low bits coded apart, bits of a coded sample.
    low: u32,
    bits: u32,
    mix_bits: u32,
    mix: i32,
}

/// An open ALAC track.
pub struct AlacDecoder<'a> {
    cfg: Config,
    info: StreamInfo,
    track: Track<'a>,
    planar: &'a mut [i32],
    out: &'a mut [i32],
    used: usize,
    stage: Stage,
    /// Bits of the byte at the read position already used.
    bit: u32,
    /// Where the frame began.
    start: u64,
    element: Element,
    /// Channels decoded so far, samples in this frame.
    done: usize,
    samples: u32,
    residual: [Residual; 2],
    predictor: [Predictor; 2],
    /// First and last (exclusive) sample of the track to hand out.
    from: u64,
    to: u64,
    /// The next sample of the frame to hand out, and the frame's end.
    cursor: usize,
    end: usize,
}

enum Fail {
    Need(usize),
    Damaged,
}

impl AlacDecoder<'_> {
    /// Run `f` over the bits from the read position on, with `n` bytes
    /// buffered (or the file's last), and consume what it read.
    fn bits<T>(
        &mut self,
        src: &mut dyn ByteSource,
        n: usize,
        f: impl FnOnce(&mut Self, &mut BitReader<'_>) -> Option<T>,
    ) -> Result<T, Fail> {
        if src.available() < n && !src.at_end() {
            return Err(Fail::Need(n));
        }
        let v = View::of(src).take(n);
        let mut r = BitReader::new(v);
        r.read(self.bit);
        let got = f(self, &mut r);
        let over = r.overrun();
        let at = r.bit_pos();
        self.bit = (at % 8) as u32;
        src.consume(at / 8);
        got.filter(|_| !over).ok_or(Fail::Damaged)
    }

    /// An element's header. `Some(true)`: the frame's end.
    fn header(&mut self, r: &mut BitReader<'_>) -> Option<bool> {
        let tag = r.field(3);
        let channels = match tag {
            // Single channel, low-frequency channel.
            0 | 3 => 1,
            1 => 2,
            // Data stream: skipped.
            4 => {
                r.field(4);
                let align = r.field(1) != 0;
                let mut n = r.field(8);
                if n == 255 {
                    n += r.field(8);
                }
                if align {
                    r.align();
                }
                return self.skip(r, n);
            }
            // Fill: skipped.
            6 => {
                let mut n = r.field(4);
                if n == 15 {
                    // (15 - 1, in this order: the byte may be 0.)
                    n = 14 + r.field(8);
                }
                return self.skip(r, n);
            }
            7 => {
                r.align();
                return Some(true);
            }
            _ => return None,
        };
        if self.done + channels > self.cfg.channels {
            return None;
        }
        // Instance, unused bits.
        r.field(4);
        if r.field(12) != 0 {
            return None;
        }
        let partial = r.field(1) != 0;
        let low = 8 * r.field(2);
        let plain = r.field(1) != 0;
        let samples = if partial { r.field(32) } else { self.cfg.frame };
        // Every element of a frame has the same samples.
        // (16 low bits of 16 would leave none to code.)
        if low >= self.cfg.depth.min(17)
            || samples == 0
            || samples > self.cfg.frame
            || self.done > 0 && samples != self.samples
        {
            return None;
        }
        self.samples = samples;
        self.element = Element { at: self.done, channels, ..Element::default() };
        if plain {
            self.element.bits = self.cfg.depth;
            self.stage = Stage::Plain(0);
            return Some(false);
        }
        let e = &mut self.element;
        e.low = low;
        e.bits = self.cfg.depth - low + channels as u32 - 1;
        e.mix_bits = r.field(8);
        e.mix = i32::from(r.field(8) as u8 as i8);
        if e.mix_bits > 31 {
            return None;
        }
        let rice = self.cfg.rice;
        for (p, res) in self.predictor.iter_mut().zip(&mut self.residual).take(channels) {
            let (mode, den, factor, order) = (r.field(4), r.field(4), r.field(3), r.field(5));
            *p = Predictor::new(mode, den, order, r);
            *res = Residual::new(Rice { pb: rice.pb * factor / 4, ..rice });
        }
        self.stage = if low > 0 { Stage::Low(0) } else { Stage::Coded(0, 0) };
        Some(false)
    }

    /// Step over `n` bytes of an element without sound (at most a few
    /// hundred).
    fn skip(&mut self, r: &mut BitReader<'_>, n: u32) -> Option<bool> {
        r.skip(8 * n as usize);
        Some(false)
    }

    /// Decode on until the frame is complete. Its length in bytes.
    fn frame(&mut self, src: &mut dyn ByteSource) -> Result<u32, Fail> {
        let stride = self.cfg.frame as usize;
        loop {
            let e = self.element;
            let n = self.samples;
            match self.stage {
                Stage::Element => {
                    // A data element is up to 513 bytes long.
                    let end = self.bits(src, HEADER_BYTES + 520, Self::header)?;
                    if end {
                        // Channels without an element are silent.
                        self.planar.get_mut(self.done * stride..).unwrap_or_default().fill(0);
                        return Ok((src.position() - self.start).min(u64::from(u32::MAX)) as u32);
                    }
                }
                Stage::Low(at) => {
                    let to = (at + PIECE as u32).min(n);
                    self.bits(src, PIECE_BYTES, |d, r| {
                        let p = d.planar.get_mut(e.at * stride..(e.at + e.channels) * stride)?;
                        let mut w = r.words();
                        for i in at..to {
                            for p in p.chunks_exact_mut(stride) {
                                let v = if let Some(v) = w.word() {
                                    w.skip(e.low);
                                    v >> (32 - e.low)
                                } else {
                                    r.resume(&w);
                                    let v = r.read(e.low);
                                    w = r.words();
                                    v
                                };
                                *p.get_mut(i as usize)? = v as i32;
                            }
                        }
                        r.resume(&w);
                        Some(())
                    })?;
                    self.stage = if to < n { Stage::Low(to) } else { Stage::Coded(0, 0) };
                }
                Stage::Coded(c, at) => {
                    let to = (at + PIECE as u32).min(n);
                    let k = usize::from(c);
                    self.bits(src, PIECE_BYTES, |d, r| {
                        let p = d.planar.get_mut((e.at + k) * stride..)?.get_mut(..n as usize)?;
                        let (from, to) = (at as usize, to as usize);
                        if !d.residual.get_mut(k)?.decode(r, p.get_mut(from..to)?, n - at, e.bits, e.low) {
                            return None;
                        }
                        d.predictor.get_mut(k)?.run(p, from, to, e.bits, e.low);
                        Some(())
                    })?;
                    self.stage = if to < n {
                        Stage::Coded(c, to)
                    } else if k + 1 < e.channels {
                        Stage::Coded(c + 1, 0)
                    } else {
                        self.element_done();
                        Stage::Element
                    };
                }
                Stage::Plain(at) => {
                    let to = (at + PIECE as u32).min(n);
                    self.bits(src, PIECE_BYTES, |d, r| {
                        for i in at..to {
                            for c in e.at..e.at + e.channels {
                                *d.planar.get_mut(c * stride + i as usize)? = r.read_signed(e.bits);
                            }
                        }
                        Some(())
                    })?;
                    self.stage = if to < n {
                        Stage::Plain(to)
                    } else {
                        self.element_done();
                        Stage::Element
                    };
                }
                Stage::Idle | Stage::Ready => return Err(Fail::Damaged),
            }
        }
    }

    /// Undo the stereo matrix of a coded pair.
    fn element_done(&mut self) {
        let e = self.element;
        self.done += e.channels;
        if e.mix == 0 || e.channels != 2 {
            return;
        }
        let n = self.samples as usize;
        let keep = (1i32 << e.low) - 1;
        let (u, v) = self.planar.split_at_mut(self.cfg.frame as usize);
        for (u, v) in u.iter_mut().zip(v).take(n) {
            let (a, b) = (*u >> e.low, *v >> e.low);
            let l = a.wrapping_add(b).wrapping_sub(e.mix.wrapping_mul(b) >> e.mix_bits);
            *u = (l << e.low) | (*u & keep);
            *v = (l.wrapping_sub(b) << e.low) | (*v & keep);
        }
    }

    /// The part of the decoded frame that is played.
    fn frame_ready(&mut self, sample: u32) {
        let base = u64::from(sample) * u64::from(self.cfg.frame);
        let n = u64::from(self.samples);
        self.cursor = self.from.saturating_sub(base).min(n) as usize;
        self.end = self.to.saturating_sub(base).min(n) as usize;
        self.stage = Stage::Ready;
    }

    /// Interleave the next part of the frame into `out`; the samples.
    fn emit(&mut self) -> usize {
        let ch = self.cfg.channels;
        let wide = self.cfg.depth > 16;
        let cap = if wide { OUT_WORDS } else { 2 * OUT_WORDS } / ch;
        let n = (self.end - self.cursor).min(cap);
        let stride = self.cfg.frame as usize;
        let shift = 32 - self.cfg.depth;
        if wide && ch == 2 {
            let (l, r) = self.planar.split_at(stride);
            let (l, r) = (l.iter().skip(self.cursor), r.iter().skip(self.cursor));
            for ((o, &a), &b) in self.out.as_chunks_mut::<2>().0.iter_mut().take(n).zip(l).zip(r) {
                *o = [a << shift, b << shift];
            }
            self.cursor += n;
            return n * ch;
        }
        for (c, p) in self.planar.chunks_exact(stride).enumerate() {
            let p = p.get(self.cursor..self.cursor + n).unwrap_or_default();
            if wide {
                for (o, &s) in self.out.iter_mut().skip(c).step_by(ch).zip(p) {
                    *o = s << shift;
                }
            } else {
                for (o, &s) in arena::as_i16(self.out).iter_mut().skip(c).step_by(ch).zip(p) {
                    *o = s as i16;
                }
            }
        }
        self.cursor += n;
        n * ch
    }
}

impl<'a> Decoder<'a> for AlacDecoder<'a> {
    const ARENA_MIN: usize = arena_for(1, 16);

    fn inspect(_src: &dyn ByteSource, hint: &ContainerInfo) -> Result<Plan, OpenError> {
        let t = hint.mp4.filter(|t| t.codec == Mp4Codec::Alac).ok_or(Unsupported::NotThisFormat)?;
        let (c, info) = config(t)?;
        Ok(Plan { info, arena: arena_for(c.channels, c.frame as usize) })
    }

    fn open(
        _src: &mut dyn ByteSource,
        arena: &'a mut [u8],
        hint: &ContainerInfo,
    ) -> Result<(Self, StreamInfo), OpenError> {
        let t = hint.mp4.filter(|t| t.codec == Mp4Codec::Alac).ok_or(Unsupported::NotThisFormat)?;
        let (cfg, info) = config(t)?;
        let mut ar = Arena::new(arena);
        let planar = ar.slice::<i32>(cfg.channels * cfg.frame as usize)?;
        let out = ar.slice::<i32>(OUT_WORDS)?;
        let track = Track::new(t, hint.mp4_start, &mut ar)?;
        let from = u64::from(info.delay);
        let d = AlacDecoder {
            cfg,
            info,
            track,
            planar,
            out,
            used: ar.used(),
            stage: Stage::Idle,
            bit: 0,
            start: 0,
            element: Element::default(),
            done: 0,
            samples: 0,
            residual: [Residual::default(); 2],
            predictor: [Predictor::default(); 2],
            from,
            to: from + info.frames.unwrap_or(0),
            cursor: 0,
            end: 0,
        };
        Ok((d, info))
    }

    // A function of its own (see the other codecs): one contiguous run
    // that `hot.toml` packs.
    #[inline(never)]
    fn decode(&mut self, src: &mut dyn ByteSource) -> Result<Step<'_>, DecodeError> {
        loop {
            match self.stage {
                Stage::Ready => {
                    if self.cursor < self.end {
                        let n = self.emit();
                        return Ok(Step::Pcm(if self.cfg.depth > 16 {
                            PcmBlock::I32(self.out.get_mut(..n).unwrap_or_default())
                        } else {
                            PcmBlock::I16(arena::as_i16(self.out).get_mut(..n).unwrap_or_default())
                        }));
                    }
                    self.stage = Stage::Idle;
                }
                Stage::Idle => {
                    let base = u64::from(self.track.sample()) * u64::from(self.cfg.frame);
                    if base >= self.to {
                        return Ok(Step::EndOfStream);
                    }
                    match self.track.next(src) {
                        Go::Ready(_) => {}
                        Go::NeedData(n) => return Ok(Step::NeedData(n)),
                        Go::Goto(p) => return Ok(Step::Goto(p)),
                        Go::End => return Ok(Step::EndOfStream),
                    }
                    self.bit = 0;
                    self.start = src.position();
                    self.done = 0;
                    self.samples = self.cfg.frame;
                    self.stage = Stage::Element;
                }
                _ => match self.frame(src) {
                    Ok(len) => {
                        let sample = self.track.sample();
                        self.track.done(src, Some(len));
                        self.frame_ready(sample);
                    }
                    Err(Fail::Need(n)) => return Ok(Step::NeedData(n)),
                    Err(Fail::Damaged) => {
                        self.track.done(src, None);
                        self.stage = Stage::Idle;
                        return Err(DecodeError::Corrupt);
                    }
                },
            }
        }
    }

    #[inline(always)]
    fn ready(&self) -> usize {
        if self.stage == Stage::Ready { self.end - self.cursor } else { 0 }
    }

    fn seek(&mut self, _src: &mut dyn SeekSource, frame: u64) -> Result<SeekStep, DecodeError> {
        let total = self.info.frames.unwrap_or(0);
        let target = frame.min(total);
        self.from = u64::from(self.info.delay) + target;
        // The next `decode` goes there.
        self.track.seek((self.from / u64::from(self.cfg.frame)).min(u64::from(u32::MAX)) as u32);
        self.stage = Stage::Idle;
        Ok(SeekStep::Done(target))
    }

    fn arena_used(&self) -> usize {
        self.used
    }
}
