//! The games' sounds as the player's output has them (GAME-SND): what was
//! asked and let through, how long the music was kept lowered, and the
//! audio itself, rendered by the firmware's own synthesiser
//! (`orpheus_dsp::effects`) over a steady stand-in for the music.

use orpheus_dsp::effects::{Effects, LOWER_MS};

/// Effects that sounded, asked at once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Heard {
    pub ms: u64,
    /// `Effect::bit`s.
    pub bits: u32,
    pub volume: u8,
}

#[derive(Default)]
pub struct SimGameSound {
    pub heard: Vec<Heard>,
    /// Requests dropped: the output was not the player's, or speech
    /// sounded.
    pub dropped: u32,
    /// The music is lowered until this time.
    until: u64,
    /// How long it was kept lowered so far.
    pub lowered_ms: u64,
}

impl SimGameSound {
    pub fn ask(&mut self, now: u64, bits: u32, volume: u8, free: bool) {
        if free {
            self.heard.push(Heard { ms: now, bits, volume });
        } else {
            self.dropped += 1;
        }
    }

    pub fn lower(&mut self, now: u64, ms: u16) {
        self.until = now + u64::from(ms);
    }

    /// The music is lowered at `now`.
    #[must_use]
    pub fn lowered(&self, now: u64) -> bool {
        now < self.until
    }

    pub fn advance(&mut self, from: u64, ms: u64) {
        self.lowered_ms += self.until.min(from + ms).saturating_sub(from);
    }

    /// Every effect heard so far.
    #[must_use]
    pub fn bits(&self) -> u32 {
        self.heard.iter().fold(0, |a, h| a | h.bits)
    }

    /// The output at 44.1 kHz from the first effect until all is quiet,
    /// one channel, over `music` (a steady level) lowered throughout or
    /// not.
    #[must_use]
    pub fn render(&self, music: i16, lower: bool) -> Vec<i16> {
        const RATE: u32 = 44_100;
        let Some(first) = self.heard.first() else { return Vec::new() };
        let mut fx = Effects::new();
        let mut out = Vec::new();
        fx.set_rate(RATE);
        let mut next = self.heard.iter().peekable();
        // Blocks of 10 ms, as the player's pieces.
        let mut at = first.ms;
        loop {
            while let Some(h) = next.next_if(|h| h.ms <= at) {
                fx.start_all(h.bits, h.volume);
            }
            let mut block = [music; RATE as usize / 100];
            fx.mix_i16(&mut block, 1, RATE, lower);
            out.extend(block);
            at += 10;
            if next.peek().is_none() && !fx.sounding() && at > first.ms + 100 + u64::from(LOWER_MS) {
                return out;
            }
        }
    }
}
