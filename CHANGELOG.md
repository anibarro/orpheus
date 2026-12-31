# Changelog

All notable changes to Orpheus are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions will
follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html) from the
first release. The detailed, dated log is [docs/STATUS.md](docs/STATUS.md).

## [Unreleased]

Nothing has been released yet. State on 2026-12-26: Orpheus runs from flash
on the reference player in the full layout (the original firmware replaced)
and is used there every day. "Not yet checked" below means: in the player's
firmware, but not yet tried there by a person; "simulator only" means: built
and tested on the computer, switched off in the player's firmware; the open
checks are in [docs/USER-CHECKS.md](docs/USER-CHECKS.md).

### Added

- **Diagnostics checks** (not yet checked on the player): keys, display, left
  and right sound, the motion sensor and the card's speed, in Settings ›
  System › Diagnostics.
- **Pictures over music** (not yet checked on the player): while music plays,
  the viewer and its slideshow show the pictures you have looked at before.
- **Steps: a Month tab** with the last thirty days (not yet checked on the
  player). Days before this version are there as far as the old seven reach.
- **Alarms play the music or the radio** (not yet checked on the player):
  Menu › Sound on the Alarm tab; a volume of their own that is heard when the
  player's is 0, and one that rises over 30 seconds. The timer has it too.
- **Lyrics** on the player (not yet checked there): Now Playing's Lyrics view
  reads an `.lrc` file beside the song or the words in its tags (ID3, FLAC,
  APE, MP4), of any length; words without times move with the song.
- **Home's order**: Settings › Display › Home screen › Menu › Move up, Move
  down. **USB Drive** lists the last three images. **Stopwatch** goes on over
  a restart. **Up next** › Menu › Properties shows a track's file. (Not yet
  checked on the player.)
- **Names typed on the player** (Files, not yet checked on the player):
  Rename… for files, folders, recordings and playlists, New folder… and a name
  for a new playlist, with the on-screen keyboard.
  A song that plays goes on playing, and the queue and bookmarks keep it.
- **Remote** (UI-6b, a row in the Bluetooth app, simulator only): presentation
  remote with a timer or countdown and a slide counter, keys for PowerPoint,
  Keynote, Google Slides, Impress, browsers and media players, or your own;
  over the USB cable, as the Bluetooth module takes no keys yet.
- **IR remote** (JACK-2, in the Jack tools, simulator only): infrared codes for an LED adapter
  in the headphone jack in twelve protocols, built-in remotes, remotes from
  the card (own text format, Pronto hex, LIRC, CSV), favourites, macros and a
  search for an unknown device's power code.
- **Boot and memory**: Rust boot stage 2 that starts the first valid
  slot and, when a slot fails three starts in a row, the next one — after
  an update also the old, superseded image (installed and tested on the
  player with a firmware made to crash) — with USB recovery only when
  nothing is left; demand paging of code and constants from SPI flash
  (1 KiB lines, 8 KiB pages) with a profile-guided page packer and a
  static proof of the resident set; rarely used code runs from the
  constants' window in SRAM3, with a trampoline for the few loads whose
  constant shares the instruction's cache line (PG-2), which made room for
  speech and Books; the UI font and merged strings paged (PG-1); watchdog
  fed only while both executors and the UI make progress; fault records
  and a crash screen; a static worst-case stack analysis
  (`cargo xtask stack`).
- **Drivers**: display (DMA), keys, microSD, audio DAC with hardware
  volume, audio input (ADC), FM tuner, accelerometer, USB device, NOR
  flash, RTC, charger at the original firmware's values, clock levels from
  24 to 288 MHz (1.0 V core supply up to 144 MHz, 1.3 V at 288 MHz),
  backlight at the original firmware's levels, Bluetooth module UART.
- **Music**: playback of MP3, FLAC, WAV, Ogg Vorbis, Opus and Speex;
  gapless joins; queue with Play next, Add to queue, remove and move;
  resume after power-off or a restart (the track reopens paused);
  bookmarks; shuffle, repeat, A–B repeat, sleep timer; music library
  (artists, albums, songs, genres, recently added) built in the
  background; album art from tags or folder covers.
