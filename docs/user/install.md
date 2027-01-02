# Install, update and restore

The website's [Install page](https://timschmidt.github.io/orpheus/install.html)
has four ways: back up, first install, update, restore. It needs Chrome,
Edge, Opera, Brave or another Chromium-based browser on a computer. It shows
which release it offers; without one only an update from a file works there,
and the files come from building the firmware (`cargo xtask build`).

**Tested so far (2026-12-31):** backup and update worked on a real player. First
install and restore from the page ran against a simulated player; their steps
were tried one by one on a real one. The boot record of a first install
starts our own player, also from switched off.

## Update

A power cut during an update is harmless: the player starts either the
previous version or the new, complete one.

* **From the browser**: plug in, *Choose the player*, *Update Orpheus*. No
  driver is needed.
* **On the player** (about 35 seconds): copy `orpheus-….ofw` (keep the
  name) to the card's top folder, then *Settings › System › Update firmware*.
  Keep 30 % battery or the cable in; music, settings and the card stay. After
  an update by cable that broke off, switch the player off and on first.
* **With the project's tools** (about 40 s):
  `cargo xtask dev update target/orpheus/orpheus-*.ofw`

## If the new version does not start

After three failed starts the player starts the previous version by itself
(Settings › System › About then shows *Failed to start*). If that fails too,
it goes to **recovery mode**. On the Install page choose the player again,
then *Start the other firmware* or *Reinstall Orpheus*. With the tools:
`cargo xtask dev switch-slot`, then `cargo xtask dev reset`.

## First install

A first install replaces the original firmware; the way back is
[restore](#restore-the-original-firmware), from your backup. **Orpheus is
experimental and comes without a warranty; in the worst case the player stays
dark until its case is opened** ([why](faq.md#will-it-damage-my-player)). Charge the
battery fully and do not unplug before the page says that it is done.

1. **Recovery mode.** The original firmware has no button for it. On a Linux
   computer (a Raspberry Pi will do) run `orpheus-recovery` with `sudo`; it
   comes with a release, or build it with `cargo xtask backup-tool`. On
   **Windows** the browser then needs the WinUSB driver once (for example with
   Zadig, device `10D6:10D6`).
2. **Back up the whole flash**, then choose the saved file: the page checks it.
   Keep that file (the browser's copy may vanish), and never post it.
3. **First install**: read the text, tick the box, *Install Orpheus*. If it is
   interrupted, plug in again and press *Continue*.

The command line, which is how the reference player was set up: `cargo xtask
dev nordump 0 0x800000 local/nor-before-full.bin`, `dev backup-verify`, `dev
install-stage2`, `dev install-full --i-have-a-backup`. These need the companion
repository [yoton-rockbox](https://github.com/timschmidt/yoton-rockbox) (point
`ORPHEUS_DIR` at it) and the udev rule `tools/udev/99-orpheus.rules`.

## Restore the original firmware

In recovery mode (Orpheus: *Settings › System › Recovery mode*) choose the
backup on the Install page, tick the box under *Restore*, *Restore the original
firmware*. Every part of the flash that differs from the backup is written
back, the boot record last but one; the data the original firmware keeps at the
end of the chip is never touched. With the tools:

```sh
cargo xtask dev restore vendor --verify               # compare only
cargo xtask dev restore vendor --i-have-a-backup      # write it back
```

## How the player is laid out

Orpheus uses the flash from `0x001000` to `0x7DFFFF`: two firmware slots
(an update goes into the one not running), its settings and a 1 KiB boot
stage. The first 4 KiB (the boot record) are written only by the
confirmed steps above, never by an update; the last 128 KiB (data the
original firmware left) are never written. See [troubleshooting](troubleshooting.md).
