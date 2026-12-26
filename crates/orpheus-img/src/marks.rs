//! Marks of a baseline JPEG's rows (AU-14b, the 100 % view): where the
//! entropy-coded data of an MCU row starts and the decoder's state there, so
//! that showing another part of a large picture does not decode everything
//! above it again.
//!
//! The table lives in the caller's memory (the end of the decoder arena,
//! 2.6 KB) between two decodes, where anything else may write in the
//! meantime: a CRC over it and a key of the file say whether it is still
//! what the last decode left ([`RowMarks::open`]).

use bytemuck::{Pod, Zeroable};

use crate::thumb::crc32;

/// Rows marked at most; a picture with more MCU rows has a mark every few.
pub const MARKS: usize = 128;

const MAGIC: u32 = 0x4B52_4D59;

/// The state before an MCU row.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    /// Position in the source.
    pub(crate) pos: u32,
    /// Bits loaded and not used yet.
    pub(crate) acc: u32,
    pub(crate) n: u8,
    /// The marker reached (0: none).
    pub(crate) marker: u8,
    pub(crate) set: u8,
    pad: u8,
    pub(crate) pred: [i16; 4],
}

impl Mark {
    pub(crate) fn new(pos: u32, acc: u32, n: u8, marker: u8, pred: [i16; 4]) -> Self {
        Self { pos, acc, n, marker, set: 1, pad: 0, pred }
    }
}

/// The marks of one file.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct RowMarks {
    magic: u32,
    crc: u32,
    key: u32,
    /// MCU rows per mark; 0 until the picture's size is known.
    every: u32,
    /// MCU rows of the picture.
    rows: u32,
    m: [Mark; MARKS],
}

impl RowMarks {
    /// The table in the last bytes of `mem`, and what is before it. `None`
    /// if `mem` is too short.
    #[must_use]
    pub fn at_end(mem: &mut [u8]) -> Option<(&mut [u8], &mut RowMarks)> {
        let n = core::mem::size_of::<RowMarks>();
        let end = (mem.as_ptr() as usize + mem.len()) & (core::mem::align_of::<RowMarks>() - 1);
        let (rest, tail) = mem.split_at_mut(mem.len().checked_sub(n + end)?);
        Some((rest, bytemuck::try_from_bytes_mut(&mut tail[..n]).ok()?))
    }

    fn sum(&self) -> u32 {
        let b = bytemuck::bytes_of(self);
        crc32(0, &b[8..])
    }

    /// Use the table for the file `key` names (a hash of its place, size
    /// and time): what it holds stays if the last decode of the same file
    /// left it, else it is emptied. True if it stayed.
    pub fn open(&mut self, key: u32) -> bool {
        let kept = self.magic == MAGIC && self.key == key && self.crc == self.sum();
        if !kept {
            *self = Self::zeroed();
            self.key = key;
        }
        // Invalid while a decode writes it.
        self.magic = 0;
        kept
    }

    /// The decode is over (also one cut short): the marks may be used again.
    pub fn close(&mut self) {
        self.magic = MAGIC;
        self.crc = self.sum();
    }

    /// Rows marked so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.m.iter().filter(|m| m.set == 1).count()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The picture has `rows` MCU rows.
    pub(crate) fn size(&mut self, rows: u32) {
        if self.rows != rows || self.every == 0 {
            self.m = [Mark::default(); MARKS];
            self.rows = rows;
            self.every = rows.div_ceil(MARKS as u32).max(1);
        }
    }

    /// Whether MCU row `row` should be marked now.
    pub(crate) fn wants(&self, row: u32) -> bool {
        self.every > 0
            && row.is_multiple_of(self.every)
            && self.m.get((row / self.every) as usize).is_some_and(|m| m.set != 1)
    }

    pub(crate) fn put(&mut self, row: u32, mark: Mark) {
        if self.every > 0
            && let Some(m) = self.m.get_mut((row / self.every) as usize)
        {
            *m = mark;
        }
    }

    /// The last marked row at or above `row`, below row 0.
    pub(crate) fn before(&self, row: u32) -> Option<(u32, Mark)> {
        if self.every == 0 {
            return None;
        }
        let i = ((row / self.every) as usize).min(MARKS - 1);
        (1..=i).rev().find(|&i| self.m[i].set == 1).map(|i| (i as u32 * self.every, self.m[i]))
    }
}
