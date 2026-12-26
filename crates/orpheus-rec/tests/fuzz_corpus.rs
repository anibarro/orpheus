//! The fuzz target's committed corpus and regression inputs, replayed on
//! stable through the same body the cargo-fuzz target runs; the seed
//! inputs (`ORPHEUS_WRITE_SEEDS=1 cargo test -p orpheus-rec --features
//! preroll,voice --test fuzz_corpus` rewrites
//! `tests/fuzz-corpus/rec_session/seed-*`); and a sweep of random scripts.

#[path = "../fuzz/src/lib.rs"]
mod bodies;
#[path = "../../../tests/replay.rs"]
mod replay;

#[test]
fn rec_session_corpus() {
    replay::replay("rec_session", bodies::rec_session);
}

/// Every format with and without the queue: sound, a late card, a mark, a
/// pause, a split, the end.
#[test]
fn seeds() {
    let mut v = Vec::new();
    for (name, format) in [("wav", 0u8), ("adpcm", 1), ("flac", 2), ("speex", 3)] {
        for (kind, queued) in [("", 0u8), ("-pre", 4)] {
            let mut d = vec![format | queued | 1 << 6, 0x82, 4, 7];
            for op in [
                [1, 255],
                [3, 200],
                [8, 255],
                [9, 255],
                [10, 255],
                [11, 255],
                [12, 0],
                [17, 0],
                [4, 99],
                [7, 255],
                [15, 0],
                [2, 40],
                [16, 0],
                [2, 255],
                [18, 0],
                [19, 0],
                [1, 128],
                [5, 255],
                [14, 9],
                [6, 77],
            ] {
                d.extend_from_slice(&op);
            }
            bodies::rec_session(&d);
            v.push((format!("{name}{kind}"), d));
        }
    }
    replay::write_seeds("rec_session", &v);
}

#[test]
fn random_scripts() {
    let mut x = 0x1234_5678u32;
    for _ in 0..if cfg!(debug_assertions) { 300 } else { 3000 } {
        let d: Vec<u8> = (0..60)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        bodies::rec_session(&d);
    }
}
