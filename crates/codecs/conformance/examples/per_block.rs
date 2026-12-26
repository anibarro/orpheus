//! `per_block dec FILE|alac:NAME|aac:NAME N`, `chain STAGES N`, `speed
//! PERCENT N`, `midi SONG N`: N blocks of one decoder, the DSP chain, the
//! time stretch or the synth, and nothing else, for callgrind (`cargo xtask
//! per-block --update`, which runs two N and takes the difference).

use std::process::ExitCode;

use orpheus_audio::{ContainerInfo, PcmBlock, SampleKind};
use orpheus_codec_conformance::{aacgen, alacgen, drive};
use orpheus_dsp::{Chain, CrossfeedParams, Format, MeterMode, OutWidth, Preset, stretch::Stretch};
use orpheus_midi::{MidiPlayer, Options, SliceSource, demo};

/// Frames of a chain's or stretch's block, as an MP3 frame.
const FRAMES: usize = 1152;

fn file(a: &str) -> Vec<u8> {
    let pick = |c: Vec<(String, Vec<u8>, bool)>, s: &str| {
        c.into_iter().find(|(n, _, _)| n.contains(s)).expect("no such generated file").1
    };
    if let Some(s) = a.strip_prefix("alac:") {
        pick(alacgen::corpus(), s)
    } else if let Some(s) = a.strip_prefix("aac:") {
        pick(aacgen::corpus(), s)
    } else {
        std::fs::read(a).expect("the input file")
    }
}

/// Decode `n` blocks; the number done.
fn decode(name: &str, n: usize) -> usize {
    let f = file(name);
    let ext = name.rsplit('.').next();
    let cfg = drive::Cfg { ring: 32768, chunk: 32768, arena: 200 << 10, force: None };
    let mut src = drive::source(&f, &cfg);
    let (format, mp4) = drive::probe(&mut src, &cfg, ext).expect("probe");
    let hint = ContainerInfo { format, mp4: mp4.as_ref(), ..ContainerInfo::default() };
    let mut arena = vec![0u8; cfg.arena];
    let (mut d, _, _) = drive::open(&mut src, &cfg, format, &hint, &mut arena).expect("open");
    let (mut out, mut bad, mut ns, mut done) = (Vec::new(), 0, 0, 0);
    while done < n {
        match drive::step(&mut d, &mut src, &cfg, &mut out, &mut bad, &mut ns).expect("step") {
            Some(drive::Next::Pcm) => done += 1,
            Some(drive::Next::End) => break,
            None => {}
        }
    }
    done
}

struct Noise(u32);

impl Noise {
    fn next(&mut self) -> i32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        self.0.cast_signed() >> 2
    }
}

/// `n` blocks through the chain with the named `stages` on.
fn chain(stages: &str, n: usize) -> usize {
    let on = |s: &str| stages.split(',').any(|x| x == s);
    let wide = on("wide");
    let rate = if on("96k") { 96_000 } else { 44_100 };
    let mut c = Chain::new(OutWidth::Bits16, false);
    let (kind, bits) = if wide { (SampleKind::I32, 24) } else { (SampleKind::I16, 16) };
    c.set_format(Format { rate, channels: 2, kind, bits }).expect("format");
    if on("eq") {
        c.set_eq_preset(Preset::Rock);
    }
    if on("bass") {
        c.set_bass(600);
    }
    if on("crossfeed") {
        c.set_crossfeed(Some(CrossfeedParams::DEFAULT));
    }
    if on("meter") {
        c.set_meter(MeterMode::PeakRms);
    }
    c.start();
    let mut x = Noise(1);
    for _ in 0..n {
        if wide {
            let mut b: Vec<i32> = (0..2 * FRAMES).map(|_| x.next()).collect();
            c.process(&mut PcmBlock::I32(&mut b));
        } else {
            let mut b: Vec<i16> = (0..2 * FRAMES).map(|_| (x.next() >> 16) as i16).collect();
            c.process(&mut PcmBlock::I16(&mut b));
        }
    }
    n
}

fn speed(percent: &str, n: usize) -> usize {
    let mut mem = vec![0u64; 4096];
    let mut s = Stretch::new_in(bytemuck::cast_slice_mut(&mut mem)).expect("memory");
    assert!(s.set_format(44_100, 2));
    s.set_speed(percent.parse().expect("percent"));
    let (mut x, mut out) = (Noise(1), [0i16; 2 * FRAMES]);
    for _ in 0..n {
        let b: Vec<i16> = (0..2 * FRAMES).map(|_| (x.next() >> 16) as i16).collect();
        let mut at = 0;
        while at < b.len() {
            let took = s.push(&b[at..]);
            at += took;
            while s.pull(&mut out) > 0 {}
            if took == 0 {
                break;
            }
        }
    }
    n
}

/// `n` pieces of 128 frames of a demo song.
fn midi(song: &str, n: usize) -> usize {
    let mut b = vec![0u8; 1 << 16];
    let len = match song {
        "etude" => demo::etude(&mut b),
        "tour" => demo::tour(&mut b),
        _ => None,
    };
    b.truncate(len.expect("a demo song"));
    let mut src = SliceSource::new(&b);
    let mut p = Box::new(MidiPlayer::new(Options::new(44_100)));
    assert!(p.open_from(&mut src, false).is_ok());
    let mut out = [0i16; 256];
    for _ in 0..n {
        assert!(p.render_from(&mut src, &mut out).is_ok());
    }
    n
}

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [what, arg, n] = a.as_slice() else {
        eprintln!("usage: per_block dec|chain|speed|midi ARG BLOCKS");
        return ExitCode::FAILURE;
    };
    let n = n.parse().expect("a number of blocks");
    let done = match what.as_str() {
        "dec" => decode(arg, n),
        "chain" => chain(arg, n),
        "speed" => speed(arg, n),
        "midi" => midi(arg, n),
        _ => return ExitCode::FAILURE,
    };
    println!("blocks={done}");
    ExitCode::SUCCESS
}
