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
