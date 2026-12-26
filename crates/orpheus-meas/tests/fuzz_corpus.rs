//! The fuzz target's committed corpus and regression inputs, replayed on
//! stable through the body the cargo-fuzz target runs (VER-4); and the seed
//! inputs (`ORPHEUS_WRITE_SEEDS=1 cargo test -p orpheus-meas --test
//! fuzz_corpus` rewrites `tests/fuzz-corpus/meas_plan/seed-*`).

mod common;

#[path = "../fuzz/src/lib.rs"]
mod bodies;
#[path = "../../../tests/replay.rs"]
mod replay;

use common::*;
use orpheus_meas::plan::{Bt, Source};
use orpheus_meas::{Header, Kind, Step};

#[test]
fn meas_plan_corpus() {
    replay::replay("meas_plan", bodies::meas_plan);
}

#[test]
fn seeds() {
    let play = |t| (step(Kind::Play), t);
    let all = [
        play("/Music/"),
        (Step { loops: 3, secs: 0, ..step(Kind::Keys) }, "dd.o"),
        (step(Kind::Radio(98_000)), ""),
        (step(Kind::Record(Source::Fm(98_000))), ""),
        (Step { until_mv: 3600, bt: Bt::Stream, ..step(Kind::Idle) }, ""),
    ];
    let v: Vec<(String, Vec<u8>)> = [
        ("one", file(&header(), &[play("/a.wav")])),
        ("all", file(&header(), &all)),
        ("drain", file(&Header { discharge: true, loud: true, floor_mv: 0, ..header() }, &all[4..])),
        ("full", file(&header(), &[play("/a.wav"); 48])),
    ]
    .into_iter()
    .map(|(n, b)| (n.to_string(), [&[1][..], &b].concat()))
    .collect();
    for (_, d) in &v {
        bodies::meas_plan(d);
    }
    replay::write_seeds("meas_plan", &v);
}
