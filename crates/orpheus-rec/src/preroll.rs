//! The pre-record buffer (AU-13c, 04 §5.2): the last [`KEEP_MS`] of what
//! the recorder hears while it does not record, so that a recording starts
//! before the voice (or the thumb) that started it.
//!
//! Two seconds of 16-bit samples do not fit the recording mode's memory
//! (96–192 KB at 48 kHz), so they are kept as 4-bit IMA ADPCM: 48 KB for
//! the microphone at 48 kHz. The bytes are the caller's, in blocks of
//! [`BLOCK`] bytes that each start with the predictor's state: the oldest
//! block can be dropped at any time.
//!
//! It is a queue in front of the encoder. While it *holds* (armed, or voice
//! activation waiting) it forgets its oldest blocks; released, it is
//! emptied into the encoder faster than new audio comes, with the new audio
//! queued behind it. The session also queues audio here when the
//! write-behind ring has no room for a block: with pre-record on, a slow
//! card costs quality for that moment before it costs audio.

use crate::adpcm::Channel;

/// What is kept before the start.
pub const KEEP_MS: u32 = 2_000;
/// Bytes per block and samples in them.
pub const BLOCK: usize = 256;
const STATE: usize = 4;
pub const BLOCK_SAMPLES: usize = (BLOCK - STATE) * 2;

/// Samples kept at `rate`.
#[must_use]
pub const fn keep_samples(rate: u32) -> usize {
    (rate as usize / 100) * (KEEP_MS as usize / 10)
}

/// Bytes the buffer needs to keep [`KEEP_MS`] of mono audio at `rate`:
/// whole blocks, one being filled and one being read.
#[must_use]
pub const fn bytes_for(rate: u32) -> usize {
    (keep_samples(rate).div_ceil(BLOCK_SAMPLES) + 2) * BLOCK
}

/// The queue over its memory (mono).
#[derive(Clone, Debug)]
pub struct PreRoll<P> {
    mem: P,
    /// Samples queued and taken since the start; `head ≥ tail`.
    head: u64,
    tail: u64,
    enc: Channel,
    dec: Channel,
}

impl<P: AsRef<[u8]> + AsMut<[u8]>> PreRoll<P> {
    #[must_use]
    pub fn new(mem: P) -> Self {
        PreRoll { mem, head: 0, tail: 0, enc: Channel::default(), dec: Channel::default() }
    }

    /// The memory back.
    #[must_use]
    pub fn into_mem(self) -> P {
        self.mem
    }

    fn blocks(&self) -> u64 {
        (self.mem.as_ref().len() / BLOCK) as u64
    }

