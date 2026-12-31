//! The stream ring with gapless read-ahead (04 §2, §2.2).
//!
//! One byte ring holds the current stream (the file the decoder reads) and,
//! once the reader has read that file to its end, the head of the next one:
//!
//! ```text
//!   ┌────────── current ──────────┐┌──── next ────┐
//!   … rd ··········· wr = end of file│0 ······ nwr │ free …
//! ```
//!
//! The decoder sees only the current stream ([`ByteSource`] and
//! [`SeekSource`] are implemented for it, positions are its file offsets);
//! the next stream's bytes follow it, but for up to 511 bytes left free: a
//! sector of a file lies at a multiple of 512 in the ring, whatever the
//! songs before it. The card's DMA reads into words only, and a sector that
//! does not begin at one costs a command of its own. When the decoder has
//! finished, [`StreamRing::hand_over`] makes the next stream the current one
//! (its offset 0 lies at the first free sector after the last byte): the new
//! decoder opens on bytes that are already there, and the old stream's
//! unread bytes (trailing tags) are dropped.
//!
//! The reader asks [`StreamRing::space`] where to read next: into the
//! current stream until its end, then into the next one. A seek in the
//! current stream drops what was read of the next one (it is read again,
//! from where its reader was, once the current one is at its end again).
//!
//! The next stream can be looked at before the hand-over
//! ([`StreamRing::next_source`]: probe, tag skip, inspect), so that work is
//! done while the current stream still plays.
//!
//! The ring's length must be a power of two. Host-tested here; the firmware
//! wraps it with its card reads (`fw/firmware/src/audio.rs`). No panic
//! paths (each would put this file's path into the resident image).

use crate::source::{ByteSource, SeekSource, SourceError};

/// One stream's part of the ring (offsets are the stream's file offsets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Part {
    rd: u64,
    wr: u64,
    /// The next stream: the offset of its first byte in the ring (it
    /// follows the current stream's last byte). Unused for the current
    /// stream (`base` places it).
    first: u64,
    len: Option<u64>,
    /// The reader reached the end of the file.
    eof: bool,
    /// The read position moved: the reader repositions the file to `wr`.
    reseek: bool,
}

impl Part {
    const fn new(len: Option<u64>) -> Self {
        Self { rd: 0, wr: 0, first: 0, len, eof: false, reseek: false }
    }
}

/// Which stream the reader is to read into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Current,
    Next,
}

/// Where the reader reads next (see [`StreamRing::space`]).
#[derive(Debug)]
pub struct Space<'r> {
    pub target: Target,
    /// Set the file's position here before reading (after a seek).
    pub seek: Option<u64>,
    /// Free, contiguous bytes of the ring for the read.
    pub buf: &'r mut [u8],
}

pub struct StreamRing<'a> {
    buf: &'a mut [u8],
    mask: u64,
    /// Ring counter of the current stream's offset 0 (the counters only
    /// grow; a byte lives at `counter & mask`).
    base: u64,
    cur: Part,
    /// Where the current file's media data ends ([`StreamRing::limit`];
    /// `u64::MAX`: with the file).
    limit: u64,
    next: Option<Part>,
}

impl<'a> StreamRing<'a> {
    /// A ring over `buf`; only its largest power-of-two prefix is used.
    /// Starts with an empty current stream at its end (nothing to read).
    #[must_use]
    pub fn new(buf: &'a mut [u8]) -> Self {
        // The top bit of the length (no panic paths: this runs in the
        // firmware's audio task).
        let ones = usize::MAX.checked_shr(buf.len().leading_zeros()).unwrap_or(0);
        let cap = ones - (ones >> 1);
        let buf = buf.get_mut(..cap).unwrap_or_default();
        let mut cur = Part::new(Some(0));
        cur.eof = true;
        Self { mask: (cap as u64).wrapping_sub(1), buf, base: 0, cur, limit: u64::MAX, next: None }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// A new current stream of `len` bytes from offset 0; the ring is
    /// emptied and a next stream forgotten. The next [`Space::seek`] asks
    /// for offset 0: the file may have been read before.
    pub fn reset(&mut self, len: Option<u64>) {
        self.base = 0;
        self.cur = Part { reseek: true, ..Part::new(len) };
        self.limit = u64::MAX;
        self.next = None;
    }

    /// Lend the ring's memory to a source that plays without a stream
    /// (the synthesiser, SYN-3): the ring is emptied first — an empty
    /// current stream at its end, as [`StreamRing::new`] leaves it, and no
    /// next stream — so whatever the borrower writes is never read as
    /// stream data. Call [`StreamRing::reset`] before the next stream.
    pub fn lend(&mut self) -> &mut [u8] {
        self.reset(Some(0));
        self.cur.eof = true;
        self.cur.reseek = false;
        &mut *self.buf
    }

    /// The ring's memory itself, for as long as the ring is not used
    /// (another task borrows the pool, RAM-1). Until a new ring is made
    /// from it this one has no room and is at its end: every read finds
    /// nothing.
    pub fn take_buf(&mut self) -> &'a mut [u8] {
        let buf = core::mem::take(&mut self.buf);
        *self = Self::new(&mut []);
        buf
    }

