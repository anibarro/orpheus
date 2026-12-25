# Integration of the December packages: what is switched off in the firmware

The room for code is the limit (floor 16,384 B, `size --check`) until PG-4
(code banks, 02 §3.7). Off in the firmware, on in the simulator:

| Feature | Package | Since |
|---|---|---|
| `wavpack`, `ape` | AU-11 | merge with BOOK-3: 6,536 B left with both |
| `playlists` | AU-12b, UI-4b | merge with BOOK-3: 2,726 B left with it, 28,142 B without (`wavpack`, `ape` off) |
| `mp4`, `aac`, `alac` | AU-10 | as delivered (`aac` also resident and stack) |
| `jack` | JACK-0/1/3 | as delivered (also resident and stack) |

**Before a release**: switch them on, or change what promises them for the
player: README.md, docs/user/{music,faq,troubleshooting}.md,
site/pages/index.html (WavPack, Monkey's Audio), CHANGELOG.md. For
`playlists` the manual (README, playlists, files, now-playing, music, faq)
and CHANGELOG.md say "not on the player yet": change them when it is on.
