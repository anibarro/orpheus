# Peripherals

**Not on the player yet**, and **no adapter for it has been built or
checked by anyone.** The app runs in the desktop simulator
(`--script "set:jack=on set:profiles=demo"`); the player's firmware does not
include it.

Buttons, sliders and timed sequences that control something plugged into the
headphone jack through a small adapter: a camera's shutter, relays, a servo, a
modular synthesiser, a microcontroller. The adapters are described in
[docs/hardware](../hardware/README.md). Never connect a device to the jack
without one, and never anything with mains voltage.

Open **Jack tools › Peripherals** and choose a profile.

![A profile](../shots/jack_camera_dark.png)

| Key | Does |
|---|---|
| **Up / Down** | Choose a control |
| **OK** | Button: send its pulse or text. Switch: on or off. Slider: start or stop. Sequence: start or stop |
| **Prev / Next** | Move a slider |
| **Menu** | All off |
| **Back** | All off, and leave |
| **Hold Back** | All off, and Home, from every screen |

A sequence, such as a picture every ten seconds, runs on with the screen
off. Music, the radio, an alarm, a USB cable or switching off end everything
at once; the profile has to be opened again then.

A profile louder than **Ask above** (−12 dBFS) asks before its first signal.
Unplug headphones first.

## Profiles

A profile is a text file in the folder `Peripherals` on the card (at most
4096 bytes). Examples are in `docs/hardware/profiles/`; copy them there. One
statement a line; `#` starts a comment.

```text
name Camera shutter
adapter shutter-release.md
level -6
toggle "Focus" right tone 10kHz
button "Shoot" left pulse 200ms tone 10kHz
sequence "Every 10 s, 100 times" repeat 100
  press "Shoot"
  wait 10s
end
```

| Line | Meaning |
|---|---|
| `name …`, `adapter …` | What is shown at the top |
| `level -6` | dBFS, for the lines after it (−12 without one) |
| `button "Name" left …` | `pulse 200ms`, with `tone 10kHz` as a burst of tone; `every 50ms times 3` for several; `serial 9600 "text\r\n"`; `fsk "text"` |
| `toggle "Name" right tone 1kHz` | On until pressed again |
| `slider "Name" left …` | `servo 1000us 2000us start 1500us`, `level 0% 100% tone 10kHz`, `pwm 1kHz 0% 80%`, with `step 5%` |
| `sequence "Name" repeat 100` … `end` | `press`, `on`, `off`, `set "Slider" 50%`, `wait 10s`; `repeat forever` |

`left`, `right` or `both` names the contact. Times are `us`, `ms`, `s`, `min`
or `h`. A profile has at most 16 controls and 48 steps.

A file with a mistake does not open; the screen shows the line and what is
wrong with it. A steady level (`level` without a tone) is refused: whether the
output can hold one has not been measured.
