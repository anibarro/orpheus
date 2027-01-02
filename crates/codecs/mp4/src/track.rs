//! The decoder's cursor over the samples of a track (ISO 14496-12 §8.7).

use orpheus_audio::arena::{self, Arena};
use orpheus_audio::mp4::{Cursor, Mp4Start, Mp4Track, Run, Want};
use orpheus_audio::{ArenaFull, ByteSource, View};

/// Chunk offsets held: a song's worth (chunks of 0.5–1 s).
pub const CHUNKS: usize = 256;
/// Sample sizes held.
pub const SIZES: usize = 256;

/// Arena bytes a [`Track`] takes.
#[must_use]
pub const fn arena_need() -> usize {
    arena::need::<[u32; 2]>(CHUNKS) + arena::need::<u32>(SIZES)
}

/// Where the next sample is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Go {
    /// The read position is at the next sample; its length, when its
    /// table entry was read.
    Ready(Option<u32>),
    /// Wait for this many bytes.
    NeedData(usize),
    /// Move the read position here.
    Goto(u64),
    /// No more samples (or the file ends in the middle of them).
    End,
}

/// The cursor. Tables are read through the decoder's own source, a window
/// at a time.
pub struct Track<'a> {
    info: Mp4Track,
    cur: Cursor,
    /// Offset and sample count of the chunks from `first` on.
    chunks: &'a mut [[u32; 2]],
    /// Sizes of the samples from `size_first` on.
    sizes: &'a mut [u32],
}

impl<'a> Track<'a> {
    /// A cursor at the first sample; `start`: the front of its tables, when
    /// that was read ahead ([`read_start`]).
    pub fn new(info: &Mp4Track, start: Option<&Mp4Start>, ar: &mut Arena<'a>) -> Result<Self, ArenaFull> {
        let mut t = Self {
            info: *info,
            cur: Cursor::default(),
            chunks: ar.slice::<[u32; 2]>(CHUNKS)?,
            sizes: ar.slice::<u32>(SIZES)?,
        };
        if let Some(s) = start {
            t.cur = s.cur;
            for (to, from) in t.chunks.iter_mut().zip(&s.chunks) {
                *to = *from;
            }
            for (to, from) in t.sizes.iter_mut().zip(&s.sizes) {
                *to = *from;
            }
        } else {
            t.seek(0);
        }
        Ok(t)
    }

    /// Number of the next sample.
    #[must_use]
    pub fn sample(&self) -> u32 {
        self.cur.sample
    }

    /// Go to sample `n` (the following [`Track::next`] calls find it).
    pub fn seek(&mut self, n: u32) {
        self.cur.run = Run::default();
        self.cur.ended = n >= self.info.samples;
        self.cur.sample = n;
        self.cur.strict = true;
        self.cur.odd = false;
        self.cur.want = Want::Find(n);
    }

    /// Make the read position the start of the next sample.
    pub fn next(&mut self, src: &mut dyn ByteSource) -> Go {
        loop {
            if self.cur.ended || self.cur.sample >= self.info.samples {
                self.cur.ended = true;
                return Go::End;
            }
            if !matches!(self.cur.want, Want::Nothing) {
                if let Some(g) = self.tables(src) {
                    return g;
                }
                continue;
            }
            let Some(&[offset, samples]) = self.chunks[..self.cur.have as usize]
                .get(self.cur.chunk.wrapping_sub(self.cur.first) as usize)
            else {
                if self.cur.chunk >= self.info.stco.count {
                    self.cur.ended = true;
                } else {
                    self.window();
                }
                continue;
            };
            if self.cur.done >= samples {
                self.cur.chunk += 1;
                self.cur.done = 0;
                self.cur.at = u64::MAX;
                continue;
            }
            if self.cur.at == u64::MAX {
                self.cur.at = u64::from(offset);
            }
            let size = if !self.cur.strict {
                None
            } else if self.info.fixed_size != 0 {
                Some(self.info.fixed_size)
            } else {
                let k = self.cur.sample.wrapping_sub(self.cur.size_first);
                match self.sizes[..self.cur.size_have as usize].get(k as usize) {
                    Some(&s) => Some(s),
                    None if self.cur.size_have > 0 && !self.cur.odd => {
                        // Every frame was as long as its entry: they
                        // delimit themselves.
                        self.cur.strict = false;
                        None
                    }
                    None => {
                        self.cur.want = Want::Sizes(0);
                        continue;
                    }
                }
            };
            let pos = src.position();
            if pos != self.cur.at {
                match self.cur.at.checked_sub(pos).and_then(|n| usize::try_from(n).ok()) {
                    Some(n) if n <= src.available() => src.consume(n),
                    _ if src.len().is_some_and(|l| self.cur.at >= l) => {
                        self.cur.ended = true;
                        continue;
                    }
                    _ => return Go::Goto(self.cur.at),
                }
            }
            return Go::Ready(size);
        }
    }

