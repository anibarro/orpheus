//! The capture side: from a ring that a converter fills on the player's
//! clock to packets on the computer's.

use super::packet::Packetiser;
use super::ring::{GUARD, wrap};

/// Follows a ring of `len` mono samples: the ADC's, or the playback ring
/// for the loopback source.
#[derive(Clone, Debug)]
pub struct Recorder {
    len: u32,
    /// Next sample to send.
    at: u32,
    /// Samples left behind a packet: 1 ms, for packets are asked for up
    /// to 0.4 ms early or late (UAC-0).
    reserve: u32,
    packets: Packetiser,
    running: bool,
    /// Times samples were skipped because no packet was asked for in time.
    pub skipped: u32,
}

impl Recorder {
    #[must_use]
    pub const fn new(rate: u32, len: u32) -> Self {
        let reserve = rate / 1000;
        Self { len, at: 0, reserve, packets: Packetiser::new(rate, reserve), running: false, skipped: 0 }
    }

    /// The next packet, with the converter about to write sample `pos`:
    /// `read` gives a sample of the ring. Returns the samples put into
    /// `out`: the nominal number, one more or one less.
    pub fn packet(&mut self, pos: u32, read: impl Fn(u32) -> i32, out: &mut [i32]) -> usize {
        let pos = wrap(pos, self.len);
        let mut waiting = wrap(pos + self.len - self.at, self.len);
        if !self.running || waiting > self.len - 2 * GUARD {
            if self.running {
                self.skipped = self.skipped.wrapping_add(1);
            }
            self.running = true;
            waiting = 2 * self.reserve;
            self.at = wrap(pos + self.len - waiting, self.len);
        }
        let n = (self.packets.next(waiting) as usize).min(out.len());
        for o in out.iter_mut().take(n) {
            *o = read(self.at);
            self.at = wrap(self.at + 1, self.len);
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::vec::Vec;

    /// A counting converter, jitter, and one 40 ms spell without packets:
    /// the samples come out in order, in one piece but for one skip.
    #[test]
    fn samples_arrive_in_order() {
        for (rate, per_ms) in [(48_000, 48.096), (16_000, 15.984), (44_100, 44.1)] {
            let ring: Vec<Cell<i32>> = std::vec![Cell::new(-1); 1024];
            let mut r = Recorder::new(rate, 1024);
            let mut written = 0u32;
            let mut got: Vec<i32> = Vec::new();
            for ms in 1..=5000u32 {
                let t = f64::from(ms) + f64::from(ms * 7919 % 400) / 1000.0;
                while written < (t * per_ms) as u32 {
                    ring[written as usize % 1024].set(written as i32);
                    written += 1;
                }
                if (3000..3040).contains(&ms) {
                    continue;
                }
                let mut out = [0; 49];
                let n = r.packet(written % 1024, |i| ring[i as usize].get(), &mut out);
                assert!(ms < 5 || n as u32 >= rate / 1000 - 1);
                if ms > 5 {
                    got.extend(&out[..n]);
                }
            }
            let breaks = got.windows(2).filter(|w| w[1] != w[0] + 1).count();
            assert!(breaks <= 1, "{rate}: {breaks}");
            // A spell longer than the ring may look like a shorter one.
            assert!(r.skipped as usize <= breaks, "{rate}");
        }
    }
}
