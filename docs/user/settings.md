# Settings

Settings are grouped by topic. Changes apply at once and are kept when the
player is off. Up and Down move, OK opens or changes, Back goes up a level.

![Settings](../shots/app_settings_dark_latin.png)

## Groups

| Group | What is in it | State |
|---|---|---|
| **Sound** | Equaliser, balance, bass, crossfeed, channel mode (stereo, mono, swapped), ReplayGain, volume limit, key click, fade on pause | Works |
| **Playback** | Shuffle, repeat, gapless, auto resume, seek step, [speed](now-playing.md), bookmark long files, tag code page | Works; speed not yet judged by ear |
| **Display** | Brightness, backlight, auto-lock, theme, accent colour, screen saver (a dim clock), animations, rotate 180°, show clock (status bar), list roll-around, Home screen apps | Works; [wallpaper](pictures.md) not yet tried on the player |
| **Power** | [Power mode](power.md), sleep timer, auto off, keys if locked (none, volume, volume and playback), battery | Auto-off and low-battery switch-off are **being checked** unplugged |
| **Date and time** | Time, date, 24-hour clock, the date's format, time zone, clock correction (seconds a day), set from radio (RDS) | Works; the clock has stopped after some restarts (known issue: set it again) |
| **Bluetooth** | On/off, device name, reconnect | See [Bluetooth](bluetooth.md). No Output choice: the headphone jack stays on while Bluetooth plays |
| **Radio** | Region, mono, seek, tapes | [Radio](radio.md), [tapes](tapes.md) |
| **Recording** | Format, quality, gain, voice start, auto split, monitor, low cut (the microphone) | See [Recorder](recorder.md); monitor is **in progress** |
| **USB** | On connect (ask, charge only, file transfer, keyboard, last disk image), read-only card, dev channel, keyboard (its layout), keypad digits, Then Enter | Works |
| **Language** | English; Russian and Japanese | English on the player; the others are **in progress** |
| **Storage** | Card info, rebuild library, clear caches, check card, format card | Works; a person's check is open ([below](#storage)) |
| **System** | About, update firmware, diagnostics, factory reset, recovery mode | Works; diagnostics **being checked** |
| **Accessibility** | Text size, hold delay, key rate (repeat), [screen reader and speech](screen-reader.md) | See [Accessibility](accessibility.md) |

![Display](../shots/app_display_dark_latin.png)

**Brightness** has the original firmware's levels, 1 to 11 (6 at first).

**Theme**: Dark, Light, Amber, White/black and Black/white
(high contrast).

**List roll-around** (on at first): Down on a list's last row goes to
the first, Up on the first to the last; a held key stops at the end.

**Home screen** chooses the apps Home shows and their order (Menu ›
**Move up**, **Move down**).

**Key click**: a click for each press (or presses and holds). **Fade on
pause**: the music fades out in 60 ms.

## Equaliser

Sound › Equaliser: nine presets and two custom curves of five bands (60
Hz to 14 kHz, ±12 dB): Prev and Next choose a band, Up and Down change
it.

![Equaliser](../shots/media_eq_dark_latin.png)

## Storage

Each stops the music first.

* **Clear caches**: removes thumbnails, album art and folder indexes; the
  player makes them again. Your files stay.
* **Check card**: reads the whole card, changes nothing, and reports any
  problems (then check the card on a computer).
  A deleted long file's space returns over some seconds; if the player is
  switched off or connected as a USB drive before that, a card check on a
  computer gives back the rest. No file is harmed.
* **Format card…**: **erases everything on the card** (it asks first);
  FAT32 up to 32 GB, exFAT above. Settings and Authenticator accounts
  stay.

## System

* **About**: version, build, firmware slot, serial number, hardware.
* **Diagnostics**: uptime and other figures; checks of the keys,
  display, sound and motion sensor; the card's speed.
* **Update firmware…**: installs an update file from the card
  ([install](install.md#update)).
* **Factory reset**: every setting back to its default. The card is
  not touched.
* **Recovery mode**: restarts into the chip's USB recovery mode, for the
  install tools ([troubleshooting](troubleshooting.md)).

Pressing OK five times on About shows a **Developer** group until the next
restart (battery logging for tests).