    /// The sample at the read position is done: the decoder has consumed
    /// it (`Some(len)`), or could not decode it (`None`: the read position
    /// may be anywhere).
    pub fn done(&mut self, src: &dyn ByteSource, len: Option<u32>) {
        let size = if !self.cur.strict {
            None
        } else if self.info.fixed_size != 0 {
            Some(self.info.fixed_size)
        } else {
            self.sizes.get(self.cur.sample.wrapping_sub(self.cur.size_first) as usize).copied()
        };
        self.cur.done += 1;
        self.cur.sample += 1;
        match (size, len) {
            (Some(s), _) => {
                self.cur.odd |= len != Some(s);
                self.cur.at = self.cur.at.saturating_add(u64::from(s));
            }
            (None, Some(_)) => self.cur.at = src.position(),
            (None, None) => {
                // Where the next sample starts is only in the table.
                self.cur.strict = true;
                self.cur.odd = true;
                self.cur.want = Want::Skip(self.cur.done, 0);
            }
        }
    }

    /// Load the chunks from `self.cur.chunk` on.
    fn window(&mut self) {
        self.cur.first = self.cur.chunk;
        self.cur.have = 0;
        self.cur.want = Want::Counts(0);
    }

    /// `n` bytes of a table at `pos`, or what to do for them.
    fn entry(src: &dyn ByteSource, pos: u64, n: usize) -> Result<View<'_>, Go> {
        let off = pos.checked_sub(src.position()).and_then(|o| usize::try_from(o).ok());
        if let Some(off) = off.filter(|&o| o <= src.available()) {
            if let Some(v) = View::of(src).range(off, n) {
                return Ok(v);
            }
            if src.at_end() {
                return Err(Go::End);
            }
            if off == 0 {
                return Err(Go::NeedData(n));
            }
        } else if src.len().is_some_and(|l| pos >= l) {
            return Err(Go::End);
        }
        Err(Go::Goto(pos))
    }

    /// The next `stsc` run. `false`: there is none.
    fn next_run(&mut self, src: &dyn ByteSource) -> Result<bool, Go> {
        let t = self.info.stsc;
        let r = self.cur.run;
        if r.read >= t.count {
            return Ok(false);
        }
        let last = r.read + 1 == t.count;
        let v = Self::entry(src, t.pos + 12 * u64::from(r.read), if last { 12 } else { 16 })?;
        let start = v.u32_be(0).unwrap_or(1).saturating_sub(1).max(r.end);
        let next = if last { u32::MAX } else { v.u32_be(12).unwrap_or(1).saturating_sub(1) };
        self.cur.run = Run {
            read: r.read + 1,
            start,
            end: next.clamp(start, self.info.stco.count.max(start)),
            per: v.u32_be(4).unwrap_or(0),
            before: r.before + u64::from(r.per) * u64::from(r.end - r.start),
        };
        Ok(true)
    }

    /// Read on in the tables. `None`: go on. A function of its own: rare,
    /// and `next` runs for every frame.
    #[inline(never)]
    fn tables(&mut self, src: &mut dyn ByteSource) -> Option<Go> {
        let r = self.read_tables(src);
        match r {
            Ok(()) => None,
            Err(Go::End) => {
                self.cur.ended = true;
                None
            }
            Err(g) => Some(g),
        }
    }

    fn read_tables(&mut self, src: &dyn ByteSource) -> Result<(), Go> {
        match self.cur.want {
            Want::Find(n) => loop {
                let r = self.cur.run;
                let into = u64::from(n) - r.before.min(u64::from(n));
                let run = u64::from(r.per) * u64::from(r.end - r.start);
                if r.read > 0 && into < run {
                    let c = (into / u64::from(r.per)) as u32;
                    self.cur.chunk = r.start + c;
                    self.cur.done = (into - u64::from(c) * u64::from(r.per)) as u32;
                    self.window();
                    return Ok(());
                }
                if !self.next_run(src)? {
                    return Err(Go::End);
                }
            },
            Want::Counts(mut k) => {
                let total = self.info.stco.count - self.cur.first.min(self.info.stco.count);
                while k < total.min(self.chunks.len() as u32) {
                    let c = self.cur.first + k;
                    if c >= self.cur.run.end {
                        self.cur.want = Want::Counts(k);
                        if !self.next_run(src)? {
                            break;
                        }
                        continue;
                    }
                    self.chunks[k as usize] = [0, self.cur.run.per];
                    k += 1;
                }
                if k == 0 {
                    return Err(Go::End);
                }
                self.cur.have = k;
                self.cur.want = Want::Offsets(0);
            }
            Want::Offsets(mut k) => {
                let e = if self.info.co64 { 8 } else { 4 };
                while k < self.cur.have {
                    self.cur.want = Want::Offsets(k);
                    let v =
                        Self::entry(src, self.info.stco.pos + u64::from(self.cur.first + k) * e, e as usize)?;
                    let (hi, lo) = if e == 8 { (v.u32_be(0), v.u32_be(4)) } else { (Some(0), v.u32_be(0)) };
                    if hi != Some(0) {
                        return Err(Go::End);
                    }
                    self.chunks[k as usize][0] = lo.unwrap_or(0);
                    k += 1;
                }
                self.cur.at = u64::MAX;
                self.cur.want = if self.cur.done > 0 { Want::Skip(self.cur.done, 0) } else { Want::Nothing };
            }
            Want::Skip(mut left, mut sum) => {
                if self.info.fixed_size != 0 {
                    sum = u64::from(left) * u64::from(self.info.fixed_size);
                    left = 0;
                }
                while left > 0 {
                    self.cur.want = Want::Skip(left, sum);
                    let i = self.cur.sample - left;
                    let v = Self::entry(src, self.info.stsz.pos + 4 * u64::from(i), 4)?;
                    sum += u64::from(v.u32_be(0).unwrap_or(0));
                    left -= 1;
                }
                let k = self.cur.chunk.wrapping_sub(self.cur.first) as usize;
                let start = self.chunks[..self.cur.have as usize].get(k).ok_or(Go::End)?[0];
                self.cur.at = u64::from(start) + sum;
                self.cur.size_have = 0;
                self.cur.want = if self.info.fixed_size == 0 { Want::Sizes(0) } else { Want::Nothing };
            }
            Want::Sizes(mut k) => {
                if k == 0 {
                    self.cur.size_first = self.cur.sample;
                    self.cur.odd = false;
                }
                let n = (self.info.samples - self.cur.sample).min(self.sizes.len() as u32);
                while k < n {
                    self.cur.want = Want::Sizes(k);
                    let i = self.cur.size_first + k;
                    let v = Self::entry(src, self.info.stsz.pos + 4 * u64::from(i), 4)?;
                    self.sizes[k as usize] = v.u32_be(0).unwrap_or(0);
                    k += 1;
                }
                self.cur.size_have = k;
                self.cur.want = Want::Nothing;
            }
            Want::Nothing => {}
        }
        Ok(())
    }
}

/// The front of the tables of the track `info`, for [`Track::new`], read a
/// window at a time: again with a window at the offset in [`Go::Goto`],
/// until [`Go::Ready`] (then `start.cur.at` is where the sound starts).
/// [`Go::End`], [`Go::NeedData`]: not to be had, the decoder reads them.
pub fn read_start(start: &mut Mp4Start, info: &Mp4Track, src: &mut dyn ByteSource) -> Go {
    let Mp4Start { cur, chunks, sizes } = start;
    if *cur == Cursor::default() {
        cur.strict = true;
        cur.want = Want::Find(0);
    }
    let mut t = Track { info: *info, cur: *cur, chunks, sizes };
    let go = t.next(src);
    *cur = t.cur;
    match go {
        // The tables are read; the sound need not be in this window.
        Go::Goto(_) if matches!(cur.want, Want::Nothing) => Go::Ready(None),
        go => go,
    }
}
