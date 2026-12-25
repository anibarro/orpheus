//! Now Playing › Speed on the player (0x0206; AU-6; feature `speed`, whose
//! stand-in without it is in `audio.rs`): the time stretch
//! (`orpheus_dsp::stretch`) between the DSP chain and the PCM ring.
//!
//! Its state lives at the end of the decoder arena's spare part, up to
//! 4 KiB; file I/O keeps `SPARE`. [`state`] is the one place that hands the
//! memory out, or refuses: Opus in stereo leaves 2,352 B (the small state,
//! stereo packed); a decoder that leaves less than 2,344 B (FLAC in stereo
//! with blocks above 7,311 frames) plays at 1×, and so does MIDI (the synth
//! takes the whole pool). At 1× nothing of this runs.
//!
//! [`PcmOut::tempo`] says that the state holds sound of the current output:
//! it lives on across a gapless join (`play_file`), is played out where the
//! output ends ([`run_out`]) and dropped where it stops (`PcmOut::stop`).
//! Speech and the key click are mixed after the stretch, at their own
//! speed.

use orpheus_dsp::stretch::{self, SPEED_ONE, Stretch, Tempo, TempoSink};

use super::{
    CLICK_AT, Fed, Ordering, PcmBlock, PcmOut, SCRATCH_FRAMES, SPARE, click_mix, media, scratch16, speech,
};

/// Samples of the scratch the feeder uses (all of it).
const SAMPLES: usize = SCRATCH_FRAMES * 4;

/// The stretch's memory (`Stretch::new_in`, then `Stretch::find`); empty:
/// the decoder leaves it no room.
pub(super) type Held<'m> = &'m mut [u8];

/// The arena's free part `free` (what the decoder does not use, or all of it
/// between two decoders) as file I/O's and the stretch's, always the arena's
/// last bytes, so that a state outlives the decoder beside it. Empty when
/// `stretch::room` refuses: the track plays at 1×. **The only place that
/// decides where the state lives and whether there is one.**
pub(super) fn state(free: &mut [u8]) -> (&mut [u8], Held<'_>) {
    let n = stretch::room(free.len(), SPARE).unwrap_or(0);
    free.split_at_mut(free.len() - n)
}

#[inline(always)]
pub(super) fn is_some(s: &Held<'_>) -> bool {
    !s.is_empty()
}

/// The state of the track before fits in this one's memory.
pub(super) fn keeps(s: &mut Held<'_>) -> bool {
    Stretch::find(s).is_some()
}

/// No stretch for the rest of this track (`slower`: the decoder does not
/// keep up). What it holds (under 0.1 s) is dropped: the output has just
/// run dry.
pub(super) fn give_up(out: &mut PcmOut, s: &mut Held<'_>) {
    off(out);
    *s = &mut [];
}

/// The next block goes through the stretch.
#[inline(always)]
pub(super) fn wanted(out: &PcmOut, s: &Held<'_>) -> bool {
    is_some(s) && (out.tempo || media::speed() != SPEED_ONE)
}

struct Pieces<'a, 'b> {
    out: &'a mut PcmOut,
    /// The decoder's block and the chain over it; none when the stretch only
    /// plays out.
    src: Option<(&'a mut orpheus_dsp::Chain, &'a PcmBlock<'b>)>,
    stereo: bool,
    frames: &'a mut u32,
}

impl TempoSink for Pieces<'_, '_> {
    fn source(&mut self, from: usize, dst: &mut [i16]) -> (usize, usize) {
        match &mut self.src {
            Some((chain, block)) => chain.process_to16(block, from, dst),
            None => (0, 0),
        }
    }

    fn piece(&mut self, s: &mut [i16]) {
        let (n, ch) = (s.len(), 1 + usize::from(self.stereo));
        if CLICK_AT.load(Ordering::Relaxed) != u32::MAX {
            click_mix(s, n, ch, orpheus_dsp::click::mix_i16);
        }
        if speech::wanted() {
            speech::mix_i16(s, n, ch);
        }
        self.out.look();
    }

    #[inline(always)]
    fn frame(&mut self, f: &[i16]) -> bool {
        let l = f.first().copied().unwrap_or(0) as u16;
        let r = if self.stereo { f.get(1).copied().unwrap_or(0) as u16 } else { l };
        *self.frames += 1;
        self.out.put(u32::from(l) | u32::from(r) << 16)
    }
}

/// The stretch made ready for the next block (a new one when the speed has
/// just left 1×). None: no memory, or a format it cannot take.
#[inline(never)]
fn ready<'m>(out: &mut PcmOut, chain: &orpheus_dsp::Chain, mem: &'m mut [u8]) -> Option<Stretch<'m>> {
    let mut s = if out.tempo { Stretch::find(mem) } else { Stretch::new_in(mem) }?;
    out.tempo = s.set_format(chain.output_rate(), usize::from(chain.format().channels));
    s.set_speed(media::speed());
    out.tempo.then_some(s)
}

/// One decoder block through the stretch: its samples ([`PcmOut::lag`]: the
/// source frames the stretch still holds). The block back: the speed is 1×, it goes
/// the plain way (what the stretch held has been written).
pub(super) async fn block<'b>(
    out: &mut PcmOut,
    chain: &mut orpheus_dsp::Chain,
    s: &mut Held<'_>,
    block: PcmBlock<'b>,
    frames: &mut u32,
) -> Result<usize, PcmBlock<'b>> {
    let Some(mut s) = ready(out, chain, s) else {
        off(out);
        return Err(block);
    };
    let (stereo, rate) = (chain.format().channels == 2, chain.format().rate);
    // 1× again and past the last cut: the rest, then without the stretch.
    let plain = s.is_plain();
    if plain {
        s.end();
    }
    let ratio = rate / chain.output_rate().max(1);
    let src = if plain { None } else { Some((chain, &block)) };
    run(&mut s, &mut Pieces { out: &mut *out, src, stereo, frames }).await;
    if plain {
        off(out);
        return Err(block);
    }
    let held = s.pending().max(0) as u32 * ratio.max(1);
    let samples = match &block {
        PcmBlock::I16(s) => s.len(),
        PcmBlock::I32(s) => s.len(),
    };
    out.lag = held.min(u32::from(u16::MAX)) as u16;
    Ok(samples)
}

/// The stretch holds nothing (any more).
fn off(out: &mut PcmOut) -> bool {
    out.lag = 0;
    core::mem::take(&mut out.tempo)
}

async fn run(s: &mut Stretch<'_>, p: &mut Pieces<'_, '_>) {
    let mut t = Tempo::new();
    while t.run(s, scratch16(SAMPLES), p) == Fed::Wait {
        p.out.half().await;
    }
}

/// The output ends (a track's end, a faded pause) or goes on without the
/// stretch (a gapless next track that leaves it no room): what it holds is
/// played.
pub(super) async fn run_out(out: &mut PcmOut, s: &mut Held<'_>) {
    if !off(out) {
        return;
    }
    let Some(mut s) = Stretch::find(s) else { return };
    s.end();
    let stereo = s.channels() == 2;
    run(&mut s, &mut Pieces { out, src: None, stereo, frames: &mut 0 }).await;
}

/// The output's natural end: what the stretch holds, then
/// [`PcmOut::finish`].
pub(super) async fn finish(out: &mut PcmOut, s: &mut Held<'_>) {
    run_out(out, s).await;
    out.finish().await;
}
