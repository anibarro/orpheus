//! The keyed carrier: timing to the sample, phase, repeats, limits.

use orpheus_jack::keyed::{Carrier, Clock, Code, Keyed, Segment};
use orpheus_jack::limits::{Limits, Refused};
use orpheus_jack::{Frame, SILENCE};
use proptest::prelude::*;

const L: Limits = Limits::UNMEASURED;

fn ir() -> Carrier {
    Carrier::antiphase(38_000, 48_000, 0, &L).unwrap()
}

/// Render to the end in blocks of `block`, releasing the key after
/// `release` frames.
fn run<const N: usize>(code: Code<N>, held: bool, block: usize, release: usize) -> Vec<Frame> {
    let mut k = Keyed::new(code, held);
    let mut out = Vec::new();
    let mut buf = vec![[7i16; 2]; block];
    while !k.finished() {
        if out.len() >= release {
            k.release();
        }
        let n = k.render(&mut buf);
        assert!(buf[n..].iter().all(|f| *f == SILENCE));
        out.extend_from_slice(&buf[..n]);
        assert!(out.len() < 1 << 22, "never ends");
    }
    out
}

/// (on, samples) runs of the output. A carrier sample is never (0, 0).
fn runs(x: &[Frame]) -> Vec<(bool, u32)> {
    let mut v: Vec<(bool, u32)> = Vec::new();
    for f in x {
        let on = *f != SILENCE;
        match v.last_mut() {
            Some(l) if l.0 == on => l.1 += 1,
            _ => v.push((on, 1)),
        }
    }
    v
}

#[test]
fn segments_are_exact_to_the_sample() {
    let list = [(true, 432), (false, 216), (true, 27), (false, 27), (true, 1), (false, 100_000), (true, 5)];
    let mut c = Code::<16>::new(ir());
    c.extend_first(list).unwrap();
    assert_eq!(runs(&run(c, false, 256, 0)), list);
    assert_eq!(c.samples(), (100_708, 0));
}

#[test]
fn left_and_right_are_opposite_and_the_difference_is_the_carrier() {
    let mut c = Code::<4>::new(ir());
    c.extend_first([(true, 48_000)]).unwrap();
    let x = run(c, false, 512, 0);
    assert!(x.iter().all(|f| f[0] == -f[1]));
    // 19 kHz on the contact: 38,000 zero crossings (LED changes) a second.
    let crossings = x.windows(2).filter(|w| (w[0][0] < 0) != (w[1][0] < 0)).count();
    assert!((37_998..=38_001).contains(&crossings), "{crossings}");
    // Full scale in both directions (the samples fall 1.8° beside the crest).
    let max = x.iter().map(|f| f[0]).max().unwrap();
    let min = x.iter().map(|f| f[0]).min().unwrap();
    assert!(max > 32_600 && min < -32_600, "{min}..{max}");
    // Free of a constant part: each LED gets the same light.
    let mean = x.iter().map(|f| f64::from(f[0])).sum::<f64>() / 48_000.0;
    assert!(mean.abs() < 1.0, "{mean}");
}

#[test]
fn every_mark_starts_at_the_same_phase_and_goes_on_through_pieces() {
    let mut a = Code::<8>::new(ir());
    a.extend_first([(true, 27), (false, 81), (true, 27)]).unwrap();
    let x = run(a, false, 64, 0);
    assert_eq!(x[..27], x[108..135]);
    let mut whole = Code::<8>::new(ir());
    whole.extend_first([(true, 40_000)]).unwrap();
    let mut pieces = Code::<8>::new(ir());
    pieces.extend_first([(true, 1), (true, 32_999), (true, 7_000)]).unwrap();
    assert_eq!(run(whole, false, 100, 0), run(pieces, false, 99, 0));
}

