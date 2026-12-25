# Serial line to a microcontroller

> **Not built, not checked by anyone.** Read [the rules](README.md) first: they
> are part of this design.

**UART (300–9600 baud, 8N1).** The player sends +level for 1 and −level for
0, and silence between messages. A comparator with hysteresis turns that
into logic levels and keeps the 1 of the stop bit during the silence.

```text
 front end S1 ───▓▓ 10 kΩ ──┬── + ┐
          S2 ── BIAS        │     │ comparator (TLV7011, MCP6561) ──┬── RX
                       ┌────│── − ┘                                 │
                     BIAS   └──────────▓▓ 220 kΩ ───────────────────┘
 BIAS: 2 × 10 kΩ divider from the microcontroller's supply, 10 µF to 0 V
```

* Hysteresis is about ±75 mV at 3.3 V: the silence stays inside it.
* After power-up the comparator may rest at 0 until the first message; the
  first byte can be lost. Send a line feed first, or ignore the first line.
* RS-232 polarity (1 negative): write `inverted` after the text and use the
  same circuit, or swap S1 and S2.

**FSK (1200 baud, 1200 Hz = 1, 2200 Hz = 0).** No comparator: S1 through
1 µF into an analogue pin biased to half the supply (2 × 10 kΩ), and a
demodulator in software (correlate each bit with both tones, or time the
zero crossings). The frames are the same 8N1 bytes; 24 bits of 1 come first
so that the receiver can settle. The tones are Bell 202's; there is no
packet format on top.
