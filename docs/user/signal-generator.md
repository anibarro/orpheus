# Signal generator

**Not on the player yet.** The Jack tools are built and tested in the
desktop simulator; the player's firmware does not include them, because it
has no room for them yet. Nothing on this page has been tried on a player.
In the simulator, show them on Home with `--script "set:jack=on"`.

Tones, sweeps, noise and bursts on the headphone jack, for checking
headphones, speakers and other equipment. Open **Jack tools ›
Signal generator**.

> **Take headphones off your ears before you start a signal.** A tone at
> −12 dBFS is as loud as the loudest music.

![Signal generator](../shots/jack_gen_dark.png)

| Key | Does |
|---|---|
| **Prev / Next** | Move between the values: waveform, frequency, level, channels |
| **Up / Down** | Change the value; hold for faster steps |
| **OK** | Start or stop |
| **Menu** | Presets and the settings pages |
| **Back** | Silence, and leave |
| **Hold Back** | Silence, and Home, from every screen |

The signal comes up and goes down over 10 ms, so it does not click, unless
**Hard edges** is on. It goes on with the screen off.

## Signals

| Group | Waveforms |
|---|---|
| One frequency | Sine, square, triangle, sawtooth, pulse (with its width) |
| A range (**From**, **To**) | Sweep, steps (2–31 tones), multi-tone (2, 4 or 8 lines at once) |
| Others | White noise, pink noise, impulses, silence |

* Frequencies go from 1 Hz to 21.6 kHz (19.8 kHz at 44.1 kHz), in steps from
  0.01 Hz to 1 kHz, by notes, or by thirds of an octave. The note next to the
  frequency counts from **A4 is**, 440 Hz unless you change it.
* The level is in **dBFS**: how far below the loudest digital signal its peak
  is. Volts are not shown: the output has not been measured.
* **Channels**: both contacts, left only, right only, or **L, R apart**, where
  the right contact has its own waveform, frequency and level. The right can
  also be moved by a **phase** or turned **upside down**, to find swapped or
  wrongly wired channels.
* **Burst on** and **Burst off** count periods: 4 on, 16 off.
* **Stop after** ends the signal by itself after 5 s to 60 min.

## Presets

1 kHz at −20 dBFS, A 440 Hz, a sweep from 20 Hz to 20 kHz, pink noise,
left/right, polarity, and others. The four entries at the end are yours: OK on
an empty one keeps the current signal; **Menu** replaces or deletes it. They
are kept on the card in `/.orpheus/jack/`.

## Safety

* Above **Ask above** (−12 dBFS) a start asks "Loud signal" first, and so
  does raising the level past it while it plays.
* Settings › Sound › **Volume limit** also limits the generator. For
  equipment with a line input, **Line level** lifts it. The volume keys do
  not change the signal.
* The jack's sleeve is not ground. Do not connect other equipment to the jack
  while the player is on a computer's USB: the player says so once, and
  plugging in a cable ends the signal.
* A constant level and 96 kHz are not offered until the output has been
  measured.

## What stops it

Music, the radio, a recording, an alarm, a USB cable, using the card on a
computer, and switching off end the signal at once. While it runs, music is
stopped (Play goes on where it was) and nothing is sent over Bluetooth. The
status bar shows a wave.