    /// Samples waiting.
    #[must_use]
    pub fn len(&self) -> usize {
        (self.head - self.tail) as usize
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    /// Room for new samples without forgetting any.
    #[must_use]
    pub fn free(&self) -> usize {
        let whole = self.tail / BLOCK_SAMPLES as u64 * BLOCK_SAMPLES as u64;
        (self.blocks() * BLOCK_SAMPLES as u64 - (self.head - whole)) as usize
    }

    /// Forget everything.
    pub fn clear(&mut self) {
        // On to a block's start: the next sample writes a state there.
        self.head = self.head.next_multiple_of(BLOCK_SAMPLES as u64);
        self.tail = self.head;
    }

    /// Byte offset of sample `n`'s block, and the sample's place in it.
    fn place(&self, n: u64) -> (usize, usize) {
        let b = BLOCK_SAMPLES as u64;
        ((n / b % self.blocks().max(1)) as usize * BLOCK, (n % b) as usize)
    }

    /// Queue samples as far as there is room; returns how many.
    pub fn push(&mut self, pcm: &[i16]) -> usize {
        let n = pcm.len().min(self.free());
        for &x in pcm.get(..n).unwrap_or(&[]) {
            let (at, i) = self.place(self.head);
            if i == 0 {
                self.save(at);
            }
            let d = self.enc.encode(i32::from(x));
            if let Some(b) = self.mem.as_mut().get_mut(at + STATE + i / 2) {
                *b = if i % 2 == 0 { d } else { *b | d << 4 };
            }
            self.head += 1;
        }
        n
    }

    /// Queue all of `pcm`, forgetting whole blocks of the oldest samples:
    /// at least `keep` stay, or what fits.
    pub fn hold(&mut self, mut pcm: &[i16], keep: usize) {
        while !pcm.is_empty() && self.blocks() > 0 {
            if self.free() == 0 {
                self.forget_block();
            }
            let n = self.push(pcm);
            pcm = pcm.get(n..).unwrap_or(&[]);
            while self.len() - self.oldest() >= keep {
                self.forget_block();
            }
        }
    }

    /// Samples left in the oldest block.
    fn oldest(&self) -> usize {
        self.len().min(BLOCK_SAMPLES - (self.tail % BLOCK_SAMPLES as u64) as usize)
    }

    fn forget_block(&mut self) {
        self.tail += self.oldest() as u64;
    }

    /// Take up to `out.len()` samples; returns how many.
    pub fn pop(&mut self, out: &mut [i16]) -> usize {
        let n = out.len().min(self.len());
        for o in out.iter_mut().take(n) {
            let (at, i) = self.place(self.tail);
            if i == 0 {
                self.load(at);
            }
            let b = self.mem.as_ref().get(at + STATE + i / 2).copied().unwrap_or(0);
            *o = self.dec.decode(if i % 2 == 0 { b & 15 } else { b >> 4 }) as i16;
            self.tail += 1;
        }
        n
    }

    fn save(&mut self, at: usize) {
        let p = (self.enc.predictor as i16).to_le_bytes();
        let s = [p[0], p[1], self.enc.index as u8, 0];
        if let Some(d) = self.mem.as_mut().get_mut(at..at + STATE) {
            d.copy_from_slice(&s);
        }
    }

    fn load(&mut self, at: usize) {
        if let Some(&[a, b, i, _]) = self.mem.as_ref().get(at..at + STATE) {
            self.dec =
                Channel { predictor: i32::from(i16::from_le_bytes([a, b])), index: i32::from(i.min(88)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    fn wave(n: usize, from: usize) -> Vec<i16> {
        (from..from + n)
            .map(|i| ((i as f32 * 0.05).sin() * 9000.0 + (i as f32 * 0.31).sin() * 2000.0) as i16)
            .collect()
    }

    fn near(a: &[i16], b: &[i16]) {
        assert_eq!(a.len(), b.len());
        let e: f64 = a.iter().zip(b).map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2)).sum();
        let s: f64 = a.iter().map(|&a| f64::from(a).powi(2)).sum();
        assert!(e < s / 1000.0, "SNR {:.1} dB", 10.0 * (s / e.max(1.0)).log10());
    }

    #[test]
    fn a_queue_in_any_portions() {
        let x = wave(20_000, 0);
        let mut q = PreRoll::new(vec![0u8; 8 * BLOCK]);
        let (mut at, mut out) = (0, Vec::new());
        let mut k = 1;
        while out.len() < x.len() {
            k = k * 7 % 1013;
            at += q.push(&x[at..(at + k).min(x.len())]);
            let mut b = vec![0i16; (k * 3) % 700];
            let n = q.pop(&mut b);
            out.extend_from_slice(&b[..n]);
        }
        near(&x[500..], &out[500..]);
    }

    #[test]
    fn holding_keeps_the_last_two_seconds() {
        for rate in [16_000, 44_100, 48_000] {
            let keep = keep_samples(rate);
            let x = wave(keep * 3 + 77, 0);
            let mut q = PreRoll::new(vec![0u8; bytes_for(rate)]);
            for c in x.chunks(320) {
                q.hold(c, keep);
                assert!(q.len() < keep + BLOCK_SAMPLES);
            }
            assert!(q.len() >= keep, "{} of {keep}", q.len());
            // One more push without forgetting.
            assert!(q.free() >= 1);
            let mut out = vec![0i16; q.len()];
            assert_eq!(q.pop(&mut out), out.len());
            near(&x[x.len() - out.len()..], &out);
        }
    }

    #[test]
    fn too_little_memory_keeps_what_fits() {
        let mut q = PreRoll::new(vec![0u8; 3 * BLOCK + 9]);
        let x = wave(9_000, 0);
        q.hold(&x, 32_000);
        assert!(q.len() > 2 * BLOCK_SAMPLES && q.len() <= 3 * BLOCK_SAMPLES);
        let mut none = PreRoll::new([0u8; 0]);
        none.hold(&x, 32_000);
        assert_eq!((none.len(), none.push(&x), none.free()), (0, 0, 0));
        q.clear();
        assert!(q.is_empty());
        assert_eq!(q.push(&x[..100]), 100);
        let mut out = [0i16; 200];
        assert_eq!(q.pop(&mut out), 100);
        near(&x[20..100], &out[20..100]);
    }
}