- **Playlists** (tried on the player with the project's tools, not yet
  checked by a person): Music › Playlists with Favourites, the queue and the
  `.m3u`, `.m3u8` and `.pls` files on the card; Add to Favourites, Add to
  playlist…, Remove from list; Play next and Add to queue on albums,
  artists, genres, folders and playlists; `.cue` sheets as a list of tracks;
  Go to folder and Delete file… in Now Playing. The player's lists are
  ordinary files in `/Playlists` on the card.
- **AAC-LC and Apple Lossless** (`.m4a`, `.mp4`, `.aac`), with seeking, tags
  and covers. On the player they decode exactly as in the tests; not yet
  checked by ear. The first start with this firmware builds the music
  library again, to read their tags; "Recently added" then goes by the
  files' dates.
- **WavPack and Monkey's Audio** (`.wv`, `.ape`): the same state. Monkey's
  Audio "Extra High" and "Insane" are too much for the player and are
  refused with a message.
- **High sample rates and fast playback**: 96 kHz WAV and FLAC files and 192
  kHz WAV files play on the player without dropouts. Loud 96 kHz/24-bit FLAC
  files, which never played before, should too (not yet tried there). A file
  or a speed that is too much for the player is noticed in the first
  moments: it says "Sample rate too high" and skips the file, or "Too fast,
  now 1.5×" and goes on at the nearest speed that works.
- **Room for more apps**: the apps' code is loaded in turns into one part of
  the memory. That made room for playlists, the new formats, speed, reading
  aloud and the rest of Pictures.
- **MIDI and the synthesiser**: `.mid`, `.midi`, `.kar` and `.rmi` files
  play from Music and Files through Orpheus's own synthesiser (band-limited
  oscillators, FM, drum models, filters, chorus, delay, reverb) and its own
  General MIDI sound set; a load governor raises the clock up to 288 MHz
  before it sheds effects and voices. Played by hand on the player: "all
  worked well".
- **Sound**: equaliser with presets and two 5-band custom curves, balance,
  bass, crossfeed, channel mode, ReplayGain, volume limit, key click, fade
  on pause.
- **Files**: sorted browsing (name, date, size) through an on-card
  directory index, letter jump, hidden files, text viewer.
- **Pictures**: JPEG, PNG, BMP, GIF and QOI viewer with fit/fill, rotation
  and slideshow. New, not yet tried on the player: a grid of thumbnails,
  full size with panning, a remembered rotation, a picture as wallpaper,
  Delete, shuffle and repeat in the slideshow.
- **Radio**: FM with presets, scanning, regions and RDS, the clock set
  from RDS if wanted; the audio takes the analogue path. Works on the
  player; stereo and RDS not yet checked by a person.
- **Recorder** (not yet checked on the player by a person; the microphone
  records there): microphone or radio to WAV, IMA ADPCM or FLAC, automatic
  gain, voice activation, auto split, low cut, marks; Recordings list with
  play and delete.
- **Steps, Stopwatch, Timer, Alarm** (not yet checked on the player): a
  step counter with a goal and a week's history; stopwatch with laps,
  timer with presets, alarms with an alert screen, beep and backlight
  flash (an alarm does not yet wake the player from off).
- **Games**: Blocks, 4096, Solitaire (Klondike), Salvo (an artillery duel
  against the computer or passing the player, with generated terrain,
  wind and drag) and Bricks (a brick breaker); settings, scores and saved
  games. Played by hand on the player: "all worked well".
- **Books**: a library of TXT, Markdown, FB2 and EPUB books with contents,
  bookmarks, Go to and reading settings (fonts, sizes, spacing, themes); on
  the player and on by default since 2026-11-27. Read aloud: the player
  reads an English book, the sentence marked and the pages following (not
  yet tried on the player).
- **Accessibility and speech**: a screen reader for every screen with
  Orpheus's own English formant speech voice (speech rate 0.25×–10×,
  voice, pitch, verbosity, sound cues, music lowered or paused while
  speaking); hold Back + Menu 2 s to switch it on or off, Back + OK for
  "where am I"; text size Large and Extra large, two high-contrast themes,
  hold delay and key repeat settings. In the player's firmware; a
  listening check on the player is open.
