# AU-6 (rest): speed, fades, levels (2026-12-25)

Host-tested and built for the player; **nothing here has run on a player**.

## Done

* **Speed 0.5× to 2×, pitch kept** (setting 0x0206, Now Playing's menu and
  Settings › Playback): `orpheus_dsp::stretch`, WSOLA, 4,096 B of state at
  the end of the decoder arena's spare part, no static RAM of its own. The
  place, A–B, seek, time left and gapless joins follow the track's own time.
  Refused, playing at 1× with the menu showing 1.0×: **Opus stereo** (its
  60,008 B leave the stretch 1,720 B too little) and **MIDI** (the synth
  takes the whole pool). Speech and key clicks keep their own speed.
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
were paged, and every gate passed. Fixed (`c49f2286`). **`check-resident`
does not notice when a renamed function drops out of a pattern.**

## Open

* 1.0× for Opus stereo: a mono stretch would fit; not built.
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
