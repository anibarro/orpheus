//! When the playback loop refills the stream ring
//! (`fw/firmware/src/audio.rs` `play_block`).
//!
//! The loop takes a decoder's block in steps and looks at the stream ring
//! after every one. FLAC and ALAC decode a whole block in one call and hand
//! it out 256 frames at a time. The block takes its bytes from the ring at
//! once, so the ring is found below half after the *first* step: the
//! decoder has just worked for 20 ms, the DAC has played on, and 17 steps
//! that need no work are still to be written. A refill at that moment lies
//! end to end with the decoder's call in one half of the PCM ring (32 ms at
//! 48 kHz).
//!
//! So while the decoder holds decoded frames ([`Decoder::ready`]) the refill
//! waits until the DAC has a half or more ahead of it ([`now`]); the steps
//! that are left bring that within a few ms of work. They take no bytes: the
//! refill comes later by some steps of the same block, never after the
//! decoder's next call, and the stream ring is never nearer to empty for it.
//! A decoder that holds nothing back (all others) is served at once.
//!
//! No panic paths (used in the firmware's audio task).
//!
//! [`Decoder::ready`]: crate::Decoder::ready

/// Whether a stream ring that wants a refill gets it now, with `ready`
/// frames of `rate` in the decoder and `head` ahead of the DAC (`i32::MAX`:
/// not running), whose ring has halves of `half` frames.
///
/// While 42 ms or more are left of a long block (4,096 frames of 48 kHz) it
/// waits for a half and a half (48 ms): a card may stop for a while in a
/// refill. Shorter blocks, and those of 96 kHz, seldom get there; their
/// refill would come after the last step, where least is ahead.
#[must_use]
pub const fn now(ready: usize, rate: u32, head: i32, half: i32) -> bool {
    // A 24th of a second.
    let much = ready * 24 >= rate as usize;
    ready == 0 || head >= if much { half + half / 2 } else { half }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chore::{Ask, DecPeak, decide};
    use crate::pcm::{Book, Reading};

    const HALF: u32 = 1536;
    const RING: u32 = 16 * 1024;

    /// A stream at the DAC's rate and what its work costs (µs).
    #[derive(Clone, Copy, Debug)]
    struct Song {
        rate: u32,
        /// Frames the DAC gets of one decoder block, and of one step.
        block: u32,
        step: u32,
        /// The block is decoded as a whole before its first step.
        whole: bool,
        /// Bytes of a block, and the calls it is decoded in (FLAC takes a
        /// frame that does not fit the ring a channel at a time).
        bytes: u32,
        parts: u32,
        /// Bytes a call asks for before it begins (the largest it can take).
        want: u32,
        /// The decoder's work for a block; a step through the chain.
        dec: u32,
        dsp: u32,
        /// A refill of half the ring.
        fill: u32,
        /// One refill in so many takes so long (0: none does).
        stall: (u32, u32),
        /// Frames in the half when the song begins (a join).
        phase: u32,
        /// Bytes in the stream ring then.
        have: u32,
        /// A chore falls due every so often, is let in for so long and
        /// takes so long (0: none); the decoder's next call is [`RELOAD`]
        /// longer for it.
        chore: (u32, u32, u32),
        blocks: u32,
    }

    /// The decoder's code comes back into the page cache after a chore
    /// (`chore::MARGIN_US`).
    const RELOAD: u32 = 5_000;

    /// Made by ffmpeg, 48 kHz, 16 bit, at 144 MHz: the song of the bug.
    const FFMPEG: Song = Song {
        rate: 48_000,
        block: 4_608,
        step: 256,
        whole: true,
        bytes: 2_952,
        parts: 1,
        want: 2_952,
        dec: 11_000,
        dsp: 500,
        fill: 13_000,
        stall: (0, 0),
        phase: 0,
        have: RING,
        chore: (0, 0, 0),
        blocks: 60,
    };

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Heard {
        /// Halves with frames the DAC played before they were written.
        lost: u32,
        /// The least headroom (frames).
        least: i32,
        /// Refills the decoder had to ask for, and all.
        asked: u32,
        fills: u32,
        /// The fewest bytes a decoder's call found.
        low: u32,
    }

    type Rule = fn(&Song, u32, u32, i32) -> bool;

    /// The rule before 2026-12-31: at once.
    fn at_once(_: &Song, available: u32, _: u32, _: i32) -> bool {
        available < RING / 2
    }

    fn cured(s: &Song, available: u32, ready: u32, head: i32) -> bool {
        available < RING / 2 && now(ready as usize, s.rate, head, HALF as i32)
    }

    struct Loop {
        s: Song,
        /// µs since the DAC started.
        t: u64,
        running: bool,
        book: Book,
        /// Bytes in the stream ring, and those not read yet.
        have: u32,
        file: u32,
        h: Heard,
    }

    impl Loop {
        fn at(&self) -> Reading {
            let f = if self.running { self.t * u64::from(self.s.rate) / 1_000_000 } else { 0 };
            Reading { played: (f / u64::from(HALF)) as u32, at: (f % u64::from(HALF)) as u32 }
        }
        fn head(&mut self) -> i32 {
            if !self.running {
                return i32::MAX;
            }
            let r = self.at();
            let l = self.book.look(r);
            self.h.lost += l.stale;
            self.h.least = self.h.least.min(l.head);
            l.head
        }
        /// Frames into the PCM ring, with the wait at a half's end
        /// (`PcmOut::half`).
        fn put(&mut self, mut n: u32) {
            while n > 0 {
                let k = n.min(HALF - self.book.fill);
                n -= k;
                self.book.fill += k - 1;
                if !self.book.wrote() {
                    continue;
                }
                if !self.running {
                    self.running = self.book.written == 2;
                    self.t = 0;
                }
                if !self.running {
                    continue;
                }
                if self.book.full(self.at().played) {
                    let next = u64::from(self.at().played + 1) * u64::from(HALF);
                    // The loop runs again a little later than the interrupt.
                    self.t = (next * 1_000_000).div_ceil(u64::from(self.s.rate)) + 50;
                }
                let r = self.at();
                self.h.lost += self.book.boundary(r).stale;
            }
        }
        fn refill(&mut self) {
            let n = (RING - self.have).min(self.file);
            if n == 0 {
                return;
            }
            self.h.fills += 1;
            let stall = self.s.stall.0 != 0 && self.h.fills.is_multiple_of(self.s.stall.0);
            let us = u64::from(self.s.fill) * u64::from(n) / u64::from(RING / 2);
            self.t += if stall { u64::from(self.s.stall.1) } else { us };
            self.have += n;
            self.file -= n;
        }
    }

    /// `play_block` from the first block to the last one: the decoder's
    /// call (and the refill it asks for), its steps, after each the refill
    /// as `rule` has it.
    fn play(s: Song, rule: Rule) -> Heard {
        let h = Heard { least: i32::MAX, low: u32::MAX, ..Heard::default() };
        let mut l = Loop {
            s,
            t: 0,
            running: false,
            book: Book::new(HALF),
            have: s.have,
            file: s.blocks * s.bytes - s.have.min(s.blocks * s.bytes),
            h,
        };
        l.put(s.phase);
        let (mut peak, mut reload, mut next) = (DecPeak(0), 0, u64::from(s.chore.0));
        for _ in 0..s.blocks {
            for _ in 0..s.parts {
                l.h.low = l.h.low.min(l.have);
                if l.have < s.want && l.file > 0 {
                    l.h.asked += 1;
                    l.refill();
                }
                let dec = s.dec / s.parts + core::mem::take(&mut reload);
                peak = peak.after(dec);
                l.t += u64::from(dec);
                l.have = l.have.saturating_sub(s.bytes / s.parts);
            }
            let mut left = s.block;
            while left > 0 {
                l.t += u64::from(s.dsp);
                l.head();
                let n = left.min(s.step);
                l.put(n);
                left -= n;
                let head = l.head();
                if rule(&s, l.have, if s.whole { left } else { 0 }, head) {
                    l.refill();
                }
                // The chore, where `chore::decide` lets it run.
                if s.chore.0 != 0 && l.running && l.t >= next {
                    let a = Ask {
                        head: l.head(),
                        rate: s.rate,
                        roomy: (HALF + HALF / 2) as i32,
                        need_us: s.chore.1,
                        waited_us: (l.t - next) as u32,
                        dec_us: peak.0,
                        busy_us: 0,
                    };
                    if decide(&a).budget().is_some() {
                        l.t += u64::from(s.chore.2);
                        next = l.t + u64::from(s.chore.0);
                        reload = RELOAD;
                    }
                }
            }
        }
        l.h
    }

    fn phases() -> impl Iterator<Item = u32> {
        (0..HALF).step_by(64)
    }

    /// The most the decoder's work may be (ms) without a loss, whatever the
    /// place in the ring.
    fn most(s: Song, rule: Rule) -> i32 {
        let fits =
            |ms: i32| phases().all(|phase| play(Song { dec: ms as u32 * 1000, phase, ..s }, rule).lost == 0);
        (0..80).take_while(|&ms| fits(ms)).count() as i32 - 1
    }

    const SONGS: [(&str, Song); 24] = {
        const fn s(rate: u32, block: u32, step: u32, bytes: u32, parts: u32, dsp: u32) -> Song {
            Song { rate, block, step, whole: step < block, bytes, parts, want: bytes / parts, dsp, ..FFMPEG }
        }
        [
            ("FLAC 4608 48k 246k", FFMPEG),
            ("FLAC 4608 48k 900k", s(48_000, 4608, 256, 10_800, 1, 500)),
            ("FLAC 4608 48k/24", s(48_000, 4608, 256, 19_000, 2, 500)),
            ("FLAC 4608 44k", s(44_100, 4608, 256, 11_000, 1, 500)),
            ("FLAC 4096 48k", s(48_000, 4096, 256, 9_800, 1, 500)),
            ("FLAC 4096 44k", s(44_100, 4096, 256, 10_000, 1, 500)),
            // Dense music: a frame that may not fit the ring is taken a
            // channel at a time, each asking for the most it can need.
            ("FLAC 4096 44k 1.1M", Song { want: 8_700, ..s(44_100, 4096, 256, 12_400, 2, 500) }),
            ("FLAC 4096 48k/24 1.9M", Song { want: 12_800, ..s(48_000, 4096, 256, 20_700, 2, 500) }),
            ("FLAC 1152 44k", s(44_100, 1152, 256, 2_800, 1, 500)),
            ("FLAC 4096 96k/24 3M", s(48_000, 2048, 128, 16_000, 2, 600)),
            ("FLAC 4608 96k/24 5M", s(48_000, 2304, 128, 30_000, 2, 600)),
            ("ALAC 4096 48k", s(48_000, 4096, 256, 9_800, 1, 500)),
            ("ALAC 4096 44k", s(44_100, 4096, 256, 10_000, 1, 500)),
            ("WavPack/APE 48k", s(48_000, 512, 512, 1_250, 1, 1_000)),
            ("WavPack 96k", s(48_000, 256, 256, 1_700, 1, 1_200)),
            ("MP3 48k 320k", s(48_000, 1152, 1152, 960, 1, 2_000)),
            ("MP3 44k 320k", s(44_100, 1152, 1152, 1_044, 1, 2_000)),
            ("AAC 1024 44k", s(44_100, 1024, 1024, 740, 1, 2_000)),
            ("HE-AAC 2048 44k", s(44_100, 2048, 2048, 370, 1, 4_000)),
            ("Vorbis 1024 48k", s(48_000, 1024, 1024, 700, 1, 2_000)),
            ("Vorbis 4096 48k", s(48_000, 4096, 4096, 2_700, 1, 8_000)),
            ("Opus 960", s(48_000, 960, 960, 480, 1, 2_000)),
            ("WAV 16 48k", s(48_000, 512, 512, 2_048, 1, 800)),
            ("FLAC 4608 48k, 2x", s(48_000, 2304, 128, 2_952, 1, 1_200)),
        ]
    };

    /// Regression (2026-12-31): a FLAC file made by ffmpeg (48 kHz, blocks
    /// of 4,608 frames) lost 0.1 to 4 ms of sound now and then in the
    /// middle of a song (`pcm: head -188 ub=fill:13ms … f=256`): the
    /// refill came right after the decoder's call, before the block it had
    /// made was written, and a chore had just taken all but its margin.
    #[test]
    fn regress_a_refill_came_between_a_block_and_its_sound() {
        // As measured at 144 MHz: decoder calls of 11 ms, refills of 13 ms.
        // Assumed: a chore of 36 ms, the longest `chore::decide` lets in
        // here (the open of the next file took 31 ms on the player). It
        // falls somewhere else in the block each time.
        let least = |rule: Rule| {
            let song = |k: u32| Song { chore: (100_000 + 1_237 * k, 36_000, 36_000), ..FFMPEG };
            (0..2_000).map(|k| play(song(k), rule)).min_by_key(|h| h.least).unwrap_or_default()
        };
        let (was, is) = (least(at_once), least(cured));
        assert!(was.lost > 0 && (-200..0).contains(&was.least), "{was:?}");
        assert!(is.lost == 0 && is.least > 300, "{is:?}");
        // The longest work a block may take (ms) with refills of 5 to 25 ms,
        // whatever the place in the ring: a half's time, as without refills.
        for (name, s) in SONGS.iter().filter(|(_, s)| s.whole && s.block >= 4_096 && s.parts == 1) {
            let half = (HALF * 1000 / s.rate) as i32 - 1;
            for fill in (5..=25).step_by(5).map(|k| k * 1000) {
                // One refill brings a block's bytes, at least half the ring.
                let s = Song { fill: fill * (RING / 2) / s.bytes.max(RING / 2), ..*s };
                assert!(most(s, cured) >= half, "{name}, refills of {fill} us");
            }
            assert!(most(Song { fill: 15_000, ..*s }, at_once) < 24, "{name}");
        }
    }

    /// The refill that waits is not a new loss: at every place in the ring,
    /// with short and long refills, one of 200 ms now and then, the stream
    /// ring full or just above half at the start, from the first block (the
    /// DAC still stopped, as after a seek) to the file's last bytes.
    #[test]
    fn a_refill_that_waits_costs_nothing_elsewhere() {
        for (name, s) in SONGS {
            for dec in (1..=33).step_by(4).map(|k| k * 1000) {
                for fill in [5_000, 12_000, 25_000] {
                    for (stall, have) in [
                        ((0, 0), RING),
                        ((7, 200_000), RING),
                        ((0, 0), RING / 2 + 1),
                        ((5, 40_000), RING / 2 + 1),
                    ] {
                        for phase in phases() {
                            let chore = if phase % 128 == 0 { (0, 0, 0) } else { (90_000, 20_000, 20_000) };
                            let s = Song { dec, fill, phase, stall, have, chore, ..s };
                            let (was, is) = (play(s, at_once), play(s, cured));
                            // A decoder that holds nothing: nothing changes.
                            assert!(s.whole || is == was, "{name} {s:?}: {is:?}, was {was:?}");
                            // No more refills the decoder asks for, none
                            // more in all, no call that finds fewer bytes.
                            assert!(is.asked <= was.asked, "{name} {s:?}: {is:?}, was {was:?}");
                            assert!(is.low >= was.low, "{name} {s:?}: {is:?}, was {was:?}");
                            assert!(is.fills <= was.fills, "{name} {s:?}: {is:?}, was {was:?}");
                            // No loss where there was none.
                            assert!(was.lost > 0 || is.lost == 0, "{name} {s:?}: {is:?}, was {was:?}");
                        }
                    }
                }
            }
        }
    }

    /// A card that stops for 36 or 45 ms in a refill now and then breaks
    /// nothing in a long block; with a half (32 ms) ahead it did.
    #[test]
    fn a_card_that_stops_for_45_ms_breaks_no_long_block() {
        fn a_half(_: &Song, available: u32, ready: u32, head: i32) -> bool {
            available < RING / 2 && (ready == 0 || head >= HALF as i32)
        }
        // One refill in 5 to 10 takes so long, the others 8 ms.
        let lost = |s: Song, long: u32, rule: Rule| {
            let all = (5..11).flat_map(|k| phases().map(move |phase| (k, phase)));
            all.filter(|&(k, phase)| {
                let s = Song { dec: 11_000, fill: 8_000, stall: (k, long), phase, blocks: 200, ..s };
                play(s, rule).lost > 0
            })
            .count()
        };
        for (name, s) in SONGS.iter().filter(|(_, s)| s.whole && s.block >= 4_096) {
            let (half, is) = (lost(*s, 36_000, a_half), lost(*s, 36_000, cured));
            assert!(half > 0, "{name}");
            if s.parts == 1 {
                assert_eq!((is, lost(*s, 45_000, cured)), (0, 0), "{name}");
            } else {
                // The refill in the middle of a frame that does not fit the
                // ring cannot wait.
                assert!(is * 2 < half, "{name}: {is} of {half}");
            }
        }
    }

    #[test]
    fn at_a_songs_tail_and_with_the_dac_stopped_it_does_not_wait() {
        assert!(now(4_352, 48_000, i32::MAX, 1536));
        // The writer is in the half being played (`Book::early`).
        let mut b = Book::new(HALF);
        (b.written, b.fill) = (5, 300);
        assert!(now(4_352, 48_000, b.headroom(Reading { played: 3, at: 400 }), HALF as i32));
        // Short of a half: only with nothing decoded.
        let at = |ready, rate, head| now(ready, rate, head, 1536);
        assert!(!at(1, 48_000, 1535) && at(1, 48_000, 1536) && at(0, 48_000, -5));
        // Much is left: a half and a half.
        assert!(at(1_999, 48_000, 1536) && !at(2_000, 48_000, 2303) && at(2_000, 48_000, 2304));
        assert!(at(3_840, 96_000, 1536) && !at(3_840, 44_100, 1536));
    }
}
