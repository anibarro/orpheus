# AU-6 (rest): speed, fades, levels (2026-12-25)

Host-tested and built for the player; **nothing here has run on a player**.

## Done

* **Speed 0.5× to 2×, pitch kept** (setting 0x0206, Now Playing's menu and
  Settings › Playback): `orpheus_dsp::stretch`, WSOLA. Its state takes what
  the decoder leaves free at the arena's end, up to 4,096 B, and works from
  2,344 B up; no static RAM of its own. The place, A–B, seek, time left and
  gapless joins follow the track's own time. Speech and key clicks keep their
  own speed.
* **Opus in stereo** leaves 2,352 B and gets a small state (stereo packed,
  04 §5.1): voices of 75 to 250 Hz join as well as with 4 KiB within 1.1 dB,
  equal channels are exact.
* **Refused** (1×, the menu shows 1.0×): MIDI; FLAC in stereo with blocks of
  7,312 to 7,604 frames (common encoders use 4,096 or 4,608); a Vorbis file
  whose set-up needs 60,041 to 62,384 B (q10 needs 55,140). Tests:
  `speed_is_refused_without_room`, `place_in_borrowed_memory`.
* In the firmware Speed is the cargo feature `speed`, **off by default**
  since the merge of 2026-12-25: with read aloud the room for code is below
  its floor until PG-4. The simulator and the browser build have it. The
  fades and the underrun fix are in either way.
* **Fades** at the PCM ring (`orpheus_audio::pcm::Edge`): 10 ms out and in
  around a seek, 10 ms out at a skip, 5 ms around an underrun. Bug found on
  the way: a decoder that came late made the DAC repeat the ring's last lap
  (`regress_underrun_replayed_the_last_lap`).
* **Levels view** wired on the player and in the simulator: peaks per
  channel, hold marks, 16 bands of a 256-point FFT, read from the PCM ring
  when the view draws (at most every 66 ms, only while visible).
* **Decimator and dither**: both were already built, tested and used by the
  firmware's chain; nothing was missing.
* `effects.toml` 0x0206: `gap` closed.

## Measured (host)

The table is in 04 §5.1 "As built (AU-6)". Weak spots: tones below 60 Hz
(44.1 kHz) or 80 Hz (48 kHz stereo) warble; at 2× one click of 40 is lost,
at 0.5× five of 40 are heard twice. The cycle figures are a model's.

A first version moved the chain's stages into a function that
`resident.toml`'s name patterns did not match: 5,916 B of per-sample code
were paged, and every gate passed. Fixed (`c49f2286`); `check-resident` now
finds it (below).

## Sizes before the merges (release image, `0020c0e3`)

| | Budget | Base `671c142a` | Without `speed` | With `speed` |
|---|---|---|---|---|
| Resident | 61,440 B | 61,344 B | 61,420 B | 61,396 B |
| `.bss` | 147,456 B | 146,944 B | 146,952 B | 146,976 B |
| Worst stack depth | | 13,552 B | 13,552 B | 13,552 B |
| Stack margin | ≥ 4,096 B | 4,112 B | 4,112 B | 4,112 B |
| Code pages | 128 | | 127 | 127 |
| Rodata pages | 64 | | 62 | 63 |

