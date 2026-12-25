#!/usr/bin/env python3
"""Drive the UAC-0 bring-up image's isochronous endpoints packet by packet
(fw/bringup/uac; docs/status-inbox/UAC-0-device.md).

    iso_probe.py out   [--seconds N] [--no-feedback]   ramp to EP 0x01, read EP 0x81
    iso_probe.py in    [--seconds N]                   read EP 0x82, check the ramp
    iso_probe.py duplex [--seconds N]                  both
    iso_probe.py share [--seconds N]                   interrupt EPs 0x83 and 0x84

Needs python3-libusb1 (`import usb1`). Opens 1209:0001 only, takes the
audio interfaces from the kernel driver and gives them back at the end.
Prints one line of numbers; exit status 0 when nothing was wrong.
"""

import argparse
import collections
import sys
import time

import usb1

VID, PID = 0x1209, 0x0001
OUT, FB, IN, INT_A, INT_B = 0x01, 0x81, 0x82, 0x83, 0x84
IF_PLAY, IF_CAPTURE, IF_VENDOR = 1, 2, 3
PACKETS = 16  # per transfer: 16 ms
TRANSFERS = 4
# Set before the transfers are cancelled: one that completes in the meantime
# must not be submitted again, or the clean-up waits for it for ever (seen on
# the player, 2026-12-25: the probe hung after its 20 s).
stopping = False


def submit(t):
    if not stopping:
        t.submit()


class Out:
    """The ramp (left = frame counter, right = its complement), paced by the
    feedback: 16.16 frames per microframe, eight microframes a packet."""

    def __init__(self, rate, use_feedback):
        self.nominal = rate * 65536 // 8000
        self.value = self.nominal
        self.use = use_feedback
        self.acc = 0
        self.n = 0
        self.sent = collections.Counter()
        self.fb = collections.Counter()
        self.fb_values = []
        self.errors = collections.Counter()

    def packets(self):
        data, sizes = bytearray(), []
        for _ in range(PACKETS):
            self.acc += (self.value if self.use else self.nominal) * 8
            frames, self.acc = self.acc >> 16, self.acc & 0xFFFF
            for _ in range(frames):
                left = self.n & 0xFFFF
                data += left.to_bytes(2, "little") + (left ^ 0xFFFF).to_bytes(2, "little")
                self.n += 1
            sizes.append(frames * 4)
            self.sent[frames] += 1
        return bytes(data), sizes

    def done(self, t):
        if t.getStatus() != usb1.TRANSFER_COMPLETED:
            self.errors[f"transfer {t.getStatus()}"] += 1
            return
        for st, _ in t.iterISO():
            if st != usb1.TRANSFER_COMPLETED:
                self.errors[f"packet {st}"] += 1
        data, sizes = self.packets()
        t.setIsochronous(OUT, data, callback=self.done, iso_transfer_length_list=sizes)
        submit(t)

    def feedback(self, t):
        if t.getStatus() != usb1.TRANSFER_COMPLETED:
            return
        for st, b in t.iterISO():
            if st != usb1.TRANSFER_COMPLETED:
                self.errors[f"feedback {st}"] += 1
                continue
            self.fb[len(b)] += 1
            if len(b) == 4:
                v = int.from_bytes(b, "little")
                self.fb_values.append(v)
                # As the Linux driver: ignore what is far off.
                if abs(v - self.nominal) < self.nominal // 8:
                    self.value = v
        submit(t)


