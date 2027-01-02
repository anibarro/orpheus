//! Bounded staging between capture blocks and the SBC encoder.

const CAPACITY: usize = 2048;

/// An active PCM capture interval and its interleaved signed 16-bit format.
/// A DMA block and any retained suffix must keep the interval captured at
/// the start of the transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capture {
    generation: u32,
    sample_rate: u32,
    channels: u8,
}

impl Capture {
    /// Opaque interval number for board interfaces that cannot store `Capture`.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }

    #[must_use]
    pub const fn sample_rate(self) -> u32 {
        self.sample_rate
    }

    #[must_use]
    pub const fn channels(self) -> u8 {
        self.channels
    }
}

pub(super) struct Pcm {
    samples: [i16; CAPACITY],
    start: usize,
    end: usize,
    capture: Capture,
}

impl Pcm {
    pub(super) const fn new(sample_rate: u32, channels: u8) -> Self {
        Self {
            samples: [0; CAPACITY],
            start: 0,
            end: 0,
            capture: Capture { generation: 0, sample_rate, channels },
        }
    }

    pub(super) const fn capture(&self) -> Capture {
        self.capture
    }

    pub(super) fn set_boot_sample_rate(&mut self, sample_rate: u32) {
        self.capture.sample_rate = sample_rate;
    }

    pub(super) fn push(&mut self, input: &[i16]) -> usize {
        let len = self.end - self.start;
        let channels = usize::from(self.capture.channels);
        let count = input.len().min(CAPACITY - len) / channels * channels;
        if self.end + count > CAPACITY {
            self.samples.copy_within(self.start..self.end, 0);
            self.start = 0;
            self.end = len;
        }
        self.samples[self.end..self.end + count].copy_from_slice(&input[..count]);
        self.end += count;
        count
    }

    pub(super) fn queued(&self) -> &[i16] {
        &self.samples[self.start..self.end]
    }

    pub(super) fn consume(&mut self, count: usize) {
        self.start += count;
        if self.start == self.end {
            self.clear();
        }
    }

    pub(super) fn discard(&mut self) {
        self.clear();
        self.capture.generation = self.capture.generation.wrapping_add(1);
    }

    fn clear(&mut self) {
        self.start = 0;
        self.end = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::Pcm;

    #[test]
    fn capture_interval_survives_a_fifo_drain_and_ends_on_discard() {
        let mut pcm = Pcm::new(48_000, 2);
        let capture = pcm.capture();
        assert_eq!((capture.sample_rate(), capture.channels()), (48_000, 2));
        assert_eq!(pcm.push(&[0; 3]), 2);
        pcm.consume(2);
        assert_eq!(pcm.capture(), capture);

        assert_eq!(pcm.push(&[1; 2]), 2);
        pcm.discard();
        assert!(pcm.queued().is_empty());
        assert_ne!(pcm.capture(), capture);
    }
}
