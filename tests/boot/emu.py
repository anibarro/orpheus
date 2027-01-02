#!/usr/bin/env python3
"""The boot stages and the flash payloads on an emulated Cortex-M4.

`cargo xtask boot-emu` builds the files and runs this; it needs the Python
package `unicorn` (a test tool only: nothing of it is part of Orpheus).
Simulated: RAM, SPI0 with its FIFOs and transfer modes, and the flash chip
behind it (write enable, 4 KiB erase, page program that only clears bits,
busy status, power cuts). The mask ROM's three functions that lead back to
USB recovery are breakpoints. For the RAM monitor also the USB controller's
FIFOs, DMA channels and flags, with a host on the other side. What this cannot show: timing, clocks, and
whatever the real controller does differently.
"""
import os
import random
import re
import struct
import sys
import time
import zlib
from collections import deque
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from unicorn import UC_ARCH_ARM, UC_HOOK_CODE, UC_HOOK_MEM_INVALID, UC_HOOK_MEM_WRITE, UC_MODE_MCLASS, UC_MODE_THUMB, Uc, UcError
from unicorn.arm_const import UC_ARM_REG_LR, UC_ARM_REG_MSP, UC_ARM_REG_PC, UC_ARM_REG_PRIMASK, UC_ARM_REG_R0, UC_ARM_REG_R4, UC_ARM_REG_R11, UC_ARM_REG_R12, UC_CPU_ARM_CORTEX_M4

SIZE, SECTOR = 8 << 20, 0x1000
SPI = 0xC00A0000
JEDEC = b"\x5e\x40\x17"
ROM_ADFU, ROM_CALLS = 0x1144, (0x11D4, 0x1258)
LOAD, BUF = 0x11E000, 0x122000
S2_NOR, S2_RAM = 0x7DF400, 0x102400
OK, REFUSED, BAD_DATA, WRONG_CHIP, NO_STAGE2, FAILED, VERIFY = 0, 0xBAD, 0xBAD1, 0xBAD2, 0xBAD3, 0x7173, 0x7174
ARM, ARM0 = (struct.unpack("<I", m)[0] for m in (b"NRWR", b"NRW0"))
WRITE, ERASE, BITS, RESTORE = 1, 2, 3, 4
le = lambda *w: struct.pack(f"<{len(w)}I", *(x & 0xFFFFFFFF for x in w))
crc = zlib.crc32


class PowerCut(Exception):
    pass