#[test]
fn repeats_while_held_and_finishes_the_list() {
    let mut c = Code::<8>::new(ir());
    c.extend_first([(true, 100), (false, 900)]).unwrap();
    c.extend_repeat([(true, 50), (false, 450)]).unwrap();
    // A tap: the first list only, whole.
    assert_eq!(run(c, false, 128, 0).len(), 1000);
    // Released in the first list: the same.
    assert_eq!(run(c, true, 128, 200).len(), 1000);
    // Released in the third repeat: that one is finished.
    let x = run(c, true, 1, 2100);
    assert_eq!(x.len(), 2500);
    assert_eq!(runs(&x)[2..4], [(true, 50), (false, 450)]);
    // At least two repeats however short the press.
    c.min_repeats = 2;
    assert_eq!(run(c, false, 128, 0).len(), 2000);
    c.repeat_first().unwrap();
    assert_eq!(run(c, false, 128, 0).len(), 3000);
}

#[test]
fn ends_with_nothing_to_send_or_to_repeat() {
    let mut k = Keyed::new(Code::<4>::new(ir()), true);
    let mut b = [[1i16; 2]; 8];
    assert_eq!(k.render(&mut b), 0);
    assert!(k.finished() && b.iter().all(|f| *f == SILENCE));
    // Held, but the repeat list is empty or has only empty segments.
    let mut c = Code::<4>::new(ir());
    c.min_repeats = 9;
    c.extend_first([(true, 10)]).unwrap();
    c.extend_repeat([(false, 0), (true, 0)]).unwrap();
    assert_eq!(run(c, true, 8, usize::MAX).len(), 10);
}

#[test]
fn cancel_is_silent_at_once() {
    let mut c = Code::<4>::new(ir());
    c.extend_first([(true, 1000)]).unwrap();
    let mut k = Keyed::new(c, true);
    let mut b = [SILENCE; 16];
    assert_eq!(k.render(&mut b), 16);
    k.cancel();
    assert_eq!(k.render(&mut b), 0);
    assert!(b.iter().all(|f| *f == SILENCE));
}

#[test]
fn refuses_what_the_output_cannot_do() {
    let e = |hz, rate, db| Carrier::antiphase(hz, rate, db, &L).unwrap_err();
    assert_eq!(e(56_000, 48_000, 0), Refused::Frequency);
    assert_eq!(e(0, 48_000, 0), Refused::Frequency);
    assert_eq!(e(38_000, 96_000, 0), Refused::Rate);
    assert_eq!(e(38_000, 48_000, 10), Refused::Level);
    assert_eq!(Carrier::antiphase(38_000, 48_000, -10, &L.with_volume_limit(29)).err(), Some(Refused::Level));
    assert!(Carrier::antiphase(43_200, 48_000, 0, &L).is_ok());
    assert_eq!(Carrier::tone(38_000, 48_000, 0, [true; 2], &L).err(), Some(Refused::Frequency));
    let mut c = Code::<3>::new(ir());
    assert_eq!(c.extend_first([(true, 1), (false, 1), (true, 1), (false, 1)]), Err(Refused::TooLong));
}

#[test]
fn a_tone_only_on_the_contacts_chosen() {
    let t = Carrier::tone(1_000, 48_000, -60, [false, true], &L).unwrap();
    let mut c = Code::<2>::new(t);
    c.extend_first([(true, 480)]).unwrap();
    let x = run(c, false, 64, 0);
    assert!(x.iter().all(|f| f[0] == 0));
    let peak = x.iter().map(|f| f[1]).max().unwrap();
    assert!((16_350..=16_423).contains(&peak), "{peak}");
}

#[test]
fn clock_does_not_drift() {
    // 562.5 µs is 27 samples at 48 kHz; 560 µs is 26.88.
    let mut c = Clock::new(48_000);
    let n: u32 = (0..1000).map(|i| c.segment(i % 2 == 0, 560).samples).sum();
    assert_eq!(n, 26_880);
}

