//! Long texts go round three times and stand still (05 §4 "Rows"); a screen
//! at rest asks for no tick (UI-7).

use orpheus_sim::AppSim;

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    s.run_script(script).unwrap_or_else(|e| panic!("`{script}`: {e:#}"));
    s
}

/// How many times in the next `ms` the UI loop would wake for something that
/// moves (it asks every 33 ms).
fn ticks(s: &mut AppSim, ms: u64) -> u64 {
    (0..ms / 33)
        .map(|_| {
            s.advance(33);
            u64::from(s.moves())
        })
        .sum()
}

/// Each round of the longest text here takes less than this.
const ROUND: u64 = 40_000;

/// 2026-12-26, on the player with the screen on: a title too long for its
/// line went to and fro for ever, playing or paused: 16-18 wake-ups and
/// 2,100-2,900 code lines a second, 288 MHz instead of 96. It goes round
/// three times now, on every screen that shows one.
#[test]
fn regress_long_titles_ran_for_ever() {
    // Focus on a long row, or a long title in the strip or on the screen.
    for (what, script) in [
        ("Now Playing", "set:queue=podcast goto:NowPlaying"),
        ("Now Playing, paused", "set:queue=podcast goto:NowPlaying ok"),
        ("Home's strip", "set:queue=podcast"),
        ("Home's strip, paused", "set:queue=podcast goto:NowPlaying ok hold:back"),
        ("a list with the strip", "set:queue=podcast prev ok"),
        ("a row of Up next", "set:queue=podcast goto:NowPlaying down*3"),
        ("a row of a folder", "goto:Files down*2 ok down ok wait:300"),
        ("a settings row", "lang:cyrillic prev ok down*8 ok down*2"),
        ("a menu's row", "lang:cyrillic goto:Files down*2 ok menu down*2"),
        ("a menu over a long title", "set:queue=podcast goto:NowPlaying menu"),
        ("a dialog over a long row", "goto:Files down*2 ok down ok wait:300 menu down*7 ok"),
        ("the quick panel", "set:queue=podcast hold:menu"),
        ("the radio's text", "set:presets=demo set:radio=101900 goto:Radio wait:2500"),
        ("a station in the strip", "set:presets=demo set:radio=101900 goto:Radio wait:2500 back"),
    ] {
        let mut s = sim(script);
        let moved = ticks(&mut s, 3 * ROUND);
        assert!(moved > 30 || what.contains(" over "), "{what} on {}: did not move", s.screen());
        let on = s.screen();
        assert_eq!(ticks(&mut s, 60_000), 0, "{what} on {on}: moves on");
    }
}

/// What starts a resting text again: another text, the focus, the screen
/// entered, a key that wakes the screen. Not any other key.
#[test]
fn a_resting_title_starts_again() {
    let rest = |s: &mut AppSim| {
        ticks(s, 3 * ROUND);
        assert!(!s.moves());
    };
    let moves = |s: &mut AppSim, keys: &str| {
        s.run_script(keys).unwrap();
        ticks(s, 1500) > 20
    };
    let mut s = sim("set:queue=podcast goto:NowPlaying");
    rest(&mut s);
    assert!(!moves(&mut s, "ok wait:300"), "a pause");
    assert!(!moves(&mut s, "ok wait:300"), "playing on");
    assert!(moves(&mut s, "power wait:500 power wait:100"), "a key woke the screen");
    rest(&mut s);
    assert!(moves(&mut s, "back wait:100 goto:NowPlaying"), "the screen entered");
    rest(&mut s);
    assert!(moves(&mut s, "up wait:100 down"), "its view entered");
    // Home's strip, and a row that gets the focus.
    let mut s = sim("set:queue=podcast");
    rest(&mut s);
    assert!(moves(&mut s, "prev ok"), "the strip of another screen");
    let mut s = sim("lang:cyrillic prev ok down*8 ok down*2");
    rest(&mut s);
    assert!(moves(&mut s, "down up"), "the focus came back");
}

/// Animations off: nothing moves, and nothing asks for ticks either (the
/// lists did, until 2026-12-26).
#[test]
fn regress_still_texts_asked_for_ticks() {
    for script in [
        "set:0x0308=0 set:queue=podcast goto:NowPlaying",
        "set:0x0308=0 set:queue=podcast",
        "set:0x0308=0 goto:Files down*2 ok down ok wait:300",
    ] {
        let mut s = sim(script);
        assert_eq!(ticks(&mut s, 5000), 0, "{script}");
    }
}
