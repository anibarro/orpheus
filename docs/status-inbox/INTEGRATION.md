# Integration of the December packages: what is switched off in the firmware

The room for code is the limit (floor 16,384 B, `size --check`) until PG-4
(code banks, 02 §3.7). Off in the firmware, on in the simulator:

| Feature | Package | Since |
|---|---|---|
| `wavpack`, `ape` | AU-11 | merge with BOOK-3: 6,536 B left with both |
| `playlists` | AU-12b, UI-4b | merge with BOOK-3: 2,726 B left with it, 28,142 B without (`wavpack`, `ape` off) |
| `mp4`, `aac`, `alac` | AU-10 | as delivered (`aac` also resident and stack) |
| `usb-audio` | M16 (UAC-1/2/4) | as delivered: resident 4,068 B over, stack margin negative, 11,790 B of code room short. **Do not install an image with it.** |
| `jack` | JACK-0/1/3 | as delivered (also resident and stack) |
| `speed` | AU-6 | as delivered. On wp/au12b-device it links and leaves 2,432 B (11,240 B without); stack and check-resident pass |
| `ir` | JACK-2 | as delivered: needs `jack`; with both the paged code has 1,092,238 B of the 1,048,576 B window (43,662 B over; `jack` alone 5,822 B over) |
| `remote` | UI-6b, BT-4 | as delivered: room for code 2,408 B with it (19,368 B without), stack margin 4,104 B (8 B above the budget); resident +180 B |

**Before a release**: switch them on, or change what promises them for the
player: README.md, docs/user/{music,faq,troubleshooting}.md,
site/pages/index.html (WavPack, Monkey's Audio), CHANGELOG.md. For
`playlists` the manual (README, playlists, files, now-playing, music, faq)
and CHANGELOG.md say "not on the player yet": change them when it is on.

**USB sound card, what is left** (report of 2026-12-25): its interrupt code
(3,752 B) becomes an overlay in the mode's leased RAM, after RAM-1 and PG-4
are in; `track` and `fade_out` get a second, paged copy (saves about 480 B of
resident memory). RAM-1's pool: the card's memory becomes a `Use::SoundCard`
loan. Books and playlists get no card work while the sound card is on: a
book opened then does not load until it is off (`uac::run` calls only
`Server::step`).

**When switching on, besides the size**:

* `mp4` (with `aac`, `alac`): raise `orpheus_library`'s `VERSION`. The
  player's library keeps the rows of files it knows, and those of MP4 files
  were written without their tags.
* `speed` together with `playlists`: stereo Opus files stay at 1.0×. The
  library then keeps 3,432 B of the arena in place of 1,120 B, and the
  stretch's smallest state (2,336 B) no longer fits. `audio/tempo.rs` asserts
  both cases, so a change shows at build time.