    /// The reader has read the current stream to its end.
    #[must_use]
    pub fn eof(&self) -> bool {
        self.cur.eof
    }

    /// The join is near: the current stream is read to its end and a next
    /// one follows it. What is left plays from the ring (its capacity at
    /// most), so this needs no length; a seek back or
    /// [`StreamRing::cancel_next`] ends it.
    #[must_use]
    pub fn tail(&self) -> bool {
        self.eof() && self.has_next()
    }

    /// Bytes of the current stream's file the reader has not read yet.
    #[must_use]
    pub fn file_left(&self) -> Option<u64> {
        self.stop().map(|l| l.saturating_sub(self.cur.wr))
    }

    /// The current stream's media data ends at `end`, before the end of
    /// its file (an MP4 whose `moov` comes last): from positions before it
    /// the reader stops there, so the next stream is read ahead right
    /// after the media data (AU-10). Positions beyond it (the sample
    /// tables) are read as usual.
    pub fn limit(&mut self, end: Option<u64>) {
        self.limit = end.unwrap_or(u64::MAX);
    }

    /// Where the reader stops: the media's end while the read position is
    /// before it, else the file's.
    fn stop(&self) -> Option<u64> {
        if self.cur.rd < self.limit && self.limit != u64::MAX { Some(self.limit) } else { self.cur.len }
    }

    /// The current stream's read position moved and the reader has not
    /// read from the new position yet.
    #[must_use]
    pub fn reseek_pending(&self) -> bool {
        self.cur.reseek
    }

    /// Move the current stream's read position to `pos` (skipping a tag
    /// larger than what is buffered): the ring is emptied, the reader reads
    /// from `pos` next.
    pub fn skip_to(&mut self, pos: u64) {
        self.cur.rd = pos;
        self.cur.wr = pos;
        self.cur.eof = self.stop().is_some_and(|l| pos >= l);
        self.cur.reseek = true;
        self.drop_next_data();
    }

    /// The bytes of the next stream are no longer where they were (the
    /// current stream's end moved): read them again from its read position.
    fn drop_next_data(&mut self) {
        if let Some(n) = &mut self.next {
            *n = Part { rd: n.rd, wr: n.rd, first: n.rd, reseek: true, ..Part::new(n.len) };
            n.eof = n.len.is_some_and(|l| n.rd >= l);
        }
    }

    // ------------------------------------------------------- next stream

    /// Read ahead into a next stream of `len` bytes (from its offset 0)
    /// after the current one; replaces any next stream.
    pub fn begin_next(&mut self, len: Option<u64>) {
        self.next = Some(Part::new(len));
    }

    /// Forget the next stream (its bytes are dropped).
    pub fn cancel_next(&mut self) {
        self.next = None;
    }

    #[must_use]
    pub fn has_next(&self) -> bool {
        self.next.is_some()
    }

    /// Bytes of the next stream in the ring.
    #[must_use]
    pub fn next_buffered(&self) -> usize {
        self.next.map_or(0, |n| (n.wr - n.rd) as usize)
    }

    /// Bytes from `counter` on, `n` of them, as one or two slices.
    fn view(&self, counter: u64, n: usize) -> Option<(&[u8], &[u8])> {
        let start = (counter & self.mask) as usize;
        let first = n.min(self.buf.len() - start);
        Some((self.buf.get(start..start + first)?, self.buf.get(..n - first)?))
    }