proptest! {
    /// Any list at any block size: the runs are the merged list, and the
    /// output does not depend on the blocks.
    #[test]
    fn any_list_any_block(
        list in prop::collection::vec((any::<bool>(), 0u32..400), 0..40),
        a in 1usize..300, b in 1usize..300,
    ) {
        let mut c = Code::<64>::new(ir());
        c.extend_first(list.iter().copied()).unwrap();
        let x = run(c, false, a, 0);
        prop_assert_eq!(&x, &run(c, false, b, 0));
        let mut want: Vec<(bool, u32)> = Vec::new();
        for (on, n) in list.into_iter().filter(|s| s.1 > 0) {
            match want.last_mut() {
                Some(l) if l.0 == on => l.1 += n,
                _ => want.push((on, n)),
            }
        }
        prop_assert_eq!(runs(&x), want);
    }

    /// The clock's edges are the exact times, rounded.
    #[test]
    fn clock_edges(us in prop::collection::vec(0u32..50_000, 1..60)) {
        let mut c = Clock::new(44_100);
        let (mut t, mut at) = (0u64, 0u64);
        for u in us {
            let s: Segment = c.segment(true, u);
            t += u64::from(u);
            at += u64::from(s.samples);
            prop_assert!((at as f64 - t as f64 * 0.0441).abs() <= 0.5 + 1e-6);
        }
    }
}

/// Built and started in place, over what an earlier, longer code left, a
/// code gives the same samples as made new; only what it has is copied.
#[test]
fn in_place_is_the_same_as_new() {
    let mut long = Code::<128>::new(Carrier::antiphase(40_000, 48_000, -60, &L).unwrap());
    long.extend_first((1..60).map(|i| (i % 2 == 1, i * 7))).unwrap();
    long.extend_repeat((1..50).map(|i| (i % 2 == 1, i * 3))).unwrap();
    long.min_repeats = 3;
    let mut fresh = Code::<128>::new(ir());
    fresh.extend_first([(true, 432), (false, 216), (true, 27)]).unwrap();
    fresh.extend_repeat([(true, 40), (false, 90)]).unwrap();
    fresh.min_repeats = 1;

    let mut placed = long;
    placed.reset(ir());
    assert_eq!(placed.samples(), (0, 0));
    placed.extend_first([(true, 432), (false, 216), (true, 27)]).unwrap();
    placed.extend_repeat([(true, 40), (false, 90)]).unwrap();
    placed.min_repeats = 1;
    assert_eq!(placed, fresh);

    let mut k = Keyed::<128>::idle();
    assert!(k.finished());
    let mut buf = [[7i16; 2]; 64];
    assert_eq!(k.render(&mut buf), 0);
    k.start(&long, true);
    k.render(&mut buf);
    k.start(&placed, false);
    let mut out = Vec::new();
    while !k.finished() {
        let n = k.render(&mut buf);
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out, run(fresh, false, 256, 0));
    assert_eq!(k.repeats(), 1);
}

/// Both lists share the room, whichever is filled first; the repeat list
/// makes way for more of the first.
#[test]
fn the_lists_share_the_room() {
    let mut a = Code::<6>::new(ir());
    a.extend_repeat([(true, 5), (false, 6)]).unwrap();
    a.extend_first([(true, 1), (false, 2), (true, 3)]).unwrap();
    let mut b = Code::<6>::new(ir());
    b.extend_first([(true, 1), (false, 2), (true, 3)]).unwrap();
    b.extend_repeat([(true, 5), (false, 6)]).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.samples(), (6, 11));
    assert_eq!(a.repeat_first(), Ok(()));
    assert_eq!(a.samples(), (6, 6));
    assert_eq!(a.extend_first([(false, 1)]), Err(Refused::TooLong));
    assert_eq!(a.samples(), (6, 6), "what fitted stays");
    assert_eq!(b.extend_repeat([(true, 1), (false, 1)]), Err(Refused::TooLong));
    let mut c = Code::<6>::new(ir());
    c.extend_first([(true, 1), (false, 2), (true, 3), (false, 4)]).unwrap();
    assert_eq!(c.repeat_first(), Err(Refused::TooLong));
    assert_eq!(c.samples(), (10, 0));
}
