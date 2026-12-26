//! Small faults found by going through the screens (UI-7, 2026-12-26).

use orpheus_sim::AppSim;

fn sim(script: &str) -> AppSim {
    let mut s = AppSim::new();
    s.run_script(script).unwrap_or_else(|e| panic!("{e:#}"));
    s
}

/// Regression: Now Playing in the quick panel said "Not available yet".
#[test]
fn regress_quick_panel_now_playing_was_not_available() {
    sim("goto:Files down*2 ok ok wait:300 ok wait:500 expect-screen:NowPlaying hold:back hold:menu \
         expect-screen:QuickPanel ok expect-screen:NowPlaying back expect-screen:Home");
}

/// Regression: without a library the Music lists said "This arrives in a
/// later version" and did not say what to do.
#[test]
fn regress_music_without_a_library_named_a_later_version() {
    let s = sim("set:library=missing goto:Music down ok expect-screen:Music");
    assert!(s.shell.overlay_shown(), "a line names Rebuild library");
}

/// Regression: OK on a firmware file in Files said "Not available yet"; it
/// opens the Update screen.
#[test]
fn regress_a_firmware_file_was_not_available() {
    sim("goto:Files up ok expect-screen:UpdateFirmware");
}

/// Regression: a dialog opened under a line shown just before had its
/// button covered (Check card: "Started" over OK).
#[test]
fn regress_a_toast_covered_a_dialogs_button() {
    let ask = "prev ok down*10 ok down*3 ok wait:50";
    let (now, later) = (sim(ask), sim(&format!("{ask} wait:4000")));
    assert!(now.shell.dialog_open());
    assert!(now.fb == later.fb, "the line is gone when the dialog opens");
}

/// Regression: a screen covered by the quick panel (or an alarm, or the USB
/// question) came back without what had been entered in it: a time being set
/// was the old one again, and the row of Up next, the equaliser's band and
/// the row of the details were the first ones, a picture at full size was
/// fitted again.
#[test]
fn regress_a_covered_screen_forgot_what_was_entered() {
    for script in [
        "prev ok down*4 ok ok next up*3 expect-screen:Picker",
        "prev ok down*4 ok down ok up*2 next down expect-screen:Picker",
        "goto:Stopwatch next menu ok wait:100 expect-screen:Picker next*2 up*5",
        "set:0x0112=5 goto:Equaliser next*3",
        "set:0x0d03=3 set:queue=podcast goto:NowPlaying wait:100 down*2",
        "set:photocard=1 next*5 ok wait:1200 next*2 ok wait:100 ok*2 down*3 next*3 wait:100 expect-screen:PictureViewer",
    ] {
        let (mut s, mut uncovered) = (sim(script), sim(script));
        s.run_script("hold:menu expect-screen:QuickPanel back wait:50").unwrap();
        uncovered.run_script("wait:100").unwrap();
        for s in [&mut s, &mut uncovered] {
            s.shell.invalidate();
            s.draw();
        }
        assert_eq!(s.screen(), uncovered.screen(), "{script}");
        assert!(s.fb == uncovered.fb, "{script}");
    }
}