    /// Make the next stream the current one: its read position stays where
    /// [`StreamRing::next_source`] left it (offset 0 if untouched), what it
    /// has buffered stays; the old stream's unread bytes are dropped. False
    /// (nothing changes) without a next stream.
    pub fn hand_over(&mut self) -> bool {
        let Some(n) = self.next.take() else { return false };
        self.base = self.next_counter(&n, n.first).wrapping_sub(n.first);
        self.cur = Part { first: 0, ..n };
        self.limit = u64::MAX;
        true
    }

    /// The next stream as a byte source (probe, tag skip, inspect before
    /// the hand-over). Consuming does not free ring space; the bytes stay
    /// until the hand-over.
    pub fn next_source(&mut self) -> Option<NextSource<'_, 'a>> {
        self.next.is_some().then_some(NextSource { r: self })
    }

    /// Bytes left free between the current stream's last one and the next
    /// stream's first, so that the sectors of its file lie at multiples of
    /// 512 (module docs; in a tiny ring of a quarter of it). The same as
    /// long as the next stream has bytes here: the current one is at its end.
    fn pad(&self, n: &Part) -> u64 {
        n.first.wrapping_sub(self.base).wrapping_sub(self.cur.wr) & (self.mask >> 2) & 511
    }

    /// Ring counter of the next stream's offset `o`.
    fn next_counter(&self, n: &Part, o: u64) -> u64 {
        self.base.wrapping_add(self.cur.wr).wrapping_add(self.pad(n)).wrapping_add(o - n.first)
    }

    // ------------------------------------------------------------ reader

    fn used(&self) -> u64 {
        (self.cur.wr - self.cur.rd)
            + self.next.map_or(0, |n| if n.wr > n.first { self.pad(&n) + (n.wr - n.first) } else { 0 })
    }

    /// Where the reader reads next: free space of at least `min` bytes (a
    /// read at the ring's end may be shorter: the contiguous part), at most
    /// `max`; into the current stream until its end, then into the next
    /// one. `None`: nothing to read, or no room. Clears the target's
    /// pending reseek (returned in [`Space::seek`]).
    pub fn space(&mut self, min: usize, max: usize) -> Option<Space<'_>> {
        self.space_in(min, max, true)
    }

    /// [`StreamRing::space`], into the next stream only if `next` (the
    /// firmware holds its read-ahead back while the DAC is short of data).
    pub fn space_in(&mut self, min: usize, max: usize, next: bool) -> Option<Space<'_>> {
        let left = if self.cur.rd < self.limit { self.limit.saturating_sub(self.cur.wr) } else { u64::MAX };
        if left == 0 {
            self.cur.eof = true;
        }
        if self.cur.eof {
            // Nothing more is read from the current file: no reposition.
            self.cur.reseek = false;
        }
        let (target, counter, pad) = if !self.cur.eof {
            (Target::Current, self.base.wrapping_add(self.cur.wr), 0)
        } else {
            let n = self.next.filter(|n| next && !n.eof)?;
            (Target::Next, self.next_counter(&n, n.wr), if n.wr > n.first { 0 } else { self.pad(&n) })
        };
        let cap = self.buf.len() as u64;
        let free = cap.saturating_sub(self.used() + pad);
        if free < min.max(1) as u64 {
            return None;
        }
        let start = (counter & self.mask) as usize;
        let n = (free as usize).min(self.buf.len() - start).min(max.max(1));
        let n = if target == Target::Current { n.min(usize::try_from(left).unwrap_or(n)) } else { n };
        let part = match target {
            Target::Current => &mut self.cur,
            Target::Next => self.next.as_mut()?,
        };
        let seek = core::mem::take(&mut part.reseek).then_some(part.wr);
        Some(Space { target, seek, buf: self.buf.get_mut(start..start + n)? })
    }

    /// `n` bytes were read into the space [`StreamRing::space`] gave for
    /// `t`.
    pub fn wrote(&mut self, t: Target, n: usize) {
        let room = self.buf.len() as u64 - self.used();
        let n = (n as u64).min(room);
        match t {
            Target::Current => {
                self.cur.wr += n;
                // The end is known with the last byte, not with the next
                // read: there may be no room for one, and a decoder that
                // waits for more is told so now.
                self.cur.eof = self.stop().is_some_and(|l| self.cur.wr >= l);
            }
            Target::Next => {
                if let Some(p) = &mut self.next {
                    p.wr += n;
                }
            }
        }
    }

    /// The reader reached the end of `t`'s file (or cannot read it).
    pub fn end(&mut self, t: Target) {
        match t {
            Target::Current => self.cur.eof = true,
            Target::Next => {
                if let Some(p) = &mut self.next {
                    p.eof = true;
                }
            }
        }
    }
}

