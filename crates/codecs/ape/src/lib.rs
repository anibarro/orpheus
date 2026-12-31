//! Monkey's Audio decoder (04 §4.1 priority B, WP AU-11).
//!
//! The range decoder, predictors, frame layout and checksum follow the
//! Monkey's Audio SDK 13.73 (`UnBitArray.cpp`, `NewPredictor.cpp`,
//! `NNFilter*.cpp`, `Interim.cpp`, `APEDecompressCore.cpp`, `Prepare.cpp`,
//! `APEHeader.cpp`; BSD-3-Clause, Copyright 2000–2027 Matthew T. Ashland,
//! all rights reserved: `LICENSE-MONKEYS-AUDIO`), written anew in Rust;
//! streaming, seeking and recovery are Orpheus's own.
//!
//! * Files of version 3.99 (2009) and later at the levels Fast, Normal and
//!   High; mono and stereo, 8, 16 and 24 bits, silent and false-stereo
//!   frames; bit-exact against `mac -d`, including the 24-bit files of
//!   versions 5.01–8.51, which add their predictions up in another way
//!   (`predict::Sums`).
//! * Refused: Extra High and Insane (`Unsupported::Compression`: 288 and
//!   1552 filter taps per sample are beyond this processor), versions
//!   before 3.99 and float files (`Encoding`), more than two channels,
//!   32 bits.
//! * Each frame's checksum is verified. A bad frame is
//!   `DecodeError::Corrupt` and decoding goes on at the next frame the seek
//!   table knows. Frames last seconds and their samples are handed out while
//!   the rest is still being read, so what was decoded before the damage has
//!   been played.
//! * The file's MD5 covers the compressed bytes including the header, which
//!   is stored after them; checking it would mean reading the file twice, so
//!   only the conformance harness does (07 §3.3).
//! * Frames (up to 294,912 samples, about a megabyte) are never buffered:
//!   parts of at most [`FRAMES`] samples are decoded from what is there.
//! * Length and seeking are exact; a seek decodes from the start of its
//!   frame, there being no other entry point.
//!
//! Memory: [`arena_for`] the number of frames: state and one part's samples
//! (about 9 KiB) and the seek table (4 bytes per frame, at most 16 KiB; of
//! longer files every second, third… entry).

#![warn(missing_docs)]
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

mod head;
mod predict;
mod range;
#[cfg(test)]
mod tests;

use bytemuck::{Pod, Zeroable};
use head::Head;
use orpheus_audio::arena::{self, Arena};
use orpheus_audio::{
    ByteSource, ContainerInfo, DecodeError, Decoder, OpenError, PcmBlock, Plan, SampleKind, SeekSource,
    SeekStep, Step, StreamInfo, View,
};
use predict::{Long, Mode, Short, Sums};
use range::{Bytes, Coder, Word};

/// Sample frames decoded per call at most.
pub const FRAMES: usize = 512;
/// Seek table entries kept at most.
pub const ENTRIES: usize = 4096;

/// Arena bytes for a stream of so many APE frames.
#[must_use]
pub const fn arena_for(frames: u32) -> usize {
    let n = if frames as usize > ENTRIES { ENTRIES } else { frames as usize };
    arena::need::<State>(1) + arena::need::<i32>(2 * FRAMES) + arena::need::<u32>(n)
}

/// Bytes the codes of one sample frame can take at most, rounded up.
const FRAME_BYTES: usize = 64;
/// Bytes to wait for (or the end) before decoding a part.
const PART: usize = 1024;
/// Bytes asked for when waiting.
const BURST: usize = 4096;

/// A frame's decoding state.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct State {
    coder: Coder,
    long: [Long; 2],
    short: [Short; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Reading the seek table: the next entry.
    Table(u32),
    /// Going to the start of a frame.
    Next,
    /// In a frame.
    Audio,
}

/// Special frames (`APE_SPECIAL_FRAME_*`).
mod special {
    /// Mono: silence.
    pub const SILENCE_1: u32 = 1;
    /// Stereo: silence on both sides.
    pub const SILENCE_2: u32 = 3;
    /// Both sides are equal.
    pub const SAME: u32 = 4;
}

