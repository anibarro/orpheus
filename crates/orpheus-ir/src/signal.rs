//! A code as mark (carrier on) and space (off) times.

use crate::carrier::DEFAULT_HZ;

/// Most times a [`Signal`] holds (marks and spaces, both parts). Air
/// conditioner codes, the longest in use, need about 600.
pub const MAX_DURS: usize = 640;

/// Longest single time accepted, µs: longer spaces are mistakes.
pub const MAX_US: u32 = 2_000_000;

/// The signal does not fit [`MAX_DURS`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Full;

/// Mark and space times in µs: a part sent once, then a part sent while
/// the key is held. Even places are marks, odd ones spaces, in each part;
/// a time over 65,535 µs is split by a zero of the other kind.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Signal {
    durs: [u16; MAX_DURS],
    once: u16,
    len: u16,
    /// Carrier frequency, Hz.
    pub carrier: u32,
    /// The repeated part is sent at least this many times, also for a
    /// short press.
    pub min_repeats: u8,
}

impl Default for Signal {
    fn default() -> Self {
        Self::new()
    }
}

impl Signal {
    #[must_use]
    pub const fn new() -> Signal {
        Signal { durs: [0; MAX_DURS], once: 0, len: 0, carrier: DEFAULT_HZ, min_repeats: 0 }
    }

    /// Empty it for another code at `carrier` Hz.
    pub fn clear(&mut self, carrier: u32) {
        self.once = 0;
        self.len = 0;
        self.carrier = carrier;
        self.min_repeats = 0;
    }

    /// The times sent once.
    #[must_use]
    pub fn once(&self) -> &[u16] {
        self.durs.get(..usize::from(self.once)).unwrap_or(&[])
    }

    /// The times repeated while the key is held.
    #[must_use]
    pub fn repeat(&self) -> &[u16] {
        self.durs.get(usize::from(self.once)..usize::from(self.len)).unwrap_or(&[])
    }

    /// Whether it lights the LED at all.
    #[must_use]
    pub fn has_mark(&self) -> bool {
        let lit = |d: &[u16]| d.iter().step_by(2).any(|&m| m > 0);
        lit(self.once()) || lit(self.repeat())
    }

    /// Start of the part being built.
    fn part(&self) -> usize {
        usize::from(self.once)
    }

    fn raw_push(&mut self, us: u16) -> Result<(), Full> {
        *self.durs.get_mut(usize::from(self.len)).ok_or(Full)? = us;
        self.len += 1;
        Ok(())
    }

    /// Append `us` of mark (`on`) or space to the part being built; times
    /// of the same kind join. A space before the part's first mark is
    /// dropped: a part starts with a mark.
    pub fn push(&mut self, on: bool, us: u32) -> Result<(), Full> {
        let n = usize::from(self.len) - self.part();
        if us == 0 || (!on && n == 0) {
            return Ok(());
        }
        let mut left = us;
        // The next place's kind: a mark at even places.
        if (n % 2 == 0) != on {
            if let Some(last) = self.durs.get_mut(usize::from(self.len) - 1) {
                let add = left.min(u32::from(u16::MAX - *last));
                *last += add as u16;
                left -= add;
            }
            if left == 0 {
                return Ok(());
            }
            self.raw_push(0)?;
        }
        while left > u32::from(u16::MAX) {
            self.raw_push(u16::MAX)?;
            self.raw_push(0)?;
            left -= u32::from(u16::MAX);
        }
        self.raw_push(left as u16)
    }

    /// Append a mark and a space.
    pub fn pair(&mut self, mark: u32, space: u32) -> Result<(), Full> {
        self.push(true, mark)?;
        self.push(false, space)
    }

    /// Length of the part being built, µs.
    #[must_use]
    pub fn part_us(&self) -> u32 {
        self.durs
            .get(self.part()..usize::from(self.len))
            .unwrap_or(&[])
            .iter()
            .fold(0, |a, &d| a.saturating_add(u32::from(d)))
    }

    /// End the part being built with the space that makes it `period` µs
    /// long, at least `min` µs of it.
    pub fn pad_to(&mut self, period: u32, min: u32) -> Result<(), Full> {
        let gap = period.saturating_sub(self.part_us()).max(min);
        self.push(false, gap)
    }

    /// End the part sent once: what follows is repeated.
    pub fn end_once(&mut self) -> Result<(), Full> {
        if self.len % 2 == 1 {
            self.raw_push(0)?;
        }
        self.once = self.len;
        Ok(())
    }

    /// End the signal (a part always ends with a space, maybe of 0).
    pub fn finish(&mut self) -> Result<(), Full> {
        if (self.len - self.once) % 2 == 1 {
            self.raw_push(0)?;
        }
        Ok(())
    }

    /// Length of `durs`, µs.
    #[must_use]
    pub fn us(durs: &[u16]) -> u64 {
        durs.iter().map(|&d| u64::from(d)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_join_and_split() {
        let mut s = Signal::new();
        s.push(false, 500).unwrap();
        assert_eq!(s.once().len() + s.repeat().len(), 0, "a leading space is dropped");
        s.push(true, 100).unwrap();
        s.push(true, 50).unwrap();
        s.push(false, 70_000).unwrap();
        s.push(false, 200_000).unwrap();
        s.push(true, 9).unwrap();
        s.end_once().unwrap();
        s.pair(1, 2).unwrap();
        s.finish().unwrap();
        assert_eq!(&s.once()[..2], &[150, 65_535]);
        assert_eq!(Signal::us(s.once()), 150 + 270_000 + 9);
        assert!(s.once().iter().step_by(2).skip(1).take(s.once().len() / 2 - 2).all(|&m| m == 0));
        assert_eq!(s.repeat(), &[1, 2]);
    }

    #[test]
    fn full_is_an_error() {
        let mut s = Signal::new();
        let mut n = 0;
        while s.pair(10, 10).is_ok() {
            n += 1;
        }
        assert_eq!(n, MAX_DURS / 2);
        assert_eq!(s.push(true, 1), Err(Full));
    }
}
