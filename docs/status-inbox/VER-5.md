# VER-5: ASan, Miri, a 32-bit `usize`, overflow checks (2026-12-26 to 30)

On the host only. The runs over the code of 2026-12-30 are not finished; see
"Not run".

## What was run

| Run | Tree | Result |
|---|---|---|
| ASan + LSan, host tests | 5c51b2b2 (26 Dec) | 3,183 passed, 9 ignored, no memory error; 39 leak reports, all from tests that leak on purpose (now kept in `keep.rs`) |
| ASan, 64 fuzz targets, corpora once | 5c51b2b2 | 14,473 inputs, clean |
| ASan + LSan with every feature | 77464035 (30 Dec) | stopped by mistake in the last large package, `orpheus-sim`: 2,785 tests passed, no report until then; the fuzz corpora had not begun |
| Codecs with overflow and debug assertions | 5c51b2b2 | 226 conformance files and the gapless joins pass, 11 Opus vector tests pass |
| Host tests, `usize` of 32 bits (`test host32`) | c482f4a8 | 3,360 passed, 11 ignored, 4 failed: explained or fixed; 82 minutes |
| Miri, 64 bits | 26 Dec | no undefined behaviour; about 435 tests of 26 crates to their end, about 114 over 60 s; `orpheus-ui` 76 and 6 |

## Faults found and fixed

* `orpheus-fs`, 32-bit `usize` only: the fill of a gap whose rest is a
  multiple of 4 GiB never ended. Only an append to an exFAT file with a
  damaged entry gets there (`96875416`).
* The player's logs and the infrared favourites: an append to an exFAT file
  whose valid length is far below its size wrote zeros over the whole gap
  (6,291,460 sectors for 3 bytes in the test). `open_append` cuts the file to
  its valid length first; a playlist with a gap over 64 KB is refused and not
  changed (`ebac4783`, `d6d94b7e`).
* `asan --lean` had left out the tests behind features (`orpheus-apps`,
  `-ui`, `-rec`) without a word. It now stops and names them.
* `cargo test` did not build in a fresh clone: a test of `orpheus-hid`
  included `docs/hw/bluetooth.md`, which is not in the repository. It skips
  now. No other test needs the folders that are not in the repository.
* asan, miri and host32 fail when 0 tests ran.

## Skipped, by name

* Miri: `orpheus-sim`, `orpheus-web`, `orpheus-codec-conformance`, `xtask`
  (`NOT_MIRI`), integration tests, and tests that need files:
  `folding_matches_ucd`, five of `orpheus-codec-opus`, two of
  `orpheus-codec-vorbis`, `any_keys` of `orpheus-ui`, two games tests of
  `orpheus-apps`. ASan runs all of these.
* Doc tests under ASan.

## Not run

* ASan with every feature to its end, Miri for `i686-unknown-linux-gnu` and
  host32 on the code of 30 December. The first host32 try there did not build
  (the `orpheus-hid` test above).
* Anything on the player.