impl ByteSource for StreamRing<'_> {
    fn peek(&self, n: usize) -> Option<(&[u8], &[u8])> {
        if self.available() < n {
            return None;
        }
        self.view(self.base.wrapping_add(self.cur.rd), n)
    }
    fn available(&self) -> usize {
        (self.cur.wr - self.cur.rd) as usize
    }
    fn consume(&mut self, n: usize) {
        self.cur.rd += n.min(self.available()) as u64;
    }
    fn position(&self) -> u64 {
        self.cur.rd
    }
    fn len(&self) -> Option<u64> {
        self.cur.len
    }
    fn at_end(&self) -> bool {
        self.cur.eof
    }
}

/// The next stream of a [`StreamRing`] ([`StreamRing::next_source`]).
pub struct NextSource<'r, 'a> {
    r: &'r mut StreamRing<'a>,
}

impl NextSource<'_, '_> {
    fn part(&self) -> Part {
        self.r.next.unwrap_or(Part::new(Some(0)))
    }

    /// Move the read position to `pos` (a tag larger than what is
    /// buffered): what was read is dropped, the reader goes on from `pos`.
    pub fn skip_to(&mut self, pos: u64) {
        if let Some(n) = &mut self.r.next {
            n.rd = pos;
            n.wr = pos;
            n.first = pos;
            n.eof = n.len.is_some_and(|l| pos >= l);
            n.reseek = true;
        }
    }
}

impl ByteSource for NextSource<'_, '_> {
    fn peek(&self, n: usize) -> Option<(&[u8], &[u8])> {
        let p = self.r.next.as_ref()?;
        if ((p.wr - p.rd) as usize) < n {
            return None;
        }
        self.r.view(self.r.next_counter(p, p.rd), n)
    }
    fn available(&self) -> usize {
        let p = self.part();
        (p.wr - p.rd) as usize
    }
    fn consume(&mut self, n: usize) {
        let a = self.available() as u64;
        if let Some(p) = &mut self.r.next {
            p.rd += (n as u64).min(a);
        }
    }
    fn position(&self) -> u64 {
        self.part().rd
    }
    fn len(&self) -> Option<u64> {
        self.part().len
    }
    fn at_end(&self) -> bool {
        self.part().eof
    }
}

