//! Now Playing › Speed on the player (0x0206; AU-6; feature `speed`, whose
//! stand-in without it is in `audio.rs`): the time stretch
//! (`orpheus_dsp::stretch`) between the decoder and the DSP chain, which works
//! on what comes out of it (DSP-96: before it, the equaliser ran over twice
//! the sound at 2×).
//!
//! Its state lives at the end of the decoder arena's spare part, up to
//! 4 KiB; file I/O keeps `SPARE`. [`state`] is the one place that hands the
//! memory out, or refuses: Opus in stereo leaves 2,336 B (the small state,
//! stereo packed); a decoder that leaves less than 2,336 B (FLAC in stereo
//! with blocks above 7,310 frames) plays at 1×, and so does MIDI (the synth
//! takes the whole pool). At 1× nothing of this runs.
//!
//! [`PcmOut::tempo`] says that the state holds sound of the current output:
//! it lives on across a gapless join (`play_file`), is played out where the
//! output ends ([`run_out`]) and dropped where it stops (`PcmOut::stop`).
//! Speech and the key click are mixed after both, at their own speed.

use orpheus_dsp::Chain;
use orpheus_dsp::stretch::{self, SPEED_ONE, Stretch, Tempo, TempoSink};

use super::{
    Beside, CHAIN, CLICK_AT, Fed, Ordering, PIECE_WORDS, PcmBlock, PcmOut, SPARE, Spare, beside_decoder,
    click_mix, effects, media, speech,
};

/// Samples of the piece buffer the feeder uses (all of it).
const SAMPLES: usize = 2 * PIECE_WORDS;

/// Beside Opus in stereo there is just enough (RAM-1 and AU-6 together were
/// 8 bytes short, and every such file would have played at 1×). Not with
/// `playlists`, whose state takes 2.3 KB of the arena's end.
const _: () = assert!(
    stretch::room(super::ARENA - crate::library::STATE - orpheus_codecs::opus_arena(2), SPARE).is_some()
        != cfg!(feature = "playlists")
);

/// The stretch's memory (`Stretch::new_in`, then `Stretch::find`); empty:
/// the decoder leaves it no room.
pub(super) type Held<'m> = &'m mut [u8];

/// The stretch's part of what lies beside a decoder: always the arena's last
/// bytes, so that a state outlives the decoder. Empty when `stretch::room`
/// refuses: the track plays at 1×. **The only place that decides where the
/// state lives and whether there is one.**
pub(super) fn state<'m>(beside: &mut Beside<'m>) -> Held<'m> {
    beside.claim_end(|free| stretch::room(free, 0)).unwrap_or_default()
}

/// The state and the pieces' memory between two decoders: nothing else is
/// in the arena.
fn alone(arena: &mut [u8]) -> Option<(Held<'_>, Spare<'_>)> {
    let (_, mut beside) = beside_decoder(arena, 0)?;
    Some((state(&mut beside), beside.spare()?))
}

#[inline(always)]
pub(super) fn is_some(s: &Held<'_>) -> bool {
    !s.is_empty()
}

/// The state of the track before fits in this one's memory.
pub(super) fn keeps(s: &mut Held<'_>) -> bool {
    Stretch::find(s).is_some()
}

/// The next block goes through the stretch.
#[inline(always)]
pub(super) fn wanted(out: &PcmOut, s: &Held<'_>) -> bool {
    is_some(s) && (out.tempo || out.speed() != SPEED_ONE)
}

struct Pieces<'a, 'b> {
    out: &'a mut PcmOut,
    chain: &'a mut Chain,
    /// The decoder's block; none when the stretch only plays out.
    src: Option<&'a PcmBlock<'b>>,
    stereo: bool,
    frames: &'a mut u32,
}

impl TempoSink for Pieces<'_, '_> {
    fn source(&mut self, from: usize, dst: &mut [i16]) -> (usize, usize) {
        self.src.map_or((0, 0), |block| self.chain.to16(block, from, dst))
    }

    fn piece(&mut self, s: &mut [i16]) {
        self.chain.after_stretch(s);
        let (n, ch) = (s.len(), 1 + usize::from(self.stereo));
        if CLICK_AT.load(Ordering::Relaxed) != u32::MAX {
            click_mix(s, n, ch, orpheus_dsp::click::mix_i16);
        }
        if effects::wanted() {
            effects::mix_i16(s, n, ch);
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

/// A new stretch. Out of line: once when the speed leaves 1×, and `ready`,
/// which runs per block, had 16 B more than its lines (hot.toml,
/// `tempo-run`).
#[cold]
#[inline(never)]
fn fresh(mem: &mut [u8]) -> Option<Stretch<'_>> {
    Stretch::new_in(mem)
}

/// The stretch made ready for the next block (a new one when the speed has
/// just left 1×). None: no memory, or a format it cannot take.
#[inline(never)]
fn ready<'m>(out: &mut PcmOut, chain: &Chain, mem: &'m mut [u8]) -> Option<Stretch<'m>> {
    let mut s = if out.tempo { Stretch::find(mem) } else { fresh(mem) }?;
    out.tempo = s.set_format(chain.output_rate(), usize::from(chain.format().channels));
    s.set_speed(out.speed());
    out.tempo.then_some(s)
}

/// One decoder block through the stretch: its samples ([`PcmOut::lag`]: the
/// source frames the stretch still holds). The block back: the speed is 1×, it goes
/// the plain way (what the stretch held has been written).
pub(super) async fn block<'b>(
    out: &mut PcmOut,
    chain: &mut Chain,
    s: &mut Held<'_>,
    spare: &mut Spare<'_>,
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
    let src = if plain { None } else { Some(&block) };
    run(&mut s, spare, &mut Pieces { out: &mut *out, chain, src, stereo, frames }).await;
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

async fn run(s: &mut Stretch<'_>, spare: &mut Spare<'_>, p: &mut Pieces<'_, '_>) {
    let mut t = Tempo::new();
    while t.run(s, spare.piece16(SAMPLES), p) == Fed::Wait {
        p.out.half().await;
    }
}

/// The output ends (a track's end, a faded pause) or goes on without the
/// stretch (a gapless next track that leaves it no room): what it holds is
/// played, through the chain (whose format is still the track's).
pub(super) async fn run_out(out: &mut PcmOut, chain: &mut Chain, s: &mut Held<'_>, spare: &mut Spare<'_>) {
    if !off(out) {
        return;
    }
    let Some(mut s) = Stretch::find(s) else { return };
    s.end();
    let stereo = s.channels() == 2;
    run(&mut s, spare, &mut Pieces { out, chain, src: None, stereo, frames: &mut 0 }).await;
}

/// [`run_out`] between two decoders.
pub(super) async fn run_out_in(out: &mut PcmOut, chain: &mut Chain, arena: &mut [u8]) {
    if let Some((mut s, mut spare)) = alone(arena) {
        run_out(out, chain, &mut s, &mut spare).await;
    }
}

/// The output's natural end: what the stretch holds, then
/// [`PcmOut::finish`].
pub(super) async fn finish(out: &mut PcmOut, chain: &mut Chain, s: &mut Held<'_>, spare: &mut Spare<'_>) {
    run_out(out, chain, s, spare).await;
    out.finish().await;
}

/// [`finish`] between two decoders.
pub(super) async fn finish_in(out: &mut PcmOut, arena: &mut [u8]) {
    // SAFETY: initialised at the start of the audio task, which is the only
    // user; between two files nobody holds it.
    let chain = unsafe { (*(&raw mut CHAIN)).assume_init_mut() };
    run_out_in(out, chain, arena).await;
    out.finish().await;
}
