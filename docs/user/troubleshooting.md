# Troubleshooting and recovery

The YM03's chip has a USB recovery mode (**ADFU**) in read-only memory, and
Orpheus' start code goes there when it finds nothing to start. The one risky
step: [FAQ](faq.md#will-it-damage-my-player).

## The player restarts by itself

If Orpheus hangs for a few seconds, the watchdog restarts it. If it crashes, it shows a **crash screen** (what
went wrong and where) and restarts after 3 seconds or a
key press. The crash details stay in memory for the developers: if you can,
[report it](../../CONTRIBUTING.md#reporting-a-bug) with what you were doing
and, if you have the tools, the output of `cargo xtask dev results`.

## The player does not start

The boot stage counts starts that do not reach a healthy firmware (the
firmware clears the count after 30 seconds of running). After **three
failed starts in a row** it tries the other firmware slots, and if none of
them works it stops in **ADFU**: the screen stays dark and a computer sees
a USB device with Actions' vendor id `10d6`. From there the
[Install page](install.md#if-the-new-version-does-not-start) starts the other
firmware or installs the release again. With the tools:

```sh
cargo xtask dev state                               # what runs on the player
cargo xtask dev stage target/orpheus/firmware.yfw   # write a good firmware
cargo xtask dev reset                               # start it
```

## Force recovery mode

When nothing else helps:

1. Unplug the player.
2. Press the reset pinhole next to the earphone jack with a paper clip.
3. Hold **Next** and plug in USB. The player starts in ADFU.

With Orpheus running, Settings › System › **Recovery mode** (or the power
menu) does the same without the pinhole.

## The Install page shows an error

Do what the text says; usually: unplug, plug in, choose the player again, and
press *Continue* if it is offered.

## The screen is dark but music plays

The screen switched off and the keys locked (Power, or the backlight and
lock timers). Press **Power** to wake it.

## The tools do not find the player

Settings › USB › **Dev channel** off hides the connection the
install and developer tools use. Switch it on again there (it takes effect
at once), or use Settings › System › Factory reset. Recovery mode (above)
works either way.

## No sound in wired headphones

* Check the volume (Vol+) and Settings › Sound › Volume limit.
* Push the plug fully in.

## A file does not play

Orpheus plays MP3, FLAC, WAV, Ogg Vorbis, Opus, Speex and MIDI. Also AAC/M4A,
ALAC, WavPack and APE (APE "Extra High" and "Insane" are refused). WMA does
not play. In [Battery saver](power.md) some files are
too much for the slow processor and stutter or stop: switch Power mode to
Automatic. "Sample rate too high": too much for the player. A FLAC skipped
without a message: [Music](music.md#playing).

A heavy MIDI file can sound thinner ([MIDI files](music.md#midi-files)).

## A recording has gaps

A slow memory card can lose moments of sound. Choose the format **WAV ADPCM**
or another card ([Recorder](recorder.md)).

## New songs are missing in the library

Stop the music, then Settings › Storage › [**Rebuild
library**](music.md#the-library).

## Pictures say "Stop playback to view pictures"

Pictures and music share memory: stop the music (hold OK on Now Playing)
and the picture appears.

## A book does not open while music plays

An EPUB is converted the first time it opens, which needs the memory
music uses ("Stop the music to prepare this book."): pause until the book
opens, then press Play.

## The clock shows 00:00

The clock sometimes stops after a restart (known issue). Set it in
Settings › Date & time.

## Going back to the original firmware

From the backup you made before the first install, on the Install page:
[restore](install.md#restore-the-original-firmware).

## Still stuck?

Wait two minutes (the restart counter needs that long at most), then
[open an issue](https://github.com/timschmidt/orpheus/issues) with what
the screen shows and what `cargo xtask dev state` prints.
