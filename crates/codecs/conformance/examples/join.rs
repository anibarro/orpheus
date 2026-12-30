//! `join IMAGE FILE`: a gapless join, for `cargo xtask per-step`
//! (xtask/src/perstep.rs). FILE is written to the FAT32 image; then, each
//! between two calls of [`orpheus_step_mark`], what the player does while the
//! last track plays (`prepare`: the file's head read from the card a window at
//! a time and taken apart) and what it does at the join (`join`: the track
//! opened, its first block decoded). `join alac:NAME|aac:NAME OUT` writes a
//! generated file.

use orpheus_audio::ContainerInfo;
use orpheus_codec_conformance::{aacgen, alacgen, drive};
use orpheus_codecs::ahead::Ahead;
use orpheus_fs::host::{FileDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, Volume};

/// Between two steps.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn orpheus_step_mark(n: u32) {
    std::hint::black_box(n);
}

/// A generated file.
fn made(a: &str) -> Option<Vec<u8>> {
    let pick = |c: Vec<(String, Vec<u8>, bool)>, s: &str| {
        c.into_iter().find(|(n, _, _)| n.contains(s)).expect("no such generated file").1
    };
    if let Some(s) = a.strip_prefix("alac:") {
        return Some(pick(alacgen::corpus(), s));
    }
    a.strip_prefix("aac:").map(|s| pick(aacgen::corpus(), s))
}

/// `firmware::audio::prepare`.
fn prepare(img: &str, f: &[u8], ext: Option<&str>) {
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let dev = FileDisk::open(std::path::Path::new(img)).expect("the image");
    let mut vol = block_on(Volume::mount(dev, &mut cache, MountOptions::default())).expect("mount");
    let mut h = block_on(vol.open("/song", OpenMode::Truncate)).expect("open");
    block_on(vol.write(&mut h, f)).expect("write");
    block_on(vol.close(h)).expect("close");
    let mut h = block_on(vol.open("/song", OpenMode::Read)).expect("open");
    let mut buf = vec![0u8; 8192];
    let mut ahead = Ahead::new();
    ahead.begin();
    println!("0 prepare");
    orpheus_step_mark(0);
    while let Some(at) = ahead.next_read() {
        h.set_position(at);
        let got = block_on(vol.read_exact_or_eof(&mut h, &mut buf)).unwrap_or(0);
        ahead.window(&buf[..got], f.len() as u64, ext.map(str::as_bytes));
    }
    orpheus_step_mark(u32::MAX);
}

fn main() {
    let (Some(a), Some(b)) = (std::env::args().nth(1), std::env::args().nth(2)) else {
        panic!("join IMAGE FILE")
    };
    // Only written, so that valgrind need not make it.
    if let Some(f) = made(&a) {
        std::fs::write(b, f).expect("write");
        return;
    }
    let f = std::fs::read(&b).expect("the input file");
    let ext = b.rsplit('.').next();
    prepare(&a, &f, ext);
    let cfg = drive::Cfg { ring: 32768, chunk: 32768, arena: 200 << 10, force: None };
    let mut src = drive::source(&f, &cfg);
    let (format, mp4) = drive::probe(&mut src, &cfg, ext).expect("probe");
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
