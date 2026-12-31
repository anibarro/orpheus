# VER-11: the verification report (2026-12-30)

`docs/verification/report-2026-12.md`, on next-image `8a25e5fc`. On the host only;
nothing was run on a player.

* The first page says for a reader who does not know the project what was tested and
  what not. **The first pre-release goes out without** full coverage, any coverage of
  `fw/`, a day of fuzzing per target, and the 8 and 24 hour soaks.
* `cargo xtask verify-report` makes six tables from the tree (coverage, settings, fuzz
  inputs, regression tests, size, soaks). No gate compares them: the report is a snapshot.
  It cuts percentages; `xtask cover` and `settings-matrix` round them.
* `metrics/coverage.csv` has the complete host run on `561f5d89` of 2026-12-26 now. It had
  been made and never recorded: 86.83 % of the regions. `metrics/static.csv` has
  `ac26c5d4`, built for this. No coverage run was made.
* `docs/regressions.md` named a test that went with the Performance setting (PWR-5): noted.

## Open

* Sanitizers on `4b3aed64` (three marked rows in section 4).
* Section 8, the player: every row for the release image is "not yet".
* A complete coverage run on the released code.
* The tests that `docs/regressions.md` does not name (counted in section 6).
* For the owner: the exceptions of the settings matrix and of the coverage.