**There is hardly any room left**: 44 B of resident space, and the usable
stack moves in steps of 256 B, so about 12 B more of resident data and `.bss`
together would drop the margin to 3,856 B. A merge with another package that
adds RAM needs wp/ram first, or `speed` taken out of the defaults. An
earlier build of this package was short by 264 B; 56 B of the audio task's
future (`plan` kept over a wait, the stretch's lag in `Blk`) were the cause.

## Gate

`cargo xtask gate --no-dev` passed at `2b7ba0b6`: fmt, clippy, `test all`
(2,481 host tests, 48 fuzz targets, settings matrix), brand, site, build,
size, check-resident, stack. **Not run: `dev hil smoke`.** `ui_keys` met
inputs that take 30 s of CPU; the time is in `orpheus_fs` (a simulated card's
directory search), none in this package's code.

## Merged with the rest (2026-12-25)

`integration-2026-12` up to `028e134e` (WavPack and Monkey's Audio, jack
tools, read aloud, playlists, MP4/AAC/ALAC, USB sound card). Wrong without a
conflict, and fixed:

* **The USB sound card would have been silent or full of holes**: the DAC's
  half interrupt clears the 1,536 frames that were played (this package). The
  sound card runs its own ring of 1,024 frames at the same address and DMA
  channel, so every interrupt would have wiped all or part of it, played or not.
  `uac::run` takes the interrupt off and gives it back (`audio::dac_irq`).
  Test: `regress_dac_interrupt_wiped_the_sound_cards_ring` (reads the source;
  the controller needs `UAC-2-device.md` step 4).
* **`--features usb-audio` did not compile** in `028e134e`: `Server::step`
  got a scratch argument with the playlists. It gets the rest of the arena.
* **A faster speed could lose a track**: a decoder that keeps up at 1× but
  not at 2× (Monkey's Audio at High by its estimate, 96 kHz files) was given
  up as "decoder too slow for this player". It now goes on at 1× and the
  menu says 1.0× (`regress_fast_speed_gave_the_track_up`).
* `play-tempo` comes last in `hot.toml`: the clusters before it fill holes
  exactly.

Looked at and right:

* **Speed beside the new decoders**: WavPack needs 5,444 B, Monkey's Audio
  9 to 25 KiB, AAC 33,476 B, ALAC 36,864 B: all leave the stretch its full
  4,096 B. Decoded and stretched on the host: WavPack and Monkey's Audio
  (`speed_with_wavpack_and_monkeys_audio`); AAC and ALAC only by size.
* **Read aloud**: speech over music is mixed after the stretch, at its own
  speed; a pause fades the music and lets the speech in the ring play out.
  Speech alone has its own ring keeping and clears for itself. A skip or a
  seek still drops up to 64 ms of speech that is in the ring, as before.
* **Jack tools**: they start their own output after the music has stopped
  and end in their own silence. After an underrun the signal fades in over
  5 ms.
* **Levels** is at rest while a jack tool, the sound card or speech alone has
  the output, and follows the music under read aloud (tests in `jack.rs`,
  `soundcard.rs`, `read_aloud.rs`).

**`check-resident`** (07 §4.3): a pattern of `resident.toml` that matches
nothing is an error, and the calls over the border of the resident per-block
code are checked. 44 patterns matched nothing: 9 could never match (deleted),
35 are functions the compiler inlines or names otherwise (marked `?` with the
reason). One of these is a real miss: `firmware::bench::*` was meant to be
cold, but the benchmark's futures are `Apart<firmware::bench::…>` and stay in
the code window. Left so: PG-4 may want the room, and `card bench`'s numbers
may change with it. With the bug of 2026-12-24 put back both checks fail and
name the 5,916 B.

SIZES

The device suite: its expected frames come from the simulator, which has
Speed and playlists. On a player without them `nowplaying/np_menu` differs
(the rows and the scroll bar); the Playback list's difference is under its
mask.

## With wp/ram and wp/device

Tried in a scratch copy with wp/ram `139318d1` and wp/device `ac54926e`
(built and the static checks run, never on a player): resident 59,900 B,
`.bss` 139,512 B, stack depth 13,300 B, margin 13,324 B, code 128/128 and
rodata 64/64 pages, room for code 20,917 B.

* `Beside::claim` cuts from the front, so its address follows the decoder's
  size. The stretch's state has to lie at the same bytes for every file (it
  outlives a gapless join): cut it off the arena's end first
  (`tempo::state`), then call `beside_decoder` on the rest.
* The DSP's piece buffer is `Spare::piece16` there; `tempo::run` takes it.
* `63fcc99a` (sound change): `begin_block` first stores
  `CODEC_FLOOR` from `tempo_floor`, then calls `sound_change`. A change of
  Speed counts as a sound change (`SOUND_GEN`), so without that fix it has
  the same dropout; with an underrun left over, `Edge` fades to silence.

## Open

* The small state at 2× on stereo music is estimated at 18.1 % of 48 MHz,
  above the 15 % of 04 §5.1.
* wp/ram (RAM-1): `audio/tempo.rs` `state(free)` is the only place that takes
  the memory; `Beside::claim(n)` goes in there. It asks for 4,096 B, takes
  2,344 B or more, aligned to 4, and treats an empty slice as a refusal. The
  state must stay at the same end address from one track to the next, or
  `keeps` has to say no.
* Decoding at 2× needs twice the decoder's speed: the governor's floor goes
  up one level (`tempo_floor`), chosen by estimate.

## User checks wanted

* Play a song and a spoken file; Now Playing › Menu › Speed, try 0.5×, 1.5×
  and 2.0×. Is the pitch the same, is speech clear, are there clicks? Go back
  to 1.0×: any jump?
* Seek and skip during loud music: no click?
* Now Playing, Down to Levels: do the bars follow the music?

## Lead's device checks

* `status` during MP3, FLAC and Vorbis at 2×: underruns 0, clock level, CPU.
* MP3 at 1× against the image before: underruns and `loads=` not worse (the
  DMA interrupt now clears 1,536 frames a half; `Edge::tail` runs once a
  block).
* The suite, `settings_playback` and the gapless journeys above all.
