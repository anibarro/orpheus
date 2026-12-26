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

**Fuzzing.** Several runs of about 10 minutes, three processes, the machine
loaded (figures at the end of this file). Every crash found was a fault above
or a gap in the check, and is stored as a regression input. One slow input (48
s) is the simulator's own cost: `sim/src/media.rs` reads each file of a
5,000-file folder by its path when it becomes the queue. Not changed.

**Goldens**: 8 pictures with the letter box, looked at.
