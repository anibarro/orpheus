//! What a recording costs the processor, and what is recorded instead when
//! the clock may not go high enough for it (REC-FIX, 2026-12-26).
//!
//! The encoders were counted on an emulated Cortex-M4 whose memory never
//! waits: the release code of `Session::feed` over music, hiss and noise at
//! 44.1 kHz, the dearest of them here, without and with the chain (low-cut,
//! automatic gain, voice activation). A player needs more, for its code
//! comes from the flash: 2.1 to 2.4 times as many cycles for the decoders
//! that were measured both ways (DSP-96).

use crate::chain::ChainConfig;
use crate::encoder::{Format, Params};

/// Player cycles for ten counted ones.
const PLAYER: u32 = 24;
/// Percent of the clock a recording may take: the card's writes, the
/// interface and the meters need the rest.
pub const FIT_PCT: u32 = 60;

/// Cycles a frame as counted.
const fn counted(p: &Params, chain: &ChainConfig) -> u32 {
    let ch = if p.channels == 2 { 2 } else { 1 };
    let chain = if chain.lowcut || chain.agc || chain.vox_db != 0 { 92 * ch } else { 0 };
    chain
        + match (p.format, ch) {
            (Format::Wav, 1) => 40,
            (Format::Wav, _) => 78,
            (Format::Adpcm, 1) => 113,
            (Format::Adpcm, _) => 222,
            (Format::Flac, 1) => 203,
            (Format::Flac, _) => 455,
            // Not counted this way: 276,728 multiply-adds at most for a frame
            // of 20 ms, 7 cycles each (04 §5.2, assumed), over `PLAYER`.
            #[cfg(feature = "voice")]
            (Format::Speex, _) => 2_523,
        }
}

/// The clock a recording fills on a player, in MHz (rounded up).
#[must_use]
pub const fn needs_mhz(p: &Params, chain: &ChainConfig) -> u32 {
    (counted(p, chain) * PLAYER / 10 * (p.rate / 100)).div_ceil(10_000)
}

/// Whether a core clock of `mhz` carries the recording.
#[must_use]
pub const fn fits(p: &Params, chain: &ChainConfig, mhz: u32) -> bool {
    needs_mhz(p, chain) * 100 <= mhz * FIT_PCT
}

/// The lowest of the clocks `mhz` (rising) that carries the recording, by
/// its place; the last one if none does.
#[must_use]
pub fn floor(p: &Params, chain: &ChainConfig, mhz: &[u32]) -> usize {
    mhz.iter().position(|&m| fits(p, chain, m)).unwrap_or(mhz.len().saturating_sub(1))
}

/// The recording for a clock that goes no higher than `mhz` (Battery saver
/// holds it at 24 MHz, 48 on the USB cable): as asked for, or in a format
/// that keeps up. That is WAV: the cheapest, and FLAC's quality; a voice
/// recording becomes WAV ADPCM if that fits.
#[must_use]
pub const fn fitted(p: Params, chain: &ChainConfig, mhz: u32) -> Params {
    if fits(&p, chain, mhz) {
        return p;
    }
    #[cfg(feature = "voice")]
    if matches!(p.format, Format::Speex) {
        let q = Params { format: Format::Adpcm, level: 0, ..p };
        if fits(&q, chain, mhz) {
            return q;
        }
    }
    Params { format: Format::Wav, level: 0, ..p }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Quality, encoder::RATE_VOICE};

    /// The governor's levels from its floors 0–4, MHz.
    const LEVELS: [u32; 5] = [48, 96, 144, 192, 288];
    const BARE: ChainConfig = ChainConfig { lowcut: false, agc: false, vox_db: 0 };
    const FULL: ChainConfig = ChainConfig { lowcut: true, agc: true, vox_db: -40 };

    fn all() -> impl Iterator<Item = (Params, ChainConfig)> {
        [Format::Wav, Format::Adpcm, Format::Flac].into_iter().flat_map(|format| {
            [(1u8, BARE), (1, FULL), (2, BARE), (2, FULL)].into_iter().flat_map(move |(channels, chain)| {
                [Quality::Voice, Quality::Standard, Quality::High]
                    .map(move |q| (Params { rate: q.rate(), channels, format, level: 1 }, chain))
            })
        })
    }

    /// Every format and source keeps up in Automatic, far below the top.
    #[test]
    fn every_recording_has_a_floor_that_carries_it() {
        for (p, c) in all() {
            let f = floor(&p, &c, &LEVELS);
            assert!(f <= 2 && fits(&p, &c, LEVELS[f]), "{p:?} {c:?}: {} MHz", needs_mhz(&p, &c));
            assert_eq!(fitted(p, &c, 288), p);
            // The Recorder's source, the microphone, at 96 MHz or less.
            assert!(p.channels == 2 || f <= 1, "{p:?}");
        }
        assert_eq!(
            floor(&Params { rate: 48_000, channels: 2, format: Format::Flac, level: 1 }, &FULL, &[1]),
            0
        );
    }

    /// Battery saver: what does not fit is recorded in a format that does.
    #[test]
    fn battery_saver_falls_back_instead_of_losing_sound() {
        for (p, c) in all() {
            for mhz in [24, 48] {
                let q = fitted(p, &c, mhz);
                assert_eq!((q.rate, q.channels), (p.rate, p.channels));
                assert!(q == p || q.format == Format::Wav);
                // 48 kHz with the whole chain takes two thirds of 24 MHz even so:
                // the least there is, and less than all.
                assert!(p.channels == 2 || needs_mhz(&q, &c) * 100 <= mhz * 67, "{q:?}");
                assert!(p.channels == 2 || mhz == 24 || q == p || c == FULL, "{p:?} at 48 MHz");
            }
        }
        let mic = Params { rate: 44_100, channels: 1, format: Format::Flac, level: 1 };
        assert_eq!(fitted(mic, &FULL, 24).format, Format::Wav);
        assert_eq!(fitted(Params { rate: RATE_VOICE, ..mic }, &FULL, 24).format, Format::Flac);
        let fm = Params { channels: 2, ..mic };
        assert_eq!(fitted(fm, &BARE, 48).format, Format::Wav);
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_voice_recording_becomes_adpcm() {
        let p = Params { rate: RATE_VOICE, channels: 1, format: Format::Speex, level: 2 };
        assert_eq!(fitted(p, &FULL, 288), p);
        assert_eq!(fitted(p, &FULL, 24).format, Format::Adpcm);
    }
}
