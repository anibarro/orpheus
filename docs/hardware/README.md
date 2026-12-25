# Jack adapters

> **Status: designs on paper. None of these adapters has been built, and
> nobody has checked them, on a bench or otherwise.** The player's output has
> not been measured either (swing, impedance, constant levels: U-AUD-15), so
> the part values are estimates. Build one only if you can check it with a
> multimeter and an oscilloscope before you connect anything you care about.

The Peripherals app ([user page](../user/peripherals.md)) puts control signals
on the headphone jack. The jack is a headphone amplifier, not a control
output; these adapters turn its signals into something a device understands.

| Adapter | For | Signal it takes | Profile |
|---|---|---|---|
| [shutter-release.md](shutter-release.md) | Camera with a wired remote | tone, two contacts | [Camera shutter](profiles/Camera%20shutter.txt) |
| [tone-relay.md](tone-relay.md) | Small relays, low voltage | tone, two contacts | [Relay board](profiles/Relay%20board.txt) |
| [gate-cv.md](gate-cv.md) | Modular synthesiser: gate and CV | tone, amplitude | [Modular gate and CV](profiles/Modular%20gate%20and%20CV.txt) |
| [servo-level.md](servo-level.md) | One hobby servo | plain pulses, 50 Hz | [Servo](profiles/Servo.txt) |
| [serial-line.md](serial-line.md) | Microcontroller | UART levels, or FSK | [Microcontroller](profiles/Microcontroller.txt) |

The IR adapter (two LEDs between left and right) belongs to the IR remote and
is the owner's own.

## Rules for every adapter

1. **Isolate it.** The sleeve of the jack is *not* ground: it is the
   amplifier's virtual ground. Joined to the ground of anything that also
   touches the USB host, it shorts that amplifier (seen on the player
   2026-11-24: the card failed to start at every boot). Every circuit here
   begins with a 1:1 audio transformer per contact, and nothing on its
   secondary side may touch the plug's sleeve.
2. **Never a direct load.** No motor, coil, lamp or battery on the plug.
   Anything with a coil gets its own supply, its own transistor and a diode.
3. **Never mains.** Low voltage (at most 24 V) on relay contacts too.
4. **Unplug headphones** before you open a profile: the signals are loud and
   some of them are 10 kHz.
5. The player gives **no constant level** (refused until it is measured). A
   "level" is a 10 kHz tone whose size is the level; the adapter rectifies it.

## The front end they share

One per contact used. The two transformers of a ready-made "ground loop
isolator" with 3.5 mm plugs serve for left and right.

```text
 plug                T1 1:1, 600 Ω : 600 Ω
 tip or ring ──────┐       ┌────── S1
                   )||(
                   )||(
 sleeve ───────────┘       └────── S2     S1, S2: only to the adapter
```

### Tone detector

Rectifies the tone (voltage doubler). `DC` rises to about twice the peak
less two diode drops, in about 1 ms, and falls in about 1 ms.

```text
 S1 ───┤├───┬────►├────┬─────┬───── DC
      C1    │    D2    │     │
     1 µF   ▲          ┴ C2  ▓ R1
            │ D1       ┬     ▓ 10 kΩ
            │          │ 100 nF
 S2 ────────┴──────────┴─────┴───── COM
```

* D1, D2: small Schottky diodes (BAT85 or similar).
* C1 film or ceramic, not an electrolytic.
* At −6 dBFS the peak at the plug is **not known**. If `DC` stays under
  0.9 V with the tone on, the transistor stages will not switch: write the
  value down, it is what U-AUD-15 asks for.

## First test of a new adapter

1. Player on battery, USB unplugged. Nothing on the adapter's output.
2. Open the profile, switch one control on, measure `DC` (or the comparator's
   output). Switch it off: it must return to 0.
3. Hold Back ("all off"), leave the app, lock the player, unplug the jack:
   after each, the output must be at rest.
4. Only then connect the device.

If you built one, please report the part values, the measured `DC` and what
you drove with it, so that this page can stop saying "nobody has".
