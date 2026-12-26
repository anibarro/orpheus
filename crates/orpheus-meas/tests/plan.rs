//! Plan files: every field there and back, and everything else refused.

mod common;

use common::*;
use orpheus_meas::plan::{
    Bt, Look, MAX_FILE, MAX_STEPS, MAX_TEXT, Plan, QUIET_VOLUME, Refused, Source, write,
};
use orpheus_meas::{Header, Kind, Step};
use orpheus_power::clock::Level;
use orpheus_power::governor::PowerMode;
use orpheus_proto::hash::crc32;

fn try_write(h: &Header, steps: &[(Step, &str)]) -> Result<usize, Refused> {
    write(h, steps, &mut vec![0; MAX_FILE])
}

fn one(s: Step, t: &str) -> Result<usize, Refused> {
    try_write(&header(), &[(s, t)])
}

#[test]
fn there_and_back() {
    let h = Header { discharge: true, loud: true, floor_mv: 3300, run: 65_535, ..header() };
    let mut steps = Vec::new();
    for (i, k) in [
        Kind::Play,
        Kind::Radio(64_000),
        Kind::Record(Source::Mic),
        Kind::Record(Source::Line),
        Kind::Record(Source::Fm(108_000)),
        Kind::Keys,
        Kind::Idle,
    ]
    .into_iter()
    .enumerate()
    {
        let look = Look {
            volume: 30 - i as u8,
            clock: [None, Some(Level::Base), Some(Level::Max)][i % 3],
            power: [PowerMode::Auto, PowerMode::Saver, PowerMode::High][i % 3],
            light: [None, Some(1), Some(11)][i % 3],
        };
        let bt = [Bt::Off, Bt::On, Bt::Stream][i % 3];
        let text = match k {
            Kind::Play => "/.orpheus/meas/Müsik/",
            Kind::Keys => "udlrobm+-.",
            _ => "",
        };
        steps.push((
            Step { kind: k, look, bt, secs: 7, loops: u16::from(!text.is_empty()), until_mv: 3300 },
            text,
        ));
    }
    let b = file(&h, &steps);
    let p = Plan::parse(&b).unwrap();
    assert_eq!(p.header, Header { steps: 7, ..h });
    for (i, s) in steps.iter().enumerate() {
        assert_eq!(p.step(i as u8), Some(*s));
    }
    assert_eq!(p.step(7), None);
    assert!(p.needs_bt());
}

#[test]
fn headers_out_of_range() {
    let s = [(step(Kind::Idle), "")];
    for (h, e) in [
        (Header { run: 0, ..header() }, Refused::Header),
        (Header { delay_s: 19, ..header() }, Refused::Header),
        (Header { delay_s: 601, ..header() }, Refused::Header),
        (Header { max_s: 0, ..header() }, Refused::Header),
        (Header { max_s: 4 * 24 * 3600 + 1, ..header() }, Refused::Header),
        (Header { floor_mv: 3549, ..header() }, Refused::Floor),
        (Header { floor_mv: 0, ..header() }, Refused::Floor),
        (Header { floor_mv: 4201, ..header() }, Refused::Floor),
        (Header { floor_mv: 3299, discharge: true, ..header() }, Refused::Floor),
    ] {
        assert_eq!(try_write(&h, &s), Err(e), "{h:?}");
    }
    assert!(try_write(&Header { floor_mv: 0, discharge: true, ..header() }, &s).is_ok());
    assert_eq!(try_write(&header(), &[]), Err(Refused::Header));
    assert!(try_write(&header(), &[s[0]; MAX_STEPS]).is_ok());
    assert!(try_write(&header(), &[s[0]; MAX_STEPS + 1]).is_err());
}

