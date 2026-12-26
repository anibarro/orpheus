# UIFIX: open drawing bugs (2026-12-25, branch `wp/uifix`)

Host and simulator only; nothing was run on a player.

**Fixed**, each with a `regress_` test in `sim/tests/redraw.rs` that fails
without the fix, and its input in `tests/regress/ui_keys/` (nothing is left in
`tests/regress-open/ui_keys/`):

| Bug | Cause |
|---|---|
| F-UI-1: the volume overlay's corners grew darker with each step | anti-aliased corners drawn again over themselves; overlays now have whole-pixel corners |
| the same in the box with the letter while jumping through a list (found here) | the same |
| F-UI-4: Now Playing's bar moved up to a second late | the bar and the time rounded in two ways |
| F-UI-5: a toggle picked in an open menu left the list under it stale | the screen under the menu was not drawn again after the pick |
| the status bar was drawn over a dialog that covers it (found here) | the bar did not ask for the dialog to be drawn after it |
| a closed tall dialog left its top edge in the status bar (found here) | closing it did not have the bar drawn again |
| a slideshow under its open menu stood on the old picture until the menu closed (found here) | a redraw that a screen asked for at a tick waited for the menu to close |
| the Lock screen kept the old station, title or battery until the minute changed (found here) | it compared the minute only |

There is no single cause. The first two share one, and so do F-UI-5, the two
status bar faults and the slideshow: something over or under an overlay
changed and the other was not drawn again.

**`ui_keys`, the check** (not the UI; 05's key grammar was the measure): a
long Back leads Home, unless Power is held with it (then the power menu may
come), a screen-reader chord holds the keys, or Back was already down. The
check knows these now, takes the hold delay from the settings, and compares
only the menu while time or a progress bar moves under it.

**Fuzzing `ui_keys`**, three processes on a loaded machine:

| Run | Time | Found |
|---|---|---|
| 1 | about 10 min | 53 crash files, gaps in the check |
| 2 | 633 s | 4 crashes, 1 slow input |
| 3 | 621 s | 1 crash |
| 4 | 628 s, 468 s of them replay | 1 crash: a gap in the check |
| 5, from 513 stored inputs | 725 s, 19,130 inputs | 2 crashes: the closed dialog and the slideshow |
| 6, after those fixes, from 515 | 739 s, 17,082 inputs | no crash, 1 slow input |

Each distinct cause is a fault in the table above or a gap in the check, and has
an input in `tests/regress/ui_keys/`. The slow inputs are the simulator's own
cost (seen in the debugger): `sim/src/media.rs` opens each file of a folder by
its path when the folder becomes the queue. Not changed.

**Goldens**: 8 pictures with the letter box, looked at.
