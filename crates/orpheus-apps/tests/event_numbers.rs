//! The kinds of `ServiceEvent::Other` are plain numbers, taken by packages
//! that are built apart from each other: a merge can put two of them on one
//! number without a conflict and without a warning.

use std::collections::BTreeMap;

/// Regression (2026-12-25, merge of AU-11 and JACK-1): both had taken 13
/// for their event, so a screen would have acted on the other's.
#[test]
fn regress_two_service_events_with_one_number() {
    let src = include_str!("../src/services.rs");
    let body = src.split("pub mod other {").nth(1).expect("mod other").split("\n}").next().unwrap();
    let mut seen = BTreeMap::new();
    for line in body.lines().map(str::trim).filter(|l| l.starts_with("pub const ")) {
        let (name, value) = line["pub const ".len()..].split_once(": u16 = ").expect("a u16 constant");
        let value: u16 = value.trim_end_matches(';').parse().expect("a plain number");
        if let Some(other) = seen.insert(value, name) {
            panic!("events {other} and {name} are both {value}");
        }
    }
    assert!(seen.len() >= 14, "{} events found", seen.len());
}