- **Bluetooth**: switch the transmitter module on and off, pair, connect,
  reconnect automatically, forget devices, send audio.
- **System**: Home (which apps it shows is a setting), Settings (sound,
  playback, display, power, date and time, Bluetooth, radio, recording,
  USB, language, storage, system, accessibility), quick settings, lock
  screen, power menu, list roll-around in every list, Brightness on the
  original firmware's 11 levels, screen saver, rotation by 180°, keys when
  locked, time zone and clock correction, Power mode (Automatic: the
  cheapest clock that keeps up, up to 288 MHz by itself; Battery saver:
  the lowest clock the peripherals allow; High performance: 288 MHz),
  power-off (auto-off and low-battery switch-off are built and await
  checks unplugged).
- **Firmware updates**: `.ofw` update files written into the slot that is
  not running, checked, and switched to only when complete, safe against a
  power cut at any step; `cargo xtask dev update` (about 40 s on the
  player); Settings › System › Update firmware from the card (not yet
  checked on the player).
- **USB**: card reader for a computer; developer channel in every USB
  personality (logs, screenshots, key injection, test commands); a USB
  keyboard personality (boot keyboard; US, UK, German and French layouts;
  typing works on the player); USB recovers by itself when the computer
  stops being answered (USB-W1).
- **USB Drive**: an `.iso` or `.img` from the card's `Images` folder
  presented to a computer as a read-only CD-ROM or disk; on the player a
  computer read test images byte for byte. Starting a real PC from one is
  not yet checked by a person.
- **Authenticator** (not yet checked on the player): time- and
  counter-based one-time codes behind a PIN, with a countdown, typed into
  the computer over the USB keyboard; accounts imported from
  `/.orpheus/otp-import.txt` on the card or sent from the developer
  channel. The PIN only stops casual use (the vault can be copied with a
  USB cable): [SECURITY.md](SECURITY.md).
- **Sequencer** (simulator and browser, hidden from Home there; built for
  the player but switched off, not yet run on one): a
  drum machine with 8 drum and 2 synth tracks, patterns, per-step
  parameter locks, songs, live recording and export to WAV and MIDI.
- **USB sound card** (simulator only): the player as a computer's headphone
  output and microphone, without a driver; a red microphone on every screen
  while a computer records it. A test on the player showed that its USB port
  can do it.
- **Sound effects in the games** (simulator only), with their own volume, and
  the music lowered if you like.
- **Jack tools** (simulator only; nothing of them has run on a player): a
  signal generator (twelve waveforms, sweeps, multi-tones, bursts, two
  independent channels, presets) and Peripherals, which controls devices
  through adapters in the headphone jack from profiles on the card (pulses,
  tones, servo, serial, timed sequences); adapter designs that nobody has
  built or checked yet
- **Tools**: `cargo xtask` for building, size, stack and residency
  budgets, tests, 1,826 golden images, codec conformance, fuzz targets
  with committed corpora, adversarial-input suites, coverage, sanitizers,
  metrics, a setting-to-effect coverage matrix for every setting, device
  commands, an on-device suite (26 journeys), a PC sampler and fault
  profiler, battery-drain reports; desktop simulator; long soaks on the
  player (`xtask dev soak`) with oracles, time series and minimised
  findings.
- **Project**: MIT OR Apache-2.0 licence (decision D-1); brand palette and
  assets (`cargo xtask brand`); user and developer documentation; website
  (`cargo xtask site`); contribution guide, code of conduct, security
  policy, issue templates and CI workflows.
- **Orpheus in the browser**: the Try it page runs the real screens of
  every app, the file system, library, decoders and sound settings
  compiled to WebAssembly (`cargo xtask wasm`), with a synthesised demo
  card, your own files kept in the browser, saved settings and resume
  point, and a developer panel with a key recorder in the fuzz-corpus
  format.
- **Browser installer** (tried as a whole against a simulated player only;
  its steps one by one on a real one): back up, first install, update,
  restore and repair over WebUSB, with the same code as the command-line
  tools. It offers the files of one named release, checked by checksum.
