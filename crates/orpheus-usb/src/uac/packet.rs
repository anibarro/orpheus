//! How many frames each capture packet carries. The ADC runs on the
//! player's clock, the packets on the computer's: the sizes change by one
//! frame so that in the long run exactly what was recorded is sent.
//!
//! The size follows the nominal rate through a fraction accumulator
//! (44.1 kHz: 44 nine times, then 45), bent by the distance of the waiting
//! frames from a small reserve, by at most half a frame a packet: so a
//! packet has the nominal size rounded down, or one more or one less,
//! whatever the jitter of the readings.

/// The packetiser of one stream.
#[derive(Clone, Debug)]
pub struct Packetiser {
    /// Frames per packet, 16.16.
    nominal: i64,
    acc: i64,
    reserve: i64,
    /// Packets that found fewer frames than they wanted.
    short: u32,
}

/// Half a frame, the most the reserve bends one packet by.
const BEND: i64 = 1 << 15;

impl Packetiser {
    /// Packets of 1 ms at `rate` Hz, keeping about `reserve` frames back
    /// (the jitter of the moment a packet is asked for).
    #[must_use]
    pub const fn new(rate: u32, reserve: u32) -> Self {
        Self { nominal: ((rate as i64) << 16) / 1000, acc: 0, reserve: reserve as i64, short: 0 }
    }

    /// The next packet's frames, with `waiting` recorded frames not sent
    /// yet. Never more than `waiting`.
    // Part of the packet handler, wherever that lies (`ring::Player::poll`).
    #[inline(always)]
    pub fn next(&mut self, waiting: u32) -> u32 {
        // What should be waiting before a packet: the reserve and the
        // packet itself. 1/32 of the distance a packet.
        let off = (i64::from(waiting) << 16) - (self.reserve << 16) - self.nominal;
        self.acc += self.nominal + (off / 32).clamp(-BEND, BEND);
        let n = (self.acc >> 16).max(0);
        self.acc -= n << 16;
        let n = n as u32;
        if n > waiting {
            // The stream has just opened (or the ADC stopped): send what is
            // there and do not owe the rest.
            self.short = self.short.wrapping_add(1);
            self.acc = 0;
            return waiting;
        }
        n
    }

    /// Packets that were short of frames.
    #[must_use]
    pub const fn short(&self) -> u32 {
        self.short
    }

    /// Largest packet at `rate`.
    #[must_use]
    pub const fn largest(rate: u32) -> u32 {
        rate / 1000 + 1
    }
}
