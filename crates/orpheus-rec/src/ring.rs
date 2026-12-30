//! The write-behind ring between the encoder and the card (04 §5.2): only
//! the indices; the bytes are the caller's (RAM the card's DMA can read).
//!
//! The ring carries the file from its first byte (the header first), so a
//! byte's ring position less the file's start is its file offset. A new file
//! can follow in the same ring ([`WriteBehind::cut`]): it starts at the next
//! whole sector, and the writes stop at the seam until the card has the new
//! file open ([`WriteBehind::go_on`]). Writes start at the oldest
//! unwritten byte, are whole 512-byte sectors (the ring's capacity is a
//! multiple of 512, so a write never starts mid-sector), end at multiples of
//! a quarter of a chunk and are at most two chunks long. They are issued
//! when [`WriteBehind::chunk`] bytes wait in one piece, or when the oldest
//! byte has waited [`WriteBehind::max_wait_ms`] (latency bound), or when
//! the file is closing (then the last partial sector goes too). A write in
//! flight keeps its bytes: the producer only ever sees [`WriteBehind::free`]
//! bytes, so it never overwrites what the card's DMA is reading.

/// Card sector.
pub const SECTOR: usize = 512;

/// One write to issue: `len` bytes from ring offset `at`, file offset
/// `file_at`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Write {
    pub at: usize,
    pub len: usize,
    pub file_at: u64,
}

/// Writes end at multiples of this in the ring, whose length is one too:
/// no write is cut short at its end.
const fn line(chunk: usize) -> usize {
    let n = chunk / 4 / SECTOR * SECTOR;
    if n == 0 { SECTOR } else { n }
}

/// The ring's indices.
#[derive(Clone, Copy, Debug)]
pub struct WriteBehind {
    cap: usize,
    chunk: usize,
    max_wait_ms: u32,
    /// Bytes produced (file offset of the next byte).
    head: u64,
    /// Bytes written to the card.
    tail: u64,
    /// Where the file being produced starts, and the one being written.
    start: u64,
    from: u64,
    /// The end of the file being written, if another one follows.
    seam: Option<u64>,
    /// The write in flight (from `tail`).
    flight: usize,
    /// When the oldest unwritten byte was produced.
    oldest_ms: Option<u64>,
    /// Highest fill seen.
    peak: usize,
}

