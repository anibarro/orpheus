# Third-party material

Orpheus is licensed under MIT OR Apache-2.0 (`LICENSE-MIT`,
`LICENSE-APACHE`) except for the parts below, which keep their own licences.
All of them are permissive (or, for fonts, the SIL Open Font License) and
their notices travel with the code.

| Path | What | Licence | Notice |
|---|---|---|---|
| `crates/codecs/opus/` | Rust port of the Opus reference decoder (libopus) | BSD-3-Clause (Xiph.Org and contributors) | `crates/codecs/opus/LICENSE-XIPH` |
| `crates/codecs/speex/` | Rust port of the Speex decoder (libspeex 1.2.1); the encoder (`src/enc.rs`) is Orpheus's own and uses the port's tables | BSD-3-Clause (Xiph.Org, Jean-Marc Valin and contributors) | `crates/codecs/speex/LICENSE-XIPH-SPEEX` |
| `crates/codecs/wavpack/` | WavPack decoder, rewritten in Rust from the WavPack library 5.8.1 | BSD-3-Clause (David Bryant) | `crates/codecs/wavpack/LICENSE-WAVPACK` |
| `crates/codecs/ape/` | Monkey's Audio decoder, rewritten in Rust from the Monkey's Audio SDK 13.73 | BSD-3-Clause (Matthew T. Ashland) | `crates/codecs/ape/LICENSE-MONKEYS-AUDIO` |
| `crates/codecs/mp3/` | MP3 decoder crate (vendored, adapted) | MIT OR Apache-2.0 | `crates/codecs/mp3/LICENSE-MIT`, `LICENSE-APACHE` |
| `crates/codecs/vorbis/` | Written from the Vorbis I specification; the floor1 inverse-dB table as copied by `lewton` | MIT OR Apache-2.0 (`lewton`) | see the crate's README |
| `crates/codecs/aac/src/tables.rs` | AAC code books and band tables, rearranged from the VisualOn AAC encoder (`aac_rom.c`) | Apache-2.0 (Copyright 2003-2010, VisualOn, Inc.) | `crates/codecs/aac/LICENSE-VISUALON` |
| `crates/codecs/alac/` | Rust port of Apple's ALAC reference decoder, changed as its header says | Apache-2.0 (Copyright 2011 Apple Inc.) | `crates/codecs/alac/LICENSE-APPLE-ALAC` |
| `crates/orpheus-ui/fonts/` | DejaVu and Fira glyph data | DejaVu (Bitstream Vera) licence; SIL OFL 1.1 | `LICENSE-DejaVu.txt`, `LICENSE-Fira.txt` |
| `sim/assets/unifont-subset.hex` | GNU Unifont glyph subset | SIL OFL 1.1 | `sim/assets/OFL-unifont.txt` |
| `crates/orpheus-tts/src/lexicon.bin`, `crates/orpheus-tts/data/eval.tsv` | Pronunciations from the CMU Pronouncing Dictionary (cmudict, commit `74790861`), selected and re-encoded by `cargo xtask tts-lexicon` (30 entries for words cmudict lacks are the project's own, `lexgen::EXTRA`) | BSD-2-Clause-style (Carnegie Mellon University) | `crates/orpheus-tts/data/LICENSE-CMUDICT` |

The speech engine's letter-to-sound rules (`crates/orpheus-tts/src/rules.rs`)
are written from NRL Report 7948 (Elovitz, Johnson, McHugh, Shore, Naval
Research Laboratory, 1976), a work of the US government in the public
domain; no implementation of them was copied. The word counts that rank the
lexicon come from public-domain Project Gutenberg books (only counts are
used; nothing of the texts is kept).

The infrared codes (`crates/orpheus-ir`) are written from published
descriptions; no code and no code database was copied. Timings: San
Bergmans' *IR Remote Control Theory* (sbprojects.net) and the IRP notations
of the JP1 Remotes wiki (hifi-remote.com), which also describes Pronto hex.
Function numbers of the built-in remotes: Philips' RC-5 tables (Wikipedia),
San Bergmans' Sony list, the key-code table in LG's television owner's
manuals, InFocus' remote information for the IN5312a, and captures in the
Tasmota documentation (single codes, decoded to their numbers). LIRC files
are read by their documented format (`lircd.conf(5)`); nothing was taken
from LIRC's source, which is GPL.

The browser build (`sim/web`, the website's Try it page) contains the
codecs, fonts and glyphs above in compiled form; the page links this file.

The ATS2851 prototype uses the MIT-licensed `nanoaudio-sbc` and
`nanoaudio-core` crates at the versions locked in `fw-bt/Cargo.lock`.
Their published source packages include the license notices.
[nanoaudio-sbc](https://crates.io/crates/nanoaudio-sbc/0.1.1) ·
[nanoaudio-core](https://crates.io/crates/nanoaudio-core/0.1.1)

Its demo card (`sim/web/demo/card/`, served as `try/pkg/demo.bin`; the
player's version is built by `cargo xtask demo-card`) holds third-party
works, each pinned with its source, SHA-256, licence and changes in
[`sim/web/demo/sources.toml`](sim/web/demo/sources.toml) and credited in
[`sim/web/demo/CREDITS.md`](sim/web/demo/CREDITS.md) and on the card in
`CREDITS.txt`. They keep their own terms, which are not the project's
licence:

| Files under `sim/web/demo/card/` | Work | Licence |
|---|---|---|
| `Music/Bach/Goldberg Variations/` | Bach, Goldberg Variations: Aria, Variatio 4; Kimiko Ishizaka (2012) | CC0 1.0 |
| `Music/Beethoven/` | Beethoven, Symphony No. 5, i.; Skidmore College Orchestra (Musopen) | Public domain |
| `Music/Caruso/*.opus` | Leoncavallo, “Vesti la giubba”; Enrico Caruso (1907) | Public domain |
| `Music/Caruso/*.lrc` | Subtitles by Wikimedia Commons user Pagliaccious (libretto public domain) | CC BY-SA 3.0 |
| `Music/Chopin/` | Chopin, Nocturne Op. 9 No. 2; Peter Johnston (Musopen) | CC0 1.0 |
| `Music/Satie/` | Satie, Gymnopédie No. 1; Daria Baiocchi (2021) | CC BY-SA 4.0 |
| `Music/Sousa/` | Sousa, The Stars and Stripes Forever; Sousa's Band (Edison, 1909) | Public domain |
| `Music/Bulfinch/` | Bulfinch, The Age of Fable ch. 24; LibriVox, read by roolynninms | Public domain |
| `MIDI/` | Bach, Prelude BWV 846; Mutopia Project, Tobias Erbsland | Public domain |
| `Pictures/Ring Nebula in Lyra.png` | Judy Schmidt, from Hubble data | CC BY 2.0 |
| `Pictures/` (the others) | Corot (1861), Hokusai (c. 1831), NASA Earthrise (1968), Muybridge (1878) | Public domain |
| `Books/` | Bulfinch, The Age of Fable (PG #3327); Browning, The Pied Piper of Hamelin (PG #18343) | Public domain; Project Gutenberg files unmodified, with the Project Gutenberg License |

`About this card.txt` and `Music/Demo tour.m3u8` are the project's own.

The time stretch in `crates/orpheus-dsp/src/stretch.rs` follows the method
of W. Verhelst and S. Hermans, "Waveform similarity based overlap-add
(WSOLA) for time-scale modification of speech", ICASSP 1993. The code is the
project's own; no implementation was copied.

The Rockbox port in the companion repository is GPL and is used only as a
hardware reference; no Rockbox code is copied (decision D-1).
