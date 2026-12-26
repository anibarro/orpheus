//! Seeking: interpolation between block headers, then a walk along them.

use orpheus_audio::{DecodeError, SeekSource, SeekStep};

use crate::{Need, Phase, WavPackDecoder, head::HEADER};

/// A bracket this small is walked from its start.
const WALK: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Search {
    target: u64,
    /// A block starts at `lo` (unless the file is damaged) with frame
    /// `lo_f`; a block after the target starts at or before `hi`, or `hi` is
    /// the end.
    lo: u64,
    lo_f: u64,
    hi: u64,
    hi_f: u64,
    probes: u8,
    /// Going from block to block from `lo` on.
    walk: bool,
    /// Where the current probe started; `None` before it.
    at: Option<u64>,
}

impl WavPackDecoder<'_> {
    fn arrive(&mut self, at: u64, from: u64) -> SeekStep {
        self.seek = None;
        self.phase = Phase::Sync;
        self.junk = false;
        self.fail = false;
        self.ended = false;
        self.pos = at;
        self.from = from;
        SeekStep::Done(from)
    }

    pub(crate) fn search(&mut self, src: &mut dyn SeekSource, frame: u64) -> Result<SeekStep, DecodeError> {
        let total = self.info.frames;
        let mut s = match self.seek.filter(|s| s.target == frame) {
            Some(s) => s,
            None => {
                if let Some(t) = total.filter(|&t| frame >= t) {
                    let done = self.arrive(t, t);
                    self.ended = true;
                    return Ok(done);
                }
                let hi = src.len().unwrap_or(self.start);
                // Without both ends there is nothing to interpolate.
                Search {
                    target: frame,
                    lo: self.start,
                    lo_f: 0,
                    hi,
                    hi_f: total.unwrap_or(0),
                    probes: 0,
                    walk: false,
                    at: None,
                }
            }
        };
        loop {
            let at = match s.at {
                Some(at) => at,
                None => {
                    let span = s.hi.saturating_sub(s.lo);
                    s.walk |= span <= WALK || s.probes >= 32 || s.hi_f <= s.lo_f;
                    let at = if s.walk {
                        s.lo
                    } else {
                        // A little early: a block found before the target
                        // is walked on from, one after it needs a new probe.
                        let f =
                            u128::from(s.target - s.lo_f) * u128::from(span) / u128::from(s.hi_f - s.lo_f);
                        s.lo + (f as u64).saturating_sub(WALK / 4).min(span - 1)
                    };
                    // (A block that is cut off, or that lies, ends behind the
                    // file.)
                    let at = at.min(src.len().unwrap_or(u64::MAX));
                    s.probes = s.probes.saturating_add(1);
                    s.at = Some(at);
                    // The walk stays in what is buffered if it can.
                    let ahead = at.wrapping_sub(src.position());
                    if ahead <= src.available() as u64 {
                        src.consume(ahead as usize);
                    } else {
                        src.seek(at)?;
                    }
                    at
                }
            };
            let found = match self.sync(src) {
                Ok(b) => b,
                Err(Need(n)) => {
                    if !s.walk && src.position() >= s.hi {
                        // Nothing starts between the probe and `hi`.
                        s.hi = at;
                        s.at = None;
                        continue;
                    }
                    self.seek = Some(s);
                    return Ok(SeekStep::NeedData(n));
                }
            };
            s.at = None;
            let Some(b) = found else {
                if !s.walk {
                    s.hi = at;
                    continue;
                }
                // The file ends before the target.
                let done = self.arrive(s.lo_f, s.lo_f.min(s.target));
                self.ended = true;
                return Ok(done);
            };
            let (first, end) = (b.first - self.base, b.first - self.base + u64::from(b.samples));
            if first <= s.target && s.target < end {
                return Ok(self.arrive(first, s.target));
            }
            if first > s.target {
                if s.walk {
                    // The target's block is missing: play on after it.
                    return Ok(self.arrive(first, first));
                }
                s.hi = at;
                s.hi_f = first;
                continue;
            }
            s.lo = src.position() + HEADER as u64 + u64::from(b.bytes);
            s.lo_f = end;
        }
    }
}
