//! WavPack decoder (04 §4.1 priority B, WP AU-11).
//!
//! The entropy decoder, the decorrelation passes and the final sample
//! fix-ups follow the WavPack 5.8.1 library (`read_words.c`,
//! `entropy_utils.c`, `unpack.c`, `decorr_utils.c`, `unpack_floats.c`,
//! `open_utils.c`; BSD-3-Clause, Copyright (c) 1998–2025 David Bryant, all
//! rights reserved: `LICENSE-WAVPACK`), written anew in Rust; block parsing,
//! streaming, seeking and recovery are Orpheus's own.
//!
//! * Lossless files and hybrid files without their correction file (the
//!   `.wvc` beside a hybrid `.wv` is not read: the player reads one file per
//!   track), every compression mode, mono, stereo, joint stereo and false
//!   stereo, 8–24-bit integers, all bit-exact against `wvunpack`.
//! * 32-bit integers and floats are played with the 24 bits (25 with the
//!   sign) of the main bit stream: the extension stream that carries the
//!   bits below is not read. Floats become left-justified integers with
//!   ±1.0 at full scale (saturated). Converting costs a shift per sample,
//!   and what is dropped lies below the DAC's 24 bits; a refusal would turn
//!   away files that play well. Such output differs from the reference by
//!   less than one 24-bit step of the block's peak.
//! * Refused: more than two channels, DSD, stream versions before 4.02
//!   (WavPack 1–3, never `wvpk` blocks).
//! * Each block's sample checksum is verified; a mismatch, an impossible
//!   code or damaged headers are `DecodeError::Corrupt`, and decoding goes on
//!   at the next block header. As the samples are handed out while the block
//!   is still being read, a checksum error is reported after them.
//! * Blocks hold up to a second and tens of kilobytes. They are never
//!   buffered: metadata is read piece by piece and the bit stream in parts of
//!   at most [`FRAMES`] frames, so a stream ring of a few kilobytes is enough.
//! * Length and seeking are exact: block headers carry the sample index. A
//!   seek interpolates between block headers, then walks them.
//!
//! Memory: [`ARENA`] bytes for any stream (the passes' weights and histories
//! and one part's samples).

#![warn(missing_docs)]
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

mod decorr;
mod head;
mod seek;
#[cfg(test)]
mod tests;
mod words;

use bytemuck::{Pod, Zeroable};
use decorr::{MAX_PASSES, Pass};
use head::{Block, HEADER, Meta, id};
use orpheus_audio::arena::{self, Arena};
use orpheus_audio::{
    ByteSource, ContainerInfo, DecodeError, Decoder, OpenError, PcmBlock, Plan, SampleKind, SeekSource,
    SeekStep, Step, StreamInfo, View,
};
use words::{Bits, Words, flag};

/// Frames decoded per call at most.
pub const FRAMES: usize = 512;

/// Arena bytes for any stream.
pub const ARENA: usize = arena::need::<State>(1) + arena::need::<i32>(2 * FRAMES);

/// Bytes one frame's codes can take at most, rounded up generously.
const FRAME_BYTES: usize = 64;
/// Bit stream bytes to wait for (or its end).
const PART: usize = 1024;
/// Bytes asked for when waiting.
const BURST: usize = 4096;

/// A block's decoding state.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct State {
    words: Words,
    passes: [Pass; MAX_PASSES],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Looking for a block header.
    Sync,
    /// Reading the block's metadata.
    Meta,
    /// In the bit stream: bytes of it not read yet.
    Audio(u32),
    /// Skipping this many bytes of the block; its metadata follows.
    Skip(u32),
}