class In:
    def __init__(self):
        self.lens = collections.Counter()
        self.errors = collections.Counter()
        self.expect = None
        self.bad = 0
        self.samples = 0
        self.first = self.last = 0.0

    def done(self, t):
        if t.getStatus() != usb1.TRANSFER_COMPLETED:
            self.errors[f"transfer {t.getStatus()}"] += 1
            return
        now = time.monotonic()
        self.first = self.first or now
        self.last = now
        for st, b in t.iterISO():
            if st != usb1.TRANSFER_COMPLETED:
                self.errors[f"packet {st}"] += 1
                continue
            self.lens[len(b) // 2] += 1
            self.samples += len(b) // 2
            for i in range(0, len(b) - 1, 2):
                v = b[i] | b[i + 1] << 8
                if self.expect is not None and v != self.expect:
                    self.bad += 1
                self.expect = (v + 1) & 0xFFFF
        submit(t)


def cancel(t):
    """Cancel a transfer; one that has just completed is not an error."""
    if t.isSubmitted():
        try:
            t.cancel()
        except usb1.USBErrorNotFound:
            pass


def share(h, seconds):
    global stopping
    got = {INT_A: [], INT_B: []}
    wrong = 0
    end = time.monotonic() + seconds
    pending = []

    def cb(t):
        nonlocal wrong
        if t.getStatus() == usb1.TRANSFER_COMPLETED:
            b = bytes(t.getBuffer()[: t.getActualLength()])
            ep = t.getEndpoint()
            if len(b) != 8 or b[0] != ep:
                wrong += 1
                print(f"  EP {ep:#04x} got {b.hex()}")
            got[ep].append(b[1] if len(b) > 1 else None)
            submit(t)

    h.claimInterface(IF_VENDOR)
    for ep in got:
        t = h.getTransfer()
        t.setInterrupt(ep, 8, callback=cb)
        t.submit()
        pending.append(t)
    while time.monotonic() < end:
        h.ctx.handleEventsTimeout(0.1)
    gaps = sum((b - a) % 256 != 1 for v in got.values() for a, b in zip(v, v[1:]))
    print(f"share: {len(got[INT_A])} on 0x83, {len(got[INT_B])} on 0x84, wrong {wrong}, gaps {gaps}")
    stopping = True
    for t in pending:
        cancel(t)
    h.ctx.handleEventsTimeout(0.1)
    return bool(got[INT_A] and got[INT_B]) and wrong == 0 and gaps == 0


def stream(h, what, seconds, rate, feedback):
    global stopping
    ok = True
    transfers = []
    out = inp = None
    if what in ("in", "duplex"):
        inp = In()
        h.claimInterface(IF_CAPTURE)
        h.setInterfaceAltSetting(IF_CAPTURE, 1)
        for _ in range(TRANSFERS):
            t = h.getTransfer(iso_packets=PACKETS)
            t.setIsochronous(IN, 128 * PACKETS, callback=inp.done)
            transfers.append(t)
    if what in ("out", "duplex"):
        out = Out(rate, feedback)
        h.claimInterface(IF_PLAY)
        h.setInterfaceAltSetting(IF_PLAY, 1)
        for _ in range(TRANSFERS):
            t = h.getTransfer(iso_packets=PACKETS)
            data, sizes = out.packets()
            t.setIsochronous(OUT, data, callback=out.done, iso_transfer_length_list=sizes)
            transfers.append(t)
        for _ in range(2):
            t = h.getTransfer(iso_packets=PACKETS)
            t.setIsochronous(FB, 4 * PACKETS, callback=out.feedback)
            transfers.append(t)
    for t in transfers:
        t.submit()
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        h.ctx.handleEventsTimeout(0.1)
    if out:
        v = out.fb_values
        print(
            f"out: {out.n} frames, packets of {dict(out.sent)} frames, errors {dict(out.errors)}; "
            f"feedback {dict(out.fb)} (by length)"
            + (f", {min(v):#x}..{max(v):#x}, last {v[-1]:#x}, nominal {out.nominal:#x}" if v else "")
        )
        ok &= not out.errors and bool(v)
    if inp:
        dt = max(inp.last - inp.first, 0.001)
        print(
            f"in: {inp.samples} samples ({inp.samples / dt:.0f} Hz by this clock), lengths {dict(inp.lens)}, "
            f"errors {dict(inp.errors)}, ramp breaks {inp.bad} (only with `in ramp`)"
        )
        ok &= not inp.errors and inp.samples > 0
    stopping = True
    for t in transfers:
        cancel(t)
    while any(t.isSubmitted() for t in transfers):
        h.ctx.handleEventsTimeout(0.1)
    if out:
        h.setInterfaceAltSetting(IF_PLAY, 0)
    if inp:
        h.setInterfaceAltSetting(IF_CAPTURE, 0)
    return ok


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=["out", "in", "duplex", "share"])
    p.add_argument("--seconds", type=float, default=10)
    p.add_argument("--rate", type=int, default=48000, choices=[44100, 48000])
    p.add_argument("--no-feedback", action="store_true", help="send the nominal rate whatever the device says")
    a = p.parse_args()
    with usb1.USBContext() as ctx:
        dev = next((d for d in ctx.getDeviceIterator() if (d.getVendorID(), d.getProductID()) == (VID, PID)), None)
        if dev is None:
            sys.exit("no 1209:0001 on the bus")
        h = dev.open()
        if "bring-up (uac)" not in (h.getProduct() or ""):
            sys.exit(f"1209:0001 is {h.getProduct()!r}, not the uac bring-up image")
        h.ctx = ctx
        h.setAutoDetachKernelDriver(True)
        if a.what == "share":
            ok = share(h, a.seconds)
        else:
            ok = stream(h, a.what, a.seconds, a.rate, not a.no_feedback)
        h.close()
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
