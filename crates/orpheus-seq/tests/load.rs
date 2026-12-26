//! What the Sequencer costs on the YM03 by the synthesiser's cost table
//! (`orpheus_synth::load::PLAYER`, cycles measured on the player at 144 MHz),
//! and what its load governor makes of it: the pieces planned, rendered and
//! "measured" as `fw/firmware/src/audio/seq.rs` does, with the estimate as
//! the measurement. The table knows the synthesiser only; the step player's
//! own share is counted apart (docs/status-inbox/SEQ-FW.md).

use orpheus_seq::model::{PATTERNS, TRACKS};
use orpheus_seq::orpheus_synth::Engine;
use orpheus_seq::orpheus_synth::load::{self, Governor, Level};
use orpheus_seq::{Chord, Project, Sequencer, Step, SynthStep, demo};

const RATE: u32 = 44_100;
const BLOCK: usize = 96;

struct Load {
    /// Cycles a frame: mean, most.
    mean: u32,
    most: u32,
    /// The highest clock asked for, MHz; the furthest the governor shed.
    mhz: u32,
    level: Level,
    /// Fewest voices allowed.
    voices: u8,
    voices_most: usize,
    /// Of the time, per mille: without the reverb, with fewer voices allowed.
    no_reverb: u32,
    fewer: u32,
    /// Voices faded by the governor.
    cut: usize,
}

/// `seconds` of `p` under the governor (or, without, the plain cost).
fn play(p: &Project, seconds: u32, governed: bool) -> Load {
    play_at(p, seconds, governed, 100)
}

/// … on a player that needs `more` per cent of the table's cycles.
fn play_at(p: &Project, seconds: u32, governed: bool, more: u32) -> Load {
    let mut s = Sequencer::new(RATE);
    let mut e = Box::new(Engine::new(RATE, 1));
    let _ = e.chorus_memory();
    let mut g = Governor::new(16, 144_000_000, RATE);
    let mut l = Load {
        mean: 0,
        most: 0,
        mhz: 0,
        level: Level::Full,
        voices: 16,
        voices_most: 0,
        no_reverb: 0,
        fewer: 0,
        cut: 0,
    };
    let (mut dry, mut few) = (0u64, 0u64);
    let (mut sum, mut frames) = (0u64, 0u64);
    let mut out = [0i16; 2 * BLOCK];
    s.play();
    while frames < u64::from(seconds * RATE) {
        let before = e.estimate(&load::PLAYER);
        let mut n = BLOCK;
        if governed {
            g.set_clock(load::CLOCKS_MHZ[usize::from(g.clock())] * 1_000_000, RATE);
            g.set_head(load::HEAD_FULL_US);
            let plan = g.plan(&before);
            e.set_fx_enabled(plan.fx);
            e.set_voice_limit(usize::from(plan.limit));
            if let Some(k) = plan.keep {
                l.cut += e.shed(usize::from(k));
            }
            n = (plan.frames as usize).clamp(1, BLOCK);
        }
        s.render_i16(p, &mut e, &mut out[..2 * n]);
        let after = e.estimate(&load::PLAYER).total();
        let cost = before.total().max(after);
        if governed {
            g.measured(&before, after, n as u32, cost * n as u32 * more / 100, 0);
            l.mhz = l.mhz.max(g.mhz());
            if g.level() as u8 > l.level as u8 {
                l.level = g.level();
            }
            l.voices = l.voices.min(g.limit());
            dry += if g.level() as u8 >= Level::Reverb as u8 { n as u64 } else { 0 };
            few += if g.level() == Level::Voices { n as u64 } else { 0 };
            assert!(!g.give_up());
        }
        l.voices_most = l.voices_most.max(e.active_voices());
        l.most = l.most.max(cost);
        sum += u64::from(cost) * n as u64;
        frames += n as u64;
    }
    l.mean = (sum / frames) as u32;
    (l.no_reverb, l.fewer) = ((dry * 1000 / frames) as u32, (few * 1000 / frames) as u32);
    l
}

fn show(what: &str, p: &Project, l: &Load) {
    let pct = |c: u32, mhz: u32| u64::from(c) * u64::from(RATE) / (u64::from(mhz) * 10_000);
    println!(
        "{what} ({}): mean {} most {} cycles a frame ({} %, {} % of 144 MHz; most {} % of 288), up to {} voices; \
         {} MHz, {:?}, at least {} voices; per mille of the time without reverb {}, with fewer voices {}; {} cut",
        p.name(),
        l.mean,
        l.most,
        pct(l.mean, 144),
        pct(l.most, 144),
        pct(l.most, 288),
        l.voices_most,
        l.mhz,
        l.level,
        l.voices,
        l.no_reverb,
        l.fewer,
        l.cut
    );
}

/// The drum demo plays whole: the governor raises the clock at most.
#[test]
fn the_demo_beat_plays_whole() {
    let mut p = Box::new(Project::NEW);
    demo::beat(&mut p);
    show("plain", &p, &play(&p, 30, false));
    let l = play(&p, 30, true);
    show("governed", &p, &l);
    assert_eq!((l.level, l.voices, l.cut), (Level::Full, 16, 0));
}

/// The demo song is arranged to play whole too (it did not until 2026-12-26:
/// 112 % of the highest clock at its fullest, without reverb for nearly all
/// of its length and with fewer voices for most of it): under 90 % of
/// 288 MHz at its fullest, and nothing shed even if the player needs a tenth
/// more than the table says.
#[test]
fn the_demo_song_plays_whole() {
    let mut p = Box::new(Project::NEW);
    demo::song(&mut p);
    let plain = play(&p, 60, false);
    show("plain", &p, &plain);
    assert!(u64::from(plain.most) * u64::from(RATE) < 288_000_000 * 9 / 10);
    for more in [100, 110] {
        let l = play_at(&p, 60, true, more);
        show("governed", &p, &l);
        assert_eq!((l.level, l.voices, l.cut), (Level::Full, 16, 0), "at {more} % of the table");
    }
}

/// The most a project can ask for: every step of every drum track with four
/// ratchets, chords with a long gate on both synth tracks, 240 BPM,
/// with the demo song's kits and bass, the four-operator piano and the reverb. The governor gets there without giving up.
#[test]
fn the_densest_project_is_shed_not_late() {
    let mut p = Box::new(Project::NEW);
    demo::song(&mut p);
    for pat in 0..PATTERNS {
        p.set_len(pat, 64);
        for step in 0..64 {
            for t in 0..TRACKS {
                p.set_step(pat, t, step, Step::hit(127).with_ratchet(4));
            }
            for t in 0..2 {
                let n = SynthStep::note(48, 100).with_chord(Chord::Seventh).with_gate(demo::gate_code(16));
                p.set_synth_step(pat, t, step, n);
            }
        }
    }
    p.set_tempo(24_000);
    p.set_preset(1, 7); // fm-epiano
    p.set_synth_sends(1, 30, 40);
    p.set_synth_sends(0, 0, 8);
    p.set_drum_sends(0, 12);
    show("plain", &p, &play(&p, 20, false));
    let l = play(&p, 20, true);
    show("governed", &p, &l);
    assert_eq!(l.mhz, 288);
    assert_eq!(l.level, Level::Voices);
    assert!(l.voices >= load::MIN_VOICES);
}
