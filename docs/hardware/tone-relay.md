# Tone relay (two channels)

> **Not built, not checked by anyone.** Read [the rules](README.md) first: they
> are part of this design.

A tone on a contact pulls a small relay in.

```text
 one channel                                +5 V (own supply)
                                              │
                                         ┌────┴────┐
                                         ▓ coil    ▲ D3 1N4148
                                         └────┬────┘
 front end + tone detector ─ DC ──▓▓ R2 ──┐   C
                                  2.2 kΩ  └── B  Q1 2N3904
                             COM ──────────── E ── 0 V (own supply)
```

* Relay: 5 V coil, at least 125 Ω (40 mA). Larger ones need a logic-level
  MOSFET in place of Q1.
* D3 across the coil is not optional.
* The supply must be the adapter's own (a battery or an isolated adapter).
* Contacts: low voltage only, at most 24 V. **Never mains.**
