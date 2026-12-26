# Recorder

Recorder records from the built-in microphone to files in `/Recordings`
on the card. It needs a card. To record the radio, use the
[Radio](radio.md)'s **Record** (its tapes go to `/Recordings/Radio`).

![Recorder ready](../shots/recorder_ready_dark_latin.png)

## The screen

While the app is open the level meter runs, so you can check the level
before you start. The top line shows the state (Ready, Recording, Paused,
Waiting for sound) and the source (MIC); below
are the time, the meter with its peak in dB (red when it clips), the
format and how much recording time the card has left. If the card could
not keep up, "N dropped" appears instead; the gaps are marked in WAV
files.

![Recording](../shots/recorder_recording_dark_latin.png)

## Keys

| Key | Does |
|---|---|
| **OK** | Start; while recording, pause and resume |
| **Next** | A mark (a cue point in WAV files) |
| **Up / Down** | Input gain, −12 to +12 dB (only with Automatic gain off) |
| **Hold OK** or **Back** | Asks "Stop recording?" |
| **Back** (not recording) | Leave the app |

Recordings are always saved, also when the card fills up ("Card full ·
recording saved"); a note names the file. Starting a recording stops the
music. See also [keys](keys.md).

## Menu

| Item | Choices |
|---|---|
| **Format** | WAV (16-bit), WAV ADPCM (about a quarter of the size), FLAC (lossless), Speex* (for speech: 6 to 13 MB an hour) |
| **Quality** | Voice (16 kHz), Standard (44.1 kHz), High (48 kHz). With Speex always 16 kHz, and more or fewer bits for it |
| **Automatic gain** | On (the default) keeps the level even; off, Up/Down set it |
| **Voice activation** | Off, −50, −40, −30 dB: writes only while the sound is above the level, and 2 s after |
| **Auto split** | Off, 15, 30, 60 min: then a new file starts |
| **Pre-record 2 s*** | Starts the file two seconds before you press OK, or before the sound that voice activation waited for |
| **Monitor in headphones*** | You hear the microphone in the headphones |
| **Low-cut filter** | Cuts rumble below about 100 Hz |
| **Recordings…** | The list below |

While recording the menu has **Stop**, Automatic gain, Voice activation
and Low-cut filter. With voice activation the screen says "Waiting for
sound" in quiet passages and the time stops. The same settings, and the
folder, are in [Settings](settings.md) › Recording.

\* In the [simulator](../../README.md); the player's firmware does not have
these yet.

### Pre-record

While Recorder is open and shows "−2 s", it keeps the last two seconds. When
you start, they are the beginning of the file, and the time starts at 0:02. If
the app has been open for less than that, you get what there is. These two
seconds are stored in a slightly rougher form than the rest.

### Listening to the microphone

Off at first, and Recorder asks before it switches it on: headphones close to
the microphone can howl. The sound is quiet on purpose and rises slowly. Start
with a low volume and keep the headphones away from the player. If it howls
anyway, Recorder switches it off after half a second and says "Monitor
howled"; switch the item off and on to try again. The headphones beside MIC show
that it is on. It stops when you leave Recorder, and it does not change the
recording.

![Monitor question](../shots/recorder_monitor_ask_dark_latin.png)

## Files

`/Recordings/REC-20261124-153012.wav` (date and time); `REC-0001.wav` and up
while the clock is not set. FLAC files end in `.flac`, Speex files in
`.spx`. The file's header
is updated every 10 seconds, so a sudden power loss costs at most the
last 10 seconds.

## Recordings

Recorder › Menu › **Recordings…** lists `/Recordings`, newest first, with
the radio's tapes in `Radio`. OK plays one in [Now Playing](now-playing.md).
Menu offers **Play folder**, **Properties** and **Delete…**, which asks
"Delete this file?" first (a deleted song of a tape may be taped again).

![Recordings](../shots/recorder_list_dark_latin.png)

## What has been tested

On the player, recording from the microphone works (levels measured,
WAV files written), and Recordings lists `/Recordings` and deletes after
the question. Listening to the recordings has not yet been checked by a
person (user check 25 in
[USER-CHECKS.md](../USER-CHECKS.md)).

## Not yet

On the player: Speex, pre-record and the monitor (they work in the
simulator). Nowhere yet: a mark that starts a new file, and renaming
recordings. MP3 recording is not planned.
