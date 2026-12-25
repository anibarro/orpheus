//! Adversarial inputs (VER-3, 07 §3.7) for playlists on the card: every
//! committed seed of the crate's fuzz target swept (`sweep` in
//! `tests/adversarial.rs`) through the fuzz body, whose oracles are in
//! `fuzz/src/lib.rs`.

#[path = "../../../tests/adversarial.rs"]
mod adversarial;
#[path = "../fuzz/src/lib.rs"]
#[allow(dead_code)]
mod bodies;

#[allow(unused_imports)]
use adversarial::{config, seeds, sweep};

/// Head bytes swept.
const HEAD: usize = 256;

#[test]
fn playlist_scan_seeds_swept() {
    for (name, s) in seeds("playlist_scan") {
        eprintln!("{name}");
        sweep(&s, 0, HEAD, bodies::playlist_scan);
    }
}
