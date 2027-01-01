<p align="center"><img src="docs/logo/orpheus-lyre.svg" alt="Orpheus logo: a lyre" width="120"></p>

# Orpheus

**Website:** <https://timschmidt.github.io/orpheus/>

A new firmware for the **Yoton YM03** MP3 player, written from scratch in
Rust on [Embassy](https://embassy.dev). It plays MP3, FLAC, Ogg Vorbis,
Opus, Speex, WAV, AAC, Apple Lossless, WavPack and Monkey's Audio with gapless
joins and an equaliser, and MIDI files through its own synthesiser; sorts folders of thousands of files, builds a
music library, tunes FM radio, records, shows pictures, reads books, plays
five games, counts steps and sends music to Bluetooth headphones, on a
128 × 128 screen with 320 KiB of RAM. A screen reader with its own speech
voice can read every screen aloud.

<p align="center">
  <img src="docs/shots/app_home_dark_latin.png" alt="Home: the grid of apps" width="256">
  <img src="docs/shots/media_np_dark_latin.png" alt="Now Playing: cover, format, artist and title, progress" width="256">
  <img src="docs/shots/radio_playing_dark_latin.png" alt="Radio: a station with its frequency and RDS name" width="256">
</p>

**Status (2027-01-01):** 0.1.1 is the latest release, a pre-release for people
who like to try things.
Orpheus runs every day on our own player. Music, Files, Pictures, Radio, the
Recorder, Bluetooth audio, the games, Books and Settings were used there.
Playlists, playback speed, the newer formats, radio tapes, reading aloud,
Steps, Stopwatch, the Authenticator, USB Drive and the screen reader passed
tests on the player, but a person has not judged all of what they do. The
Sequencer (a drum machine), the presentation remote, the USB sound card and the
jack tools are built, but switched off in the player's firmware. What works,
what does not and what was never tried stands in the
[release notes](CHANGELOG.md); the [verification
report](docs/verification/report-2026-12.md) has the figures, the
[log](docs/STATUS.md) every day's work.

## Try it

**In your browser:** [timschmidt.github.io/orpheus/try.html](https://timschmidt.github.io/orpheus/try.html)
runs the real screens of every app, the file system, library, decoders and
sound settings compiled to WebAssembly, with a demo card and room for your
own files (they stay in your browser). The desktop simulator runs the same screens
(see Build below):

```sh
cargo run -p orpheus-sim --features window -- --window
```

## Install

**From the browser**, with Chrome, Edge, Opera or Brave: the website's
[Install page](https://timschmidt.github.io/orpheus/install.html) does four
things over the USB cable:

* **Back up** the whole flash chip into a file. This is your way back.
* **First install**: replaces the maker's firmware with Orpheus.
* **Update** Orpheus; music and settings stay.
* **Restore** the maker's firmware from your backup.

It offers the latest release, or says that there is none yet. The first
install and the restore need the player in recovery mode; for the first one
you need a Linux computer once.

**Read the page before a first install.** Orpheus is experimental and comes
without any warranty. In the worst case the player stays dark until its case is
opened. The manual has every step, and the command line for Linux:
[install, update and restore](docs/user/install.md).

## Build

```sh
git clone https://github.com/timschmidt/orpheus && cd orpheus
cargo test --workspace      # host crates, simulator and golden images
cargo xtask build           # firmware image: target/orpheus/firmware.yfw
cargo xtask gate --no-dev   # everything a change must pass
```

The toolchain is pinned in `rust-toolchain.toml`; nothing else is needed.
More in [getting started](docs/dev/getting-started.md).

## Documentation

| For | Read |
|---|---|
| Using the player | [Manual](docs/user/README.md) · [FAQ](docs/user/faq.md) · [Troubleshooting](docs/user/troubleshooting.md) |
| Developing | [Getting started](docs/dev/getting-started.md) · [Architecture](docs/dev/architecture.md) · [How-to guides](docs/dev/how-to/README.md) |
| The plan | [PLAN.md](docs/PLAN.md) · [Milestones](docs/plan/08-milestones.md) · [STATUS.md](docs/STATUS.md) |
| Contributing | [CONTRIBUTING.md](CONTRIBUTING.md) · [Code of Conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) |
| Brand | [Logo, palette and rules](docs/brand/README.md) |

The reverse-engineering notes on the hardware (`docs/hw/`) and the vendor
documents stay out of the repository (decision D-7 in the plan). The
Rockbox port in the companion repository
([yoton-rockbox](https://github.com/timschmidt/yoton-rockbox)) is a
hardware reference only.

## Licence

Licensed under either of

* Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
* MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. The Opus, Speex, WavPack and Monkey's Audio decoder
ports keep the BSD-3-Clause licence of their originals, and the bundled fonts keep theirs; see
[THIRD-PARTY.md](THIRD-PARTY.md).

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