/// An open WavPack stream.
pub struct WavPackDecoder<'a> {
    st: &'a mut State,
    buf: &'a mut [i32],
    info: StreamInfo,
    used: usize,
    /// Flag bits every block of the stream shares.
    like: u32,
    /// Position of the first block and its first frame's number.
    start: u64,
    base: u64,
    phase: Phase,
    block: Block,
    /// Bytes of the block after the current phase's.
    left: u32,
    /// Frames of the block decoded.
    done: u32,
    passes: usize,
    /// `ID_INT32_INFO` (bits sent, zeros, ones, duplicates) or
    /// `ID_FLOAT_INFO` (flags, shift, largest exponent, normal exponent).
    fix: [u8; 4],
    /// Bits taken from the source and not decoded.
    sr: u32,
    bc: u32,
    crc: u32,
    /// Next frame of the time line, and the first one wanted after a seek.
    pos: u64,
    from: u64,
    seek: Option<seek::Search>,
    /// Bytes were skipped looking for a header.
    junk: bool,
    /// A damaged block to report.
    fail: bool,
    ended: bool,
}

/// Stop: wait for so many bytes.
struct Need(usize);

impl WavPackDecoder<'_> {
    /// The next block header at or after the read position, which ends up
    /// there. `Ok(None)`: the source ended.
    fn sync(&mut self, src: &mut dyn ByteSource) -> Result<Option<Block>, Need> {
        loop {
            let v = View::of(src);
            if v.len() < HEADER {
                if !src.at_end() {
                    return Err(Need(HEADER));
                }
                let n = v.len();
                src.consume(n);
                return Ok(None);
            }
            if let Some(b) = Block::parse(&v)
                && b.flags & head::LIKE == self.like
                && b.first >= self.base
            {
                return Ok(Some(b));
            }
            let k = (1..v.len()).find(|&i| v.byte(i) == b'w').unwrap_or(v.len());
            src.consume(k);
            self.junk = true;
        }
    }

    /// Start the block whose header was just consumed.
    fn begin(&mut self, b: Block) {
        self.block = b;
        self.left = b.bytes;
        self.done = 0;
        self.passes = 0;
        self.fix = [0; 4];
        self.crc = u32::MAX;
        self.pos = b.first - self.base;
        *self.st = State::zeroed();
        self.phase = Phase::Meta;
        if b.samples == 0 {
            self.skip_block();
        }
    }

    /// The rest of the block is not wanted.
    fn skip_block(&mut self) {
        self.done = self.block.samples;
        let rest = if let Phase::Audio(n) | Phase::Skip(n) = self.phase { n } else { 0 };
        self.phase = Phase::Skip(rest.saturating_add(self.left));
        self.left = 0;
    }

    /// The block is damaged.
    fn spoil(&mut self) {
        self.skip_block();
        self.fail = true;
    }

    /// One metadata piece.
    fn meta(&mut self, src: &mut dyn ByteSource) -> Result<(), Need> {
        if self.left < 2 {
            // The end; a block that never came to its bit stream is damaged.
            self.fail |= self.done < self.block.samples;
            self.left = 0;
            self.phase = Phase::Sync;
            return Ok(());
        }
        let v = View::of(src).take(self.left as usize);
        let short = |n: usize| if src.at_end() { Ok(()) } else { Err(Need(n)) };
        let Some(m) = Meta::parse(&v) else {
            if v.len() < 4.min(self.left as usize) {
                short(4.min(self.left as usize))?;
            }
            self.spoil();
            return Ok(());
        };
        if m.head + m.size > self.left {
            self.spoil();
            return Ok(());
        }
        // (Behind the samples nothing is read: `skip_block`.)
        let wanted = matches!(m.id, id::TERMS..=id::PROFILE | id::FLOAT | id::INT32);
        if wanted {
            // Real ones are at most 512 bytes.
            let ok = m.size as usize <= PART
                && match v.range(m.head as usize, (m.size - m.odd) as usize) {
                    Some(p) => self.piece(m.id, &p).is_some(),
                    None => {
                        short((m.head + m.size) as usize)?;
                        false
                    }
                };
            if !ok {
                self.spoil();
                return Ok(());
            }
        }
        src.consume(m.head as usize);
        self.left -= m.head + m.size;
        self.phase = if m.id == id::BITS {
            (self.sr, self.bc) = (0, 0);
            Phase::Audio(m.size)
        } else {
            Phase::Skip(m.size)
        };
        Ok(())
    }

    /// Take a metadata piece in; `None` if it makes no sense.
    #[inline(never)]
    fn piece(&mut self, what: u8, p: &View<'_>) -> Option<()> {
        let flags = self.block.flags;
        let mono = flags & flag::MONO_DATA != 0;
        let ch = if mono { 1 } else { 2 };
        let passes = &mut self.st.passes;
        match what {
            id::TERMS => self.passes = decorr::read_terms(p, passes, mono)?,
            id::WEIGHTS => decorr::read_weights(p, &mut passes[..self.passes], ch)?,
            id::HISTORY => {
                // Version 4.02 stored the noise shaper's state first.
                let old = self.block.version == 0x402 && flags & flag::HYBRID != 0;
                decorr::read_history(p, &mut passes[..self.passes], ch, if old { 2 * ch } else { 0 })?;
            }
            id::ENTROPY => self.st.words.read_medians(p, ch)?,
            id::PROFILE => self.st.words.read_profile(p, ch, flags & flag::HYBRID_BITRATE != 0)?,
            _ => self.fix = p.array(0)?,
        }
        Some(())
    }

    /// Decode the next part of the bit stream (`rest` bytes of it unread)
    /// into `buf`; returns the frames.
    fn part(&mut self, src: &mut dyn ByteSource, rest: u32) -> Result<usize, Need> {
        let avail = src.available();
        let rest_b = rest as usize;
        if avail < rest_b.min(PART) && !src.at_end() {
            return Err(Need(rest_b.min(BURST)));
        }
        let flags = self.block.flags;
        let mono = flags & flag::MONO_DATA != 0;
        let ch = if mono { 1 } else { 2 };
        let v = View::of(src).take(rest_b);
        let last = v.len() == rest_b || src.at_end();
        let want = ((self.block.samples - self.done) as usize).min(FRAMES);
        let mut b = Bits::new(v, self.sr, self.bc);
        let n = self.st.words.frames(
            &mut b,
            &mut self.buf[..want * ch],
            ch,
            flags,
            if last { 0 } else { FRAME_BYTES },
        );
        let used = v.len() - b.left();
        let past = b.past_end();
        (self.sr, self.bc) = (b.sr, b.bc);
        src.consume(used);
        self.phase = Phase::Audio(rest - used as u32);
        let Some(n) = n.filter(|_| !past) else {
            self.spoil();
            return Ok(0);
        };
        let buf = &mut self.buf[..n * ch];
        for p in &mut self.st.passes[..self.passes] {
            p.run(buf, ch, self.done as usize);
        }
        if !self.finish(n, ch) {
            self.spoil();
            return Ok(0);
        }
        self.done += n as u32;
        if self.done == self.block.samples {
            // Reported after these samples.
            self.fail = self.crc != self.block.crc;
            self.skip_block();
        }
        Ok(n)
    }

    /// Joint stereo and the checksum; false if a value is out of range.
    fn finish(&mut self, n: usize, ch: usize) -> bool {
        let flags = self.block.flags;
        // A magnitude the encoder states; lossy coding may overshoot it.
        let mut limit = (1u32 << (flags >> 18 & 0x1F)).saturating_add(2);
        if flags & flag::HYBRID != 0 {
            limit = limit.saturating_mul(4).saturating_add(128);
        }
        let mut crc = self.crc;
        if ch == 1 {
            for &s in &self.buf[..n] {
                crc = crc.wrapping_mul(3).wrapping_add(s as u32);
                if s.unsigned_abs() > limit {
                    return false;
                }
            }
        } else {
            let joint = flags & flag::JOINT_STEREO != 0;
            for f in self.buf[..2 * n].as_chunks_mut::<2>().0 {
                if joint {
                    f[1] = f[1].wrapping_sub(f[0] >> 1);
                    f[0] = f[0].wrapping_add(f[1]);
                }
                let [l, r] = *f;
                crc = crc.wrapping_mul(9).wrapping_add((l as u32).wrapping_mul(3)).wrapping_add(r as u32);
                if l.unsigned_abs() > limit || r.unsigned_abs() > limit {
                    return false;
                }
            }
        }
        self.crc = crc;
        true
    }

    /// Turn `n` decoded frames into output samples in place, from frame
    /// `skip` on; returns how many samples `buf` holds.
    fn output(&mut self, skip: usize, n: usize) -> usize {
        let flags = self.block.flags;
        let ch = usize::from(self.info.channels);
        let bits = u32::from(self.info.bits);
        let falsely = flags & flag::FALSE_STEREO != 0;
        let from = if falsely { 1 } else { ch };
        self.buf.copy_within(skip * from..n * from, 0);
        let n = n - skip;
        let b = &mut self.buf[..n * from];
        if flags & flag::FLOAT != 0 {
            let [_, shift, max, norm] = self.fix;
            // The value is s · 2^(shift + max − 150), 1.0 being full scale.
            let e = i32::from(shift & 31) + i32::from(max) - i32::from(norm) + 8;
            for s in b.iter_mut() {
                *s = scale(*s, e);
            }
        } else {
            let mut shift = flags >> 13 & 0x1F;
            if flags & flag::INT32 != 0 {
                shift += self.widen(n * from, shift);
            }
            let shift = shift & 31;
            let b = &mut self.buf[..n * from];
            if flags & flag::HYBRID != 0 {
                // Lossy: clipped to the sample size.
                let max = (i32::MAX >> (32 - bits)) >> shift;
                for s in b.iter_mut() {
                    *s = (*s).clamp(!max, max);
                }
            }
            let up = shift + 32 - bits;
            for s in b.iter_mut() {
                // `up` can exceed 31 in damaged files only.
                *s = s.wrapping_shl(up);
            }
        }
        if falsely {
            for i in (0..n).rev() {
                let s = self.buf[i];
                self.buf[2 * i] = s;
                self.buf[2 * i + 1] = s;
            }
        }
        n * ch
    }

    /// Redundant low bits of the integers (`ID_INT32_INFO`): returns the
    /// extra left shift.
    fn widen(&mut self, len: usize, shift: u32) -> u32 {
        let [sent, mut zeros, mut ones, mut dups] = self.fix.map(|v| u32::from(v & 31));
        let flags = self.block.flags;
        if sent != 0 || zeros + ones + dups == 0 {
            return sent + zeros + ones + dups;
        }
        // Lossy 32-bit files are clipped at 24 bits.
        let mut extra = 0;
        if flags & flag::HYBRID != 0 && flags & flag::BYTES_STORED == 3 {
            while shift + extra < 8 && zeros + ones + dups > 0 {
                if zeros > 0 {
                    zeros -= 1;
                } else if ones > 0 {
                    ones -= 1;
                } else {
                    dups -= 1;
                }
                extra += 1;
            }
        }
        for s in &mut self.buf[..len] {
            let v = *s;
            *s = if zeros > 0 {
                v << zeros
            } else if ones > 0 {
                (v.wrapping_add(1) << ones).wrapping_sub(1)
            } else {
                (v.wrapping_add(v & 1) << dups).wrapping_sub(v & 1)
            };
        }
        extra
    }
}

