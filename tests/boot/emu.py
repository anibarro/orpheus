#!/usr/bin/env python3
"""The boot stages and the flash payloads on an emulated Cortex-M4.

`cargo xtask boot-emu` builds the files and runs this; it needs the Python
package `unicorn` (a test tool only: nothing of it is part of Orpheus).
Simulated: RAM, SPI0 with its FIFOs and transfer modes, and the flash chip
behind it (write enable, 4 KiB erase, page program that only clears bits,
busy status, power cuts). The mask ROM's three functions that lead back to
USB recovery are breakpoints. What this cannot show: timing, clocks, and
whatever the real controller does differently.
"""
import struct
import sys
import time
import zlib
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from unicorn import UC_ARCH_ARM, UC_HOOK_CODE, UC_HOOK_MEM_INVALID, UC_MODE_MCLASS, UC_MODE_THUMB, Uc, UcError
from unicorn.arm_const import UC_ARM_REG_LR, UC_ARM_REG_MSP, UC_ARM_REG_PC, UC_ARM_REG_PRIMASK, UC_ARM_REG_R4, UC_ARM_REG_R11, UC_CPU_ARM_CORTEX_M4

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
            assert op in (0x03, 0x05, 0x9F, 0xAB, 0xFF, 0x0B), f"unexpected flash command {op:#x}"


class Player:
    """RAM, SPI0 and the flash; `run` starts code and says how it ended."""

    def __init__(self, flash, spi_ctl=0x8000_1138, drop_first=True):
        self.f = flash
        self.u = u = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
        u.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_M4)
        u.mem_map(0, 0x10000)
        u.mem_map(0x100000, 0x38000)
        u.mem_map(0x158000, 0x8000)
        u.mem_map(0xE0000000, 0x100000)
        u.mem_write(0x100000, b"\xa5" * 0x38000)
        self.regs = {}
        u.mmio_map(0xC0000000, 0x9F000, self.rd, None, self.wr, None)
        u.mmio_map(0xC00A0000, 0x1000, self.spi_rd, None, self.spi_wr, None)
        u.mmio_map(0xC00A1000, 0x200000 - 0xA1000, self.rd2, None, self.wr2, None)
        self.ctl = spi_ctl  # as the ROM's last attempt may leave it
        self.rx_left = 0
        self.drop_first = self.drop = drop_first
        self.dead_spi = False
        self.exc = None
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

    def rd(self, u, off, size, _):
        return self.regs.get(off, 0)

    def wr(self, u, off, size, v, _):
        # An SPI0 reset clears its registers and the chip select state.
        if off == 0 and self.regs.get(0, 0) & 0x40 and not v & 0x40:
            self.ctl, self.drop = 0, self.drop_first
        self.regs[off] = v

    def rd2(self, u, off, size, _):
        # Key ADCs (stage 2): no key held.
        return 0x2E7 if off + 0xC00A1000 == 0xC0010050 else self.regs.get(off + 0xA1000, 0)

    def wr2(self, u, off, size, v, _):
        self.regs[off + 0xA1000] = v

    def ready(self):
        r = self.regs
        pins = all(r.get(0x1C0034 + 4 * i) == 0x3027 for i in range(4))
        return not self.dead_spi and r.get(0, 0) & 0x40 and r.get(0x1008, 0) & 0x40 and pins

    def spi_rd(self, u, off, size, _):
        if off == 0:
            return self.ctl
        if off == 4:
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

    def run(self, at, sp, stop_at=None, seconds=50):
        self.rom, self.exc = [], None
        self.u.reg_write(UC_ARM_REG_MSP, sp)
        try:
            self.u.emu_start(at | 1, stop_at or 0xFFFFFFFE, timeout=seconds * 1_000_000)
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
        raise AssertionError(f"hangs at {pc:#x}")

    def write(self, a, b):
        self.u.mem_write(a, bytes(b))

    def read(self, a, n):
        return bytes(self.u.mem_read(a, n))


# ------------------------------------------------------------------ helpers

D = Path(sys.argv[1] if len(sys.argv) > 1 else "target/orpheus/install")
FILES = {n: (D / f"{n}.bin").read_bytes() for n in ("norread", "norwrite", "norwrite0", "ramtest", "stage1", "stage2")}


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


def start(f, **kw):
    """What the ROM does with a plain record in sector 0, then ours."""
    rec = bytes(f.d[:512])
    hw = struct.unpack("<256H", rec)
    if rec[2] != 0xA5 or rec[3] != 1 or hw[0] != (sum(hw[1:]) + 0x1234) & 0xFFFF:
        return "no record", None
    p = Player(f, **kw)
    p.write(0x101000, rec)
    return p.run(0x101010, 0x101B18, stop_at=0x100100), p


# -------------------------------------------------------------------- tests


def t_reader():
    for addr, n in ((0, 0x1000), (0x7FF000, 0x1000), (0x7DF3F0, 0x30)):
        f = stock()
        p = Player(f)
        r = payload(p, "norread", (addr, n, BUF), 0x11F800, 0x11F840, 7)
        got = p.read(BUF, n)
        assert r[1:6] == (0, addr, n, 0x17405E, crc(got)) and got == STOCK[addr : addr + n] and not f.ops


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


def t_boot_without_stage2():
    bad = [bytearray(FILES["stage2"]) for _ in range(4)]
    bad[0][0] ^= 1
    bad[1][0x3FF] ^= 0x80
    bad[2][4] ^= 1
    bad[3][0x200:] = b"\xff" * 0x200
    for s2 in [b"\xff" * 0x400, bytes(0x400), *map(bytes, bad)]:
        f = stock(x0=FILES["stage1"], x7df400=s2, x1000=slot())
        how, p = start(f)
        assert how == "recovery" and p.read(0x137FFC, 4) == b"\xa5" * 4, "stage 2 must not have run"
    # The flash or the controller does not answer: no hang.
    f = stock(x0=FILES["stage1"], x7df400=FILES["stage2"])
    p = Player(f)
    p.dead_spi = True
    p.write(0x101000, FILES["stage1"])
    assert p.run(0x101010, 0x101B18) == "recovery"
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


def one(name):
    t0 = time.time()
    try:
        globals()[name]()
        return name, None, time.time() - t0
    except BaseException as e:  # noqa: BLE001 - reported below
        import traceback

        return name, f"{e!r}\n{traceback.format_exc()}", time.time() - t0


if __name__ == "__main__":
    names = [n for n in globals() if n.startswith("t_")]
    bad = 0
    with ProcessPoolExecutor() as ex:
        for name, err, s in ex.map(one, names):
            print(f"  {'FAIL' if err else 'ok  '} {name[2:]} ({s:.1f} s)" + (f"\n{err}" if err else ""))
            bad += err is not None
    print(f"boot emulation: {len(names) - bad} of {len(names)} passed")
    sys.exit(bad != 0)
