# FORK-2: the browser's first install and our own boot payloads (2026-12-30)

Branch `wp/web3`: contributor anibarro's 14 commits (WEB-3 / T-6), merged with
their history, and a review with fixes on top. **Nothing here was run on a
player by us, and nothing is published.** The contributor ran the backup, the
first write, a restore rehearsal and the boot-record test on their own stock
YM03 (their entries in STATUS §3).

## What it brings

The Install page and the tools need no file of the companion repository for a
first install any more. How it works and in which order it writes:
09 §5 "As built".

## Found in the review and fixed

| Severity | Fault | Now |
|---|---|---|
| Critical | "Reinstall Orpheus" on a player with its original firmware wrote slot A over that firmware, without a backup and under the original boot record: a possible brick | Refused unless Orpheus' boot stages and an Orpheus slot (or its remains) are there |
| High | The restore took another player's backup; the scrambling seems to differ per player | Refused by the bytes of sector 0 that an install keeps |
| High | The page took a tick for "I saved the backup"; the browser may have blocked the download | The saved file must be chosen and is read again; a damaged one is known by the checksum in its name |
| Medium | A write-protected chip was noticed at the first failed block | Refused before the first write |
| Medium | `xtask dev install-full` would have called a stage 2 without the new sum outdated; `install-stage2` refused a player the page had set up | Both accepted |
| Low | Two tabs; "Continue" after a reload went on with the browser's older backup; some errors were not shown | One tab at a time (Web Locks); the backup in use is stored with the job; shown |

Known and left: a backup file under a name without the checksum cannot be
checked for damage before a restore (the page says so). An interrupted
install cannot be finished by a release with other boot stages: restore first.

## Two ways to do the same, on purpose

`xtask dev install-boot` stays beside the page's first install: reasons in its
doc comment. The boot record's format, stage 2 and the write guards are shared.

`xtask dev install-stage2` now writes stage 2 with its sum in header word 1.
The reference player's stage 1 does not read that word (`ym03boot1.c`).

## Left for the owner

1. **Decide whether to offer the first install at all.** The remaining risk: if
   the ROM accepts our stage 1 and it hangs, the case must be opened. It
   started once from the flash, on one player, after a watchdog restart; never
   from power-off.
2. **Before a release, on a player whose owner accepts that risk** (not the
   reference player running the factory firmware, CLAUDE.md rule 9):
   1. `orpheus-ramtest` with a backup: writes nothing.
   2. From the page: back up, first install, start from power-off, restore,
      start the original firmware. Risk as in 1, and the first real erase of
      an original firmware.
3. **On the Orpheus player** nothing is needed. Its boot record is another
   one, so the page refuses a first install there; do not use the page's
   restore on it for a test (it erases Orpheus).
4. **To publish**: `cargo xtask site`, `wasm`, `build --release`,
   `install-release`, then put `target/orpheus/site/release/` on the site. The
   Pages workflow does not do it, so merging publishes the page's text but no
   release: without its manifest the page can write nothing but an update file
   that the visitor chooses.
5. CLAUDE.md rule 1 names `install-boot` and `restore vendor` as the only
   writers of sector 0. The page and `orpheus-boottest` now are two more, for
   other people's players; the wording is the owner's to change.

## Checks

Passed: host tests of orpheus-host (32), -proto, -update, -backup and
-install-web; the power-cut tests at every flash operation (151 of an install,
330 of a restore, `ORPHEUS_ALL_CUTS=1`); xtask tests (290); `boot-emu` 20 of
20 (unicorn 2.1.4 in a venv); the installer's Node suite (10); the page in
Chromium, an update and a whole first install on the simulated player;
`backup-tool` (x86-64), `install-release`; clippy (workspace, fw); size;
check-resident. **The firmware image is byte for byte that of 695672b7**
(`firmware.yfw`, SHA-256 `032f2cdb…`).

Failed, and the same at 695672b7: `stack --check` (books `bindex` steps over
their line-load budget), clippy for fw with `--all-features` (the settings
store's key count in `firmware/src/ui.rs`), `site --check`
(`docs/user/settings.md` has 651 words of 600).

Not run: anything on a player; the restore in Chromium (the Node suite and
the host tests cover the flow); WebUSB with real hardware, two real tabs, an
old browser; `backup-tool` for arm64; golden and settings tests (nothing they
cover changed); `xtask gate`.
