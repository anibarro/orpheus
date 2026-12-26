# Recorder

Recorder records from the built-in microphone to files in `/Recordings`
on the card. It needs a card. To record the radio, use the
[Radio](radio.md)'s **Record** (its tapes go to `/Recordings/Radio`).

![Recorder ready](../shots/recorder_ready_dark_latin.png)

## The screen

The level meter runs before you start. The top line shows the state
(Ready, Recording, Paused, No sound yet) and the source (MIC); below are the time, the meter with its peak in dB (red when it clips), the
format and how much recording time the card has left. If the card could
not keep up, "N dropped" appears instead; WAV files mark the gaps.

![Recording](../shots/recorder_recording_dark_latin.png)

## Keys

| Key | Does |
|---|---|
| **OK** | Start; while recording, pause and resume |
| **Next** | A mark (a cue point in WAV files) |
| **Up / Down** | Input gain, −12 to +12 dB (only with Auto gain off) |
| **Hold OK** or **Back** | Asks "Stop recording?" |
| **Back** (not recording) | Leave the app |

Recordings are always saved, also when the card fills up ("Card full ·
recording saved"); a note names the file. If the card or the player was too
slow for a moment, sound is missing there: the note then also says how many
gaps the recording has ("Saved · Gaps: 2"). Starting a recording stops the
music; music or a USB function started while it records asks "Stop
recording?" first. See also [keys](keys.md).

## Menu

| Item | Choices |
|---|---|
| **Format** | WAV (16-bit), WAV ADPCM (about a quarter of the size), FLAC (lossless), Speex* (for speech: 6 to 13 MB an hour). In Battery saver a format that needs a higher clock than it allows is recorded as WAV (Speex as WAV ADPCM) |
| **Quality** | Voice (16 kHz), Standard (44.1 kHz) or High (48 kHz); the line under the meters shows the rate. With Speex always 16 kHz, and more or fewer bits for it |
| **Auto gain** | On (the default) keeps the level even; off, Up/Down set it |
| **Voice start** | Off, −50, −40, −30 dB: writes only while the sound is above the level, and 2 s after |
| **Auto split** | Off, 15, 30, 60 min: then a new file starts |
| **Pre-record 2 s*** | Starts the file two seconds before OK, or before the sound Voice start waited for |
| **Monitor*** | You hear the microphone in the headphones |
| **Low-cut filter** | Cuts rumble below about 100 Hz |
| **Recordings…** | The list below |

While recording the menu has **Stop**, Auto gain, Voice start
and Low-cut filter. With Voice start the screen says "No
sound yet" in quiet passages and the time stops. The same settings, and the
folder, are in [Settings](settings.md) › Recording.

\* In the simulator; the player does not have these yet.

**Pre-record**: while "−2 s" shows, Recorder keeps the last two seconds. They
become the beginning of the file, always in the quality of WAV ADPCM.

**Monitor**: headphones close to the microphone can howl, so Recorder asks
first and plays quietly. If it howls, Recorder switches it off ("Monitor howled");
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

On the player: recording from the microphone, listing and deleting.
Nobody has listened to the recordings yet (user check 25 in
[USER-CHECKS.md](../USER-CHECKS.md)).

## Not yet

On the player: Speex, pre-record and the monitor. Nowhere: a mark that starts
a new file, renaming recordings, MP3.