- **Settings › Storage** (not yet checked on the player): Clear caches
  (thumbnails, art, folder indexes), Check card (reads everything, changes
  nothing) and Format card (FAT32 or exFAT in the card's own partition,
  after a question); **System › Diagnostics**, a read-only page.

### Changed

- Settings › System › Performance is gone: Power mode alone decides the
  clock, and Automatic reaches 288 MHz by itself when the work needs it
  (decision D-4 as revised).
- Restart (power menu) and a reboot save the place first, so the track
  reopens paused where it was.
- Playback speed (0.5× to 2×, the pitch kept) is in Now Playing's menu again
  (measured on the player, not yet checked by ear). MIDI and stereo Opus
  files play at 1.0×.
- A skip or a seek fades out and in (10 ms), and a decoder that comes late
  leaves a short silence instead of the last 64 ms again (not yet checked on
  the player).
- Brightness uses the original firmware's levels 1–11 (default 6); a
  brightness chosen before is not carried over.
- Bluetooth volume: the player always plays at its own volume and sends
  full scale to the headphones (the module cannot tell whether a sink
  scales the volume).
- The settings store holds 192 keys (was 128), in the same flash format.
- Books and the speech voice are in the default firmware.
- Settings › Recording › Source no longer offers Line-in (the player has
  no line input); Settings › Bluetooth › Output is hidden (the headphone
  jack and Bluetooth always carry the same sound).

### Fixed

- **Reset to defaults did not last**: only the first eight settings were
  stored, the others were back at the next start. (Not yet checked on the
  player.)
- **Ogg Vorbis, Opus and Speex songs had no length**: Now Playing showed
  `-0:00` and an empty bar. Automatic bookmarks work in long ones too. (Not
  yet checked on the player.)
- **Connected to a computer nothing happened**: the player asks what to do, or
  does what Settings › USB › When connected says. Unplugged while the computer
  had the card, it takes the card back (by Bertrand Fan; not yet checked on
  this player).
- **A skip showed the empty cover** between two covers, in Big art twice: the
  last cover stays until the next one is there (by Bertrand Fan).
- **Now Playing showed the file name** and no artist on the player: it shows
  the artist and title from the music library (by Bertrand Fan). The cover is
  not loaded again when they arrive, nor in Big art for each song of an album.
- **The cover on Now Playing came late and the music skipped** while it was
  loaded (up to half a minute in Big art): it is read in short pieces between
  the music now. Found and first fixed by Bertrand Fan.
- **The player no longer restarts by itself during long card work** (a picture
  of several MB, clearing the caches, "Rebuild", a slow card): the screen and
  USB get their turn after every step. (Not yet checked on the player; the
  radio tape's part follows.)
- **A setting's name shrank to a letter** beside a long value in the focused
  row (Radio › Region); the value is cut now, and moves.
- **An alarm or the timer made no sound** while the Recorder or a radio tape
  ran; only the screen showed it.
- **The queue plays only the songs that were put into it**: when a queued song
  was deleted and a new file (a tape, a recording) took its place on the card,
  the queue played that file. The song is passed over now, and the player says
  "Song not found".
- **The player restarted by itself** when a track was started while a freshly
  opened book was still being laid out, and with some Opus speech files.
- **A change of the equaliser or the bass stopped the sound** for up to half a
  second, or ended the track.
- **Format card failed** on a slow card and left the card unusable until a
  restart; an unreadable card could not be formatted at all.
- **A time being set was lost** when the quick settings, an alarm or the USB
  question came up over it: the alarm kept its old time.
- **Delete could remove another recording** than the one its question named.
- **The Authenticator's accounts could be lost** when the power went during an
  import, a new PIN, "Next code" or a delete. A new PIN now asks for the
  present one.
- **Power cuts while the card is written** could leave two files sharing a
  piece of the card, or make a file vanish. Writes are ordered now so that
  neither happens, tested with a cut at every write.
- A tape or a recording was ended without a question when music or USB needed
  the player; it asks "Stop recording?" first.
- With Now Playing open the processor ran at its highest speed for nothing;
  long titles stop scrolling after three rounds. How much battery
  that saves is not measured.
- Faint texts: every text has a contrast of at least 4.5:1 in every theme
  (still to come: the Sequencer). About 150 texts that were cut off are whole.

- **Saves are whole or not made**: the queue, bookmarks and the place to
  resume, the step history, the Jack generator's presets, games and scores,
  Sequencer projects. They were cut to nothing before they were written, so
  that a power cut or a full card at that moment lost them. When bookmarks or
  a game cannot be saved, the player says so.
- Books: a card that failed to give or take data for a moment could cut a book
  short for good, or leave a hole in it; such a book is now prepared again.
  The place in a book is saved whole or not at all, and turning the page
  works after a page was open for a long time. Each book is prepared once more
  when it is next opened; its place is kept.
- **Files are not lost when the power goes during a rename**: the old name
  went before the new one was written. A song re-recorded from a tape over
  the one before and the IR remote's favourites could vanish that way.
- Bluetooth: music no longer goes silent as soon as it starts (the command
  sent to the module at every start silenced it), and headphones that
  reconnect while Bluetooth starts are shown as connected.
- The screen reader's speech was choppy on the player (its code paged in
  faster than it played); it is continuous alone, and over music the words
  are (TTS-3b). FLAC clicked many times a second: the clock governor took
  the audio task's decoding for idle time and left the processor at its
  lowest speed; FLAC now plays without underruns, and sources above
  48 kHz get the speed they need from their first block (AQ-0).