/// An open Monkey's Audio stream.
pub struct ApeDecoder<'a> {
    st: &'a mut State,
    buf: &'a mut [i32],
    /// Where frames `0`, `stride`, `2 · stride`… start, from the header;
    /// 0: not known.
    table: &'a mut [u32],
    stride: u32,
    head: Head,
    used: usize,
    /// Position of the header.
    start: u64,
    phase: Phase,
    /// The current frame, and in it the sample frames decoded.
    frame: u32,
    done: u32,
    codes: u32,
    stored: u32,
    crc: u32,
    word: Word,
    sums: Sums,
    /// The first sample frame wanted after a seek.
    from: u64,
    /// The next frame starts at its table entry (not where the last ended).
    jump: bool,
    /// A damaged frame to report once something was consumed.
    fail: bool,
    ended: bool,
}

/// Stop: wait for so many bytes.
struct Need(usize);

impl ApeDecoder<'_> {
    /// Offset of frame `k` from the header, if known.
    fn entry(&self, k: u32) -> Option<u64> {
        if k == 0 {
            // The words are counted from here.
            return Some(match self.table.first() {
                Some(&e) if e >= self.head.table => u64::from(e),
                _ => self.head.audio,
            });
        }
        if k >= self.head.frames || !k.is_multiple_of(self.stride) {
            return None;
        }
        self.table.get((k / self.stride) as usize).filter(|&&e| e > 0).map(|&e| u64::from(e))
    }

    /// Read the seek table.
    fn load(&mut self, src: &mut dyn ByteSource, mut k: u32) -> Result<(), Need> {
        let there = self.head.frames.min(self.head.table_len / 4);
        while k < there {
            let n = (src.available() / 4).min((there - k) as usize);
            if n == 0 {
                if src.at_end() {
                    break;
                }
                self.phase = Phase::Table(k);
                return Err(Need(((there - k) as usize * 4).min(BURST)));
            }
            let v = View::of(src);
            for i in 0..n {
                if k.is_multiple_of(self.stride)
                    && let Some(e) = self.table.get_mut((k / self.stride) as usize)
                {
                    *e = v.u32_le(4 * i).unwrap_or(0);
                }
                k += 1;
            }
            src.consume(4 * n);
        }
        // Entries out of order (damage, or past 4 GiB) are not used.
        let mut last = 0;
        for e in self.table.iter_mut() {
            if *e <= last || u64::from(*e) >= self.head.end {
                *e = 0;
            } else {
                last = *e;
            }
        }
        self.phase = Phase::Next;
        self.jump = true;
        Ok(())
    }

    /// The position in the file where the word with frame offset `off`
    /// starts, and the bytes of it before the frame.
    fn word_at(&self, off: u64) -> (u64, u32) {
        let zero = self.entry(0).unwrap_or(0);
        let odd = off.saturating_sub(zero) % 4;
        (self.start + off - odd, odd as u32)
    }

    /// Start the current frame.
    fn begin(&mut self, src: &mut dyn ByteSource) -> Result<(), Need> {
        if self.jump {
            // To the first known frame not before the read position. (Only
            // every `stride`-th is in the table, which has a fixed size: a
            // damaged header's frame count is not walked.)
            self.frame = self.frame.checked_next_multiple_of(self.stride).unwrap_or(u32::MAX);
            let (at, odd) = loop {
                if self.frame >= self.head.frames {
                    self.ended = true;
                    return Ok(());
                }
                if let Some(e) = self.entry(self.frame) {
                    let (at, odd) = self.word_at(e);
                    if at >= src.position() || at + 4 == src.position() {
                        break (at, odd);
                    }
                }
                self.frame = self.frame.saturating_add(self.stride);
            };
            // It may start in the word read last.
            let mut word = self.word.all;
            if at >= src.position() {
                let ahead = at - src.position();
                let k = orpheus_audio::source::skip(src, ahead);
                if k < ahead || src.available() < 4 {
                    if src.at_end() {
                        self.ended = true;
                        return Ok(());
                    }
                    return Err(Need(((ahead - k) as usize).clamp(4, BURST)));
                }
                word = View::of(src).u32_le(0).unwrap_or(0);
                src.consume(4);
            }
            self.word = Word::from(word, odd);
            self.jump = false;
        }
        if src.available() < 16 && !src.at_end() {
            return Err(Need(16));
        }
        if src.is_empty() {
            // Cut off.
            self.ended = true;
            return Ok(());
        }
        let v = View::of(src);
        let mut b = Bytes::new(v, self.word);
        self.stored = b.u32();
        self.codes = if self.stored >> 31 != 0 { b.u32() } else { 0 };
        self.st.coder = Coder::start(&mut b);
        self.word = b.w;
        let used = v.len() - b.left();
        src.consume(used);
        self.st.long = [Long::zeroed(); 2];
        for s in &mut self.st.short {
            s.start();
        }
        self.crc = u32::MAX;
        self.done = 0;
        self.phase = Phase::Audio;
        Ok(())
    }

    /// The frame is damaged: on to the next known one.
    fn spoil(&mut self) {
        self.sums.frame(false);
        self.fail = true;
        self.jump = true;
        self.frame += 1;
        self.done = 0;
        self.phase = Phase::Next;
    }

    /// Decode the next part of the frame into `buf` (left and right or mono,
    /// native sample values); returns its sample frames.
    fn part(&mut self, src: &mut dyn ByteSource) -> Result<usize, Need> {
        let ch = usize::from(self.head.info.channels);
        let len = self.head.len_of(self.frame);
        let want = ((len - self.done) as usize).min(FRAMES);
        // The frame ends within a word of where the next one starts.
        let end = self.entry(self.frame + 1).unwrap_or(self.head.end);
        let to = self.start.wrapping_add(end).wrapping_add(4);
        let rest = usize::try_from(to.saturating_sub(src.position())).unwrap_or(usize::MAX);
        let avail = src.available();
        if avail < rest.min(PART) && !src.at_end() {
            return Err(Need(rest.min(BURST)));
        }
        let v = View::of(src).take(rest);
        let spare = if v.len() == rest || src.at_end() { 0 } else { FRAME_BYTES };
        let mut b = Bytes::new(v, self.word);
        let silent = self.codes & if ch == 2 { special::SILENCE_2 } else { special::SILENCE_1 };
        let silent = silent == if ch == 2 { special::SILENCE_2 } else { special::SILENCE_1 };
        // Coded channels.
        let coded = match ch {
            _ if silent => 0,
            2 if self.codes & special::SAME == 0 => 2,
            _ => 1,
        };
        let buf = &mut self.buf[..want * ch];
        let n = residuals(&mut self.st.coder, &mut b, buf, want, coded, spare);
        let whole = n.is_none_or(|n| n == want);
        if n.is_some() && whole && self.done as usize + want == len as usize {
            self.st.coder.finish(&mut b);
        }
        let ok = b.filler == 0;
        self.word = b.w;
        let used = v.len() - b.left();
        src.consume(used);
        // (`Some(0)` cannot be: a sample frame's codes fit in the wait above.)
        let n = n.unwrap_or(0);
        if n == 0 || !ok {
            self.spoil();
            return Ok(0);
        }
        self.predict(n, coded);
        if !self.join(n, ch, coded) {
            self.spoil();
            return Ok(0);
        }
        self.done += n as u32;
        if self.done == len {
            if !self.crc >> 1 != self.stored & 0x7FFF_FFFF {
                self.spoil();
                return Ok(0);
            }
            self.sums.frame(true);
            self.phase = Phase::Next;
        }
        Ok(n)
    }

    /// Residuals to samples: `coded` interleaved channels, the difference
    /// first if there are two.
    fn predict(&mut self, n: usize, coded: usize) {
        let State { long, short, .. } = &mut *self.st;
        let buf = &mut self.buf[..n * coded];
        if self.head.taps > 0 {
            for (c, l) in long.iter_mut().enumerate().take(coded) {
                // The mid channel uses the first filter.
                let at = coded - 1 - c;
                l.run(&mut buf[at..], coded, self.head.taps, self.sums.mode == Mode::Wide);
            }
        }
        let [x, y] = short;
        if coded == 2 {
            let mut mid = x.out;
            for f in buf.as_chunks_mut::<2>().0 {
                f[0] = y.next(f[0], mid, &mut self.sums);
                mid = x.next(f[1], f[0], &mut self.sums);
                f[1] = mid;
            }
        } else {
            for s in buf {
                *s = x.next(*s, 0, &mut self.sums);
            }
        }
    }

    /// Channels as they were encoded to native samples of all channels, and
    /// the checksum. False: values no encoder wrote.
    fn join(&mut self, n: usize, ch: usize, coded: usize) -> bool {
        let bits = u32::from(self.head.info.bits);
        let buf = &mut self.buf[..n * ch];
        match (ch, coded) {
            (_, 0) => buf.fill(0),
            (2, 1) => {
                for i in (0..n).rev() {
                    let v = buf[i];
                    buf[2 * i] = v;
                    buf[2 * i + 1] = v;
                }
            }
            (2, _) => {
                for f in buf.as_chunks_mut::<2>().0 {
                    let [y, x] = *f;
                    let l = x.wrapping_sub(y / 2);
                    *f = [l, l.wrapping_add(y)];
                }
            }
            _ => {}
        }
        let mut crc = self.crc;
        let up = 32 - bits;
        let mut ok = true;
        for s in buf {
            // The encoder's arithmetic wraps for 8 and 24 bits.
            let v = *s << up >> up;
            ok &= v == *s || bits != 16;
            *s = v;
            // The file's bytes: 8-bit ones are unsigned.
            let mut bytes = if bits == 8 { v as u32 ^ 0x80 } else { v as u32 };
            for _ in 0..bits / 8 {
                crc = crc_byte(crc, bytes);
                bytes >>= 8;
            }
        }
        self.crc = crc;
        ok
    }

    /// `n` decoded sample frames, the first being number `at`: drop those
    /// before a seek's target, left-justify; returns the samples in `buf`.
    fn output(&mut self, at: u64, n: usize) -> usize {
        let ch = usize::from(self.head.info.channels);
        let skip = usize::try_from(self.from.saturating_sub(at)).map_or(n, |s| s.min(n));
        self.buf.copy_within(skip * ch..n * ch, 0);
        let len = (n - skip) * ch;
        let up = 32 - u32::from(self.head.info.bits);
        if self.head.info.sample == SampleKind::I32 {
            for s in &mut self.buf[..len] {
                *s <<= up;
            }
        } else {
            // Packed in place, two at a time.
            for i in 0..len.div_ceil(2) {
                let a = self.buf[2 * i] << up;
                let b = self.buf.get(2 * i + 1).map_or(0, |&b| b << up);
                self.buf[i] = (a as u32 >> 16 | b as u32 & 0xFFFF_0000) as i32;
            }
        }
        len
    }
}