impl WriteBehind {
    /// `chunk` is rounded down to whole sectors (`chunk` ≤ `cap`), `cap` to
    /// whole [`Self::line`]s.
    #[must_use]
    pub fn new(cap: usize, chunk: usize, max_wait_ms: u32) -> Self {
        let cap = cap / SECTOR * SECTOR;
        let chunk = (chunk / SECTOR * SECTOR).clamp(SECTOR, cap.max(SECTOR));
        let cap = cap / line(chunk) * line(chunk);
        WriteBehind {
            cap,
            chunk,
            max_wait_ms,
            head: 0,
            tail: 0,
            start: 0,
            from: 0,
            seam: None,
            flight: 0,
            oldest_ms: None,
            peak: 0,
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.cap
    }

    #[must_use]
    pub fn chunk(&self) -> usize {
        self.chunk
    }

    #[must_use]
    pub fn max_wait_ms(&self) -> u32 {
        self.max_wait_ms
    }

    /// Bytes waiting (including a write in flight).
    #[must_use]
    pub fn fill(&self) -> usize {
        (self.head - self.tail) as usize
    }

    /// Room for the producer.
    #[must_use]
    pub fn free(&self) -> usize {
        self.cap - self.fill()
    }

    /// Highest fill so far.
    #[must_use]
    pub fn peak(&self) -> usize {
        self.peak
    }

    /// Bytes produced (the file's length so far).
    #[must_use]
    pub fn produced(&self) -> u64 {
        self.head - self.start
    }

    /// Bytes on the card (of the file being produced).
    #[must_use]
    pub fn written(&self) -> u64 {
        self.tail.saturating_sub(self.start)
    }

    /// The file ends here and another one follows; its first byte goes to
    /// the next whole sector. `false`: the seam before is not written yet, or
    /// there is no room to pad.
    pub fn cut(&mut self) -> bool {
        let next = self.head.next_multiple_of(SECTOR as u64);
        if self.seam.is_some() || (next - self.head) as usize > self.free() {
            return false;
        }
        self.seam = Some(self.head);
        self.head = next;
        self.start = next;
        true
    }

    /// A file ended and is not all written, or the next one is not open.
    #[must_use]
    pub fn seam(&self) -> bool {
        self.seam.is_some()
    }

    /// Everything before the seam is on the card.
    #[must_use]
    pub fn at_seam(&self) -> bool {
        self.seam == Some(self.tail) && self.flight == 0
    }

    /// The next file is open: the writes go on with it.
    pub fn go_on(&mut self) {
        if self.at_seam() {
            self.seam = None;
            self.tail = self.start;
            self.from = self.start;
        }
    }

    /// Where `n` bytes go: up to two ring pieces `(at, len)` (the second
    /// after the wrap, `len` 0 if none); `None` if they do not fit.
    #[must_use]
    pub fn put_at(&self, n: usize) -> Option<[(usize, usize); 2]> {
        if n > self.free() || self.cap == 0 {
            return None;
        }
        let at = (self.head % self.cap as u64) as usize;
        let first = n.min(self.cap - at);
        Some([(at, first), (0, n - first)])
    }

    /// `n` bytes were copied where [`Self::put_at`] said.
    pub fn put(&mut self, n: usize, now_ms: u64) {
        let n = n.min(self.free());
        if n == 0 {
            return;
        }
        if self.fill() == self.flight {
            self.oldest_ms = Some(now_ms);
        }
        self.head += n as u64;
        self.peak = self.peak.max(self.fill());
    }

    /// The next write to issue, if one is due (none while one is in
    /// flight). `closing`: everything left, the last sector partial.
    pub fn next_write(&mut self, now_ms: u64, closing: bool) -> Option<Write> {
        if self.flight != 0 || self.cap == 0 {
            return None;
        }
        // Up to the seam: the end of a file, all of it.
        let fill = self.seam.map_or(self.fill(), |s| (s - self.tail) as usize);
        let closing = closing || self.seam.is_some();
        if fill == 0 {
            return None;
        }
        let at = (self.tail % self.cap as u64) as usize;
        let run = fill.min(self.cap - at);
        // At most two chunks at a time: the ring gets the room of a write
        // back when it is over.
        let whole = run.min(2 * self.chunk) / SECTOR * SECTOR;
        let waited = self.oldest_ms.is_some_and(|t| now_ms.saturating_sub(t) >= u64::from(self.max_wait_ms));
        // A run that reaches the ring's end and more waits after the wrap:
        // the run is all that can go in one piece now.
        let to_end = at + run == self.cap && fill > run;
        // Back to a line after a write that did not end at one.
        let line = line(self.chunk);
        let len = if closing {
            run.min(2 * self.chunk)
        } else if whole >= self.chunk {
            (at + whole) / line * line - at
        } else if (waited || to_end) && whole > 0 {
            whole
        } else {
            return None;
        };
        self.flight = len;
        Some(Write { at, len, file_at: self.tail - self.from })
    }

    /// The write in flight finished (`ok`) or failed (its bytes stay and it
    /// is issued again).
    pub fn done(&mut self, ok: bool, now_ms: u64) {
        if ok {
            self.tail += self.flight as u64;
            self.oldest_ms = (self.fill() > 0).then_some(now_ms);
        }
        self.flight = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_whole_aligned_chunks() {
        let mut r = WriteBehind::new(8 * 1024, 2048, 500);
        assert!(r.put_at(100).is_some());
        r.put(100, 0);
        assert_eq!(r.next_write(10, false), None, "not a sector yet, not old");
        r.put(5000, 20);
        let w = r.next_write(30, false).unwrap();
        assert_eq!((w.at, w.len, w.file_at), (0, 4096, 0));
        assert_eq!(r.next_write(30, false), None, "one in flight");
        r.done(true, 40);
        assert_eq!(r.fill(), 1004);
        // Latency bound: 1004 bytes wait; after 500 ms one sector goes.
        assert_eq!(r.next_write(100, false), None);
        let w = r.next_write(600, false).unwrap();
        assert_eq!((w.at, w.len, w.file_at), (4096, 512, 4096));
        r.done(true, 600);
        let w = r.next_write(600, true).unwrap();
        assert_eq!((w.len, w.file_at), (492, 4608));
        r.done(true, 600);
        assert_eq!(r.fill(), 0);
    }

    #[test]
    fn wraps_and_never_overlaps_the_write_in_flight() {
        let mut r = WriteBehind::new(4096, 1024, 100);
        r.put(3584, 0);
        let w = r.next_write(0, false).unwrap();
        assert_eq!(w.len, 2048, "two chunks at most");
        // In flight: only 512 bytes are free.
        assert_eq!(r.free(), 512);
        assert!(r.put_at(513).is_none());
        r.done(true, 1);
        assert_eq!(r.next_write(1, false).map(|w| (w.at, w.len)), Some((2048, 1536)));
        r.done(true, 1);
        let p = r.put_at(2048).unwrap();
        assert_eq!(p, [(3584, 512), (0, 1536)]);
        r.put(2048, 2);
        let w = r.next_write(2, false).unwrap();
        assert_eq!((w.at, w.len), (3584, 512), "up to the wrap");
        r.done(true, 3);
        let w = r.next_write(3, false).unwrap();
        assert_eq!((w.at, w.len, w.file_at), (0, 1536, 4096));
    }

    #[test]
    fn the_piece_before_the_wrap_goes_at_once() {
        let mut r = WriteBehind::new(5 * 1024, 2048, 10_000);
        r.put(4096, 0);
        let w = r.next_write(0, false).unwrap();
        assert_eq!(w.len, 4096);
        r.done(true, 0);
        // 1 KiB to the end, more after the wrap: no waiting for a chunk.
        r.put(2048, 1);
        let w = r.next_write(1, false).unwrap();
        assert_eq!((w.at, w.len), (4096, 1024));
    }

    #[test]
    fn writes_go_back_to_the_lines_and_are_not_cut_at_the_end() {
        // 13.5 KiB make a ring of 13 lines of 1 KiB; blocks of 700 bytes.
        let mut r = WriteBehind::new(13 * 1024 + 512, 4096, 1000);
        assert_eq!(r.capacity(), 13 * 1024);
        // The first sector waited too long and went alone.
        r.put(700, 0);
        assert_eq!(r.next_write(1_000, false).map(|w| w.len), Some(512));
        r.done(true, 1_000);
        let mut short = 0;
        for i in 0..2_000 {
            r.put(700, 1_000 + i);
            while let Some(w) = r.next_write(1_000 + i, false) {
                assert_eq!((w.at + w.len) % 1024, 0);
                assert!(w.len <= 8192);
                short += u32::from(w.len < 1024);
                r.done(true, 1_000 + i);
            }
        }
        assert_eq!(short, 0, "one of 1.5 KiB leads back");
    }

    #[test]
    fn a_failed_write_is_issued_again() {
        let mut r = WriteBehind::new(4096, 1024, 100);
        r.put(2048, 0);
        let w = r.next_write(0, false).unwrap();
        r.done(false, 1);
        assert_eq!(r.next_write(1, false), Some(w));
    }

    #[test]
    fn a_seam_between_two_files() {
        let mut r = WriteBehind::new(4096, 1024, 500);
        r.put(1500, 0);
        assert!(r.cut() && r.seam() && !r.at_seam());
        assert!(!r.cut(), "one at a time");
        assert_eq!((r.produced(), r.written(), r.fill()), (0, 0, 1536));
        r.put(700, 0);
        assert_eq!(r.produced(), 700);
        // All of the first file, its last sector partial; then nothing.
        assert_eq!(r.next_write(0, false), Some(Write { at: 0, len: 1500, file_at: 0 }));
        assert!(!r.at_seam());
        r.done(true, 0);
        assert_eq!(r.next_write(9_999, true), None);
        assert!(r.at_seam());
        r.go_on();
        assert_eq!((r.written(), r.fill(), r.seam()), (0, 700, false));
        assert_eq!(r.next_write(0, true), Some(Write { at: 1536, len: 700, file_at: 0 }));
        r.done(true, 0);
        assert_eq!((r.written(), r.fill()), (700, 0));
    }
}
