//! The decoder's cursor over the samples of a track (ISO 14496-12 §8.7).

use orpheus_audio::arena::{self, Arena};
use orpheus_audio::mp4::Mp4Track;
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

/// A run of chunks with the same number of samples (one `stsc` entry).
#[derive(Debug, Clone, Copy, Default)]
struct Run {
    /// Entries read so far (this run is entry `read − 1`).
    read: u32,
    /// The first chunk after it (0-based).
    end: u32,
    /// Samples per chunk.
    per: u32,
    /// Samples before it.
    before: u64,
    start: u32,
}

/// What is being read before the next sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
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
    Nothing,
}

/// The cursor. Tables are read through the decoder's own source, a window
/// at a time.
pub struct Track<'a> {
    info: Mp4Track,
    /// Offset and sample count of the chunks from `first` on.
    chunks: &'a mut [[u32; 2]],
    first: u32,
    have: u32,
    run: Run,
    /// The current chunk, the samples of it already done, and the next
    /// sample's number.
    chunk: u32,
    done: u32,
    sample: u32,
    /// File offset of the next sample.
    at: u64,
    want: Want,
    /// Sizes of the samples from `size_first` on.
    sizes: &'a mut [u32],
    size_first: u32,
    size_have: u32,
    /// The sizes are used (at the start, after a seek, after damage).
    strict: bool,
    /// A frame of this window of sizes was not as long as its entry.
    odd: bool,
    ended: bool,
}

impl<'a> Track<'a> {
    /// A cursor at the first sample.
    pub fn new(info: &Mp4Track, ar: &mut Arena<'a>) -> Result<Self, ArenaFull> {
        let mut t = Self {
            info: *info,
            chunks: ar.slice::<[u32; 2]>(CHUNKS)?,
            first: 0,
            have: 0,
            run: Run::default(),
            chunk: 0,
            done: 0,
            sample: 0,
            at: 0,
            want: Want::Nothing,
            sizes: ar.slice::<u32>(SIZES)?,
            size_first: 0,
            size_have: 0,
            strict: true,
            odd: false,
            ended: false,
        };
        t.seek(0);
        Ok(t)
    }

    /// Number of the next sample.
    #[must_use]
    pub fn sample(&self) -> u32 {
        self.sample
    }

    #[must_use]
    pub fn info(&self) -> &Mp4Track {
        &self.info
    }

    /// Go to sample `n` (the following [`Track::next`] calls find it).
    pub fn seek(&mut self, n: u32) {
        self.run = Run::default();
        self.ended = n >= self.info.samples;
        self.sample = n;
        self.strict = true;
        self.odd = false;
        self.want = Want::Find(n);
    }

    /// Make the read position the start of the next sample.
    pub fn next(&mut self, src: &mut dyn ByteSource) -> Go {
        loop {
            if self.ended || self.sample >= self.info.samples {
                self.ended = true;
                return Go::End;
            }
            if self.want != Want::Nothing {
                if let Some(g) = self.tables(src) {
                    return g;
                }
                continue;
            }
            let Some(&[offset, samples]) =
                self.chunks[..self.have as usize].get(self.chunk.wrapping_sub(self.first) as usize)
            else {
                if self.chunk >= self.info.stco.count {
                    self.ended = true;
                } else {
                    self.window();
                }
                continue;
            };
            if self.done >= samples {
                self.chunk += 1;
                self.done = 0;
                self.at = u64::MAX;
                continue;
            }
            if self.at == u64::MAX {
                self.at = u64::from(offset);
            }
            let size = if !self.strict {
                None
            } else if self.info.fixed_size != 0 {
                Some(self.info.fixed_size)
            } else {
                let k = self.sample.wrapping_sub(self.size_first);
                match self.sizes[..self.size_have as usize].get(k as usize) {
                    Some(&s) => Some(s),
                    None if self.size_have > 0 && !self.odd => {
                        // Every frame was as long as its entry: they
                        // delimit themselves.
                        self.strict = false;
                        None
                    }
                    None => {
                        self.want = Want::Sizes(0);
                        continue;
                    }
                }
            };
            let pos = src.position();
            if pos != self.at {
                match self.at.checked_sub(pos).and_then(|n| usize::try_from(n).ok()) {
                    Some(n) if n <= src.available() => src.consume(n),
                    _ if src.len().is_some_and(|l| self.at >= l) => {
                        self.ended = true;
                        continue;
                    }
                    _ => return Go::Goto(self.at),
                }
            }
            return Go::Ready(size);
        }
    }

    /// The sample at the read position is done: the decoder has consumed
    /// it (`Some(len)`), or could not decode it (`None`: the read position
    /// may be anywhere).
    pub fn done(&mut self, src: &dyn ByteSource, len: Option<u32>) {
        let size = if !self.strict {
            None
        } else if self.info.fixed_size != 0 {
            Some(self.info.fixed_size)
        } else {
            self.sizes.get(self.sample.wrapping_sub(self.size_first) as usize).copied()
        };
        self.done += 1;
        self.sample += 1;
        match (size, len) {
            (Some(s), _) => {
                self.odd |= len != Some(s);
                self.at = self.at.saturating_add(u64::from(s));
            }
            (None, Some(_)) => self.at = src.position(),
            (None, None) => {
                // Where the next sample starts is only in the table.
                self.strict = true;
                self.odd = true;
                self.want = Want::Skip(self.done, 0);
            }
        }
    }

