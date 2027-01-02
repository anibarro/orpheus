# Gate and CV for a modular synthesiser

> **Not built, not checked by anyone.** Read [the rules](README.md) first: they
> are part of this design.

Left: a gate, about 5 V while its tone is on. Right: a voltage that follows
the amplitude of its tone.

```text
 left  ─ front end + tone detector ─ DC ──▓▓ 2.2 kΩ ── B  Q1 2N3904
                                     COM ───────────── E ── 0 V
        +5 V ──▓▓ 10 kΩ ──┬────────────────────────── C
                          └── inverter (one gate of a
                              74HC14) ──▓▓ 1 kΩ ── GATE

 right ─ front end + tone detector ─ DC ── + ┐
                                             │ op-amp ──▓▓ 1 kΩ ── CV
                       0 V ──▓▓ 10 kΩ ──┬─ − ┘
                                        └──▓▓ RV1 100 kΩ (gain) ── output
                                     COM ── 0 V
```

* Supply: the synthesiser's; op-amp rail-to-rail on 0 V/+5 V (MCP6002), or
  any on ±12 V.
* The CV is **not calibrated**: the diodes take the first few per cent (the
  bottom of the slider does nothing) and temperature moves it. Good for a
  filter or a level, not for 1 V/octave pitch.
* It follows a step in about 1 ms with C2 = 100 nF; 10 kHz ripple is left on
  it: a 1 kΩ/100 nF low-pass before the op-amp takes most of it out.
