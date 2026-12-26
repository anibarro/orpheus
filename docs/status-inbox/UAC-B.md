# UAC-B: the USB sound card's packet code in lent RAM (2026-12-25, branch `wp/uacram`)

Part 1 of 2: everything but the link step and the loader, which wait for
`wp/room`. Design: docs/plan/02-architecture.md §3.8. **Nothing here has run on a
player.** `usb-audio` stays off.

## What was done

* **A loan of its own** (`Use::SoundCard`, the pool's first 22 KiB). The USB
  task holds it for as long as the sound card is on; the card task keeps
  58,272 B and goes on serving requests, playlists' jobs and, new, **Books**
  (an EPUB is prepared beside the sound card).
* **The overlay's order** (`orpheus_pager::overlay`) with the pager's last MPU
  region lent (`PagerCore::lend_region`), tested against a model of the
  machine; its device side `atj2157_hal::overlay` and
  `pager::{lend_region, set_lent_region, return_region}`. Nothing in the
  firmware calls it yet.
* **The packet handler is closed**: eight functions in `.text.ovl_uac.*`,
  4,312 B, that call nothing outside but the two 64-bit divisions
  (resident) and refer to no constants in the literal pools. Thread mode
  has copies of its own of what both need.
* **Set-up, descriptors and class requests are in the code bank of the sound
  card's screen**; `stack.toml`'s `bank_free` names the packets and the
  converters' loop instead of all of `firmware::uac`.
* **`tape-work` is 10 lines again** with `usb-audio`: 16 B too many had left 31 KB
  of the code window empty.
* **"Could not start"** on the screen when the memory (later: the code) is not
  to be had; OK tries again.
* **Two faults found by reading, fixed** (docs/regressions.md): the sound card's
  end dropped the card task's request wherever it was; the USB interrupt was
  below the card task's executor, which spins on the card up to 8 ms.
  With a packet handler bound the interrupt has the audio DMA's level now.

## Numbers

| | Base (`usb-audio` off) | Before, on | **Now, on** | Now, on, loader called, less the overlay (calculated) |
|---|---|---|---|---|
| Resident image (budget 61,440 B) | 59,400 B | 63,720 B | **63,992 B** | 59,968 B (+568) |
| Room for code | 57,362 B | 6,314 B | **44,370 B** | 44,160 B |
| Common code pages free (4 to stay) | 7 | 0 | **5** | 5 |
| `.bss` (budget 147,456 B) | 139,712 B | 139,804 B | **139,820 B** | 139,820 B |
| Stack margin (floor 4,096 B) | 13,388 B | 8,444 B | **8,212 B** | 12,268 B |

The last column: a trial build that calls `overlay::load`, `start` and the drop
(64,280 B resident, `check-resident` and `stack --check` pass) less the
handler's 4,312 B. Cost with the feature off: 104 B resident (59,296 B at a5eacb9e).

## Device steps

`UAC-2-device.md` 17 (card work under the stream), 18 (page mapping with five
regions), 19 (a start that fails).
