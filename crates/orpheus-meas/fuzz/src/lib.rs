//! Fuzz-target body of `orpheus-meas` (VER-4), shared by the cargo-fuzz
//! target in `fuzz_targets/` (nightly) and the stable replay of the
//! committed corpus (`tests/fuzz_corpus.rs`, every `cargo test`).
//!
//! * [`meas_plan`] — a plan file. The first byte's lowest bit: put the CRC
//!   right first (else hardly any input gets past it). Oracles: no panic;
//!   an accepted plan is within every limit the engine relies on
//!   ([`sane`]) and, written again, reads back the same.

#![forbid(unsafe_code)]

use orpheus_meas::plan::{
    Bt, FLOOR_MV, Kind, MAX_FILE, MAX_RUN_S, MAX_TEXT, MAX_VOLUME, Plan, QUIET_VOLUME, key_of, write,
};
use orpheus_proto::hash::crc32;

/// What the engine relies on.
pub fn sane(p: &Plan<'_>) {
    let h = p.header;
    assert!(h.run > 0 && (1..=48).contains(&h.steps) && (20..=600).contains(&h.delay_s));
    assert!((1..=MAX_RUN_S).contains(&h.max_s));
    assert!(h.floor_mv >= FLOOR_MV || h.discharge);
    let steps: Vec<_> = (0..h.steps).map(|i| p.step(i).expect("every step of an accepted plan")).collect();
    for (s, t) in &steps {
        assert!(s.secs != 0 || s.loops != 0 || s.until_mv != 0, "a step without an end");
        assert!(s.look.volume <= if h.loud { MAX_VOLUME } else { QUIET_VOLUME });
        assert!(t.len() <= MAX_TEXT);
        match s.kind {
            Kind::Play => assert!(t.starts_with('/') && !t.contains("//") && t.split('/').all(|n| n != "..")),
            Kind::Keys => assert!(t.bytes().all(|c| key_of(c).is_some())),
            _ => assert!(t.is_empty() && s.loops == 0),
        }
    }
    assert_eq!(p.needs_bt(), steps.iter().any(|s| s.0.bt != Bt::Off));
    let mut b = vec![0; MAX_FILE];
    // (Texts may lie over one another in a file not written here.)
    if let Ok(n) = write(&h, &steps, &mut b) {
        let q = Plan::parse(&b[..n]).unwrap();
        assert_eq!(q.header, h);
        assert!(steps.iter().enumerate().all(|(i, s)| q.step(i as u8) == Some(*s)));
    }
}

pub fn meas_plan(data: &[u8]) {
    let Some((&first, plan)) = data.split_first() else { return };
    let mut b = plan.to_vec();
    if first & 1 == 1 && b.len() > 4 {
        let end = b.len() - 4;
        let c = crc32(&b[..end]);
        b[end..].copy_from_slice(&c.to_le_bytes());
    }
    if let Ok(p) = Plan::parse(&b) {
        sane(&p);
    }
}