/// `v` · 2^`e`, saturated.
fn scale(v: i32, e: i32) -> i32 {
    if e <= 0 {
        return v >> (-e).min(31);
    }
    let w = i64::from(v) << e.min(31);
    w.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

impl<'a> Decoder<'a> for WavPackDecoder<'a> {
    const ARENA_MIN: usize = ARENA;

    fn inspect(src: &dyn ByteSource, _hint: &ContainerInfo) -> Result<Plan, OpenError> {
        let (_, info) = head::parse(src)?;
        Ok(Plan { info, arena: ARENA })
    }

    fn open(
        src: &mut dyn ByteSource,
        arena: &'a mut [u8],
        _hint: &ContainerInfo,
    ) -> Result<(Self, StreamInfo), OpenError> {
        let (b, info) = head::parse(src)?;
        let mut ar = Arena::new(arena);
        let st = ar.one::<State>()?;
        let buf = ar.slice::<i32>(2 * FRAMES)?;
        let d = WavPackDecoder {
            st,
            buf,
            info,
            used: ar.used(),
            like: b.flags & head::LIKE,
            start: src.position(),
            base: b.first,
            phase: Phase::Sync,
            block: Block::default(),
            left: 0,
            done: 0,
            passes: 0,
            fix: [0; 4],
            sr: 0,
            bc: 0,
            crc: 0,
            pos: 0,
            from: 0,
            seek: None,
            junk: false,
            fail: false,
            ended: info.frames == Some(0),
        };
        Ok((d, info))
    }

    #[inline(never)]
    fn decode(&mut self, src: &mut dyn ByteSource) -> Result<Step<'_>, DecodeError> {
        let start = src.position();
        loop {
            if self.ended || self.info.frames.is_some_and(|t| self.pos >= t) {
                self.ended = true;
                return Ok(Step::EndOfStream);
            }
            if self.fail {
                // Every error consumes something (the harness of 07 §3.3
                // counts on it): a byte of the damaged block, or the next
                // header.
                if src.position() == start {
                    if src.available() == 0 && !src.at_end() {
                        return Ok(Step::NeedData(1));
                    }
                    let Phase::Skip(n @ 1..) = self.phase else {
                        self.junk = true;
                        self.fail = false;
                        continue;
                    };
                    if src.available() == 0 {
                        self.ended = true;
                        continue;
                    }
                    self.phase = Phase::Skip(n - 1);
                    src.consume(1);
                }
                self.fail = false;
                return Err(DecodeError::Corrupt);
            }
            let step = match self.phase {
                Phase::Sync => self.sync(src).map(|b| {
                    match b {
                        Some(b) => {
                            src.consume(HEADER);
                            self.fail = core::mem::take(&mut self.junk);
                            self.begin(b);
                        }
                        None => self.ended = true,
                    }
                    0
                }),
                Phase::Meta => self.meta(src).map(|()| 0),
                Phase::Skip(n) => {
                    let k = src.available().min(n as usize);
                    src.consume(k);
                    let n = n - k as u32;
                    self.phase = if n > 0 { Phase::Skip(n) } else { Phase::Meta };
                    if n > 0 {
                        if src.at_end() {
                            self.ended = true;
                            Ok(0)
                        } else {
                            Err(Need((n as usize).min(BURST)))
                        }
                    } else {
                        Ok(0)
                    }
                }
                Phase::Audio(rest) => self.part(src, rest),
            };
            let n = match step {
                Ok(n) => n as u64,
                Err(Need(n)) => return Ok(Step::NeedData(n)),
            };
            if n == 0 {
                continue;
            }
            // Drop what lies before a seek's target or after the end.
            let at = self.pos;
            self.pos += n;
            let end = self.info.frames.map_or(n, |t| n.min(t - at));
            let skip = self.from.saturating_sub(at);
            if skip >= end {
                continue;
            }
            let len = self.output(skip as usize, end as usize);
            return Ok(Step::Pcm(if self.info.sample == SampleKind::I32 {
                PcmBlock::I32(&mut self.buf[..len])
            } else {
                // Packed in place (the high halves hold the samples).
                for i in 0..len.div_ceil(2) {
                    let [a, b] = [self.buf[2 * i], self.buf[(2 * i + 1) % (2 * FRAMES)]];
                    self.buf[i] = (a as u32 >> 16 | b as u32 & 0xFFFF_0000) as i32;
                }
                PcmBlock::I16(&mut arena::as_i16(self.buf)[..len])
            }));
        }
    }

    fn seek(&mut self, src: &mut dyn SeekSource, frame: u64) -> Result<SeekStep, DecodeError> {
        self.search(src, frame)
    }

    fn arena_used(&self) -> usize {
        self.used
    }
}
