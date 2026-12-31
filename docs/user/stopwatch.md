# Stopwatch

The Stopwatch app has three tabs: **Stopwatch**, **Timer** and **Alarm**.
The stopwatch and the timer keep running when you leave the app or the
screen goes off.

![Stopwatch with laps](../shots/tools_sw_running_dark_latin.png)

**Prev** goes to the previous tab. **Next** goes to the next tab when the
tab has no other use for it (below). The strip at the bottom shows the
keys; **Back** leaves.

## Stopwatch

| Key | Does |
|---|---|
| **OK** | Start / stop |
| **Next** | Running: take a lap. Stopped: reset (asks first if there are laps). Not started: next tab |
| **Up / Down** | Scroll the laps |

The time shows minutes, seconds and hundredths, and H:MM:SS from an
hour. Each lap row shows its number, the lap time and the time since the
start; the last 20 laps are listed.

## Timer

| Key | Does |
|---|---|
| **Up / Down** | Choose one of the last five durations (while not started) |
| **Menu** | **Set duration…**: Prev/Next choose hours, minutes or seconds, Up/Down change, OK sets. Up to 9 hours |
| **OK** | Start / pause / resume |
| **Next** | Started: back to the full duration. Otherwise: next tab |

A duration you start moves to the front of the five.

![Timer running](../shots/tools_timer_running_dark_latin.png)

## Alarm

Four alarms, each with a time, repeat days and a switch. **Up/Down**
choose one; **OK** switches it on or off. **Menu › Time…** sets its time;
**Menu › Repeat…** lists the seven days, and OK ticks or unticks one. With
no day ticked the alarm rings once and then switches itself off.

**Menu › Sound** chooses what this alarm plays: a beep, the **music** where it
stopped, or the **radio's** last station (the row shows a sign for these two).
If that does not sound within 6 seconds, the alarm beeps.

**Menu › Alarm volume** is for all alarms and the timer: **As player** (the
player's volume, but at least 15) or 10 to 30, never above the volume limit.
**Rising volume** begins low and takes 30 seconds.

Alarms sound **only in the headphones**: the player has no speaker.

Alarms follow the player's clock and do not ring while it is not set
([Settings](settings.md) › Date and time).

![Alarms](../shots/tools_alarm_dark_latin.png)

## When it rings

When the timer reaches zero or an alarm is due, an alert opens over any
screen: "Time's up" with the duration, or "Alarm" with the time. The
screen lights, the backlight flashes and a beep pattern plays through the
headphones; music pauses and resumes afterwards. A
recording or a tape goes on under it (the microphone may hear the beeps). It
rings for a minute unless you stop it. Music or radio that an alarm started
plays on after the minute; your own volume returns when it ends.

| Key | Does |
|---|---|
| **OK** or **Back** | Stop |
| **Next** | Alarm only: snooze; it rings again in 9 minutes |

![An alarm ringing](../shots/tools_alarm_alert_dark_latin.png)

## Status bar

A **bell** shows while an alarm is on, a timer runs or an alarm is
snoozed. A **dot** shows while the stopwatch runs. Auto-off waits while
the stopwatch or the timer runs.

Alarms and the timer also sound while the [Recorder](recorder.md) records or a
[radio tape](tapes.md) runs, and the recording goes on (tested on the player with the
timer and a recording).

## The player must be on

An alarm does **not** wake the player from off (the screen may be off).
Switching the player off stops the timer;
the stopwatch runs on by the clock, to the second, without its laps.

## What has been tested

The stopwatch starts, stops and resets in the automatic on-device tests.
The alerts, their sounds and the backlight flash have **not been checked by
a person yet**
(user check 22 in [USER-CHECKS.md](../USER-CHECKS.md)).

## Not yet

**In progress**: alarms that wake the player from off.
