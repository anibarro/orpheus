# UI-6b / BT-4 — for the worker with the player: the remote over USB

Built and simulated, **never run on a player**. Needs a firmware with the
feature `remote` (off today, no room for its code: `docs/STATUS.md`, 2026-12-25, UI-6b). Rules as for
any firmware install (CLAUDE.md 1, 2, 4, 7).

## Before: the desktop must ignore the keys

The project's udev rule covers this personality: it matches every input
device of HID id `0003:1209:0001`, which the remote shares with the USB
keyboard. Check it before `remote connect`, and stop if it is not there:

    diff tools/udev/99-orpheus.rules /etc/udev/rules.d/99-orpheus.rules

Limits: `LIBINPUT_IGNORE_DEVICE` is for libinput (Wayland, X.org with
libinput). A text console reads every keyboard: stay in the graphical
session. A product id other than `1209:0001` needs the rule changed first.

`dev cmd X` stands for `cargo xtask dev cmd 'X' --wait 0`.

## Commands

* `remote connect | off | status`: answers `remote: ok= link= idle=`; link 0
  off, 1 waiting, 2 live, 3 the computer sleeps, 4 taken by something else.
* `remote tap <n>`: action n (`orpheus_hid::remote::Action`: 1 Right, 2 Left,
  12 Esc, 14 F5, 18 B, 26 play/pause, 29 volume +). Only while live.

## Steps

**1. Enumeration.** `dev cmd 'remote connect'`; within 2 s `remote status`
says `link=2`. `lsusb -v -d 1209:0001`: "YM03 remote", one HID interface,
report descriptor of 83 bytes, one interrupt IN of 8 bytes. In `dmesg` two
inputs, "Keyboard" and "Consumer Control". For each of them

    udevadm info /dev/input/eventN | grep LIBINPUT_IGNORE_DEVICE=1

must print a line. **If not, `remote off` and stop.**

**2. Reports.** Find the `/dev/hidrawN` whose `uevent` has
`HID_ID=0003:00001209:00000001`; run `xxd -c 5 /dev/hidrawN` in one terminal
and `dev cmd 'remote tap 1'` in another. Expected: `01 00 4f 00 00`, then
`01 00 00 00 00`, about 24 ms apart. `remote tap 29`: two bytes, `02` and a
bit, then `02 00`. Nothing may appear in the desktop.

**3. Releases.** For each of these: `remote tap 1` and at once the action;
the last report of each kind on `hidraw` must be the released one.
`remote off`; `usb kbd`; `usb dev`; restart from the power menu.

**4. Cable.** Pull it while live: `link=1`, on the screen "waiting" and "Plug in the USB cable"
within a second; off once the app is left. Plug in again: live by itself
only while the app is open.

**5. Sleep.** Suspend the workstation while live: the screen says that the
computer sleeps; after it wakes the first reports are releases.

**6. The other personalities.** Authenticator typing as in USB-5, card reader
speed as in 06 §2.4 with this image: same as without the feature.

**7. By hand, on a computer without the rule (owner):** user check 52
in `docs/USER-CHECKS.md`.
