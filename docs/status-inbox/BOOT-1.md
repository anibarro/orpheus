# BOOT-1: our boot record on the owner's player (2026-12-30)

Branch `wp/boot1`. **Prepared, nothing run on a player.** Owner's decision:
PLAN §5, D-15. §1 is for the device agent, §2 for the owner.

## Done

* **Stage 1 has a guard against a hang** (496 of 512 bytes; stage 2 is
  unchanged): the second start after one that hung goes to USB recovery
  (02 §2.2). It counts as new: what ran on the contributor's player were
  the bytes before it.
* `dev install-boot --i-have-a-backup --stage1 orpheus|ym03boot1 [--check]`,
  `dev stage1-ramtest [--marked | --hang]`, `dev boot-restarts N` (07 §2).
* **`install-stage2` was the most dangerous step of the plan** and is changed:
  it wrote upwards, so a reset between its first and last page left a stage 2
  with a good magic and no code behind it, which the present stage 1 starts,
  at every start. The magic now goes first and comes last. Regression test
  over every cut; it fails with the old order.

## 1. Checklist for the device agent

Last of all device work. All in one worktree: the runs from RAM are recorded
in its `local/`. The other YM03 is not on the USB (rule 9). Do not pull the
cable in steps 3 and 7. **If a step shows anything else than written here,
stop and report; do not go on to the next one.**

0. The files are the tested ones.
   ```sh
   mkdir -p local && cargo xtask install-files && sha256sum target/orpheus/install/stage?.bin
   ```
   `b928a1d1…` stage 1, `ab5674a9…` stage 2. *Other sums:* stop; other bytes
   were not tested.
1. `cargo xtask dev state` → `orpheus`. `cargo xtask dev info` → battery
   3900 mV or more, uptime over 60,000 ms. *Less:* charge, wait.
2. `cargo xtask dev backup-verify` → `vendor NOR backups present and intact`.
   Then, for the record,
   ```sh
   cargo xtask dev nordump 0 0x1000 local/sector0-start.bin
   cargo xtask dev nordump 0x7DF000 0x1000 local/bootsector-start.bin
   ```
   *Backup missing or changed:* stop (rule 2).
3. Stage 2 with its sum, under the old stage 1.
   ```sh
   cargo xtask dev install-stage2     # "stage 2 (1024 bytes) installed at 0x7DF400"
   cargo xtask dev reset
   ```
   The firmware is back within seconds. *An error from `install-stage2`:* do
   not reset; the same command again (it continues). *The player is in
   recovery after the reset:* `dev slots --stay` says why; the same again.
4. `cargo xtask dev boot-restarts 3` → `normal: 3 of 3 …; watchdog: 3 of 3 …;
   recovery: 3 of 3 …`. About 7 minutes. *A restart that is not a clean first
   start* ends it with the reason: stop.
5. Our stage 1 from RAM, no flash write. Wait a minute after each start of
   the firmware.
   ```sh
   cargo xtask dev stage1-ramtest            # start passed … as orpheus: started firmware from slot …
   cargo xtask dev stage1-ramtest --marked   # marked passed … as adfu-rom: USB recovery: the start before it hung …
   cargo xtask dev reset
   cargo xtask dev stage1-ramtest --hang     # hang passed, back after 11 to 16 s as orpheus …
   ```
   `--hang` really hangs the chip; the watchdog must end it. *Not back after
   two minutes:* the guard is worth nothing on this player. The flash is as
   before; the owner presses the reset pinhole, the old stage 1 starts it.
   Report; do not go on.
6. Every check, no write (firmware running for a minute):
   ```sh
   cargo xtask dev install-boot --i-have-a-backup --stage1 orpheus --check
   cargo xtask dev reset
   ```
   `boot record in sector 0: ym03boot1 (6d5b7b67…)`, then `every check passed
   for Orpheus (b928a1d1…); nothing was written`. *`ANOTHER one`:* the way
   back would not be the same bytes: stop. *Any refusal* names its reason.
7. Sector 0 (a minute after the reset):
   ```sh
   cargo xtask dev install-boot --i-have-a-backup --stage1 orpheus
   ```
   `Orpheus (b928a1d1…) is in sector 0, read back twice, nothing else changed`.
   *An error after "writing sector 0":* **no reset, no unplugging**; the same
   command again. If it fails again, the way back (below).
8. `cargo xtask dev reset` → the firmware. This is the first start from the
   new record. *Recovery instead, after 11 to 16 s or at once:* the guard
   worked: `dev slots --stay` for the reason, then the way back. *Nothing on
   the bus after two minutes:* stop, tell the lead; §2 "If the screen stays
   dark".
9. `cargo xtask dev boot-restarts 10` → 10 of 10 of each kind (about 25 min).
   Keep the times: the longest `normal` one is `[N]` in §2.
10. The guard from the flash:
    ```sh
    cargo xtask dev stage1-ramtest --hang    # hang passed, back after 11 to 16 s as adfu-rom: USB recovery: the start before it hung …
    cargo xtask dev reset                    # the firmware
    ```
    Now it must be recovery, not the firmware as in step 5.