/// A seek empties the ring; the reader refills it from the new position.
impl SeekSource for StreamRing<'_> {
    fn seek(&mut self, pos: u64) -> Result<(), SourceError> {
        let len = self.cur.len.ok_or(SourceError::NotSeekable)?;
        if pos > len {
            return Err(SourceError::OutOfRange);
        }
        self.skip_to(pos);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// Files behind the ring, read the way the firmware reads them.
    struct Files<'d> {
        cur: &'d [u8],
        next: Option<&'d [u8]>,
        pos: [usize; 2],
        chunk: usize,
    }

    impl Files<'_> {
        /// One `fill`: read until the ring is full or nothing is left.
        fn fill(&mut self, r: &mut StreamRing<'_>) {
            while let Some(sp) = r.space(1, self.chunk) {
                let (i, data) = match sp.target {
                    Target::Current => (0, self.cur),
                    Target::Next => (1, self.next.unwrap()),
                };
                if let Some(p) = sp.seek {
                    self.pos[i] = p as usize;
                }
                let n = sp.buf.len().min(data.len() - self.pos[i].min(data.len()));
                sp.buf[..n].copy_from_slice(&data[self.pos[i]..self.pos[i] + n]);
                let t = sp.target;
                self.pos[i] += n;
                if n == 0 { r.end(t) } else { r.wrote(t, n) }
            }
        }

        fn hand_over(&mut self, r: &mut StreamRing<'_>) {
            assert!(r.hand_over());
            self.cur = self.next.take().unwrap();
            self.pos = [self.pos[1], 0];
        }
    }

    fn data(n: usize, salt: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(salt ^ (i >> 8) as u8)).collect()
    }

    /// 2026-12-31 (by a test of FLAC-8192): the last bytes of a file filled
    /// the ring but for less than a sector. The end was seen only by the next
    /// read, which found no room; when the decoder had used most of the ring
    /// at once and asked for more, that read brought nothing, and the
    /// firmware ended the song some KB early: "stream needs a larger ring".
    #[test]
    fn regress_the_end_of_a_file_was_not_known_with_its_last_byte() {
        for (len, limit) in [(1000, None), (5000, Some(1000))] {
            let mut buf = [0u8; 1024];
            let mut r = StreamRing::new(&mut buf);
            r.reset(Some(len));
            r.limit(limit);
            for n in [600, 400] {
                assert!(!r.eof());
                assert!(r.space(1, 600).is_some_and(|s| s.buf.len() >= n));
                r.wrote(Target::Current, n);
            }
            assert!(r.eof() && r.space(512, 1024).is_none(), "{limit:?}");
            r.consume(900);
            assert!(r.at_end() && r.available() == 100);
        }
        // Without a length only a read that finds nothing tells.
        let mut buf = [0u8; 1024];
        let mut r = StreamRing::new(&mut buf);
        r.reset(None);
        r.wrote(Target::Current, 1000);
        assert!(!r.eof());
    }

    /// Bug (2026-12-26): every thumbnail in Pictures was the broken-picture
    /// sign. The file had been searched for the camera's own thumbnail, and
    /// after `reset` the ring read on from there instead of from offset 0.
    /// The second try at a folder's cover (without the big copy) had the
    /// same fault.
    #[test]
    fn regress_reset_read_on_from_where_the_file_was() {
        let d = data(300, 5);
        let mut buf = [0u8; 256];
        let mut r = StreamRing::new(&mut buf);
        let mut f = Files { cur: &d, next: None, pos: [77, 0], chunk: 64 };
        for _ in 0..2 {
            r.reset(Some(d.len() as u64));
            f.fill(&mut r);
            assert_eq!(r.position(), 0);
            let (a, b) = r.peek(200).unwrap();
            assert_eq!([a, b].concat(), d[..200]);
        }
        // Lent out: at its end, nothing to go back to.
        r.lend();
        assert!(r.eof() && !r.reseek_pending());
    }

    /// Bug (the player, 50c96709, 2026-12-31): after a gapless join an ALAC
    /// of 1.9 Mbit/s had 72 to 92 frames of sound left again and again at
    /// 288 MHz, where the song before it kept 350 and more at 144. The next
    /// file lay in the ring behind the last byte of the one before it, for
    /// three of four lengths at no multiple of 4: the card's DMA cannot read
    /// there, and every sector became a command and a copy of its own
    /// (`yoton_bsp::card`, `dma_ok`), until the end of the song.
    #[test]
    fn regress_a_song_after_a_join_was_read_sector_by_sector() {
        let songs: Vec<Vec<u8>> =
            [9_001, 20_002, 40_003, 30_512, 7_777].iter().zip(1..).map(|(&n, k)| data(n, k)).collect();
        for skip in [0u64, 1_000, 5_001] {
            let mut buf = std::vec![0u8; 4096];
            let start = buf.as_ptr() as usize;
            let mut r = StreamRing::new(&mut buf);
            r.reset(Some(songs[0].len() as u64));
            for (k, a) in songs.iter().enumerate() {
                let b = songs.get(k + 1);
                if let Some(b) = b {
                    r.begin_next(Some(b.len() as u64));
                    // An MP4's sound begins somewhere in the file.
                    r.next_source().unwrap().skip_to(skip);
                }
                let (mut pos, mut out) = ([r.cur.wr as usize, 0], Vec::new());
                let from = r.position() as usize;
                loop {
                    while let Some(sp) = r.space(512, 4096) {
                        let i = usize::from(sp.target == Target::Next);
                        pos[i] = sp.seek.map_or(pos[i], |p| p as usize);
                        let at = sp.buf.as_ptr() as usize - start;
                        assert_eq!(at % 512, pos[i] % 512, "song {k}, {:?} at {}", sp.target, pos[i]);
                        let d = if i == 0 { a } else { b.unwrap() };
                        let n = sp.buf.len().min(d.len() - pos[i]);
                        sp.buf[..n].copy_from_slice(&d[pos[i]..pos[i] + n]);
                        let t = sp.target;
                        pos[i] += n;
                        if n == 0 { r.end(t) } else { r.wrote(t, n) }
                    }
                    let n = r.available().min(700);
                    if n == 0 {
                        break;
                    }
                    let (x, y) = r.peek(n).unwrap();
                    out.extend([x, y].concat());
                    r.consume(n);
                }
                assert!(r.at_end() && out == a[from..], "song {k}");
                assert_eq!(r.hand_over(), b.is_some());
            }
        }
    }

    /// Consume everything of the current stream in `step`-byte reads.
    fn drain(r: &mut StreamRing<'_>, f: &mut Files<'_>, step: usize, out: &mut Vec<u8>) {
        loop {
            f.fill(r);
            let n = r.available().min(step);
            if n == 0 && r.at_end() {
                return;
            }
            let (a, b) = r.peek(n).unwrap();
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            r.consume(n);
        }
    }

    #[test]
    fn two_streams_back_to_back() {
        for (la, lb, step, chunk) in
            [(5000, 7000, 100, 512), (4096, 4096, 1000, 4096), (1, 3, 7, 3), (0, 9000, 33, 700)]
        {
            let (a, b) = (data(la, 1), data(lb, 2));
            let mut buf = std::vec![0u8; 1024];
            let mut r = StreamRing::new(&mut buf);
            r.reset(Some(la as u64));
            let mut f = Files { cur: &a, next: None, pos: [0, 0], chunk };
            let mut out = Vec::new();
            // Read A until its reader is at the end, then prefetch B.
            while !r.eof() {
                f.fill(&mut r);
                let n = r.available().min(step);
                let (x, y) = r.peek(n).unwrap();
                out.extend_from_slice(x);
                out.extend_from_slice(y);
                r.consume(n);
            }
            r.begin_next(Some(lb as u64));
            f.next = Some(&b);
            drain(&mut r, &mut f, step, &mut out);
            assert_eq!(out, a, "A alone, no byte of B");
            assert!(r.next_buffered() > 0 || lb == 0);
            f.hand_over(&mut r);
            assert_eq!(r.position(), 0);
            assert_eq!(r.len(), Some(lb as u64));
            let mut out = Vec::new();
            drain(&mut r, &mut f, step, &mut out);
            assert_eq!(out, b);
        }
    }

    /// Bug (measured 2026-12-30 on `ac26c5d4`): the clock rose before a
    /// join only for songs whose length is known, not for Vorbis
    /// (`orpheus_power::governor::tail_floor`). The tail needs none: it is
    /// there for what the ring holds before the end, and gone after a seek
    /// back, without a next song, and after the hand-over.
    #[test]
    fn regress_join_tail_needs_no_length() {
        let (a, b) = (data(5000, 1), data(7000, 2));
        let mut buf = std::vec![0u8; 1024];
        let mut r = StreamRing::new(&mut buf);
        r.reset(Some(5000));
        let mut f = Files { cur: &a, next: Some(&b), pos: [0, 0], chunk: 512 };
        // The next song is announced long before the end (256 KiB).
        r.begin_next(Some(7000));
        let mut from = None;
        while !r.at_end() {
            f.fill(&mut r);
            if r.tail() && from.is_none() {
                from = Some(r.position());
            }
            assert_eq!(r.tail(), from.is_some(), "once there, it stays to the end");
            r.consume(r.available().min(100));
        }
        assert!(from.is_some_and(|p| (5000 - 1024..5000).contains(&p)), "{from:?}");
        // The next song cancelled, then another one; the last of the list.
        r.cancel_next();
        assert!(!r.tail());
        r.begin_next(Some(7000));
        assert!(r.tail());
        // A seek back, and to the end again.
        r.seek(1000).unwrap();
        assert!(!r.tail());
        f.fill(&mut r);
        assert!(!r.tail());
        r.seek(4900).unwrap();
        f.fill(&mut r);
        assert!(r.tail());
        // The next song's own start is no tail.
        f.hand_over(&mut r);
        assert!(!r.tail());
        r.begin_next(Some(10));
        assert!(!r.tail());
    }

    /// The memory lent to the synthesiser is the whole ring; afterwards
    /// the ring reads nothing until the next stream, whatever was written
    /// into it, and a stream read after it is intact.
    #[test]
    fn lent_memory_is_never_read_as_stream_data() {
        let a = data(3000, 5);
        let mut buf = std::vec![0u8; 1024];
        let mut r = StreamRing::new(&mut buf);
        r.reset(Some(a.len() as u64));
        let mut f = Files { cur: &a, next: None, pos: [0, 0], chunk: 300 };
        f.fill(&mut r);
        r.begin_next(Some(10));
        let lent = r.lend();
        assert_eq!(lent.len(), 1024);
        lent.fill(0xEE);
        assert_eq!(r.available(), 0);
        assert!(r.at_end() && r.eof());
        assert_eq!(r.next_buffered(), 0);
        assert!(!r.hand_over(), "no next stream after a lend");
        r.reset(Some(a.len() as u64));
        let mut f = Files { cur: &a, next: None, pos: [0, 0], chunk: 300 };
        let mut out = Vec::new();
        drain(&mut r, &mut f, 77, &mut out);
        assert_eq!(out, a);
    }

    #[test]
    fn hand_over_drops_unread_tail() {
        let (a, b) = (data(3000, 3), data(2000, 4));
        let mut buf = std::vec![0u8; 4096];
        let mut r = StreamRing::new(&mut buf[..3000]);
        assert_eq!(r.capacity(), 2048);
        r.reset(Some(3000));
        let mut f = Files { cur: &a, next: Some(&b), pos: [0, 0], chunk: 4096 };
        r.begin_next(Some(2000));
        f.fill(&mut r);
        assert_eq!(r.available(), 2048);
        assert!(!r.eof());
        while r.position() < 2900 {
            let n = r.available().min(2900 - r.position() as usize);
            r.consume(n);
            f.fill(&mut r);
        }
        assert!(r.eof());
        // 100 bytes of A left (a trailing tag) when the decoder ends.
        assert_eq!(r.available(), 100);
        // A's end at 3000 and the 72 bytes to the next sector.
        assert_eq!(r.next_buffered(), 2048 - 100 - 72);
        f.hand_over(&mut r);
        let mut out = Vec::new();
        drain(&mut r, &mut f, 64, &mut out);
        assert_eq!(out, b);
    }

    #[test]
    fn seek_in_current_rereads_next() {
        let (a, b) = (data(6000, 5), data(5000, 6));
        let mut buf = std::vec![0u8; 2048];
        let mut r = StreamRing::new(&mut buf);
        r.reset(Some(6000));
        let mut f = Files { cur: &a, next: Some(&b), pos: [0, 0], chunk: 300 };
        r.begin_next(Some(5000));
        let mut sink = Vec::new();
        while r.next_buffered() == 0 {
            f.fill(&mut r);
            let n = r.available().min(500);
            r.consume(n);
        }
        // Seek back in A: B's bytes are gone and read again later.
        r.seek(100).unwrap();
        assert_eq!(r.next_buffered(), 0);
        assert!(r.has_next());
        drain(&mut r, &mut f, 77, &mut sink);
        assert_eq!(sink, a[100..]);
        f.hand_over(&mut r);
        let mut out = Vec::new();
        drain(&mut r, &mut f, 77, &mut out);
        assert_eq!(out, b);
    }

    #[test]
    fn next_stream_read_and_skipped_before_the_hand_over() {
        let (a, b) = (data(5000, 8), data(9000, 9));
        let mut buf = std::vec![0u8; 2048];
        let mut r = StreamRing::new(&mut buf);
        r.reset(Some(5000));
        let mut f = Files { cur: &a, next: Some(&b), pos: [0, 0], chunk: 700 };
        r.begin_next(Some(9000));
        let mut out = Vec::new();
        while r.next_buffered() < 300 {
            f.fill(&mut r);
            let n = r.available().min(400);
            let (x, y) = r.peek(n).unwrap();
            out.extend_from_slice(x);
            out.extend_from_slice(y);
            r.consume(n);
        }
        {
            // A 100-byte tag consumed, then a skip past what is buffered.
            let mut n = r.next_source().unwrap();
            let (x, y) = n.peek(100).unwrap();
            assert_eq!([x, y].concat(), b[..100]);
            n.consume(100);
            assert_eq!(n.position(), 100);
            n.skip_to(4000);
            assert_eq!(n.available(), 0);
        }
        // A seek in the current stream keeps the next stream's position.
        r.seek(out.len() as u64).unwrap();
        loop {
            f.fill(&mut r);
            let n = r.available().min(333);
            if n == 0 && r.at_end() {
                break;
            }
            let (x, y) = r.peek(n).unwrap();
            out.extend_from_slice(x);
            out.extend_from_slice(y);
            r.consume(n);
        }
        assert_eq!(out, a);
        {
            let n = r.next_source().unwrap();
            assert_eq!(n.position(), 4000);
            let k = n.available().min(50);
            let (x, y) = n.peek(k).unwrap();
            assert_eq!([x, y].concat(), b[4000..4000 + k]);
        }
        f.hand_over(&mut r);
        assert_eq!(r.position(), 4000);
        let mut rest = Vec::new();
        drain(&mut r, &mut f, 123, &mut rest);
        assert_eq!(rest, b[4000..]);
    }

    /// An MP4 with its `moov` behind the media data: the tables are read,
    /// then the media, and the next stream follows the media's end.
    #[test]
    fn next_stream_follows_the_media_not_the_file() {
        let (a, b) = (data(9000, 3), data(5000, 9));
        let mut buf = [0u8; 2048];
        let mut r = StreamRing::new(&mut buf);
        r.reset(Some(9000));
        r.limit(Some(6000));
        let mut f = Files { cur: &a, next: Some(&b), pos: [0, 0], chunk: 512 };
        // The tables at 7000: read to the end of the file.
        r.skip_to(7000);
        assert_eq!(r.file_left(), Some(2000));
        f.fill(&mut r);
        assert_eq!(r.peek(4).unwrap().0, &a[7000..7004]);
        // The media from 1000: up to 6000 only, then the next stream.
        r.skip_to(1000);
        assert_eq!(r.file_left(), Some(5000));
        r.begin_next(Some(5000));
        let mut out = Vec::new();
        drain(&mut r, &mut f, 100, &mut out);
        assert_eq!(out, a[1000..6000]);
        assert!(r.eof() && r.next_buffered() > 0);
        // Back to a table from there, and again to the media's last bytes.
        r.skip_to(6500);
        assert!(!r.eof());
        f.fill(&mut r);
        assert_eq!(r.peek(2).unwrap().0, &a[6500..6502]);
        r.skip_to(5990);
        out.clear();
        drain(&mut r, &mut f, 100, &mut out);
        assert_eq!(out, a[5990..6000]);
        f.hand_over(&mut r);
        out.clear();
        drain(&mut r, &mut f, 100, &mut out);
        assert_eq!(out, b);
    }

    #[test]
    fn skip_and_cancel() {
        let a = data(10_000, 7);
        let mut buf = std::vec![0u8; 1024];
        let mut r = StreamRing::new(&mut buf);
        r.reset(Some(10_000));
        let mut f = Files { cur: &a, next: None, pos: [0, 0], chunk: 512 };
        f.fill(&mut r);
        r.skip_to(9_000);
        assert!(r.reseek_pending() && r.available() == 0);
        assert_eq!(r.file_left(), Some(1_000));
        let mut out = Vec::new();
        drain(&mut r, &mut f, 100, &mut out);
        assert_eq!(out, a[9_000..]);
        r.begin_next(Some(5));
        // Held back: no space is offered for the next stream (its pending
        // reposition stays).
        assert!(r.space_in(1, 100, false).is_none());
        r.cancel_next();
        assert!(!r.hand_over());
        r.skip_to(20_000);
        assert!(r.eof());
        assert!(r.space(1, 100).is_none());
    }

    /// RAM-1: while the ring's memory is lent to another task the ring is
    /// empty, has no room and is at its end, whatever it held before; a
    /// ring made from the memory that came back plays.
    #[test]
    fn a_ring_without_its_memory_reads_nothing() {
        let mut buf = [7u8; 64];
        let mut r = StreamRing::new(&mut buf);
        r.reset(Some(100));
        let n = r.space(1, 64).unwrap().buf.len();
        r.wrote(Target::Current, n);
        r.begin_next(Some(5));
        let mem = r.take_buf();
        assert_eq!(mem.len(), 64);
        assert_eq!((r.capacity(), r.available(), r.eof(), r.has_next()), (0, 0, true, false));
        assert!(r.space(1, 64).is_none());
        r.reset(Some(3));
        assert!(r.space(1, 64).is_none(), "no room, not even for a new stream");
        r.wrote(Target::Current, 9);
        assert!(r.peek(1).is_none());
        assert_eq!(r.lend().len(), 0);
        assert_eq!(r.take_buf().len(), 0);
        let mut r = StreamRing::new(mem);
        r.reset(Some(3));
        assert_eq!(r.space(1, 64).unwrap().buf.len(), 64);
    }
}
