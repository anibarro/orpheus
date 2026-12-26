# Measure the player with the cable out

`cargo xtask meas` measures the player as it is used: on its battery, with
USB unplugged, the output recorded by the workstation's line input. The
design is [07 §5.11](../../plan/07-tooling-testing.md); the engine in the
player is `crates/orpheus-meas`, built into the firmware with
`--features meas`.

## The rule of the cables

The player's jack has no ground of its own: its sleeve is a driven output.
While USB is plugged in, the audio cable would connect that output to the
workstation's ground.

**USB and the audio cable are never in the player at the same time.**

* Before a run: USB out first, then the audio cable in.
* After a run: the audio cable out first, then USB in.

If it goes wrong all the same: an armed player has its amplifier switched
off, and during a run it switches it off as soon as USB has power, and ends
the run.

Nobody wears headphones on the player during a run: it plays test tones and
data bursts, by itself.

## A run, step by step

You need a player with a firmware that has the feature, a stereo cable from
the player's jack to the rear blue line input, and the input's name
(`pactl list short sources`; not one that ends in `.monitor`).

1. Plug the player into USB. The audio cable is **not** in the player.
2. `cargo xtask meas plan tests/meas/first.toml` says what the plan does.
3. `cargo xtask meas run tests/meas/first.toml --input NAME`. The tool
   checks that the player on USB runs Orpheus and that its battery is full
   enough, and says **which input it will record and for how long**. It goes
   on only after you type `yes`. Whatever that input hears is in the file:
   take a microphone off it.
4. The tool uploads the signals, arms the player and tells you when to
   unplug USB. Do that, then plug the audio cable into the player; the plan
   leaves time for it (a minute).
5. Leave the player alone. Holding Back on it for 1.5 s ends the run early.
6. When the tool says that the run should be over: **audio cable out, then
   USB in**. The player restarts by itself. The tool fetches the log and
   writes `local/meas/run-N/report.html`.

A run that is not recorded (`capture = false`) needs no audio cable and
nothing in the jack.

Settings are not changed: the run's neutral sound settings (equaliser off,
no crossfeed, no key clicks, no screen reader) are gone with the restart.
Playing a folder of music does change where the player goes on afterwards.

### When something else happens

| | |
|---|---|
| The tool names a device `10d6:…` | A player with the factory firmware, or one in recovery mode, is on USB. The tool sends nothing to it. Unplug it |
| `meas refused: battery …` | Charge the player; the message says to how much |
| The plan needs a Bluetooth device and none is paired | Pair one in the player's Bluetooth app first; a run never pairs |
| The computer or the tool was stopped during a run | `cargo xtask meas pull N` with the run's number, when USB is back in |
| The player restarted in the middle | The run is not taken up again. The report calls it incomplete and quotes the reason of the restart |
| The report says that no marker was found | Wrong input, the cable not in, or the input turned down |

## First: what the recording itself does

The input's own noise, distortion and frequency response are in every
figure until they are known. With a cable from the workstation's line
**output** to its line **input** (the player is not part of it, no
loudspeakers or headphones on that output):

```
cargo xtask meas rig-check --input NAME --output NAME
```

plays a test signal of 30 s at full level and records it, after a typed
`yes`. The result, `local/meas/rig.json`, is used by every later analysis:
the response is taken out, and a figure that the recording cannot resolve is
marked `≤` or `≥` in place of a false number. Playing and recording by hand
works too: `--signal OUT.wav`, then `rig-check REC.wav --input NAME`.

## Plans

A plan is a TOML file; those in `tests/meas/` are ready to use:

| Plan | What | Time | Recorded |
|---|---|---|---|
| `first.toml` | shows that everything works together | 3 min | yes |
| `audio.toml` | response, distortion, noise, crosstalk, clock | 6 min | yes |
| `volume.toml` | four volumes | 3 min | yes |
| `power.toml` | use of the battery by activity | 4 h | no |
| `discharge.toml` | music from full until the player switches itself off (D-13) | a day or more | no |

```toml
title = "Noise with the screen on"
delay_s = 60            # from unplugging to the first step, 20 to 600
floor_mv = 3550         # the run ends here; lower only with discharge = true
# loud = true           # needed for a volume over 20 (of 30)
# capture = false       # nothing is recorded
# max_minutes = 60      # the end, whatever happens; else worked out

[settings]              # for this run only
"0x0103" = 3            # bass +3

[[step]]
name = "noise"          # names the step in the report and in budgets.toml
signal = "noise"        # or play = "/Music/", radio_mhz = 98.5, idle = true,
                        # record = "mic" | "line" | "fm 98.5", keys = "ddo"
signal_s = 30           # length of noise, clock and tone
volume = 20
backlight = 6           # not given: the screen is off
clock = 96              # not given: as always (the governor)
power = "saver"         # or "high", "automatic"
bluetooth = "off"       # or "on", "stream" (to a device paired before)
minutes = 5             # or seconds, loops, until_mv
```

Signals: `response`, `thd-level`, `thd-frequency`, `dynamic`, `noise`,
`imd`, `crosstalk`, `clock`, `tone`. A long step with `noise` or `tone`
finds clicks and says whether they go with card access, code page loads or
the processor's load.

## The report and the history

`cargo xtask meas report local/meas/run-N` makes the page again;
`--record` adds the figures to `metrics/meas/history.csv`, `--accept`
(completed runs only) makes them what later runs of the same plan are
compared with. Limits go into `budgets.toml`, `[audio]` and `[battery]`:
`"STEP/FIGURE" = { min = N, max = N }`, with the measured number and the
reason in the same commit.

Milliamperes and hours in the report are estimates from the battery gauge's
typical curve. Only a discharge run measures a runtime.

## The reference player

The second YM03 with the factory firmware is never connected while these
commands run. Copy the signals (`cargo xtask meas signals DIR`) into
`ORPHEUS-REF/` on its card through its own card reader mode, unplug it, play
them from its menus into the line input, record by hand, and

```
cargo xtask meas signal thd-level REC.wav
```

gives the same figures for its recording.