/// Residuals of `coded` channels into the front of `buf` (which has a
/// sample frame per output frame), as long as more than `spare` bytes are
/// there. Returns the sample frames; `None` if the data is damaged.
fn residuals(
    c: &mut Coder,
    b: &mut Bytes<'_>,
    buf: &mut [i32],
    want: usize,
    coded: usize,
    spare: usize,
) -> Option<usize> {
    if coded == 0 {
        return Some(want);
    }
    let mut n = 0;
    for f in buf[..want * coded].chunks_exact_mut(coded) {
        if b.left() < spare {
            break;
        }
        for (i, s) in f.iter_mut().enumerate() {
            // The difference channel comes first and has the second level.
            *s = c.residual(b, coded - 1 - i)?;
        }
        n += 1;
    }
    Some(n)
}

/// The usual reflected CRC-32, half a byte at a time.
#[inline]
fn crc_byte(crc: u32, byte: u32) -> u32 {
    const T: [u32; 16] = {
        let mut t = [0u32; 16];
        let mut i = 0;
        while i < 16 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 4 {
                c = if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let c = crc ^ byte & 0xFF;
    let c = c >> 4 ^ T[(c & 15) as usize];
    c >> 4 ^ T[(c & 15) as usize]
}

impl<'a> Decoder<'a> for ApeDecoder<'a> {
    const ARENA_MIN: usize = arena_for(0);

    fn inspect(src: &dyn ByteSource, _hint: &ContainerInfo) -> Result<Plan, OpenError> {
        let h = head::parse(src)?;
        Ok(Plan { info: h.info, arena: arena_for(h.frames) })
    }

    fn open(
        src: &mut dyn ByteSource,
        arena: &'a mut [u8],
        _hint: &ContainerInfo,
    ) -> Result<(Self, StreamInfo), OpenError> {
        let head = head::parse(src)?;
        let mut ar = Arena::new(arena);
        let st = ar.one::<State>()?;
        let buf = ar.slice::<i32>(2 * FRAMES)?;
        let table = ar.slice::<u32>((head.frames as usize).min(ENTRIES))?;
        let start = src.position();
        // Only what is buffered for certain.
        src.consume(head.table as usize);
        let d = ApeDecoder {
            st,
            buf,
            table,
            stride: head.frames.div_ceil(ENTRIES as u32).max(1),
            head,
            used: ar.used(),
            start,
            phase: Phase::Table(0),
            frame: 0,
            done: 0,
            codes: 0,
            stored: 0,
            crc: 0,
            word: Word::default(),
            sums: Sums::new(head.sums_open),
            from: 0,
            jump: false,
            fail: false,
            ended: false,
        };
        Ok((d, head.info))
    }

    #[inline(never)]
    fn decode(&mut self, src: &mut dyn ByteSource) -> Result<Step<'_>, DecodeError> {
        let start = src.position();
        loop {
            if self.fail {
                if self.ended && src.available() > 0 {
                    src.consume(1);
                }
                // Every error consumes something (the harness of 07 §3.3
                // counts on it); else it waits for the next frame's start.
                if src.position() > start {
                    self.fail = false;
                    return Err(DecodeError::Corrupt);
                }
            }
            if self.ended || self.phase != Phase::Audio && self.frame >= self.head.frames {
                self.ended = true;
                return Ok(Step::EndOfStream);
            }
            let at = self.head.start_of(self.frame) + u64::from(self.done);
            let step = match self.phase {
                Phase::Table(k) => self.load(src, k).map(|()| 0),
                Phase::Next => self.begin(src).map(|()| 0),
                Phase::Audio => self.part(src),
            };
            let n = match step {
                Ok(n) => n,
                Err(Need(n)) => return Ok(Step::NeedData(n)),
            };
            if n == 0 {
                continue;
            }
            if self.phase == Phase::Next {
                self.frame += 1;
                self.done = 0;
            }
            let len = self.output(at, n);
            if len > 0 {
                return Ok(Step::Pcm(if self.head.info.sample == SampleKind::I32 {
                    PcmBlock::I32(&mut self.buf[..len])
                } else {
                    PcmBlock::I16(&mut arena::as_i16(self.buf)[..len])
                }));
            }
        }
    }

    fn seek(&mut self, src: &mut dyn SeekSource, frame: u64) -> Result<SeekStep, DecodeError> {
        if let Phase::Table(k) = self.phase
            && let Err(Need(n)) = self.load(src, k)
        {
            return Ok(SeekStep::NeedData(n));
        }
        let total = self.head.info.frames.unwrap_or(0);
        let to = frame.min(total);
        self.from = to;
        self.fail = false;
        self.done = 0;
        self.phase = Phase::Next;
        self.ended = to >= total;
        if !self.ended {
            let mut k = (to / u64::from(self.head.frame_len)) as u32;
            k -= k % self.stride;
            let at = loop {
                match self.entry(k) {
                    Some(e) => break e,
                    None => k = k.saturating_sub(self.stride),
                }
            };
            self.frame = k;
            self.jump = true;
            // (In a file that is cut off it may lie behind the end.)
            src.seek(self.word_at(at).0.min(src.len().unwrap_or(u64::MAX)))?;
        }
        Ok(SeekStep::Done(to))
    }

    fn arena_used(&self) -> usize {
        self.used
    }
}
