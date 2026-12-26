//! `join FILE`: the container probed (`prepare`, which the player does while
//! the last track plays), then the track opened and its first block decoded
//! (`join`), each between two calls of [`orpheus_step_mark`]: what a gapless
//! join runs in the codecs, for `cargo xtask per-step` (xtask/src/perstep.rs). `join alac:NAME|aac:NAME OUT` writes a generated file.

use orpheus_audio::ContainerInfo;
use orpheus_codec_conformance::{aacgen, alacgen, drive};

/// Between two steps.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn orpheus_step_mark(n: u32) {
    std::hint::black_box(n);
}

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

fn main() {
    let name = std::env::args().nth(1).expect("join FILE");
    let f = file(&name);
    // `join alac:NAME OUT`: only written, so that valgrind need not make it.
    if let Some(out) = std::env::args().nth(2) {
        std::fs::write(out, f).expect("write");
        return;
    }
    let cfg = drive::Cfg { ring: 32768, chunk: 32768, arena: 200 << 10, force: None };
    let mut src = drive::source(&f, &cfg);
    println!("0 prepare");
    orpheus_step_mark(0);
    let (format, mp4) = drive::probe(&mut src, &cfg, name.rsplit('.').next()).expect("probe");
    orpheus_step_mark(u32::MAX);
    let hint = ContainerInfo { format, mp4: mp4.as_ref(), ..ContainerInfo::default() };
    let mut arena = vec![0u8; cfg.arena];
    println!("1 join");
    orpheus_step_mark(1);
    let (mut d, _, _) = drive::open(&mut src, &cfg, format, &hint, &mut arena).expect("open");
    let (mut out, mut bad, mut ns) = (Vec::new(), 0, 0);
    while !matches!(
        drive::step(&mut d, &mut src, &cfg, &mut out, &mut bad, &mut ns).expect("step"),
        Some(drive::Next::Pcm | drive::Next::End)
    ) {}
    orpheus_step_mark(u32::MAX);
}
