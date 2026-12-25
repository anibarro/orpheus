# Camera shutter release

> **Not built, not checked by anyone.** Read [the rules](README.md) first: they
> are part of this design.

Closes the two contacts of a camera's wired remote (2.5 mm plug: sleeve
common, ring focus, tip shutter on many makes; **check yours**).

```text
 left  ─ front end + tone detector ─ DC ──▓▓ R2 2.2 kΩ ──B  Q1 2N3904
                                     COM ───────────────E ── common
                                                        C ── shutter

 right ─ front end + tone detector ─ DC ──▓▓ R3 2.2 kΩ ──B  Q2 2N3904
                                     COM ───────────────E ── common
                                                        C ── focus
```

* The transformers isolate the camera from the player; both `COM` meet only
  at the camera's common contact.
* The camera must hold its contacts at a few volts, positive, and let less
  than 10 mA flow when closed. Measure first: voltage with a multimeter, then
  current through a 1 kΩ resistor to common.
* The shutter closes about 1 ms after the player's edge; the camera's own
  delay is far longer.
