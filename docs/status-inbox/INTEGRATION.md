# Integration of the December packages: what is switched off in the firmware

Since PG-4 (code banks, 02 §3.7; docs/status-inbox/PG-4.md) `wavpack`,
`ape`, `playlists`, `mp4`, `aac`, `alac` and `speed` are on in the firmware.
Still off, on in the simulator:

| Feature | Package | Since |
|---|---|---|
| `usb-audio` | M16 (UAC-1/2/4) | its packet handler is an overlay now (02 §3.8), and an image with it is within every budget: resident +304 B, room for code 54,076 B. `run_uac` does not load the overlay yet: **do not install an image with it.** |
| `jack`, `ir` | JACK-0/1/3, JACK-2 | `ir` needs `jack`, so both or neither. As they are the common code needs 113 of the 112 pages. With the remote's screens and parsers in the bank `jack` and the clusters' places given up, the image links with 29,900 B of room (32 KB wanted), 3 common pages free (4) and 400 B of resident memory (500) |
| `remote` | UI-6b, BT-4 | as delivered: room for code 2,408 B with it (19,368 B without), stack margin 4,104 B (8 B above the budget); resident +180 B |

**Before a release**: the manual (README, playlists, files, music, faq,
troubleshooting), site/pages/index.html and CHANGELOG.md call playlists and
the new formats "not yet checked on the player": change that after the checks.

**USB sound card, what is left** (report of 2026-12-25): its interrupt code
(4,316 B linked) is an overlay in the mode's leased RAM since 2026-12-30 (02
§3.8; PG-4), not loaded by `run_uac` yet; `track` and `fade_out` get a second, paged copy (saves about 480 B of
resident memory). RAM-1's pool: the card's memory becomes a `Use::SoundCard`
loan. Books and playlists get no card work while the sound card is on: a
book opened then does not load until it is off (`uac::run` calls only
`Server::step`).

**`speed` together with `playlists`**: stereo Opus files stay at 1.0×. The
library then keeps 3,432 B of the arena in place of 1,120 B, and the
stretch's smallest state (2,336 B) no longer fits. `audio/tempo.rs` asserts
both cases, so a change shows at build time.

