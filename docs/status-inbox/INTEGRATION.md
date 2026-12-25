# Integration of the December packages: what is switched off in the firmware

Since PG-4 (code banks, 02 §3.7; docs/status-inbox/PG-4.md) `wavpack`,
`ape`, `playlists`, `mp4`, `aac` and `alac` are on in the firmware. Still off,
on in the simulator:

| Feature | Package | Since |
|---|---|---|
| `usb-audio` | M16 (UAC-1/2/4) | as delivered: resident 4,068 B over, stack margin negative, 11,790 B of code room short. **Do not install an image with it.** |
| `jack` | JACK-0/1/3 | as delivered. Fits since PG-4 (48,160 B of room, 440 B of resident memory left with it); off because speed and ir come first |

**Before a release**: the manual (README, playlists, files, music, faq,
troubleshooting), site/pages/index.html and CHANGELOG.md call playlists and
the new formats "not yet checked on the player": change that after the checks.

**USB sound card, what is left** (report of 2026-12-25): its interrupt code
(3,752 B) becomes an overlay in the mode's leased RAM, after RAM-1 and PG-4
are in; `track` and `fade_out` get a second, paged copy (saves about 480 B of
resident memory). RAM-1's pool: the card's memory becomes a `Use::SoundCard`
loan.
