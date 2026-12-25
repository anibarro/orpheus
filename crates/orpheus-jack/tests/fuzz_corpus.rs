//! The fuzz target's committed corpus and regression inputs, replayed on
//! stable through the body the cargo-fuzz target runs (VER-4); and the
//! seeds (`ORPHEUS_WRITE_SEEDS=1 cargo test -p orpheus-jack --test
//! fuzz_corpus` rewrites `tests/fuzz-corpus/jack_profile/seed-*`).

#[path = "../fuzz/src/lib.rs"]
mod bodies;
#[path = "../../../tests/replay.rs"]
mod replay;

#[test]
fn jack_profile_corpus() {
    assert!(replay::replay("jack_profile", bodies::jack_profile) >= 9);
}

/// Seeds: the shipped profiles, one with every statement, damaged ones.
#[test]
fn jack_profile_seeds() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hardware/profiles");
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| {
            let f = f.unwrap().path();
            let name = f.file_stem().unwrap().to_str().unwrap().to_lowercase().replace(' ', "-");
            (name, std::fs::read(f).unwrap())
        })
        .collect();
    v.sort();
    let every = b"name x\nadapter y\nlevel -12.5dB\nbutton \"A\" left pulse 1.5ms every 20ms times 3\n\
        slider \"P\" right pwm 1kHz 0% 80% start 5% step 1%\nslider \"Q\" right pwm 50Hz 0% 100% tone 8kHz\n\
        button \"S\" both serial 300 \"a\\x00\\\"\\r\\n\" inverted\nbutton \"F\" left fsk \"z\"\n\
        sequence \"Z\" repeat 3\npress \"A\"\nset \"P\" 7%\noff \"P\"\nwait 10ms\nend\n"
        .to_vec();
    v.push(("cut".into(), every[..every.len() - 20].to_vec()));
    let mut flip = every.clone();
    flip[70] ^= 0x15;
    v.push(("flip".into(), flip));
    v.push(("every".into(), every));
    v.push(("quote".into(), b"button \"\\".to_vec()));
    replay::write_seeds("jack_profile", &v);
    for (name, s) in &v {
        eprintln!("seed {name}");
        bodies::jack_profile(s);
    }
}