#[test]
fn steps_that_cannot_be_carried_out() {
    let bad = Err(Refused::Step(0));
    let play = step(Kind::Play);
    for p in [
        "",
        "music.mp3",
        "/",
        "//a",
        "/a//b",
        "/../a",
        "/a/..",
        "/a/./b",
        "/.hidden/a",
        "/a/.b",
        "/.orpheus",
        "/.orpheus/",
        "/a\\b",
        "/a:b",
        "/a\nb",
    ] {
        assert_eq!(one(play, p), bad, "{p:?}");
    }
    assert!(one(play, "/Music/").is_ok() && one(play, "/.orpheus/meas/x.wav").is_ok());
    let long = format!("/{}", "a".repeat(MAX_TEXT));
    assert_eq!(one(play, &long), bad);
    assert!(one(play, &long[..MAX_TEXT]).is_ok());
    // No end; a 24 MHz decoder; loops of nothing; text of nothing.
    assert_eq!(one(Step { secs: 0, ..play }, "/a"), bad);
    assert_eq!(one(Step { look: Look { clock: Some(Level::Low), ..play.look }, ..play }, "/a"), bad);
    assert_eq!(one(Step { loops: 1, ..step(Kind::Idle) }, ""), bad);
    assert_eq!(one(step(Kind::Idle), "x"), bad);
    assert_eq!(one(step(Kind::Keys), ""), bad);
    // The power key has no letter.
    assert_eq!(one(step(Kind::Keys), "dp"), bad);
    assert_eq!(one(step(Kind::Radio(63_999)), ""), bad);
    assert_eq!(one(step(Kind::Record(Source::Fm(108_001))), ""), bad);
    assert_eq!(one(Step { until_mv: 3299, ..play }, "/a"), bad);
    assert_eq!(one(Step { look: Look { light: Some(12), ..play.look }, ..play }, "/a"), bad);
    assert_eq!(one(Step { look: Look { light: Some(0), ..play.look }, ..play }, "/a"), bad);
}

/// Loud only by the plan's own word.
#[test]
fn loud_needs_the_flag() {
    let s = |volume| (Step { look: Look { volume, ..step(Kind::Idle).look }, ..step(Kind::Idle) }, "");
    assert!(try_write(&header(), &[s(QUIET_VOLUME)]).is_ok());
    assert_eq!(try_write(&header(), &[s(0), s(QUIET_VOLUME + 1)]), Err(Refused::Loud(1)));
    assert!(try_write(&Header { loud: true, ..header() }, &[s(30)]).is_ok());
    assert_eq!(try_write(&Header { loud: true, ..header() }, &[s(31)]), Err(Refused::Step(0)));
}

/// Every truncation, every flipped bit and every byte value in every place
/// with the CRC made right again: refused, or a plan within the limits.
#[test]
fn damaged_files() {
    let b = file(&header(), &[(step(Kind::Play), "/a/b.wav"), (step(Kind::Radio(90_000)), "")]);
    for n in 0..b.len() {
        assert!(Plan::parse(&b[..n]).is_err());
    }
    assert!(Plan::parse(&[&b[..], &[0]].concat()).is_err());
    assert_eq!(Plan::parse(&vec![0; MAX_FILE + 1]).unwrap_err(), Refused::Length);
    let end = b.len() - 4;
    for i in 0..b.len() {
        for bit in 0..8 {
            let mut x = b.clone();
            x[i] ^= 1 << bit;
            assert!(Plan::parse(&x).is_err(), "{i}.{bit}");
        }
    }
    let mut taken = 0;
    for i in 0..end {
        for v in 0..=255 {
            let mut x = b.clone();
            x[i] = v;
            let c = crc32(&x[..end]);
            x[end..].copy_from_slice(&c.to_le_bytes());
            if let Ok(p) = Plan::parse(&x) {
                taken += 1;
                bodies::sane(&p);
            }
        }
    }
    assert!(taken > 1000, "{taken}");
}

// `sane` only; the target itself is `fuzz_corpus.rs`'s.
#[allow(dead_code)]
#[path = "../fuzz/src/lib.rs"]
mod bodies;
