# MEAS-1, MEAS-2, MEAS-4: the tooling for M13 (2026-12-26)

Branch `wp/meas`, from 2f375752. **Host and simulated player only: nothing
of it has run on the player, no sound input was recorded and nothing was
played on the workstation.** The specification as built is in 07 §5.11, the
page for the owner in docs/dev/how-to/measure.md.

## Done

* **MEAS-2** `crates/orpheus-meas` (`no_std`, no `unsafe`): plan file,
  engine with its interlocks, log, card paths; `sim`: a simulated player
  (time, battery, USB, jack, a card with a real file system that can be cut
  off at any write, a hanging card task, an amplifier that does not come on).
  Firmware part `fw/firmware/src/meas.rs` behind the feature `meas`, **off**;
  `dac::amp_cut`, `amp_up`, `amp_on` in the HAL. Fuzz target `meas_plan`.
* **MEAS-4** `xtask/src/meas/`: `meas run | pull | analyse | report | plan |
  signals | signal`; five plans in `tests/meas/`; `budgets.toml` `[audio]`
  and `[battery]` as empty tables with their format.
* **MEAS-1** `meas rig-check` and the correction file; the cable procedure.

The interlocks and the test of each (`crates/orpheus-meas/tests/interlock.rs`
and `runs.rs`, `xtask/src/meas/tests.rs`):

| Interlock | Test |
|---|---|
| Armed with USB in: amplifier and virtual ground off; USB and amplifier never at once, whatever happens (300 random histories) | `interlock.rs`, `whatever_happens` |
| USB back in the middle: off in the same 10-ms tick, run over, restart | `interlock.rs` |
| No charger, regulator or power-off call | none is needed: `trait Player` has no such method |
| Low battery: only the firmware's own switch-off, only below the floor of a "discharge" plan | `interlock.rs` |
| Every other end: muted, idle, restart by USB without a key | `runs.rs` |
| Writes only under `/.orpheus/meas/`; an existing log is never touched | `interlock.rs`, `runs.rs` |
| Too weak a battery, a loud step without the flag, Bluetooth without a known device: refused at arming | `interlock.rs`, `plan.rs` |
| Cut off by a reset: not taken up again, `meas pull` says so with the boot log's line | `a_run_cut_off` |
| A `10d6` device, another device under Orpheus's id, no answer: nothing is sent | `only_the_orpheus_player`, `the_wrong_player_comes_back` |
| No recording without a typed yes at a terminal | `no_yes_no_recording` |

## Numbers

| | default image | with `meas` |
|---|---|---|
| resident | 59,916 B | +40 B |
| `.bss` | 139,448 B | +1,080 B |
| room for code | 10,666 B (under the 16,384 B wanted, as before until PG-4) | −16,838 B |
| stack margin | 13,316 B | 12,292 B |
| check-resident | passes | passes |

The default image itself changed by 129 B of room for code against 2f375752
(10,795 B there; resident, `.bss` and stack the same). It has no room for the
feature: 33 groups of 16 KiB where 32
fit. The bytes come from two builds without `books` and `read-aloud`, the
stack margin and check-resident from a build without `read-aloud` (2,592 B of
room for code left). It is over the 1 KB / no-`.bss` line of the task, so it
stays a feature after PG-4 too; as a bank it is a good candidate, except the
VBUS check in the key tick and `amp_cut`.

## What to know

* The amplifier's cut clears the output stage without the vendor's ramps:
  it may click. It is an emergency exit, never the normal end of a run.
* Switching the amplifier on for the run blocks the card task for about
  0.3 s (code reading, not measured).
* A music folder played by a plan changes the owner's queue and resume point.
* The milliamperes and hours of the report are estimates from the gauge's
  curve until a discharge run gives the cell's own.

## Not built

Resampler aliasing and the DSP chain against its design (AQ-1), pops at
pause, stop and volume change, port switching, MEAS-3, plugged/unplugged
pairs. Playback of the reference player is recorded by hand (`meas signal`).

## Steps on the player (device worker; first the interlock, nothing in the jack)

1. `xtask dev backup-verify`. In `fw/firmware/Cargo.toml` take `read-aloud`
   out of `default` (not committed), `cargo xtask build --release --features
   meas`, stage it. After the steps stage the ordinary image again.
2. `cargo xtask meas plan tests/meas/first.toml`; upload by hand is not
   needed.
3. A copy of `first.toml` with `capture = false`, `cargo xtask meas run`
   on it. After "THE PLAYER IS ARMED": in a second terminal `cargo xtask dev
   cmd 'meas status'` must say `amp=0`; the virtual ground at the jack's
   sleeve against USB ground with a meter: 0 V (the owner's part).
4. Leave USB in: after 30 minutes `meas status` must say `off`, sound works
   again after a restart. (Or `meas stop`.)
5. Again, USB out: the screen, then dark. After about 3 min USB in: restart
   by itself within 10 s, the log is fetched, the report has three steps.
   Look at the times of `mark` and `begin`, the rows' columns, `amp` and
   whether `jack` in `meas status` follows a plug.
6. USB in during a step: the run must end as `cable`, restart by itself.
   The time from VBUS to the cut: PA register by `dev peek`, or a scope.
7. Back held 1.5 s during a step: `stopped`, no menu opens.
8. A step with `radio_mhz`, one with `record = "mic"`, one with
   `bluetooth = "stream"` (the owner's paired headphones), `power.toml`
   shortened to 2 minutes a step: every step has rows, the governor's levels
   are as asked.
9. Memory and card: `meas status` before and after, underruns 0 while the
   log is written during playback.

## User checks wanted

* The first recorded run: `cargo xtask meas rig-check --input … --output …`
  with a cable from the workstation's line output to its line input, then
  `cargo xtask meas run tests/meas/first.toml --input …` as
  docs/dev/how-to/measure.md says. Does the player click when a run begins,
  ends, and when USB goes in too early?
* Is volume 20 of 30 the right limit for a plan without `loud`, and is it
  low enough not to clip the line input?
* The D-13 discharge run (`tests/meas/discharge.toml`), a day or more.

## Files likely to conflict

`budgets.toml` (end), `xtask/src/main.rs`, `xtask/src/dev/mod.rs` (three
items `pub(crate)`), `fw/firmware/src/{main,ui,audio,usbdev,rec,services,
media,drain}.rs` (one or two `cfg(feature = "meas")` lines each), `docs/plan/
07-tooling-testing.md` §5.11.

## Checks

Passed: `cargo fmt` (both workspaces), host clippy `--workspace
--all-targets`, `cargo test --workspace` (3,051 passed, 14 ignored, goldens
included), `settings-matrix --check`, `site --check`, firmware clippy
(default, `--features meas`, `--workspace`), firmware build, stack,
check-resident; fuzz `meas_plan` 61 s, 568,201 runs, nothing found.
Failed as known until PG-4: `size --check` (room for code). Not run: the
gate as a whole, firmware clippy with all features, everything on the player,
`meas run`, `meas pull` and the playing form of `rig-check` themselves (they
open USB or sound; their logic ran against stand-ins).
