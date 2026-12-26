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
not keep up, "N dropped" appears instead; WAV files mark the gaps.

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
| **Pre-record 2 s*** | Starts the file two seconds before OK, or before the sound voice activation waited for |
| **Monitor in headphones*** | You hear the microphone in the headphones |
| **Low-cut filter** | Cuts rumble below about 100 Hz |
| **Recordings…** | The list below |

While recording the menu has **Stop**, Automatic gain, Voice activation
and Low-cut filter. With voice activation the screen says "Waiting for
sound" in quiet passages and the time stops. The same settings, and the
folder, are in [Settings](settings.md) › Recording.

\* In the simulator; the player does not have these yet.

**Pre-record**: while "−2 s" shows, Recorder keeps the last two seconds. They
become the beginning of the file, in the quality of WAV ADPCM whatever the
format. If the app was open for less, you get what there is.

**Monitor**: headphones close to the microphone can howl, so Recorder asks
first and plays quietly. Start with a low volume and keep the headphones away
from the player. If it howls, Recorder switches it off ("Monitor howled");
switch it off and on to try again. The recording is not changed.

![Monitor question](../shots/recorder_monitor_ask_dark_latin.png)

## Files

`/Recordings/REC-20261124-153012.wav` (date and time); `REC-0001.wav` and up
while the clock is not set. FLAC files end in `.flac`, Speex files in
`.spx`. Before a file
reaches 2 GB (6 hours of WAV at High) the recording goes on in a new one,
without a gap. The file's header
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

On the player: Speex, pre-record and the monitor. Nowhere: a mark that starts
a new file, renaming recordings, MP3.
