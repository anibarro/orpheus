## UI-6b, BT-4 host part — Remote (2026-12-25, branch wp/remote)

Simulator and host only. Nothing was run on the player or typed into a real
computer. The firmware has the code behind the feature `remote`, which is
off.

**Done**
* `orpheus-hid`: the module's descriptor (83 bytes, as read 2026-11-24) and
  builders for its two reports; actions and nine profiles from the makers'
  documentation plus Custom; `Keys`, which releases every press by itself;
  `Transport` with the simulator's computer, USB, and Bluetooth, which
  answers "not available" (BT-3 is open).
* The app: Connect, Present, the Custom program's keys. 05 §7.12 "As built"
  has what differs from the plan (no automatic reconnect, no dimming, no
  tone in the headphones, no pointer).
* **Where**: a "Remote" row at the end of the Bluetooth app. D-10 makes it a
  Bluetooth remote, and the row needs no bit of the full hidden-app mask.
* Firmware: a USB personality of its own (`CURRENT` 5): same single
  interrupt endpoint, own descriptor. The Authenticator's boot keyboard is
  unchanged.
* Numbers: `services::other` 17, settings list 0x15 (0x1501–0x1505,
  0x1510–0x1517, words 0x1580–0x1583), screens 95–98.

**Keys that stay pressed: none.** Tests in `sim/tests/remote.rs`
(`released`): by itself, leaving the app, cable pulled, computer asleep,
disconnect, and taken over by the card reader, sound card, USB Drive,
charging only, Authenticator, power-off and restart. Property test over random sequences:
`what_was_pressed_is_released` (`orpheus-hid`); `random_walks` drives the
whole app (80 walks of 80 steps). In the firmware the same `Keys` runs; its
USB glue has no host test.

**Nothing is sent** before Connect, from the lock screen, from a menu's
choice or another app, or with the screen dark and no show running
(`remote::may_send`, one place).

**Measured** (thumbv7em, merge with 5d06aac8)

| | off | `remote` | |
|---|---|---|---|
| Room for code (floor 16,384 B) | 19,368 B | 2,408 B | 16,960 B; **13,976 B short of the floor** |
| Resident | 61,188 B | 61,368 B | +180 B |
| .bss | 146,880 B | 146,948 B | +68 B |
| Deepest stack | 13,560 B | 13,560 B | 0 |
| Stack margin (budget 4,096 B) | 4,360 B | 4,104 B | −256 B: 8 B above the budget |

It takes nothing of the arena. An image with `remote` alone builds and passes
`stack --check` and `check-resident`; only `size --check` fails. Not measured
together with `jack`, `ir`, `usb-audio` or `playlists`. Card and USB
throughput: not measured (no player); no card or mass-storage code changed.

**Checks** on the merge with 5d06aac8

* Pass: host tests (the whole workspace once: 2,998 passed, 5 failed, 14
  ignored; the five came from the new row and from my strings, were
  corrected, and `orpheus-sim` and `xtask` then passed whole), golden,
  `settings-matrix --check` (0 errors), `site --check`, `brand --check`, fmt
  and clippy (host; `fw/` workspace; firmware with `remote` alone and with
  `usb-audio`, with `jack,ir`, and with all of them); firmware with the
  feature off: build, size, stack, check-resident.
* Fuzz `ui_keys`: the five regression inputs pass; the 808 stored seeds were
  not replayed under the fuzzer (`cargo test` replays them). New inputs, about
  3,700 runs in 150 s, three findings, none in this package's code:
  a stale first row in Files (**fails the same on 5d06aac8**; kept as open,
  F-UI-5), and twice "a long Back did not lead Home" with Power held down at
  the same time, whose menu then opens (the target's check does not know a
  held Power; no fault of the UI, input not kept).
  The target reaches the Remote's row but not a computer;
  `sim/tests/remote.rs::random_walks` does that.
* Not run: the full gate (the lead's), Miri, ASan, coverage, the browser
  build's self-test, anything on a player or a computer.
* The on-device suite's `bluetooth` journey now masks the scroll bar: the
  simulator's list has one row more than a firmware without the feature.
  Not run on the player.

**Open questions**
* BT-3: the command that makes the module send its reports.
* The keys come from documentation; nobody has pressed them in the programs.
  Google's page has no "from the beginning" key for Slides on a PC, so Start
  there is Ctrl+F5 (current slide).
* Impress starts at the current slide on F5 too if its option "Always with
  current page" is on.
* The keyboard's product id: the udev rule covers `1209:0001` only.
* A computer that falls asleep within the 24 ms of a press gets the release
  as the first report after it wakes.

**User checks wanted (for USER-CHECKS)**, once the feature is in the firmware
* A real presentation in PowerPoint or Impress, and one in Google Slides, on
  a computer without the project's udev rule: start, next, previous, black,
  end, OK again. Is the timer readable at arm's length?
* Countdown of 5 minutes: do you notice the amber and the red flash?
* Pull the cable in a show and plug it in again: does the show go on?
* An hour of presenting over the cable, then with **Screen › Goes dark**.

**Lead's device checks**: `docs/status-inbox/UI-6b-device.md` (hidraw; the
installed udev rule already covers this personality).