    /// Load the chunks from `self.chunk` on.
    fn window(&mut self) {
        self.first = self.chunk;
        self.have = 0;
        self.want = Want::Counts(0);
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
        let r = self.run;
        if r.read >= t.count {
            return Ok(false);
        }
        let last = r.read + 1 == t.count;
        let v = Self::entry(src, t.pos + 12 * u64::from(r.read), if last { 12 } else { 16 })?;
        let start = v.u32_be(0).unwrap_or(1).saturating_sub(1).max(r.end);
        let next = if last { u32::MAX } else { v.u32_be(12).unwrap_or(1).saturating_sub(1) };
        self.run = Run {
            read: r.read + 1,
            start,
            end: next.clamp(start, self.info.stco.count.max(start)),
            per: v.u32_be(4).unwrap_or(0),
            before: r.before + u64::from(r.per) * u64::from(r.end - r.start),
        };
        Ok(true)
    }

    /// Read on in the tables. `None`: go on.
    fn tables(&mut self, src: &mut dyn ByteSource) -> Option<Go> {
        let r = self.read_tables(src);
        match r {
            Ok(()) => None,
            Err(Go::End) => {
                self.ended = true;
                None
            }
            Err(g) => Some(g),
        }
    }

    fn read_tables(&mut self, src: &dyn ByteSource) -> Result<(), Go> {
        match self.want {
            Want::Find(n) => loop {
                let r = self.run;
                let into = u64::from(n) - r.before.min(u64::from(n));
                let run = u64::from(r.per) * u64::from(r.end - r.start);
                if r.read > 0 && into < run {
                    let c = (into / u64::from(r.per)) as u32;
                    self.chunk = r.start + c;
                    self.done = (into - u64::from(c) * u64::from(r.per)) as u32;
                    self.window();
                    return Ok(());
                }
                if !self.next_run(src)? {
                    return Err(Go::End);
                }
            },
            Want::Counts(mut k) => {
                let total = self.info.stco.count - self.first.min(self.info.stco.count);
                while k < total.min(CHUNKS as u32) {
                    let c = self.first + k;
                    if c >= self.run.end {
                        self.want = Want::Counts(k);
                        if !self.next_run(src)? {
                            break;
                        }
                        continue;
                    }
                    self.chunks[k as usize] = [0, if c >= self.run.start { self.run.per } else { 0 }];
                    k += 1;
                }
                if k == 0 {
                    return Err(Go::End);
                }
                self.have = k;
                self.want = Want::Offsets(0);
            }
            Want::Offsets(mut k) => {
                let e = if self.info.co64 { 8 } else { 4 };
                while k < self.have {
                    self.want = Want::Offsets(k);
                    let v = Self::entry(src, self.info.stco.pos + u64::from(self.first + k) * e, e as usize)?;
                    let (hi, lo) = if e == 8 { (v.u32_be(0), v.u32_be(4)) } else { (Some(0), v.u32_be(0)) };
                    if hi != Some(0) {
                        return Err(Go::End);
                    }
                    self.chunks[k as usize][0] = lo.unwrap_or(0);
                    k += 1;
                }
                self.at = u64::MAX;
                self.want = if self.done > 0 { Want::Skip(self.done, 0) } else { Want::Nothing };
            }
            Want::Skip(mut left, mut sum) => {
                if self.info.fixed_size != 0 {
                    sum = u64::from(left) * u64::from(self.info.fixed_size);
                    left = 0;
                }
                while left > 0 {
                    self.want = Want::Skip(left, sum);
                    let i = self.sample - left;
                    let v = Self::entry(src, self.info.stsz.pos + 4 * u64::from(i), 4)?;
                    sum += u64::from(v.u32_be(0).unwrap_or(0));
                    left -= 1;
                }
                let k = self.chunk.wrapping_sub(self.first) as usize;
                let start = self.chunks[..self.have as usize].get(k).ok_or(Go::End)?[0];
                self.at = u64::from(start) + sum;
                self.size_have = 0;
                self.want = if self.info.fixed_size == 0 { Want::Sizes(0) } else { Want::Nothing };
            }
            Want::Sizes(mut k) => {
                if k == 0 {
                    self.size_first = self.sample;
                    self.odd = false;
                }
                let n = (self.info.samples - self.sample).min(SIZES as u32);
                while k < n {
                    self.want = Want::Sizes(k);
                    let i = self.size_first + k;
                    let v = Self::entry(src, self.info.stsz.pos + 4 * u64::from(i), 4)?;
                    self.sizes[k as usize] = v.u32_be(0).unwrap_or(0);
                    k += 1;
                }
                self.size_have = k;
                self.want = Want::Nothing;
            }
            Want::Nothing => {}
        }
        Ok(())
    }
}
