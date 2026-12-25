# Servo level shifter

> **Not built, not checked by anyone.** Read [the rules](README.md) first: they
> are part of this design.

Makes a 5 V servo pulse from the player's plain pulse (500–2500 µs every
20 ms, positive).

```text
                    +5 V (servo supply, 1 A or more)
                      │                 │
                      ▓ 100 kΩ          ▓ 4.7 kΩ (LM393 needs it)
                      │                 │
 front end S1 ────────│───── + ┐        │
          S2 ── BIAS ─┤        │ LM393 ─┴──────── servo signal
                      │    ┌ − ┘   │
                      ▓    │       └─▓▓ 1 MΩ ─ to +  (hysteresis)
             47 kΩ    │    │
                      │    └── TH (trim: BIAS + 0.2 V, from a 10 kΩ
                     0 V         trimmer between BIAS and +5 V)
     BIAS to 0 V: 10 µF
```

* The transformer does not pass a constant level: the resting line lies a
  little under BIAS and a long pulse droops. TH must stay under the top of
  the drooped pulse; look at `+` with an oscilloscope at 2500 µs. Use a
  transformer good to 20 Hz.
* If the polarity is wrong (the servo gets the gap instead of the pulse),
  swap S1 and S2.
* Servo and adapter share the servo's supply; the player shares nothing.
* With the pulses off (all off, app closed) the line rests at 0 V: most
  analogue servos go limp, many digital ones hold their last place.
