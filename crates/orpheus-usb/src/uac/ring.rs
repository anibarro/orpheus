//! The playback ring between the packets and the DAC. The DAC's DMA goes
//! round it for ever; a packet is written ahead of it. Frames only: the
//! memory is the caller's.
//!
//! What the DAC has played is silenced at once ([`Ring::played_to`] says
//! which part), so when the computer stops sending, the DAC runs into
//! silence instead of repeating the ring.

/// Up to two stretches of the ring, `(first frame, frames)`: the second is
/// what wraps to the start.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Spans(pub [(u32, u32); 2]);

impl Spans {
    #[must_use]
    pub const fn frames(&self) -> u32 {
        self.0[0].1 + self.0[1].1
    }
}

/// Fill accounting of a ring of `len` frames.
#[derive(Clone, Debug)]
pub struct Ring {
    len: u32,
    target: u32,
    /// Next frame written, next frame the DAC plays.
    w: u32,
    r: u32,
    /// Frames written and not played; below 0 the DAC is ahead.
    fill: i32,
    played: u32,
    starved: bool,
    pub underruns: u32,
    pub overruns: u32,
}

/// Frames kept free between the write position and the DAC: more than one
/// packet, for a reading of the DAC's position is a moment old.
pub const GUARD: u32 = 64;

impl Ring {
    /// A ring of `len` frames, kept at `target` frames of sound. The write
    /// position starts `target` ahead of the DAC: a stream begins with that
    /// much silence.
    #[must_use]
    pub const fn new(len: u32, target: u32) -> Self {
        Self {
            len,
            target,
            w: target % len,
            r: 0,
            fill: target as i32,
            played: 0,
            starved: false,
            underruns: 0,
            overruns: 0,
        }
    }

    fn spans(&self, from: u32, n: u32) -> Spans {
        let a = n.min(self.len - from);
        Spans([(from, a), (0, n - a)])
    }

    /// Start a stream: the write position goes back to `target` ahead of
    /// the DAC. The counters stay.
    pub fn restart(&mut self) {
        self.w = (self.r + self.target) % self.len;
        self.fill = self.target as i32;
        self.starved = false;
    }

    /// The DAC is at frame `pos` of the ring. Must be called more than once
    /// per round. Returns the part just played: silence it.
    pub fn played_to(&mut self, pos: u32) -> Spans {
        let pos = pos % self.len;
        let d = (pos + self.len - self.r) % self.len;
        let s = self.spans(self.r, d);
        self.r = pos;
        self.played = self.played.wrapping_add(d);
        // Bounded, however long nobody writes.
        self.fill = (self.fill - d as i32).max(-(self.len as i32));
        if self.fill <= 0 && !self.starved {
            self.starved = true;
            self.underruns = self.underruns.wrapping_add(1);
        }
        s
    }

    /// Where the next `n` frames go. After an underrun, and when they do
    /// not fit, the stream starts over at the target distance.
    pub fn write(&mut self, n: u32) -> Spans {
        let n = n.min(self.len - GUARD - self.target);
        if self.starved {
            self.restart();
        } else if self.fill + n as i32 > (self.len - GUARD) as i32 {
            self.overruns = self.overruns.wrapping_add(1);
            self.restart();
        }
        let s = self.spans(self.w, n);
        self.w = (self.w + n) % self.len;
        self.fill += n as i32;
        s
    }

    /// Frames waiting for the DAC.
    #[must_use]
    pub const fn fill(&self) -> i32 {
        self.fill
    }
    #[must_use]
    pub const fn target(&self) -> u32 {
        self.target
    }
    /// Frames the DAC has played (wrapping): the feedback's input.
    #[must_use]
    pub const fn played(&self) -> u32 {
        self.played
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_wrap_and_never_reach_the_dac() {
        let mut r = Ring::new(1024, 384);
        let mut pos = 0;
        for i in 0..10_000u32 {
            let n = 47 + i % 3;
            let s = r.write(n);
            assert_eq!(s.frames(), n);
            for (a, k) in s.0 {
                assert!(a + k <= 1024);
            }
            pos = (pos + 48) % 1024;
            let p = r.played_to(pos);
            assert_eq!(p.frames(), 48);
            assert!(r.fill() > 0 && r.fill() < 1024 - GUARD as i32);
        }
        assert_eq!((r.underruns, r.overruns), (0, 0));
    }

    #[test]
    fn an_underrun_counts_once_and_starts_over() {
        let mut r = Ring::new(1024, 384);
        for i in 1..=400u32 {
            r.played_to(i * 48 % 1024);
        }
        assert_eq!(r.underruns, 1);
        let at = 400 * 48 % 1024;
        assert_eq!(r.write(48).0[0].0, (at + 384) % 1024);
        assert_eq!(r.fill(), 384 + 48);
        // A burst that does not fit drops back to the target.
        for _ in 0..20 {
            r.write(48);
        }
        assert!(r.overruns >= 1 && r.fill() <= 1024 - GUARD as i32);
        // An absurd packet cannot leave the ring either.
        assert!(r.write(u32::MAX).frames() <= 1024 - GUARD - 384);
    }
}
