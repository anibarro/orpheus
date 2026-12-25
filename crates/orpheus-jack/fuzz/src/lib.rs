//! Fuzz target bodies of orpheus-jack (also run on stable by
//! `tests/fuzz_corpus.rs`).

use orpheus_jack::engine::End;
use orpheus_jack::limits::Limits;
use orpheus_jack::profile::{Kind, MAX_NAME, Profile, ProfileError};
use orpheus_jack::{Engine, SILENCE};

/// A profile file, then a finger on every control: whatever parses never
/// trips the guard, is never refused, never goes above its level, and is
/// silent after "all off".
pub fn jack_profile(data: &[u8]) {
    let limits = Limits::UNMEASURED;
    let mut p = Profile::EMPTY;
    let r = p.parse(data, 48_000, &limits);
    if let Err(ProfileError { line, .. }) = r {
        assert!(usize::from(line) <= data.iter().filter(|b| **b == b'\n').count() + 1);
        assert!(p.controls().is_empty() && p.name().is_empty());
        return;
    }
    assert!(!p.controls().is_empty() && p.name().len() <= MAX_NAME);
    let peak = i32::from(orpheus_jack::level::peak(p.loudest())) + 1;
    let mut e = Engine::<4>::new(48_000, limits);
    e.rig.profile = p;
    e.open_rig();
    let mut b = [SILENCE; 480];
    for i in 0..e.rig.profile.controls().len() {
        assert!(!e.rig.profile.label(i).is_empty());
        if let Some(Kind::Slider { min, max, .. }) = e.rig.profile.control(i).map(|c| c.kind) {
            for v in [min, max, min.midpoint(max), i16::MIN, i16::MAX] {
                assert!(e.rig.set(i, v).is_ok());
            }
        }
        for _ in 0..2 {
            assert!(e.rig.press(i).is_ok());
            for _ in 0..25 {
                assert!(e.render(&mut b), "{:?}", e.end());
                assert_eq!(e.end(), End::Stopped);
                assert!(b.iter().flatten().all(|v| i32::from(*v).abs() <= peak));
            }
        }
    }
    e.all_off();
    assert!(e.render(&mut b) && b.iter().all(|f| *f == SILENCE));
}
