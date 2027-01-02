# Changelog

All notable changes to Orpheus are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions
follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html). The
detailed, dated log is [docs/STATUS.md](docs/STATUS.md).

## [Unreleased]

### Changed

- USB uses the Embassy releases of 2026-12-07. Behind a slow (full speed) USB
  hub the player now describes itself as the standard asks.
- Long texts in an enlarged font move in steps of whole font pixels: even while
  they scroll. Thanks to [@earv1](https://github.com/earv1) (#4).

### Added

- For developers: `cargo xtask size --per-app` and `--json`. Thanks to
  [@earv1](https://github.com/earv1) (#5).

### Fixed

- Card reader: copying much to the player could fail, and the computer lost the
  card. The clock now stays steady while the card is with the computer, and
  after a USB error the computer can go on at once.

## [0.1.1] - 2027-01-01

One fault of 0.1.0 is cured: the player could restart while it prepared a long
book that was opened for the first time.

Nothing else in the player's firmware has changed, so the remarks, the risks
and the known issues of 0.1.0 below hold for this version too.

### Fixed

- **Books**: the first time a long book is opened, the player needs up to a
  minute or more to work out its pages. If the screen went dark in that time
  because no key was pressed, or if you held Back to go to Home, the player
  stopped answering and restarted after a few seconds. Now it goes on preparing
  the book, and Home works meanwhile.
- **Install page**: it keeps every backup of the original firmware that it
  makes, each on its own, and lists them. Before, the backup of another player
  or a wrong file could take the place of the one the browser kept. It says why
  a file is no backup. The file that you download is still the one that counts.
- **Install page**: a first install that broke off can go on with the files of
  a newer release. The right backup would have been refused.

### Known issues

- **Books**: the page that you turned to last is not remembered when you leave
  a book for Home by holding Back. If the player is reset after that, or its
  battery runs empty, up to 16 pages are lost. A short press of Back keeps the
  place. 0.1.0 does the same.
- When a song starts, or is paused or stopped, the keys and the screen can
  stand still for about a second while the player waits for the card. 0.1.0
  does the same.

## [0.1.0] - 2027-01-01

Orpheus is a new, free firmware for the Yoton YM03 music player. This is a
first pre-release, for people who like to try things. It plays music every day
on our own player, but not every part was tried there. Read the known issues.

### Before you install

- **It replaces the maker's firmware.** Your music stays on the card. The way
  back is the backup that you make before the first install: the
  [Install page](https://timschmidt.github.io/orpheus/install.html) writes it
  back. Without that backup there is no way back. Keep the file, and never
  post it: it holds your player's own data.
- **A first install can go wrong.** In the worst case the player stays dark
  until its case is opened and it is repaired inside. An update does not carry
  this risk: the version before stays on the player and starts again if the
  new one does not.
- **There is no warranty of any kind.** You use it at your own risk.
- **Tested players: two.** On the project's own player this version was
  installed as an update: from the Install page, from our tools and from a file on
  the card. Our boot record
  started it after 30 of 30 restarts and both times from switched off. On a
  second player the backup worked, and the steps of a first install and of the
  way back were tried one by one and undone. **Nobody has yet done a whole first
  install or a whole way back with the Install page on a real player.**

What the remarks below mean: *not yet tried* is something that nobody, and no
test, has used on a player. *Tested, not judged* is something that our test
tools ran on the player with the right result, but that nobody has listened to
or used by hand. An app without a remark was used on the player by a person;
that does not mean every function in it. All of this was seen on development
versions. The program of this release was then tried on 2026-12-31: updates,
31 tests of screens and functions, music beside other work.

### What it can do

#### Music

- Plays MP3, FLAC, WAV, Ogg Vorbis, Opus and Speex, and MIDI files with
  its own synthesiser.
- Plays AAC and Apple Lossless (`.m4a`, `.mp4`, `.aac`), WavPack and Monkey's
  Audio (tested, not judged). Monkey's Audio "Extra High" and "Insane" are
  refused with a message.
- WAV files up to 192 kHz and most FLAC files up to 96 kHz (tested, not
  judged; which do not play is under the known issues). Other formats at 96
  kHz are not yet tried.
- Songs that belong together follow each other without a gap: measured between
  Apple Lossless songs, from FLAC, MP3 and `.m4a` into `.m4a`, and between
  songs of the same format for FLAC, MP3, AAC, Ogg Vorbis and Opus.
- A music library by artist, album, song and genre, made by the player itself.
  Folders work without it.
- A queue that you can change, shuffle, repeat, A–B repeat, bookmarks, a sleep
  timer. After switching off, the song goes on where it stopped.
- Playlists (`.m3u`, `.m3u8`, `.pls`) and `.cue` sheets, made on the player or
  on a computer (tested, not judged; a list from a computer not yet tried).
- Speed from 0.5× to 2× with the pitch kept (tested, not judged).
- Equaliser, bass, balance, crossfeed for headphones, equal loudness by the
  files' own tags (ReplayGain), a volume limit.
- Covers from the files or their folder. Lyrics from an `.lrc` file or from
  the song's tags (not yet tried).

#### More than music

**Bluetooth**: sends the sound to headphones and speakers. A contributor plays
music on AirPods Pro 2 and a speaker with it. The headphones' own keys are not
yet checked.

**Radio**: FM with presets, scanning, stereo, and the station's name and text
where it sends them. The earphones' cable is the antenna. *Radio tapes* record
the radio and keep each song as a file of its own (tested, not judged).

**Recorder**: the microphone, as WAV, WAV ADPCM (a quarter of the size) or
FLAC (the radio is recorded in the Radio app). Automatic gain, start by voice, marks and a new file every few
minutes are there too (not yet judged one by one).

**Pictures**: JPEG, PNG, BMP, GIF (the first frame) and QOI, as thumbnails,
whole, or at full size; rotation, slideshow, delete. A picture as wallpaper,
and pictures while music plays, are not yet tried.

**Books**: TXT, Markdown, FB2 and EPUB, with contents, bookmarks, fonts and
sizes. The player can read an English book aloud (tested, not judged).

**Games**: Blocks, 4096, Solitaire, Salvo and Bricks.

**Files**: browse, sort, play, read text files, delete. Rename and new folders
are not yet tried.

**Steps, stopwatch, timer, alarm** (tested, not judged): nobody has compared
the steps with steps that they counted, or checked by hand that an alarm rings
on time. The month of steps, an alarm that plays music or the radio, and its
own volume are not yet tried.

#### With a computer

- The player as a card reader. We measured 14 MB/s reading and 7.6 MB/s
  writing with a newer card, about 8.6 and 3 with an old one.
- *USB Drive*: a disk image from the card, shown to a computer as a CD or a
  disk. A computer read it right; nobody has started one from it yet.
- *Authenticator*: one-time codes for signing in, behind a PIN, typed into the
  computer over the cable. Not yet used with a real site. The PIN does not
  protect against somebody who has your player and a cable:
  [security](https://github.com/timschmidt/orpheus/blob/main/SECURITY.md).

#### Everything else

**Accessibility**: a screen reader with a voice of its own reads every screen
(tested, not judged since its voice was repaired). Hold Back and Menu for two
seconds to switch it on. Larger text, high contrast, slower keys. The voice is
English, and so are the menus.

**Install and update**: the website installs, updates, backs up and restores,
in a browser. An update from a file on the card works too (tested, not
judged). Either takes about 35 seconds. If a new
version does not start, the player starts the one before by itself.

**Try it first**: the website runs the same screens in the browser, without a
player: [Try it](https://timschmidt.github.io/orpheus/try.html).

The presentation remote, the USB sound card, the sequencer, the infrared
remote, the signal generator and sounds in the games are built, but switched
off in this firmware: none of them is ready for the player yet.

### Known issues

**It can still stop.** In a test of 71 minutes an earlier version did not
restart. Longer tests were not made. When something hangs, the player restarts
by itself after some seconds.

#### Music

- Ogg Vorbis, Opus and Speex: the tags are not read. The library lists these
  songs by file name under "Unknown artist", in an album named after their
  folder. A cover inside the file is not shown; a `cover.jpg` or `folder.jpg`
  beside it is.
- Some MP3 files (without a length tag) and `.aac` files show no total time.
  Ogg Vorbis and Opus show it now, Speex should (not yet tried).
- FLAC files in stereo with blocks of 8,192 samples do not play: they need more
  memory than the player gives. The program `ffmpeg` writes such files at 88.2
  and 96 kHz. The program `flac` makes a file that fits, without loss:
  `flac -o new.flac old.flac`. The player shows no message for such a file, it
  goes on to the next song.
- Browsing a large folder beside a 24-bit Apple Lossless song leaves little in
  reserve. Nothing was lost in 6 minutes of testing, but a very short gap is
  possible.
- Battery saver: a short gap can be heard where one song runs into the next.
- Making a cover for a song that is new to the player can cause a short
  dropout.
- Deleting a file while music plays can take more than a minute, and the sound
  can stop several times, for up to a second each (measured with an old, slow
  card). Until then the file can still be played. Stop the music before you
  delete.
- On a card that is slow to write, the step counter can interrupt the music once
  after a start, for about a second (calculated, not measured).
- Speex: when you hold Next or Previous, the position follows slowly and can
  still move for some seconds after you let go.
- Once in a long test the sound stopped for a moment (0.065 seconds) just after
  a song began. We do not know why.
- Opus files with speech can drop out for a moment when the equaliser is on.
- A faint regular ticking in wired headphones, heard in November, was found and
  fixed by measurement. Nobody has listened since.
- The library is only read while no song is loaded. Stop the music after you
  add many files.

#### Radio and recording

- On an old, slow memory card recordings and tapes lose moments of sound. The
  note at the end counts them ("Saved · Gaps: 2 · try ADPCM"). Measured with a
  2 GB card that stops for up to 1.1 seconds. Recordings in stereo WAV: 0.8 to
  2.5 seconds missing in 10 seconds, 0.9 to 3.8 in 100. In WAV ADPCM: at most
  one gap of 0.4 seconds, in five tests.
- Radio tapes on that card: 22 to 36 seconds missing in 5 minutes, 51 seconds
  in 20 minutes. Most of it is lost in the first two minutes, and more again
  later at the same places of the tape. Another format does not help there;
  another card may.
- On such a card the songs of a tape are saved only after you stop it. If the
  tape ran longer than the time under Buffer, only its last songs are kept.
- While a tape saves its songs without a cable in the headphone jack, the
  screen says "Plug in earphones" instead of "saving songs". "Stop saving"
  leaves an empty folder behind.
- An older version restarted once during a tape of more than 20 minutes. That
  is changed, and a tape of 20 minutes ran through.
- A power cut costs about the last 10 seconds of a recording.

#### Books and pictures

- An EPUB is prepared only while no music plays; a pause is enough. The player
  says so.
- While a song is loaded, Pictures shows only pictures that it has shown
  before.
- A very large picture can take half a minute.
- A deleted book stays in the list until you choose "Search again".

#### Files and card

- A folder that is new to the player is not sorted while a song is loaded.
- "Play folder" in the menu plays the folder that is open, not the one under
  the cursor. If the open one has no songs of its own, nothing plays and the
  queue is empty. Open the folder first.
- Right after much was written to an old, slow card, a song can take up to 3
  seconds to start, and the screen stands still for up to 2 of them.
- Deleting a long file frees its space over some seconds, beside music over a
  minute or more. Switched off before that, the space stays taken until a computer checks the card.
- A memory card that stops answering while you switch off can cost the last
  place or setting, or restart the player (read in the code, never seen).

#### Power and clock

- We have not measured how long the battery lasts. Switching off by itself,
  after a time or with an empty battery, is not yet checked without the cable.
- The clock has stopped after some restarts. Set it again in Settings › Date
  and time.
- When you switch it off, the player waits one second for the memory card. On a
  very slow card the last place in a song or book and the last steps can be
  lost (from reading the code, not yet seen).
- An alarm does not wake a player that is switched off, and is heard only in
  the headphones.

#### Settings and language

- "Factory reset" kept only a part of its changes in an older version. The
  repair is tested on a computer only.
- The menus are in English. File names and tags in Chinese, Japanese and Korean
  need a font that is not there yet.

### Thanks

- **Bertrand Fan**: Bluetooth that was silent, covers and names on Now Playing,
  the question when a computer is at the cable, and a first install on a second
  player with our command-line tools.
- **anibarro**: the backup and the first install in the browser.
- **earv1**: fixes for FLAC, for the screen's start and for the restart into
  recovery mode.

## Before 0.1.0: how it was made

The list that was kept until the first release, for developers. No released
version had these states, so "changed" and "fixed" mean the development
versions of November and December 2026. Its remarks on what was checked are of
their time; the ones above count.

State on 2026-12-26: Orpheus runs from flash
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
  player); Settings › System › Update firmware from the card
  (about 35 s).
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
- Some FLAC songs at 48 kHz lost up to 4 thousandths of a second of sound now
  and then: the card was read just before a decoded block was written out
  (FLAC-BLK; not yet tried on the player).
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

[Unreleased]: https://github.com/timschmidt/orpheus/compare/v0.1.1...main
[0.1.1]: https://github.com/timschmidt/orpheus/releases/tag/v0.1.1
[0.1.0]: https://github.com/timschmidt/orpheus/releases/tag/v0.1.0