11. Hand over to the owner (§2). Never by a test (rule 4).

**Way back**, at any point from step 7 on, firmware running or recovery:
```sh
cargo xtask dev install-boot --i-have-a-backup --stage1 ym03boot1
cargo xtask dev reset
```

## 2. For the owner: the start from power-off

Have the computer ready and the battery charged.

1. Unplug the player. Hold **Power** for 4 seconds until it switches off.
   Wait one minute.
2. Hold **Power** for about a second. The screen should light up within
   `[N]` seconds, as always.
3. Switch it off again, wait a minute, and this time start it by plugging in
   the cable.
4. If you like: leave it off overnight and start it once more.

That is all. If each start looked as usual, the test is passed.

**If the screen stays dark**, stop at the first step that helps:

1. Plug it into the computer and wait **30 seconds** without touching it. If
   the start code hung, the chip restarts itself after 11 seconds and then
   waits for the computer, with a dark screen. Tell us: we then see it and
   put the old start code back over the cable. Nothing is lost.
2. Leave the cable in. Press the **reset pinhole** next to the earphone jack
   once with a paper clip. Wait 30 seconds.
3. Leave the cable in. Hold **Power** for 10 seconds, let go, wait 30 seconds.
4. Unplug. Hold **Next**, press the pinhole, keep holding Next and plug in the
   cable. Wait 30 seconds.
5. Then stop and tell us. Please do not open the case and do not go on
   trying: it gets no better, and it gets no worse by waiting. Music and
   settings are still there.

## 3. What can hang, and what gets the player out

| Where | Way out without opening it |
|---|---|
| Stage 1 from its mark on; stage 2 until it decides | Second start: USB recovery, by itself, after about 11 s. Emulated for each instruction (six in IT blocks could not be tried) |
| Stage 2 while it loads the firmware | Its counter: recovery after three starts |
| The firmware | As before: watchdog, counter, other slot |
| Stage 2 missing or damaged | Stage 1 sees the sum: recovery |
| **The first 22 instructions of stage 1**: copying itself in RAM | **None.** They touch no peripheral |
| **The watchdog does not run after power-on** and stage 1 or 2 hangs as well | **None** but the pinhole and Next, if stage 2 is reached. The ROM arms it at every start; that it counts after power-off is not shown |
| The ROM itself; a flash chip that answers wrongly but plausibly | None; not changed by this |

* **Long press of Power**: resets the chip in hardware after 8 s by the
  register's reset values (datasheet §4.1.4.8). Not tried on a player. It
  starts the same boot record again, so alone it helps against nothing here.
* **Unreadable or invalid sector 0**: the ROM goes on to USB recovery. That
  is read from its code and emulated (01 §9); no record tells of a player that
  was started with a blank sector 0.
* **Watchdog as stage 1's first act**: the ROM has armed it already; stage 1
  sets it again.
* **A side effect**: a reset (pinhole, long press) within the first second or
  so of a start leads to recovery once; the next restart is normal.

**Power cut between erase and write of sector 0**: USB recovery, then the same
command finishes. Evidence: the ROM's own code, run in an emulator from the
reset vector after a cut at each of the 17 steps in both directions, 34 of 34
(`boot-emu`, test `rom`; NAND, eFuse and SD part replaced by "nothing found").
Those cuts are in our writer's order; `install-boot` uses the companion's
sector-0 payload, page by page upwards as well. From the second page on the
record is whole and the player starts; the command then restores the rest.

## 4. Texts for after the test

*02 §2.2*, for "the present bytes have run on no player yet": "The present
bytes started the reference player from the NOR on `[date]`: `[10]` restarts
of each kind and `[n]` starts from power-off." Recommendation: "Rust, for
every player."

*site/pages/install.md, "Is it safe?"*, from "If the chip accepted that code"
to "The risk is not zero.": "If that code hung, the chip's watchdog would
restart the player after 11 seconds, and the second start would go to
recovery mode by itself. This was tried on a real player with a hang made on
purpose, and the code has started that player `[n]` times from power-off. A
fault in its first few instructions would still mean opening the case. The
risk is small, not zero."

*docs/user/troubleshooting.md*, under "Force recovery mode": "If the screen
stays dark at a start, plug the player into the computer and wait 30 seconds:
after a start that hung it goes to recovery mode by itself."

## Checks

Passed on the merge with 722123b3: `boot-emu` 24 of 24 (with the ROM dump),
`orpheus-host`, `orpheus-proto`, clippy for the changed host crates, `fmt`,
`site --check`. `xtask`: 310 passed, **1 failed, not from here**:
`the_nor_driver_is_a_residency_root` looks for the interrupt masking in
`erase_sector`/`program_page`; it moved to `erase_raw`/`program_raw` with
049b3526, and the test and `nor.rs` are the same on next-image. Not touched.

Not run: anything on a player, the gate, the firmware build.