class Flash:
    def __init__(self, data):
        self.d = bytearray(data)
        self.jedec = JEDEC
        self.wel = False
        self.busy = 0
        self.ops = []  # ("erase"|"program", address)
        self.cut = None  # tear this operation, then stop
        self.stuck = False  # a cell that does not take its program
        self.silent = False
        self.any_command = False  # the ROM also tries the chip as a NAND
        self.start()

    def start(self):
        self.cmd = bytearray()

    def write(self, b):
        self.cmd.append(b)

    def read(self):
        c = self.cmd
        if self.silent:
            return 0xFF
        op = c[0] if c else 0
        n = getattr(self, "n", 0)
        self.n = n + 1
        if op == 0x9F:
            return self.jedec[n % 3]
        if op == 0x05:
            if self.busy:
                self.busy -= 1
                return 1
            return 2 if self.wel else 0
        if op == 0x35:
            return 0x42  # QE, and CMP for the test to see
        if op == 0x03 and len(c) == 4:
            assert not self.busy, "read while busy"
            return self.d[(int.from_bytes(c[1:4], "big") + n) % SIZE]
        return 0

    def deselect(self):
        c, self.cmd, self.n = self.cmd, bytearray(), 0
        if not c:
            return
        op = c[0]
        if op == 0x06:
            self.wel = True
        elif op in (0x20, 0x02):
            a = int.from_bytes(c[1:4], "big")
            if not self.wel or self.busy or len(c) < 4 or (op == 0x20) != (len(c) == 4):
                raise AssertionError(f"bad write command {c[:4].hex()} wel={self.wel}")
            self.wel, self.busy = False, 3
            torn = self.cut == len(self.ops)
            self.ops.append(("erase" if op == 0x20 else "program", a))
            if op == 0x20:
                a &= ~0xFFF
                self.d[a : a + (SECTOR // 2 if torn else SECTOR)] = b"\xff" * (SECTOR // 2 if torn else SECTOR)
            else:
                body = c[4:]
                for i, b in enumerate(body[: len(body) // 2] if torn else body):
                    p = (a & ~0xFF) | ((a + i) & 0xFF)
                    self.d[p] &= b
                if self.stuck:
                    self.d[a] ^= 0xFF
            if torn:
                raise PowerCut
        else:
            assert self.any_command or op in (0x03, 0x05, 0x35, 0x9F, 0xAB, 0xFF, 0x0B), f"unexpected flash command {op:#x}"


class Player:
    """RAM, SPI0 and the flash; `run` starts code and says how it ended."""

    def __init__(self, flash, spi_ctl=0x8000_1138, drop_first=True, seed=None, rom=False):
        """`seed`: RAM, core registers and peripheral registers as after a
        start from power-off: anything. `rom`: SPI0 works already, as the
        ROM leaves it when it has just read the record."""
        self.f = flash
        self.rnd = random.Random(seed) if seed is not None else None
        self.u = u = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
        u.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_M4)
        u.mem_map(0, 0x10000)
        u.mem_map(0x100000, 0x38000)
        u.mem_map(0x158000, 0x8000)
        u.mem_map(0xE0000000, 0x100000)
        u.mem_write(0x100000, b"\xa5" * 0x38000)
        self.regs = {}
        if self.rnd:
            u.mem_write(0x100000, self.rnd.randbytes(0x38000))
            for r in range(UC_ARM_REG_R0, UC_ARM_REG_R12 + 1):
                u.reg_write(r, self.rnd.getrandbits(32))
        if rom:
            self.regs.update({0: 0x40, 0x1008: 0x40, **{0x1C0034 + 4 * i: 0x3027 for i in range(4)}})
        u.mmio_map(0xC0000000, 0x9F000, self.rd, None, self.wr, None)
        u.mmio_map(0xC00A0000, 0x1000, self.spi_rd, None, self.spi_wr, None)
        u.mmio_map(0xC00A1000, 0x200000 - 0xA1000, self.rd2, None, self.wr2, None)
        self.ctl = spi_ctl  # as the ROM's last attempt may leave it
        self.rx_left = 0
        self.drop_first = self.drop = drop_first
        self.dead_spi = False
        self.polls = 0
        self.exc = None
        self.usb = None
        self.rom = []
        for a in ROM_CALLS:
            u.mem_write(a, b"\x70\x47")  # bx lr
        u.hook_add(UC_HOOK_CODE, self.code, begin=0, end=0xFFFF)
        u.hook_add(UC_HOOK_CODE, self.stage2, begin=S2_RAM + 0x10, end=S2_RAM + 0x10)
        self.stop_at = None
        u.hook_add(UC_HOOK_MEM_INVALID, self.bad)

    def bad(self, u, kind, addr, size, value, _):
        self.fail(AssertionError(f"access to {addr:#x} from {u.reg_read(UC_ARM_REG_PC):#x}"))
        return False

    def fail(self, e):
        self.exc = self.exc or e
        self.u.emu_stop()

    def code(self, u, addr, size, _):
        if addr in ROM_CALLS or addr == ROM_ADFU:
            self.rom.append(addr)
            if addr == ROM_ADFU:
                u.emu_stop()
        else:
            self.fail(AssertionError(f"ran into the ROM at {addr:#x}"))

    def stage2(self, u, *_):
        # The emulator stops at `yield` (stage 2's delay loops): a nop.
        self.stage2_bytes = b = self.read(S2_RAM, 0x400)
        hw = [0xBF00 if h == 0xBF10 else h for h in struct.unpack("<512H", b)]
        self.write(S2_RAM, struct.pack("<512H", *hw))

    def reg(self, off):
        if off == 0x10050:
            return 0x2E7  # key ADC (stage 2): no key held
        if self.rnd and off not in self.regs:
            self.regs[off] = self.rnd.getrandbits(32)
        return self.regs.get(off, 0)

    def rd(self, u, off, size, _):
        return self.reg(off)

    def wr(self, u, off, size, v, _):
        # An SPI0 reset clears its registers and the chip select state.
        if off == 0 and self.regs.get(0, 0) & 0x40 and not v & 0x40:
            self.ctl, self.drop = 0, self.drop_first
        self.regs[off] = v

    def rd2(self, u, off, size, _):
        if self.usb and 0 <= off - 0x9F000 < 0x400:
            return self.usb.rd(off - 0x9F000)
        return self.reg(off + 0xA1000)

    def wr2(self, u, off, size, v, _):
        if self.usb and 0 <= off - 0x9F000 < 0x400:
            try:
                self.usb.wr(off - 0x9F000, v)
            except AssertionError as e:
                self.fail(e)
            return
        self.regs[off + 0xA1000] = v

    def ready(self):
        r = self.regs
        pins = all(r.get(0x1C0034 + 4 * i) == 0x3027 for i in range(4))
        return not self.dead_spi and r.get(0, 0) & 0x40 and r.get(0x1008, 0) & 0x40 and pins

    def spi_rd(self, u, off, size, _):
        if off == 0:
            return self.ctl
        if off == 4:
            self.polls += 1
            if not self.ready():
                return 0x44  # busy, nothing received, TX never empty
            return 0x10 | (0 if self.ctl & 3 == 1 and self.rx_left else 4)
        if off == 0xC and self.ctl & 3 == 1 and self.rx_left:
            self.rx_left -= 1
            if self.drop:
                return 0
            b = self.f.read()
            return b ^ 0x5A if self.ctl & 0x1000 else b  # descrambler left on
        return 0

    def spi_wr(self, u, off, size, v, _):
        try:
            if off == 0:
                if self.ctl & 8 and not v & 8:
                    self.f.start()
                if not self.ctl & 8 and v & 8:
                    if self.drop and self.f.cmd and self.f.cmd[0] in (0x03, 0x9F, 0x05):
                        self.drop = False
                        self.f.start()
                    elif not self.ready():
                        self.f.start()
                    else:
                        self.f.deselect()
                self.ctl = v
            elif off == 8 and self.ctl & 3 == 2 and not self.ctl & 8:
                self.f.write(v & 0xFF)
            elif off == 0x10:
                self.rx_left = v
        except (PowerCut, AssertionError) as e:
            self.fail(e)

    def run(self, at, sp, stop_at=None):
        self.rom, self.exc = [], None
        self.u.reg_write(UC_ARM_REG_MSP, sp)
        try:
            self.u.emu_start(at | 1, stop_at or 0xFFFFFFFE, timeout=LIMIT * 1_000_000)
        except UcError as e:
            self.exc = self.exc or e
        if self.exc:
            raise self.exc
        pc = self.u.reg_read(UC_ARM_REG_PC)
        if self.rom[-1:] == [ROM_ADFU]:
            assert tuple(self.rom) == ROM_CALLS + (ROM_ADFU,), self.rom
            assert not self.u.reg_read(UC_ARM_REG_PRIMASK) & 1, "interrupts left masked"
            return "recovery"
        if stop_at is not None and pc == stop_at & ~1:
            return "reached"
        raise AssertionError(f"hangs at {pc:#x} after {self.polls:,} polls")

    def write(self, a, b):
        self.u.mem_write(a, bytes(b))

    def read(self, a, n):
        return bytes(self.u.mem_read(a, n))


class Usb:
    """The controller as the ROM's recovery mode leaves it, and the host's
    side of the cable. Any register that would disturb the connection fails
    the test."""

    # GIMR..GIMR2 may be written; the flags are write-1-to-clear.
    MASKS = (0x130, 0x134, 0x138, 0x13C)

    def __init__(self, player):
        self.p = player
        self.r = {}
        self.out = deque()  # packets the host sends; the first is in FIFO 2
        self.got = bytearray()  # what the host has received
        self.reading = True
        self.stat = 0
        self.late = {}  # a running DMA: channel -> polls until done
        self.lag = 0  # the OUT flag outlives its packet for a moment
        self.idle = 0
        self.stop_idle = 60
        self.bus = 0  # GISR2
        self.stay = 0  # bits of it that come back after being cleared
        self.setup = None
        self.ep0 = bytearray()
        self.cx = None
        self.toggles = []

    def rd(self, o):
        if o == 0x144:
            return 1 if self.setup else 0
        if o == 0x14C:
            return self.bus | self.stay
        if o == 0x148:
            if self.lag:
                self.lag -= 1
                return 0x20
            if not self.out:
                self.idle += 1
                if self.idle > self.stop_idle and not self.late:
                    self.p.u.emu_stop()
                return 0
            return 0x10 if len(self.out[0]) == 512 else 0x20
        if o == 0x1B8:
            return len(self.out[0]) if self.out and not self.lag else 0
        if o == 0x328:
            for k in list(self.late):
                if k == 1 and not self.reading:
                    self.idle += 1
                    if self.idle > self.stop_idle and not self.out:
                        self.p.u.emu_stop()
                    continue
                self.late[k] -= 1
                if self.late[k] <= 0:
                    self.finish(k)
            return self.stat
        return self.r.get(o, 0)

    def finish(self, k):
        del self.late[k]
        ctl, at = self.r[0x300 + 8 * k], self.r[0x304 + 8 * k]
        n, to_host = ctl >> 8, ctl >> 1 & 1
        assert at % 4 == 0 and 0x118000 <= at and at + n <= 0x11C000, f"DMA at {at:#x}+{n:#x}"
        self.stat |= 1 << k
        if k == 0 and to_host:
            self.ep0 += self.p.read(at, n)
        elif k == 0:
            assert n == 8 and self.setup
            self.p.write(at, self.setup)
            self.setup = None
        elif to_host:
            assert k == 1 and n
            self.got += self.p.read(at, n)
        else:
            assert k == 3 and self.out and len(self.out[0]) == n, "DMA length is not the packet's"
            self.p.write(at, self.out.popleft())
            self.lag = 3

    def wr(self, o, v):
        self.idle = 0
        if o == 0x328:
            self.stat &= ~v
        elif o == 0x14C:
            self.bus &= ~v
        elif o == 0x120:
            self.cx = v & 5
        elif o == 0x330:
            if not v & 1:
                self.late.clear()
            self.r[o] = v
        elif o in (0x300, 0x304, 0x308, 0x30C, 0x318, 0x31C):
            self.r[o] = v
            if o % 8 == 0 and v & 1:
                assert self.r.get(0x330) == 1
                self.late[(o - 0x300) // 8] = 3
        elif o in (0x160, 0x184):
            if v & 0x1000:
                self.toggles.append(o)
            self.r[o] = v
        elif o == 0x1B8 and v & 0x1000:
            if self.out:
                self.out.popleft()
        elif o == 0x1B0 and v & 0x1000:
            pass
        else:
            assert o in self.MASKS, f"USB register {o:#x} written: {v:#x}"
            self.r[o] = v


class Link:
    """A host talking to the monitor on one connection."""

    def __init__(self, flash):
        self.p = p = Player(flash)
        p.usb = self.usb = Usb(p)
        self.usb.bus = 7  # left over from the ROM's enumeration
        p.write(0x118000, FILES["monitor"])
        p.u.reg_write(UC_ARM_REG_MSP, 0x100F00)
        self.pc = 0x118000
        assert self.go() == "waits"

    def go(self, seconds=100):
        p = self.p
        p.rom, p.exc, self.usb.idle = [], None, 0
        try:
            p.u.emu_start(self.pc | 1, 0xFFFFFFFE, timeout=seconds * 1_000_000)
        except UcError as e:
            p.exc = p.exc or e
        if p.exc:
            raise p.exc
        self.pc = p.u.reg_read(UC_ARM_REG_PC)
        if p.rom[-1:] == [ROM_ADFU]:
            return "recovery"
        assert 0x118000 <= self.pc < 0x119000, f"stopped at {self.pc:#x}"
        return "waits"

    def send(self, sub, n, addr, out=b"", want=0, cdb0=0xCD, tag=5):
        cdb = struct.pack("<BIII", cdb0, sub, n, addr).ljust(16, b"\0")
        cbw = struct.pack("<4sIIBBB", b"USBC", tag, len(out) or want, 0x80 if want else 0, 0, 16) + cdb
        self.usb.out.append(cbw)
        self.usb.out.extend(out[i : i + 512] for i in range(0, len(out), 512))

    def answer(self, tag=5):
        b, self.usb.got = bytes(self.usb.got), bytearray()
        assert len(b) >= 13 and b[-13:-1] == struct.pack("<4sII", b"USBS", tag, 0), b[-20:]
        return b[-1], b[:-13]

    def cmd(self, *a, **kw):
        self.send(*a, **kw)
        assert self.go() == "waits"
        return self.answer(kw.get("tag", 5))

    def write(self, at, b):
        for i in range(0, len(b), 0x10000):
            assert self.cmd(0x13, len(b[i : i + 0x10000]), at + i, out=b[i : i + 0x10000]) == (0, b"")

    def read(self, at, n):
        s, b = self.cmd(0x93, n, at, want=n)
        assert s == 0 and len(b) == n
        return b

    def run(self, name, words, args, report, n, data=b""):
        if data:
            self.write(BUF, data)
        self.write(LOAD, FILES[name])
        self.write(report, bytes(4 * n))
        self.write(args, le(*words))
        assert self.cmd(0x31, 0, LOAD) == (0, b"")
        return struct.unpack(f"<{n}I", self.read(report, 4 * n))


# ------------------------------------------------------------------ helpers

D = Path(sys.argv[1] if len(sys.argv) > 1 else "target/orpheus/install")
FILES = {n: (D / f"{n}.bin").read_bytes() for n in ("monitor", "norread", "norwrite", "norwrite0", "ramtest", "stage1", "stage2")}


def noise(n, seed=1):
    out, x = bytearray(), seed
    while len(out) < n:
        x = (x * 1103515245 + 12345) & 0x7FFFFFFF
        out += struct.pack("<H", x >> 12 & 0xFFFF)
    return bytes(out[:n])


STOCK = bytearray(noise(0x20000) * 64)
STOCK[0x762000:0x7E0000] = b"\xff" * 0x7E000
STOCK[:4] = b"\x76\x22\x6f\x23"
STOCK = bytes(STOCK)


def stock(**at):
    f = Flash(STOCK)
    for a, b in at.items():
        a = int(a[1:], 16)
        f.d[a : a + len(b)] = b
    return f


def payload(p, name, words, args, report, n, data=b""):
    p.write(BUF, data)
    p.write(LOAD, FILES[name])
    p.write(report, bytes(4 * n))
    p.write(args, le(*words))
    # The ROM's own stack while its USB mode runs.
    assert p.run(LOAD, 0x100F00) == "recovery"
    return struct.unpack(f"<{n}I", p.read(report, 4 * n))


def writer(p, name, op, addr, length, data=b"", arm=None, spoil=None):
    w = [arm or (ARM0 if name == "norwrite0" else ARM), op, addr, length, crc(data) if data else 0]
    w.append(crc(le(*w)))
    if spoil is not None:
        w[spoil] ^= 4
    r = payload(p, name, w, 0x121F00, 0x121F40, 8, data)
    assert r[0] == struct.unpack("<I", b"NRWD")[0], "no report"
    assert p.read(0x121F00, 4) == bytes(4), "the arguments would work twice"
    return r[1:]


def changed(f, base=STOCK):
    return [a for a in range(0, SIZE, SECTOR) if f.d[a : a + SECTOR] != base[a : a + SECTOR]]


def refused(name, want, op, addr, length, data=b"", flash=None, **kw):
    f = flash or stock()
    before = bytes(f.d)
    r = writer(Player(f), name, op, addr, length, data, **kw)
    assert r[0] == want, f"{name} {op} {addr:#x}+{length:#x}: {r[0]:#x}, expected {want:#x}"
    assert not f.ops and f.d == before, "something was written"


def slot():
    """A small slot image that stage 2 accepts (`orpheus_proto::slot`)."""
    body = noise(0x900, 9)
    h = bytearray(128)
    h[:4] = b"YFW1"
    struct.pack_into("<I", h, 4, 1)
    struct.pack_into("<5I", h, 0x10, 0x1000, len(body), 0x100000, 0x100101, sum(body))
    return bytes(h).ljust(0x1000, b"\xff") + body


INFO, SEEN = 0x137FFC, 0x137CFC  # orpheus_proto::mailbox, ::bootrec
HUNG, NO_STAGE2_INFO = 0x4209, 0x420A  # upper half: why stage 1 went to recovery


def start(f, ram=None, hang_at=None, **kw):
    """What the ROM does with a plain record in sector 0, then ours. `ram`:
    the player before a watchdog reset; SRAM0 keeps its content. `hang_at`:
    the code gets no further than this address."""
    rec = bytes(f.d[:512])
    hw = struct.unpack("<256H", rec)
    if rec[2] != 0xA5 or rec[3] != 1 or hw[0] != (sum(hw[1:]) + 0x1234) & 0xFFFF:
        return "no record", None
    p = Player(f, **kw)
    if ram:
        p.write(0x100000, ram.read(0x100000, 0x38000))
    p.write(0x101000, rec)
    if hang_at is not None:
        p.hung = False

        def stop(u, *_):
            p.hung = True
            u.emu_stop()

        p.u.hook_add(UC_HOOK_CODE, stop, begin=hang_at, end=hang_at)
        try:
            how = p.run(0x101010, 0x101B18, stop_at=0x100100)
        except AssertionError:
            if not p.hung:
                raise
        if p.hung:
            # The emulator does not stop inside an IT block.
            assert p.u.reg_read(UC_ARM_REG_PC) == hang_at, "IT block"
            return "hangs", p
        return how, p
    return p.run(0x101010, 0x101B18, stop_at=0x100100), p


# -------------------------------------------------------------------- tests


def t_reader():
    for addr, n in ((0, 0x1000), (0x7FF000, 0x1000), (0x7DF3F0, 0x30)):
        f = stock()
        p = Player(f)
        r = payload(p, "norread", (addr, n, BUF), 0x11F800, 0x11F840, 8)
        got = p.read(BUF, n)
        assert r[7] == 0x4200 and r[1:6] == (0, addr, n, 0x17405E, crc(got)) and got == STOCK[addr : addr + n] and not f.ops


def t_write():
    f, p = stock(), None
    p = Player(f)
    d = bytearray(noise(0x3000, 5))
    d[0x1000:0x2000] = STOCK[0x301000:0x302000]  # already there
    d[0x2100:0x2F00] = b"\xff" * 0xE00
    r = writer(p, "norwrite", WRITE, 0x300000, 0x3000, bytes(d))
    assert r == (OK, 0x300000, 0x3000, 0x17405E, crc(d), 2, 16 + 2), r
    assert f.d[0x300000:0x303000] == d and changed(f) == [0x300000, 0x302000]
    # Again: nothing to do. Then an erase, and bits.
    n = len(f.ops)
    assert writer(p, "norwrite", WRITE, 0x300000, 0x3000, bytes(d))[5:] == (0, 0) and len(f.ops) == n
    r = writer(p, "norwrite", ERASE, 0x300000, 0x2000)
    assert r[0] == OK and r[5:] == (2, 0) and f.d[0x300000:0x302000] == b"\xff" * 0x2000
    r = writer(p, "norwrite", ERASE, 0x300000, 0x2000)
    assert r[0] == OK and r[5:] == (0, 0)
    r = writer(p, "norwrite", BITS, 0x300010, 4, b"\0\0\0\x0f")
    assert r[0] == OK and r[5:] == (0, 1) and f.d[0x300010:0x300014] == b"\0\0\0\x0f"
    n = len(f.ops)
    assert writer(p, "norwrite", BITS, 0x300010, 4, b"\0\0\x01\x0f")[0] == REFUSED and len(f.ops) == n
    # A blank sector is programmed without an erase; the last allowed one.
    r = writer(p, "norwrite", WRITE, 0x7DF000, 0x1000, noise(0x1000, 3))
    assert r[0] == OK and r[5:] == (0, 16)


def t_write_most():
    f = stock()
    d = noise(0x10000, 8)
    r = writer(Player(f), "norwrite", WRITE, 0x1000, 0x10000, d)
    assert r[0] == OK and f.d[0x1000:0x11000] == d and changed(f) == list(range(0x1000, 0x11000, SECTOR))


def t_write_refusals():
    d = noise(0x1000, 5)
    for addr, n in ((0, 0x1000), (0x7E0000, 0x1000), (0x7DF000, 0x2000), (0x1100, 0x1000), (0x1000, 0), (0x1000, 0x11000)):
        refused("norwrite", REFUSED, WRITE, addr, n, (d * 17)[:n])
        refused("norwrite", REFUSED, ERASE, addr, n)
    refused("norwrite", REFUSED, BITS, 0, 4, b"\0" * 4)
    refused("norwrite", REFUSED, BITS, 0x7E0000, 4, b"\0" * 4)
    refused("norwrite", REFUSED, RESTORE, 0x1000, 0x1000, d)
    refused("norwrite", REFUSED, WRITE, 0x1000, 0x1000, d, arm=ARM0)
    for i in (1, 2, 3, 4, 5):
        refused("norwrite", REFUSED, WRITE, 0x1000, 0x1000, d, spoil=i)
    # Data damaged on the way.
    f = stock()
    p = Player(f)
    w = [ARM, WRITE, 0x1000, 0x1000, crc(d) ^ 1]
    r = payload(p, "norwrite", w + [crc(le(*w))], 0x121F00, 0x121F40, 8, d)
    assert r[1] == BAD_DATA and not f.ops
    f = stock()
    f.jedec = b"\xef\x40\x17"
    refused("norwrite", WRONG_CHIP, WRITE, 0x1000, 0x1000, d, flash=f)
    f = stock()
    p = Player(f)
    p.dead_spi = True
    assert writer(p, "norwrite", WRITE, 0x1000, 0x1000, d)[0] == WRONG_CHIP and not f.ops


def t_bad_cell():
    f = stock()
    f.stuck = True
    r = writer(Player(f), "norwrite", WRITE, 0x1000, 0x1000, noise(0x1000, 5))
    assert r[0] == VERIFY and changed(f) == [0x1000]
    f = stock(x7df400=FILES["stage2"])
    f.stuck = True
    r = writer(Player(f), "norwrite0", WRITE, 0, 0x1000, FILES["stage1"] + STOCK[0x200:0x1000])
    assert r[0] == VERIFY and r[5] == 3 and changed(f) == [0, 0x7DF000], r


def t_sector0():
    ours = FILES["stage1"] + STOCK[0x200:0x1000]
    f = stock(x7df400=FILES["stage2"])
    r = writer(Player(f), "norwrite0", WRITE, 0, 0x1000, ours)
    assert r == (OK, 0, 0x1000, 0x17405E, crc(ours), 1, 16), r
    assert f.d[:0x1000] == ours and changed(f) == [0, 0x7DF000]
    assert f.ops[-1] == ("program", 0), "the record's own page comes last"
    r = writer(Player(f), "norwrite0", RESTORE, 0, 0x1000, STOCK[:0x1000])
    assert r[0] == OK and f.d[:0x1000] == STOCK[:0x1000]
    # Refusals: no stage 2, a damaged one, a record that would not start.
    refused("norwrite0", NO_STAGE2, WRITE, 0, 0x1000, ours)
    bad = bytearray(FILES["stage2"])
    bad[0x155] ^= 1
    refused("norwrite0", NO_STAGE2, WRITE, 0, 0x1000, ours, flash=stock(x7df400=bytes(bad)))
    bad = bytearray(ours)
    bad[0x55] ^= 1
    s2 = dict(x7df400=FILES["stage2"])
    refused("norwrite0", BAD_DATA, WRITE, 0, 0x1000, bytes(bad), flash=stock(**s2))
    refused("norwrite0", BAD_DATA, WRITE, 0, 0x1000, STOCK[:0x1000], flash=stock(**s2))
    refused("norwrite0", BAD_DATA, RESTORE, 0, 0x1000, b"\xff" * 0x1000, flash=stock(**s2))
    refused("norwrite0", REFUSED, WRITE, 0x1000, 0x1000, ours, flash=stock(**s2))
    refused("norwrite0", REFUSED, WRITE, 0, 0x2000, ours * 2, flash=stock(**s2))
    refused("norwrite0", REFUSED, ERASE, 0, 0x1000, flash=stock(**s2))
    refused("norwrite0", REFUSED, WRITE, 0, 0x1000, ours, arm=ARM, flash=stock(**s2))


def t_sector0_cuts():
    """Power lost in any step of a boot-record write: either the ROM finds no
    record (and goes on to USB recovery) or the whole new one is there."""
    ours = FILES["stage1"] + STOCK[0x200:0x1000]
    for cut in range(18):
        f = stock(x7df400=FILES["stage2"])
        f.cut = cut
        try:
            r = writer(Player(f), "norwrite0", WRITE, 0, 0x1000, ours)
            assert cut == 17 and r[0] == OK
        except PowerCut:
            f.cut = None
            f.busy = 0
            assert start(f)[0] == "no record", f"cut {cut}"
            assert writer(Player(f), "norwrite0", WRITE, 0, 0x1000, ours)[0] == OK
        assert f.d[:0x1000] == ours


def t_boot():
    """Stage 1, stage 2, firmware, from any state the ROM may leave SPI0 in."""
    for ctl in (0x138, 0x8000_1138, 0xFFFF_FFFF, 0x1130, 0):
        for drop in (True, False):
            f = stock(x0=FILES["stage1"], x7df400=FILES["stage2"], x1000=slot())
            how, p = start(f, spi_ctl=ctl, drop_first=drop)
            assert p.stage2_bytes == FILES["stage2"]
            assert how == "reached" and p.read(0x100000, 0x900) == noise(0x900, 9), (hex(ctl), drop, how)
            assert not f.ops
    # No slot: stage 2 goes to recovery; a stage 2 without a sum still starts.
    old = bytearray(FILES["stage2"])
    old[4:8] = bytes(4)
    f = stock(x0=FILES["stage1"], x7df400=bytes(old))
    f.d[0x1000:0x1004] = f.d[0x200000:0x200004] = b"\xff" * 4
    how, p = start(f)
    assert how == "recovery" and p.read(0x137FFC, 4) != b"\xa5" * 4, "stage 2 decided"


LIMIT = 50  # seconds before a run counts as a hang
COLD = 40  # starts from power-off, each with other contents


def damaged_stage2s():
    """Stage 2 as a fault could leave it: name, bytes."""
    good = FILES["stage2"]
    yield "blank", b"\xff" * 0x400
    yield "zero", bytes(0x400)
    yield "magic", bytes([good[0] ^ 1]) + good[1:]
    yield "second half blank", good[:0x200] + b"\xff" * 0x200
    yield "one bit of the code", good[:0x40] + bytes([good[0x40] ^ 4]) + good[0x41:]


def t_cold_start():
    """From power-off RAM, core and peripheral registers hold anything: the
    result is the same each time."""
    for seed in range(COLD):
        ctl = random.Random(seed).getrandbits(32)
        f = stock(x0=FILES["stage1"], x7df400=FILES["stage2"], x1000=slot())
        how, p = start(f, seed=seed, rom=seed % 2 == 0, spi_ctl=ctl)
        assert how == "reached" and p.read(0x100000, 0x900) == noise(0x900, 9) and not f.ops, seed
        for name, s2 in damaged_stage2s():
            f = stock(x0=FILES["stage1"], x7df400=s2, x1000=slot())
            how, p = start(f, seed=seed, spi_ctl=ctl)
            assert how == "recovery" and not hasattr(p, "stage2_bytes"), (seed, name)
        f = stock(x0=FILES["stage1"], x7df400=FILES["stage2"])
        f.silent = True
        assert start(f, seed=seed, spi_ctl=ctl)[0] == "recovery"


def executed(f):
    """The addresses a good start runs, in order: stage 1, stage 2."""
    seen = {}
    orig = Player.run

    def run(self, *a, **kw):
        self.u.hook_add(UC_HOOK_CODE, lambda u, at, *_: seen.setdefault(at), begin=0x101000, end=0x15FFFF)
        return orig(self, *a, **kw)

    Player.run = run
    try:
        assert start(f)[0] == "reached"
    finally:
        Player.run = orig
    return [a for a in seen if a != 0x100100]


def in_it_block(a):
    """Whether an IT instruction makes the one at `a` conditional."""
    code, base = (FILES["stage2"], S2_RAM) if a >= S2_RAM else (FILES["stage1"], a & ~0xFFF)
    if a >= 0x103000:
        return False
    for back in (2, 4, 6, 8):
        o = a - base - back
        h = struct.unpack_from("<H", code, o)[0] if o >= 0 else 0
        if h >> 8 == 0xBF and h & 0xF and 4 - (h & -h & 0xF).bit_length() + 1 >= back // 4 + (back % 4 > 0):
            return True
    return False


def t_hang_guard():
    """The boot code hangs at any one of its instructions, at every start.
    The watchdog the ROM has armed resets the player; from the mark on, the
    second start goes to USB recovery, and a hang while the firmware is
    loaded ends there through stage 2's counter."""
    good = dict(x0=FILES["stage1"], x7df400=FILES["stage2"], x1000=slot())
    at = executed(stock(**good))
    assert len(at) > 300 and at[0] == 0x101010
    unguarded, skipped = [], 0
    for a in at:
        if in_it_block(a):
            skipped += 1
            continue
        f, p, ways = stock(**good), None, []
        while len(ways) < 5 and ways[-1:] != ["recovery"]:
            how, p = start(f, ram=p, hang_at=a)
            ways.append(how)
        if ways[-1] != "recovery":
            unguarded.append(a)
            continue
        info = struct.unpack("<I", p.read(INFO, 4))[0]
        assert (len(ways), info >> 16) == (2, HUNG) or (info >> 16 == 0x4205 and len(ways) == 4), (hex(a), ways, hex(info))
        # Once out of recovery the player starts as ever.
        assert start(f, ram=p)[0] == "reached" and not f.ops
    # What is left: moving the record, and the instructions up to the mark.
    i = [at.index(a) for a in unguarded]
    assert i == list(range(len(i))) and len(i) < 30, [hex(a) for a in unguarded]
    # Where `xtask dev stage1-ramtest --hang` puts its loop: after the mark.
    loop = [o for o in range(16, 512, 2) if FILES["stage1"][o : o + 2] == b"\x03\x27"]
    assert len(loop) == 1 and at.index(0x102000 + loop[0]) >= len(i), loop
    print(f"    {len(at)} instructions, {len(i)} before the mark, {skipped} in IT blocks not tried")


def t_hang_guard_leaves_other_starts_alone():
    f = stock(x0=FILES["stage1"], x7df400=FILES["stage2"], x1000=slot())
    # Restart after restart, with the RAM as the start before left it.
    p = None
    for _ in range(4):
        how, p = start(f, ram=p)
        assert how == "reached"
        p.write(0x137FF8, le(0))  # a healthy firmware clears the counter
    # Asked for recovery: stage 2 still tells which start came before.
    p.write(0x137FF4, b"ADFU")
    how, p = start(f, ram=p)
    assert how == "recovery" and p.read(INFO, 4) == le(0x42040100)
    # The mark alone, without a start since power-on, means nothing.
    p.write(SEEN, le(0))
    p.write(INFO, le(0x42080000))
    assert start(f, ram=p)[0] == "reached"
    # Power-on content never looks like a hang.
    for seed in range(COLD):
        assert start(f, seed=seed)[0] == "reached"
    # A stage 2 that hangs by itself (whole, with a good sum).
    s2 = bytearray(FILES["stage2"])
    s2[0x10:0x12] = b"\xfe\xe7"
    s2[4:8] = bytes(4)
    s2[4:8] = le(-sum(struct.unpack("<256I", s2)))
    f = stock(x0=FILES["stage1"], x7df400=bytes(s2), x1000=slot())
    how, p = start(f, hang_at=0x102410)
    assert how == "hangs"
    assert start(f, ram=p, hang_at=0x102410)[0] == "recovery"


def t_boot_record_on_stock():
    """`orpheus_host::writetest`'s boot test: the record in sector 0 before
    the original's own bytes, stage 2, no Orpheus: recovery, with traces."""
    for ctl in (0x138, 0x8000_1138, 0xFFFF_FFFF, 0x1130, 0):
        f = stock(x7df400=FILES["stage2"])
        f.d[:0x200] = FILES["stage1"]
        how, p = start(f, spi_ctl=ctl)
        assert how == "recovery" and not f.ops
        assert p.read(0x102080, 0x180) == FILES["stage1"][0x80:]
        assert p.stage2_bytes == FILES["stage2"]
        assert p.read(0x137FFC, 4) == le(0x42060000)


def t_boot_without_stage2():
    bad = [bytearray(FILES["stage2"]) for _ in range(4)]
    bad[0][0] ^= 1
    bad[1][0x3FF] ^= 0x80
    bad[2][4] ^= 1
    bad[3][0x200:] = b"\xff" * 0x200
    for s2 in [b"\xff" * 0x400, bytes(0x400), *map(bytes, bad)]:
        f = stock(x0=FILES["stage1"], x7df400=s2, x1000=slot())
        how, p = start(f)
        assert how == "recovery" and p.read(INFO, 4) == b"\xa5\xa5" + struct.pack("<H", NO_STAGE2_INFO)
        assert not hasattr(p, "stage2_bytes"), "stage 2 must not have run"
    # The flash or the controller does not answer: no hang.
    f = stock(x0=FILES["stage1"], x7df400=FILES["stage2"])
    p = Player(f)
    p.dead_spi = True
    p.write(0x101000, FILES["stage1"])
    assert p.run(0x101010, 0x101B18) == "recovery" and p.polls < 5_000_000
    f.silent = True
    assert start(f)[0] == "recovery"


def t_stage1_from_ram():
    """The exact record started from elsewhere in RAM, as a test on a player
    does before the record is ever written."""
    for at in (0x104000, 0x11E000):
        for s2, want in ((b"\xff" * 0x400, "recovery"), (FILES["stage2"], "reached")):
            p = Player(stock(x7df400=s2, x1000=slot()))
            p.write(at, FILES["stage1"])
            assert p.run(at + 0x10, 0x100F00, stop_at=0x100100) == want


def t_chain_from_ram():
    """`orpheus_host::writetest`'s chain: the record from RAM starts the
    stage 2 in the flash, which finds no Orpheus on a stock player."""
    f = stock(x7df400=FILES["stage2"])
    p = Player(f)
    p.write(LOAD, FILES["ramtest"])
    p.write(BUF, FILES["stage1"])
    p.write(0x121F00, le(struct.unpack("<I", b"RTST")[0], 1))
    p.write(0x137FF4, bytes(12))
    p.u.reg_write(UC_ARM_REG_LR, 0x108001)
    assert p.run(LOAD, 0x100F00, stop_at=0x108000) == "recovery" and not f.ops
    assert p.read(0x102080, 0x180) == FILES["stage1"][0x80:]
    assert p.stage2_bytes == FILES["stage2"]  # before this emulator shortens its waits
    assert p.read(0x137FF4, 12) == le(0, 0, 0x42060000), p.read(0x137FF4, 12).hex()


def t_ramtest():
    """`fw/payloads/ramtest`: start the record from RAM, return to the ROM."""
    back = 0x108000  # stands for the ROM's code after its call
    arm = struct.unpack("<I", b"RTST")[0]
    saved = [regs for regs in range(UC_ARM_REG_R4, UC_ARM_REG_R11 + 1)]

    def go(op, rec, armed=arm, **kw):
        f = stock(**kw)
        p = Player(f)
        p.write(LOAD, FILES["ramtest"])
        p.write(BUF, rec)
        p.write(0x121F40, bytes(24))
        p.write(0x121F00, le(armed, op))
        p.u.reg_write(UC_ARM_REG_LR, back | 1)
        for i, r in enumerate(saved):
            p.u.reg_write(r, 0x1000 + i)
        how = p.run(LOAD, 0x100F00, stop_at=back)
        assert not f.ops
        if how == "reached":
            assert [p.u.reg_read(r) for r in saved] == [0x1000 + i for i in range(8)], "registers lost"
            assert p.u.reg_read(UC_ARM_REG_MSP) == 0x100F00 and not p.u.reg_read(UC_ARM_REG_PRIMASK)
        return how, p

    how, p = go(1, FILES["stage1"])
    assert how == "recovery" and p.read(0x102000, 0x200) == FILES["stage1"]
    assert p.read(S2_RAM, 0x400) == b"\xff" * 0x400
    bad = bytearray(FILES["stage1"])
    bad[0x40] ^= 1
    for op, rec, armed in ((1, bytes(bad), arm), (1, FILES["stage1"], 0), (3, b"", arm)):
        how, p = go(op, rec, armed)
        assert how == "reached" and p.read(0x121F40, 4) == bytes(4)
    how, p = go(2, b"")
    r = struct.unpack("<6I", p.read(0x121F40, 24))
    assert how == "reached" and p.read(BUF + 0x1000, 0x1000) == STOCK[:0x1000]
    assert r[1:] == (0, back | 1, 0x100F00, 0x17405E, crc(STOCK[:0x1000])), r


def writer_words(op, addr, data, n=None, arm=ARM):
    w = [arm, op, addr, n or len(data), crc(data) if data else 0]
    return w + [crc(le(*w))]


def t_monitor_commands():
    k = Link(stock())
    ping = struct.pack("<4s3I", b"OMON", 1, 0, 0)
    assert k.cmd(0x7E, 16, 0, want=16) == (0, ping) and k.cmd(0x7E, 16, 0, want=16, tag=9) == (0, ping)
    for n in (1, 13, 31, 511, 512, 513, 0x1000, 0x1234, 0x10000):
        d = noise(n, n)
        k.write(BUF + 3, d)
        assert k.read(BUF + 3, n) == d and k.p.read(BUF + 2, 1) == b"\xa5" and k.p.read(BUF + 3 + n, 1) == b"\xa5"
        k.p.write(BUF, b"\xa5" * 0x10010)
    # Refused, and the connection goes on: its own memory, peripherals, the
    # ROM, another entry, the ROM's jump, a data stage that does not fit.
    before = k.p.read(0x118000, 0x1000)
    for a in (0x118000, 0x11BFE0, 0x117FFF, 0xC00A0000, 0x137C00):
        assert k.cmd(0x13, 0x300, a, out=b"x" * 0x300) == (1, b"")
    assert k.p.read(0x118000, 0x1000) == before
    for sub, n, a, want in ((0x93, 4, 0, 4), (0x93, 4, 0xC0020000, 4), (0x31, 0, 0x120000, 0), (0x93, 8, BUF, 4)):
        assert k.cmd(sub, n, a, want=want) == (1, b"")
    assert k.cmd(0x20, 0, LOAD) == (2, b"") and k.cmd(0x21, 0, LOAD) == (2, b"")
    assert k.cmd(0x7E, 16, 0, want=16) == (0, ping)
    # An empty packet and rubbish are dropped.
    k.usb.out.append(b"")
    k.usb.stop_idle = 3000
    assert k.go() == "waits"
    k.usb.out.clear()
    k.usb.out.append(b"rubbish")
    assert k.go() == "waits" and not k.usb.got and k.cmd(0x7E, 16, 0, want=16) == (0, ping)


def t_monitor_host_gives_up():
    k = Link(stock())
    ping = struct.pack("<4s3I", b"OMON", 1, 0, 0)
    d = noise(0x2000)
    k.write(BUF, d)
    # The page stops reading in the middle, then comes back.
    k.usb.reading = False
    k.send(0x93, 0x2000, BUF, want=0x2000)
    assert k.go() == "waits"
    k.send(0x7E, 16, 0, want=16, tag=6)
    k.usb.stop_idle = 3000
    assert k.go() == "waits"
    k.usb.reading = True
    assert k.go() == "waits" and k.answer(6) == (0, ping)
    # It stops writing in the middle.
    k.send(0x13, 0x1000, BUF, out=noise(0x1000, 4))
    while len(k.usb.out) > 4:
        k.usb.out.pop()
    k.send(0x7E, 16, 0, want=16, tag=7)
    assert k.go() == "waits" and k.answer(7) == (0, ping)


def t_monitor_control_and_bus():
    k = Link(stock())
    for req, cx, tog, data in (
        (b"\x02\x01\0\0\x81\0\0\0", 1, [0x160], b""),
        (b"\x02\x01\0\0\x02\0\0\0", 1, [0x184], b""),
        (b"\x80\x00\0\0\0\0\x02\0", 1, [], b"\0\0"),
        (b"\x80\x06\0\x03\0\0\xff\0", 4, [], b""),
    ):
        k.usb.setup, k.usb.cx, k.usb.toggles, k.usb.ep0 = req, None, [], bytearray()
        assert k.go() == "waits" and (k.usb.cx, k.usb.toggles, k.usb.ep0) == (cx, tog, data), req
    # A suspend that ends is no reason to leave; one that stays, or a bus
    # reset, leads to the ROM's recovery mode.
    k.usb.bus = 2
    assert k.go() == "waits"
    k.usb.bus = 4
    assert k.go() == "waits" and k.cmd(0x7E, 16, 0, want=16)[0] == 0
    k.usb.bus = 1
    assert k.go() == "recovery"
    k = Link(stock())
    k.usb.stay, k.usb.stop_idle = 2, 1 << 60
    assert k.go(seconds=600) == "recovery"


def t_monitor_restart():
    """The chip ignores a system reset request (a player, 2026-12-30): the
    restart must be the watchdog's, armed once and not fed again."""
    k = Link(stock())
    k.send(0, 0, 0, cdb0=0xB0)
    k.p.regs.pop(0x3001C, None)
    try:
        k.go(seconds=3)
    except AssertionError:
        pass
    assert k.answer() == (0, b"") and k.p.regs[0x3001C] == 0x11, k.p.regs.get(0x3001C)


def t_monitor_payloads():
    """Read, write, erase and the boot record in one connection."""
    f = stock()
    k = Link(f)
    r = k.run("norread", (0x7F0000, 0x10000, BUF), 0x11F800, 0x11F840, 8)
    assert r[1:6] == (0, 0x7F0000, 0x10000, 0x17405E, crc(STOCK[0x7F0000:])) and k.read(BUF, 0x10000) == STOCK[0x7F0000:]
    d = noise(0x2000, 8)
    r = k.run("norwrite", writer_words(WRITE, 0x300000, d), 0x121F00, 0x121F40, 8, d)
    assert r[1] == OK and f.d[0x300000:0x302000] == d
    r = k.run("norwrite", writer_words(ERASE, 0x300000, b"", 0x1000), 0x121F00, 0x121F40, 8)
    assert r[1] == OK and f.d[0x300000:0x301000] == b"\xff" * 0x1000
    s2 = b"\xff" * 0x400 + FILES["stage2"] + b"\xff" * 0x800
    r = k.run("norwrite", writer_words(WRITE, 0x7DF000, s2), 0x121F00, 0x121F40, 8, s2)
    assert r[1] == OK
    ours = FILES["stage1"] + STOCK[0x200:0x1000]
    r = k.run("norwrite0", writer_words(WRITE, 0, ours, arm=ARM0), 0x121F00, 0x121F40, 8, ours)
    assert r[1] == OK and changed(f) == [0, 0x300000, 0x301000, 0x7DF000]
    # Arguments work once.
    n = len(f.ops)
    assert k.cmd(0x31, 0, LOAD) == (0, b"") and len(f.ops) == n
    assert k.p.read(0x11BFE0, 4) == bytes(4)


def t_monitor_write_test():
    """The first write on a player: `orpheus_host::writetest`'s block."""
    f = stock()
    k = Link(f)
    d = bytes((i ^ (i >> 8) * 37) & 0xFF for i in range(SECTOR))
    r = k.run("norwrite", writer_words(WRITE, 0x763000, d), 0x121F00, 0x121F40, 8, d)
    assert r[1:] == (OK, 0x763000, SECTOR, 0x17405E, crc(d), 0, 16), r
    assert f.d[0x763000:0x764000] == d and changed(f) == [0x763000]
    r = k.run("norwrite", writer_words(ERASE, 0x763000, b"", SECTOR), 0x121F00, 0x121F40, 8)
    assert r[1] == OK and r[6:] == (1, 0) and f.d == STOCK and len(f.ops) == 17


def t_monitor_faults():
    """A payload that faults ends with a status; the emulator's part is the
    core's exception entry and return."""
    k = Link(stock())
    p = k.p
    k.write(LOAD, struct.pack("<HHHH", 0xB5F0, 0x4801, 0x6800, 0xBF00) + le(0x80000000) * 3)
    k.send(0x31, 0, LOAD)
    try:
        k.go()
        raise RuntimeError("no fault")
    except AssertionError as e:
        assert "access to 0x80000000" in str(e), e
    pc = LOAD + 4
    vt = struct.unpack("<I", p.read(0xE000ED08, 4))[0]
    handler = struct.unpack("<I", p.read(vt + 12, 4))[0]
    sp = p.u.reg_read(UC_ARM_REG_MSP) - 32
    assert 0x11A100 < sp < 0x11BFE0
    p.write(sp, le(0, 0, 0, 0, 0, 0, pc, 0x01000000))
    p.write(0xE000ED28, le(0x8200))
    p.u.reg_write(UC_ARM_REG_MSP, sp)
    p.u.reg_write(UC_ARM_REG_LR, 0xFFFFFFF9)
    p.exc = None
    try:
        p.u.emu_start(handler | 1, 0xFFFFFFF8, timeout=5_000_000)
    except UcError:
        pass
    assert p.u.reg_read(UC_ARM_REG_PC) & ~1 == 0xFFFFFFF8, hex(p.u.reg_read(UC_ARM_REG_PC))
    sp = p.u.reg_read(UC_ARM_REG_MSP)
    fr = struct.unpack("<8I", p.read(sp, 32))
    p.u.reg_write(UC_ARM_REG_MSP, sp + 32)
    p.u.reg_write(UC_ARM_REG_R0, fr[0])
    k.pc = fr[6]
    assert fr[7] == 0x01000000 and not fr[6] & 1
    assert k.go() == "waits" and k.answer() == (1, b"")
    assert k.cmd(0x7E, 16, 0, want=16) == (0, struct.pack("<4s3I", b"OMON", 1, 0x8200, pc))
    r = k.run("norread", (0, 0x1000, BUF), 0x11F800, 0x11F840, 8)
    assert r[1] == 0


class Rom(Player):
    """The mask ROM's own code (a dump in $ORPHEUS_ROM; not part of this
    repository) from reset on. Stand-ins: the NAND, eFuse and SD parts find
    nothing, USB does not start, the SPI NOR is found, and its read copies from the simulated
    chip, descrambled when the ROM asks for that. Delays take no time."""

    NAND, EFUSE, NOR_FOUND, SD, DELAY, NOR_READ = 0x17EC, 0x82C, 0x31AC, 0x1F90, 0x4B28, 0x2224
    USB_START, ENTER, FEED = 0x2D34, 0x198, 0x28D8

    def __init__(self, flash, seed=1, ram=None):
        super().__init__(flash, seed=seed)
        rom = Path(os.environ["ORPHEUS_ROM"]).read_bytes()
        self.u.mem_write(0, rom)
        if ram:
            self.write(0x100000, ram.read(0x100000, 0x38000))
        self.reads, self.feeds, self.end, self.low = [], 0, None, 0x138000
        flash.any_command = True
        stubs = {self.NAND: 1, self.EFUSE: 0, self.NOR_FOUND: 0, self.SD: 1, self.DELAY: 0, self.NOR_READ: 0}
        stubs[self.USB_START] = 0
        word = lambda a: struct.unpack("<I", self.read(a, 4))[0]

        def ret(u, at, *_):
            r0 = stubs[at]
            if at == self.NOR_FOUND:
                r0 = int(word(0x100098) != 0)  # the chip is on the first pins
            if at == self.NOR_READ:
                addr, n, to, nand = (u.reg_read(UC_ARM_REG_R0 + i) for i in range(4))
                plain = not word(0x10009C)
                self.reads.append((addr, plain, nand))
                sent = [addr >> 8, addr, 0]
                if not nand or word(0x1000A8) == 1:
                    sent.insert(0, addr >> 16)
                # As a NOR understands it: three address bytes, one empty.
                a = int.from_bytes(bytes(b & 0xFF for b in sent[:3]), "big")
                d = (b"\xff" * (4 - len(sent)) + bytes(self.f.d[a : a + n]))[:n]
                u.mem_write(to, d if plain else bytes(b ^ 0x5A for b in d))
            u.reg_write(UC_ARM_REG_R0, r0)
            u.reg_write(UC_ARM_REG_PC, u.reg_read(UC_ARM_REG_LR))

        for a in stubs:
            self.u.hook_add(UC_HOOK_CODE, ret, begin=a, end=a)
        self.u.hook_add(UC_HOOK_CODE, self.enter, begin=self.ENTER, end=self.ENTER)
        self.u.hook_add(UC_HOOK_CODE, self.recovery, begin=ROM_ADFU, end=ROM_ADFU)
        self.u.hook_add(UC_HOOK_CODE, self.feed, begin=self.FEED, end=self.FEED)
        self.u.hook_add(UC_HOOK_MEM_WRITE, self.wrote, begin=0x100000, end=0x137FFF)

    def code(self, *_):
        pass

    def ready(self):
        return True  # a controller that does not run only makes its waits longer

    def wrote(self, u, kind, addr, *_):
        if self.end is None:
            self.touched = getattr(self, "touched", set())
            self.touched.add(addr & ~0xFF)

    def enter(self, u, *_):
        self.end = "record", u.reg_read(UC_ARM_REG_R0)
        u.emu_stop()

    def recovery(self, u, *_):
        self.end, self.feeds = ("recovery", None), 0
        if not self.go_on:
            u.emu_stop()

    def feed(self, u, *_):
        self.feeds += 1
        if self.end and self.feeds > 20:
            u.emu_stop()

    def boot(self, go_on=False):
        self.go_on = go_on
        self.u.reg_write(UC_ARM_REG_MSP, struct.unpack("<I", self.read(0, 4))[0])
        self.u.emu_start(struct.unpack("<I", self.read(4, 4))[0], 0xFFFFFFFE, timeout=20_000_000)
        assert self.end, f"the ROM hangs at {self.u.reg_read(UC_ARM_REG_PC):#x}"
        return self.end[0]


def t_rom():
    """What the mask ROM does with sector 0, and in what state it starts it."""
    if "ORPHEUS_ROM" not in os.environ:
        print("    NOT RUN: no ROM dump")
        return
    good = dict(x0=FILES["stage1"] + STOCK[0x200:0x1000], x7df400=FILES["stage2"], x1000=slot())
    # RAM from before a reset: the mark is still there when stage 1 starts.
    f = stock(**good)
    before = Player(f, seed=5)
    r = Rom(f, ram=before)
    assert r.boot() == "record" and r.end[1] == 0x101011 and r.reads[::2] == [(0, False, 0), (0, True, 0)]
    assert r.regs[0x3001C] == 0x1D, "the watchdog is on: reset after 11.2 s"
    assert r.read(0x101000, 0x200) == FILES["stage1"]
    for a, n in ((0x108000, 0x30000),):
        assert r.read(a, n) == before.read(a, n), "the ROM keeps the upper RAM"
    print(f"    RAM the ROM writes before it starts stage 1: {min(r.touched):#x}..{max(r.touched) + 0x100:#x}")
    # Sector 0 as every cut of the power leaves it, from both sides.
    ends = {}
    ours, original = bytes(good["x0"]), STOCK[:0x1000]
    for what, args in (("install", (WRITE, ours)), ("way back", (RESTORE, original))):
        for cut in range(17):
            f = stock(**(good | dict(x0=original if what == "install" else ours)))
            f.cut = cut
            try:
                writer(Player(f), "norwrite0", args[0], 0, 0x1000, args[1])
                raise AssertionError("not cut")
            except PowerCut:
                pass
            r = Rom(f)
            ends[what, cut] = r.boot()
            assert ends[what, cut] == "recovery" and {a & ~0x200 for a, _, nand in r.reads if not nand} == {0, 0x1000, 0x10000}
    for bad in (b"\xff" * 0x1000, bytes(0x1000), noise(0x1000, 3)):
        r = Rom(stock(**(good | dict(x0=bad))))
        assert r.boot() == "recovery"
    # In recovery the ROM feeds the watchdog itself, for as long as it waits.
    r = Rom(stock(**(good | dict(x0=b"\xff" * 0x1000))))
    assert r.boot(go_on=True) == "recovery" and r.feeds > 20 and r.regs[0x3001C] == 0x1D
    print(f"    {len(ends)} cuts: USB recovery each time")


def compare(path):
    """What another stage 1 (`path`, a linked image or a record) does beside
    ours, from the states the ROM can leave. Prints; decides nothing."""
    global LIMIT
    LIMIT = 5
    raw = Path(path).read_bytes()
    rec = bytearray(raw.ljust(0x200, b"\0"))
    rec[2:4] = b"\xa5\x01"
    rec[:2] = struct.pack("<H", (sum(struct.unpack("<255H", rec[2:])) + 0x1234) & 0xFFFF)
    both = {"ours": FILES["stage1"], Path(path).name: bytes(rec)}

    def result(s1, s2, silent=False, **kw):
        seen = set()
        for seed in range(6):
            f = stock(x0=s1, x7df400=s2, x1000=slot())
            f.silent = silent
            try:
                how, p = start(f, seed=seed, **kw)
                ran = "" if not hasattr(p, "stage2_bytes") or s2 == FILES["stage2"] else "starts the damaged stage 2: "
            except (AssertionError, UcError) as e:
                how, ran = re.sub(r" at 0x.*after [\d,]+ polls", ": still waiting", str(e)), ""
                if "waiting" in how:
                    seen.add(how)
                    break
            assert not f.ops
            seen.add(ran + {"reached": "Orpheus starts"}.get(how, how))
        return " / ".join(sorted(seen))

    rom = dict(rom=True, drop_first=False)
    rows = [("whole, SPI0 as the ROM leaves it", FILES["stage2"], dict(spi_ctl=0x138, **rom))]
    rows.append(("whole, descrambler left on", FILES["stage2"], dict(spi_ctl=0x1138, **rom)))
    rows.append(("whole, first transfer dropped", FILES["stage2"], dict(spi_ctl=0x138, rom=True)))
    rows.append(("whole, SPI0 in reset", FILES["stage2"], dict(spi_ctl=0)))
    rows.append(("whole, the flash is silent", FILES["stage2"], dict(silent=True, spi_ctl=0x138, **rom)))
    rows += [(f"damaged: {n}", d, dict(spi_ctl=0x138, **rom)) for n, d in damaged_stage2s()]
    for title, s2, kw in rows:
        print(title)
        for name, s1 in both.items():
            print(f"    {name:16} {result(s1, s2, **kw)}")


def one(name):
    t0 = time.time()
    try:
        globals()[name]()
        return name, None, time.time() - t0
    except BaseException as e:  # noqa: BLE001 - reported below
        import traceback

        return name, f"{e!r}\n{traceback.format_exc()}", time.time() - t0


if __name__ == "__main__":
    if len(sys.argv) > 2:  # DIR OTHER_STAGE1
        compare(sys.argv[2])
        sys.exit(0)
    names = [n for n in globals() if n.startswith("t_")]
    bad = 0
    with ProcessPoolExecutor() as ex:
        for name, err, s in ex.map(one, names):
            print(f"  {'FAIL' if err else 'ok  '} {name[2:]} ({s:.1f} s)" + (f"\n{err}" if err else ""))
            bad += err is not None
    print(f"boot emulation: {len(names) - bad} of {len(names)} passed")
    sys.exit(bad != 0)