- Authenticator › Time check showed local time labelled UTC; it shows
  UTC.
- Music › Shuffle all restarted the player on a large library (the
  watchdog); USB could go deaf until a restart (USB-W1); a test request
  left in memory could make later starts return to USB recovery after
  five minutes; playback spent most of the processor on reloading its own
  code from flash while the interface was busy (e.g. browsing Pictures),
  and the step counter's sensor bus ran at a third of its intended speed.
- Long card operations (cover search, game saves, index lookups) no longer
  starve the interface or cause dropouts; browsing a large folder while an
  MP3 plays has no dropouts.
- The analogue output was nearly muted (amplifier gain never set); the
  microphone recorded silence; the radio's state was overwritten by the
  step counter.
- Recorder › Recordings listed the card's root, and showed a deleted
  recording until reopened.
- A rare flash read error at start-up (the settings store not mounted
  once): thread-mode flash reads now cannot race the pager.
- Idle Home reloaded code all the time (slow keys) because two settings
  lookups shared a cache line; MIDI playback first tripped the watchdog,
  then stopped every song, then underran: now the three test songs play
  to the end without underruns.
- Updates installed from a PG-2 image were too slow and reset by the
  watchdog (the SHA-256 loop ran from the constants' window).
- A damaged Bricks save with a valid checksum could stop the simulator or
  load a broken game on the player; two settings overflowed at the ends of
  their ranges (found by the adversarial suites).

### Known issues

- The first FLAC gapless join after a queue starts can tick (3–4
  underruns); MP3 joins are clean.
- Making album art for a new track can cause a short dropout.
- Pictures cannot be viewed while a track is loaded (shared memory).
- An EPUB is prepared only while no music plays: it waits until the music
  is paused or stopped. Other books are prepared beside music, which can still cause a
  short dropout on a slow memory card.
- On a slow memory card a recording can lose moments of sound; the note at
  the end counts them ("Saved · Gaps: 2 · try ADPCM"). The format WAV ADPCM
  bridges pauses of the card of 1.2 seconds, WAV in stereo 0.3.
- Recording as FLAC could restart the player. The fix is in the code, not yet
  on the player.
- An alarm or the timer is silent when the player's volume is 0.
- A short gap (about a tenth of a second) when a track runs into an `.m4a`
  file.
- A faint regular ticking in wired headphones (AU-0b), also heard with the
  Rockbox port, not with the original firmware.
- The clock has stopped after some restarts (set it again).
- Menus are English only on the player; Russian and Japanese run in the
  simulator. CJK file names need the font pack (in progress).
- The lyrics of `.kar` files show in the simulator only.
- Hybrid-mode Opus still causes more flash reads than other codecs.

[Unreleased]: https://github.com/timschmidt/orpheus/commits/main
