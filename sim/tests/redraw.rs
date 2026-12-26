//! Golden-consistent redraws: what the partial redraws left on the panel is
//! what a full repaint draws (05 §5.1; the oracle of the `ui_keys` fuzz
//! target, here for the journeys that once failed it).

use orpheus_sim::AppSim;

/// Run `script` (drawing after each command, as the player does) and compare
/// the frame with a full repaint.
fn same_as_a_full_repaint(script: &str) {
    let mut s = AppSim::new();
    for c in script.split(' ') {
        s.run_script(c).unwrap();
        s.draw();
        let before = s.fb.clone();
        s.shell.invalidate();
        s.draw();
        let n = (0..before.len()).filter(|&i| s.fb[i] != before[i]).count();
        let at = (0..before.len()).find(|&i| s.fb[i] != before[i]).map(|i| (i % 128, i / 128));
        assert_eq!(n, 0, "after `{c}` of `{script}` on {}: first at {at:?}", s.screen());
        // The next command starts from the partial redraws' state again:
        // both frames are the same.
    }
}

/// The same, comparing only at the end (a repaint in between hides what
/// partial redraws leave behind).
fn same_at_the_end(script: &str) {
    let mut s = AppSim::new();
    for c in script.split(' ') {
        s.run_script(c).unwrap();
        s.draw();
    }
    let before = s.fb.clone();
    s.shell.invalidate();
    s.draw();
    let at = (0..before.len()).find(|&i| s.fb[i] != before[i]).map(|i| (i % 128, i / 128));
    assert_eq!(at, None, "`{script}` on {}", s.screen());
}

/// F-UI-5 (2026-12-25): a toggle picked in a menu that stays open changed
/// the list under it (Files › Show hidden), which was not drawn again until
/// the menu closed: its first row kept the old focus.
#[test]
fn regress_f_ui_5_menu_pick_left_the_screen_under_it_stale() {
    for s in ["next ok menu up up ok", "next ok vol+ menu up up ok vol+ up"] {
        same_at_the_end(s);
        same_as_a_full_repaint(s);
    }
}

/// F-UI-4 (2026-11-24): Now Playing decided by one rounding of the position
/// whether its bar had moved and drew it by another, so the bar's first
/// pixels came up to a second late.
#[test]
fn regress_f_ui_4_now_playing_bar_rounded_two_ways() {
    for ms in (2_400..3_000).step_by(50) {
        same_at_the_end(&format!("goto:Music ok wait:{ms}"));
        same_at_the_end(&format!("goto:Music ok down wait:{ms}"));
    }
}

/// F-UI-1 (2026-11-24): the volume overlay's corners were blended over
/// themselves at each volume step and grew darker.
#[test]
fn regress_f_ui_1_volume_corners_compounded() {
    for s in
        ["vol+ vol+ vol+ vol-", "goto:Music ok vol+ wait:300 vol+", "theme:light next ok menu vol+ vol+ down"]
    {
        same_at_the_end(s);
        same_as_a_full_repaint(s);
    }
}

/// Found by the `ui_keys` corpus on 2026-12-26, the day toasts took a second
/// line: such a toast reaches five rows under the volume overlay and was
/// drawn over its lower edge when it came second.
#[test]
fn regress_two_line_toast_over_the_volume() {
    for s in ["goto:BtPaired vol+ ok", "goto:BtPaired vol+ ok vol-", "goto:BtPaired ok vol+ wait:300 ok"] {
        same_at_the_end(s);
        same_as_a_full_repaint(s);
    }
}

/// Found by `ui_keys` on 2026-12-25: the Lock screen was drawn again only when
/// the minute changed, so a station tuned while it came up (or the next
/// track's title) stayed wrong for up to its two seconds.
#[test]
fn regress_lock_screen_kept_the_old_station() {
    same_at_the_end("goto:Radio ok next next next next power hold:back:1168");
    same_at_the_end("goto:Music ok power down set:battery=41 wait:50");
}

/// Found by `ui_keys` on 2026-12-25: the letter shown while jumping through a
/// list (held Next) was blended over itself with each redraw of the list
/// under it, as the volume overlay in F-UI-1.
#[test]
fn regress_letter_box_corners_compounded() {
    for s in [
        "press:next ok release:up hold:back:700 back up ok ok ok ok up up up",
        "goto:Files press:next wait:700 down down up",
    ] {
        same_at_the_end(s);
    }
}

/// Found by `ui_keys` on 2026-12-25: a dialog tall enough to cover the status
/// bar (the Authenticator's note on the PIN, in Russian) was drawn over by
/// the bar when the bar changed (Power locked the keys).
#[test]
fn regress_status_bar_over_a_tall_dialog() {
    same_at_the_end("lang:cyrillic goto:Authenticator wait:100 power");
    same_at_the_end("lang:cyrillic goto:Authenticator wait:100 set:battery=12 wait:100");
}

/// Found by `ui_keys` on 2026-12-25: closing a dialog tall enough to cover the
/// status bar (the Authenticator's note on the PIN) left its top edge in the
/// bar until the bar next changed.
#[test]
fn regress_tall_dialog_left_in_the_status_bar() {
    let script = "up up press:down ok up ok ok prev ok up up hold:back:700 ok ok";
    same_at_the_end(script);
    same_at_the_end("lang:cyrillic goto:Authenticator wait:100 ok");
}

/// Found by `ui_keys` on 2026-12-25: a slideshow started from the menu, with
/// the menu left open, went on to its next picture, which was not drawn until
/// the menu closed (F-UI-5's fix left the redraws a tick asks for).
#[test]
fn regress_slideshow_under_its_open_menu() {
    same_at_the_end("next down ok ok menu ok wait:9436");
}
