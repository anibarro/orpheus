# USB sound card

The player can be a computer's sound card: what the computer plays comes
out of the headphone jack (and a connected Bluetooth headset), and the
player's microphone is an input for calls and recordings.

**Not in the released firmware yet.** It works in the simulator; it has not
been tried on a player.

![Sound card](../shots/soundcard_both_dark_latin.png)

## Before you plug anything into the jack

Use **headphones** (or a Bluetooth headset). Do not connect the headphone
jack to speakers, an amplifier or a mixer that is connected to the same
computer or shares its ground: the jack's return line is not ground, and
such a connection can damage the player. The player says so the first time.
Bluetooth has no such limit.

## Using it

1. Connect the player to the computer and choose **Sound card**; or open
   Settings › USB › **Sound card** first and connect then. To get it every
   time, set Settings › USB › **When connected**.
2. Choose "YM03 sound card" as the output (and input) on the computer.
   Linux, macOS and Windows 10 (1703) or newer need no driver. For
   an older computer set Menu › **USB Audio version** to 1.0.

| Key | Does |
|---|---|
| OK | play or pause on the computer |
| Prev / Next | previous or next track on the computer |
| Volume keys | the computer's volume (with the screen off too) |
| Up / Down | the player's own volume, if the computer ignores the volume keys |
| Menu | mute, input gain, input source, channels, monitor, USB Audio version |
| Back | stop being a sound card |

The two bars show the level played and the level recorded, each with its
format: 24/44.1 is 24 bits at 44.1 kHz. The last line names where the sound
goes; it shows the number of gaps instead if the computer did not send
sound in time.

**Source** is what the computer records: the microphone, the radio (switch
it on first), or **Playback**, what is being played. **Monitor** lets you hear
the microphone in the headphones.

Music on the player stops while it is a sound card, and alarms and the screen
reader make no sound. The memory card stays with the player.
