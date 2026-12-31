# FAQ

## What is Orpheus?

A replacement firmware for the Yoton YM03, a clip-on MP3 player with a
128 × 128 colour screen, a microSD slot, an FM tuner and a Bluetooth
transmitter. It is written in Rust from scratch and is open source (MIT or
Apache-2.0).

## Is it finished?

No. Music, Files, Now Playing, MIDI files, Pictures, Radio, Bluetooth audio, the
Recorder, the games, Books and Settings were used on the player; Steps, Stopwatch,
the Authenticator, USB Drive and the screen reader run there but wait for a
person's check of some functions. The
[manual's app table](README.md#apps) says which is which. The Sequencer, a
presentation remote, the USB sound card and tools for the headphone jack are
built and run in the simulator, not on the player yet. A release, once there is one,
is on the [Install page](https://timschmidt.github.io/orpheus/install.html).
[STATUS.md](../STATUS.md) is the detailed log, and the
[changelog](../../CHANGELOG.md) summarises it.

## Can I try it without a player?

Yes: the website's [Try it](https://timschmidt.github.io/orpheus/try.html)
page runs the same screens, menus, file system, library, decoders and sound
settings in the browser, with a demo card and room for your own files
(they stay in your browser). Developers can also run the desktop simulator
([getting started](../dev/getting-started.md)).

## Will it damage my player?

Some risk remains, but the YM03's recovery mode is in read-only memory. Only
the first install could leave a player whose
case must be opened: it writes the boot record, and no key forces recovery
mode. After it, only a restore writes the boot record. The tools refuse to write without a backup. See
[troubleshooting](troubleshooting.md).

## Can I go back to the original firmware?

Yes, from the backup made before installing:
[restore](install.md#restore-the-original-firmware).

## Does it touch my music?

Orpheus reads your card and writes only in three folders: `/.orpheus/` (the
library, sorted-folder caches, cover thumbnails, the queue and resume point,
saved games, prepared books), `/Recordings` for recordings and `/Playlists`
for playlists. Other files change only when you choose **Rename…** or
**Delete…**, or format the card. Delete `/.orpheus/` at any time; the player
rebuilds what it needs (saved games and bookmarks are lost).

## Which audio formats play?

MP3, FLAC, WAV, Ogg Vorbis, Opus and Speex, and MIDI files (`.mid`, `.midi`,
`.kar`, `.rmi`), which the player's own synthesiser plays with its own set of
instruments. AAC, ALAC, WavPack and Monkey's Audio (APE) play too: the player
decodes them exactly as the test tools do, but nobody has listened to them
there yet.

## Does the battery last as long as with the original firmware?

That is a goal and is being measured. Orpheus runs the processor at
1.0 V instead of the chip's default 1.2 V and slows it down when it has
nothing to do. [Power mode](power.md) explains the choices.

## Can the player receive Bluetooth audio from my phone?

No. The Bluetooth module in the YM03 can only send audio.

## Why are some apps missing from Home?

Settings › Display › Home screen chooses which apps Home shows. The
[Sequencer](sequencer.md) is not in the player's firmware yet.

## Can the player read the screen aloud?

Yes: hold **Back + Menu** for 2 seconds to switch the
[screen reader](screen-reader.md) on or off. Its voice is English only.

## Which languages are there?

The menus are in English. Russian and Japanese translations exist and are
**in progress** on the player. File names and tags in Latin, Greek and
Cyrillic script show as they are; Chinese, Japanese, Korean and other
scripts need a larger font that is **in progress**.

## How do I report a problem?

See [CONTRIBUTING.md](../../CONTRIBUTING.md#reporting-a-bug). For security
problems, [SECURITY.md](../../SECURITY.md).
