#!/usr/bin/env python3
"""Runs a linked firmware slot image with code banks in an emulated
Cortex-M4 (docs/plan/02-architecture.md §3.7). Called by
`cargo xtask bank-run`, which writes the plan (addresses by name) it reads.

What is real: the slot image as pagelink wrote it, loaded as stage 2 loads
it, and all code that runs: `_start`, `main`, the slot search, the NOR
driver, the MemManage handler with the pager, the start-up up to the
executor, and the banked functions named `real` in the plan.

What is modelled here: exception entry and return, the MPU (its registers
decide what is mapped), the aliases of SRAM2/SRAM3, SPI0 with the NOR and DMA
channel 0. Every other register keeps what was written to it. No interrupt
arrives by itself; the RT executor's is entered where the scenario says so.
Time is not modelled.

Unicorn (GPL-2.0) executes the instructions. It is a tool of the workstation,
no part of Orpheus: docs/dev/how-to/bank-run.md.
"""

import ctypes
import hashlib
import json
import random
import struct
import sys
import time
import zlib

from unicorn import (
    UC_ARCH_ARM, UC_ERR_FETCH_PROT, UC_ERR_FETCH_UNMAPPED, UC_ERR_READ_PROT, UC_ERR_READ_UNMAPPED,
    UC_ERR_WRITE_PROT, UC_ERR_WRITE_UNMAPPED, UC_HOOK_BLOCK, UC_HOOK_CODE, UC_HOOK_MEM_FETCH_UNMAPPED,
    UC_HOOK_MEM_READ_UNMAPPED, UC_HOOK_MEM_WRITE_UNMAPPED, UC_MODE_MCLASS, UC_MODE_THUMB, UC_PROT_ALL,
    UC_PROT_EXEC, UC_PROT_READ, UC_PROT_WRITE, Uc, UcError, arm_const as A,
)

LINE = 1024
CODE, RO, FAR, FAR_END = 0x200000, 0x300000, 0x400000, 0x800000
STRIDE, GATE, DEPTH = 0x40000, 0x7C0000, 16
SRAM0, SRAM1 = (0x100000, 0x38000), (0x158000, 0x8000)
SLOTS = (0x1000, 0x200000)
BOOT_INFO = 0x137FFC
FAULT = 0x137D00
GPR = [A.UC_ARM_REG_R0 + i for i in range(13)]
STACKED = GPR[:4] + [A.UC_ARM_REG_R12, A.UC_ARM_REG_LR]
FP = [A.UC_ARM_REG_S0 + i for i in range(32)]
KEEP = GPR + FP + [A.UC_ARM_REG_SP, A.UC_ARM_REG_LR, A.UC_ARM_REG_PC, A.UC_ARM_REG_XPSR,
                   A.UC_ARM_REG_BASEPRI, A.UC_ARM_REG_FPSCR]
MEMMANAGE = 4
RT_IRQ = 16 + 60  # some interrupt: only its level counts


class Wrong(Exception):
    pass


def need(ok, what):
    if not ok:
        raise Wrong(what)


class Player:
    def __init__(self, nor):
        self.nor = nor
        uc = self.uc = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
        uc.ctl_set_cpu_model(A.UC_CPU_ARM_CORTEX_M4)
        uc.ctl_set_page_size(LINE)
        for base, size in (SRAM0, SRAM1):
            uc.mem_map(base, size)
        self.bufs = [ctypes.create_string_buffer(0x8000 + 0x10000) for _ in range(2)]
        self.phys = [(ctypes.addressof(b) + 0xFFFF) & ~0xFFFF for b in self.bufs]
        self.mapped, self.tags = {}, {}
        # Set by whoever starts an image: whether the NOR address a line was
        # loaded from is the one of the address it is mapped at.
        self.belongs = lambda va, nor: True
        self.regs, self.mpu, self.sys = {}, [[0, 0] for _ in range(8)], {}
        self.active = []
        self.spi = {"tx": [], "at": 0, "low": False}
        self.ticks = 0
        self.stops, self.hit, self.skip, self.blocks = set(), None, None, 0
        self.bad = None
        self.count = {"faults": 0, "lines": 0, "insns": 0}
        self.break_in, self.it, self.ipsr_hooks = None, 0, []
        for base in (0xC0000000, 0xC0100000):
            uc.mmio_map(base, 0x100000, self.io_read, base, self.io_write, base)
        uc.mmio_map(0xE0000000, 0x100000, self.scs_read, None, self.scs_write, None)
        uc.hook_add(UC_HOOK_BLOCK, self.on_block)
        uc.hook_add(UC_HOOK_CODE, self.on_window, begin=CODE, end=CODE + 0xFFFFF)
        uc.hook_add(UC_HOOK_MEM_READ_UNMAPPED | UC_HOOK_MEM_WRITE_UNMAPPED | UC_HOOK_MEM_FETCH_UNMAPPED,
                    self.on_unmapped)

    # ---------------------------------------------------------- registers

    def io_read(self, _uc, off, _size, base):
        a = base + off
        if a == 0xC00A0004:  # SPI0 STA: sent, idle, data ready
            return 0x10
        if a == 0xC00A000C:
            return self.spi_next()
        if a == 0xC0070104:  # DMA0 START: finished
            return 0
        if a == 0xC0030108:  # T0 counts down, 1 µs a read
            self.ticks += 1
            return -self.ticks & 0xFFFFFFFF
        if a == 0xC0030004:  # RTC_REGUPDATA: done
            return 0x5A69
        return self.regs.get(a, 0)

    def io_write(self, _uc, off, _size, v, base):
        a = base + off
        if a == 0xC00A0000:  # SPI0 CTL: bit 3 is CS, high
            low = v & 8 == 0
            if low and not self.spi["low"]:
                self.spi.update(tx=[], at=0)
            self.spi["low"] = low
        elif a == 0xC00A0008:
            self.spi["tx"].append(v & 0xFF)
        elif a == 0xC0070104 and v & 1:
            self.dma()
        self.regs[a] = v

    def spi_next(self):
        t, i = self.spi["tx"], self.spi["at"]
        self.spi["at"] += 1
        head = {0x03: 4, 0x0B: 5}.get(t[0]) if t else None
        if head is None:
            return 0
        need(len(t) == head, f"NOR command {bytes(t).hex()}")
        self.spi["from"] = t[1] << 16 | t[2] << 8 | t[3]
        return self.nor[(t[1] << 16 | t[2] << 8 | t[3]) + i & 0x7FFFFF]

    def dma(self):
        dst, n = self.regs[0xC0070110], self.regs[0xC0070118]
        data = bytes(self.spi_next() for _ in range(n))
        for bank, base in enumerate((0x10000000, 0x18000000)):
            if base <= dst < base + 0x8000:
                need(dst % LINE == 0 and n == LINE, f"a line read of {n} B to {dst:#x}")
                # Only with the MPU off: nothing can run from the line then.
                need(self.sys.get("ctrl", 0) & 1 == 0, "a line loaded with the MPU on")
                self.tags[bank, dst - base] = self.spi["from"]
                ctypes.memmove(self.phys[bank] + dst - base, data, n)
                self.count["lines"] += 1
                return
        self.uc.mem_write(dst, data)

    def scs_read(self, _uc, off, _size, _):
        a = 0xE0000000 + off
        if a in (0xE000E300, 0xE000E304):
            w = 32 * ((a >> 2) & 1)
            return sum(1 << (n - 16 - w) for n in self.active if 0 <= n - 16 - w < 32)
        return {0xE000ED28: self.sys.get("cfsr", 0), 0xE000ED34: self.sys.get("mmfar", 0)}.get(a, self.regs.get(a, 0))

    def scs_write(self, _uc, off, _size, v, _):
        a = 0xE0000000 + off
        if a == 0xE000ED94:
            self.sys["ctrl"] = v
            if v & 1:
                self.sync()
        elif a == 0xE000ED98:
            self.sys["rnr"] = v & 7
        elif a == 0xE000ED9C:
            self.mpu[self.sys["rnr"]][0] = v
        elif a == 0xE000EDA0:
            self.mpu[self.sys["rnr"]][1] = v
        elif a == 0xE000ED28:
            self.sys["cfsr"] = self.sys.get("cfsr", 0) & ~v
        else:
            self.regs[a] = v

    # ---------------------------------------------------------------- MPU

    def wanted(self):
        """{line address: (SRAM 2/3, physical offset, rights)} the MPU grants
        in the paging windows; everything else there must be denied."""
        w = {}
        for n, (rbar, rasr) in enumerate(self.mpu):
            if not rasr & 1:
                continue
            size = 1 << (((rasr >> 1) & 31) + 1)
            base = rbar & ~31 & ~(size - 1)
            ap = (rasr >> 24) & 7
            if n == 0:
                need(ap == 0 and base == 0 and size == 0x800000 or ap == 0 and base == CODE, "region 0 denies the windows")
                continue
            rights = 0 if ap == 0 else UC_PROT_READ | (UC_PROT_WRITE if ap in (1, 2, 3) else 0) | (0 if rasr >> 28 & 1 else UC_PROT_EXEC)
            if not CODE <= base < FAR:
                continue
            need(size <= 0x8000, f"region {n} of {size:#x} B in the windows")
            for a in range(base, base + size, LINE):
                if rasr >> (8 + (a - base) // (size // 8)) & 1:
                    continue
                if rights:
                    w[a] = (int(a >= RO), a & 0x7FFF, rights)
                else:
                    w.pop(a, None)
        return w

    def sync(self):
        w = self.wanted()
        for a, m in w.items():
            if m[0] == 0 or a % 0x8000 < 0x4000:
                at = self.tags.get(m[:2])
                need(at is not None and self.belongs(a, at), f"{a:#x} is mapped and holds NOR {at and hex(at)}")
        for a in [a for a, m in self.mapped.items() if w.get(a) != m]:
            self.uc.mem_unmap(a, LINE)
            del self.mapped[a]
        for a, m in w.items():
            if a not in self.mapped:
                self.uc.mem_map_ptr(a, LINE, m[2], self.phys[m[0]] + m[1])
                self.uc.ctl_remove_cache(a, a + LINE)
                self.mapped[a] = m

    # --------------------------------------------------------- exceptions

    def rd(self, a):
        return struct.unpack("<I", self.uc.mem_read(a, 4))[0]

    def enter(self, n, pc):
        r = self.uc.reg_read
        x = r(A.UC_ARM_REG_XPSR) & 0xFE00FC00 | 1 << 24 | (self.active[-1] if self.active else 0)
        sp = r(A.UC_ARM_REG_SP) - 104
        if sp & 7:
            sp, x = sp & ~7, x | 1 << 9
        self.uc.mem_write(sp, struct.pack("<24I", *[r(g) & 0xFFFFFFFF for g in STACKED], pc & ~1, x,
                                          *[r(f) & 0xFFFFFFFF for f in FP[:16]])[:104])
        w = self.uc.reg_write
        w(A.UC_ARM_REG_SP, sp)
        w(A.UC_ARM_REG_LR, 0xFFFFFFE1 if self.active else 0xFFFFFFE9)
        self.active.append(n)
        w(A.UC_ARM_REG_XPSR, 1 << 24)

    def leave(self):
        r, w = self.uc.reg_read, self.uc.reg_write
        self.active.pop()
        sp = r(A.UC_ARM_REG_SP)
        f = struct.unpack("<24I", self.uc.mem_read(sp, 96))
        for reg, v in zip(STACKED, f):
            w(reg, v)
        for reg, v in zip(FP, f[8:]):
            w(reg, v)
        w(A.UC_ARM_REG_SP, sp + 104 + (4 if f[7] & 1 << 9 else 0))
        w(A.UC_ARM_REG_XPSR, f[7] & 0xFE00FC00 | 1 << 24)
        w(A.UC_ARM_REG_PC, f[6] | 1)

    def memmanage(self, pc, cfsr, addr=None):
        need(MEMMANAGE not in self.active, f"a fault in the fault handler: pc {pc:#x} address {addr}")
        self.count["faults"] += 1
        self.sys["cfsr"] = self.sys.get("cfsr", 0) | cfsr
        if addr is not None:
            self.sys["mmfar"] = addr
        self.enter(MEMMANAGE, pc)
        self.uc.reg_write(A.UC_ARM_REG_PC, self.rd(self.regs[0xE000ED08] + 4 * MEMMANAGE))

    def load(self, base, image):
        """An image's resident part. `MRS Rd, IPSR` in it is executed here:
        the emulator does not know that an exception is active."""
        self.uc.mem_write(base, image)
        self.uc.ctl_flush_tb()  # what it translated of the image before
        for h in self.ipsr_hooks:
            self.uc.hook_del(h)
        self.ipsr_hooks = [
            self.uc.hook_add(UC_HOOK_CODE, self.on_ipsr, GPR[image[i + 3] & 15], begin=base + i, end=base + i)
            for i in range(0, len(image) - 3, 2)
            if image[i:i + 2] == b"\xEF\xF3" and image[i + 2] == 5 and 0x80 <= image[i + 3] <= 0x8C]

    def on_ipsr(self, uc, a, _size, reg):
        uc.reg_write(reg, self.active[-1] if self.active else 0)
        uc.reg_write(A.UC_ARM_REG_PC, a + 4 | 1)

    # ---------------------------------------------------------- execution

    def on_block(self, uc, a, _size, _):
        self.blocks += 1
        need(self.blocks < 2_000_000, f"does not come to its stop, now at {a:#x}")
        if a in self.stops and self.skip != a:
            self.hit = a
            uc.emu_stop()
        self.skip = None

    def on_window(self, uc, a, _size, _):
        """Instructions in the code window (`break_in`: how many until the
        preemption; not those of the handler, which is resident)."""
        self.count["insns"] += 1
        # Unicorn does not stop on an instruction in an IT block: the next
        # one behind it (`bankjump` interrupts such blocks on the player).
        in_it, self.it = self.it > 0, max(self.it - 1, 0)
        op = struct.unpack("<H", uc.mem_read(a, 2))[0]
        if op & 0xFF00 == 0xBF00 and op & 15:
            self.it = 4 - next(i for i in range(4) if op >> i & 1)
        if in_it:
            return
        if self.break_in is not None:
            if self.break_in == 0:
                self.hit, self.break_in = a, None
                uc.emu_stop()
            else:
                self.break_in -= 1

    def on_unmapped(self, _uc, access, a, _size, _v, _):
        self.bad = (access, a)
        return False

    def run(self, stops, pc=None, again=False):
        """Until the block at one of `stops` is about to run; its address."""
        if pc is None:
            pc = self.uc.reg_read(A.UC_ARM_REG_PC)
        self.stops, self.hit, self.blocks = set(stops), None, 0
        self.skip = pc & ~1 if again else None
        while True:
            self.bad = None
            try:
                self.uc.emu_start(pc | 1, 0xFFFFFFFE)
            except UcError as e:
                self.fault(e)
            if self.hit is not None:
                self.uc.reg_write(A.UC_ARM_REG_PC, self.hit | 1)
                return self.hit
            pc = self.uc.reg_read(A.UC_ARM_REG_PC)

    def fault(self, e):
        need(self.hit is None, f"ran on past a stop at {self.hit and hex(self.hit)}")
        pc = self.uc.reg_read(A.UC_ARM_REG_PC)
        if pc & 0xFFFFFF00 == 0xFFFFFF00:
            return self.leave()
        if self.sys.get("ctrl", 0) & 1:
            if e.errno in (UC_ERR_FETCH_UNMAPPED, UC_ERR_FETCH_PROT) and CODE <= pc < FAR_END:
                return self.memmanage(pc, 1)
            if self.bad and CODE <= self.bad[1] < FAR_END and e.errno in (
                    UC_ERR_READ_UNMAPPED, UC_ERR_READ_PROT, UC_ERR_WRITE_UNMAPPED, UC_ERR_WRITE_PROT):
                return self.memmanage(pc, 0x82, self.bad[1])
        raise Wrong(f"{e} at pc {pc:#x}, access {self.bad and hex(self.bad[1])}")

    # -------------------------------------------------------------- state

    def save(self):
        return ([self.uc.reg_read(r) for r in KEEP], [bytes(self.uc.mem_read(*m)) for m in (SRAM0, SRAM1)],
                [ctypes.string_at(p, 0x8000) for p in self.phys], json.dumps([self.mpu, self.sys, self.active]),
                dict(self.regs), dict(self.tags))

    def restore(self, s):
        for a in list(self.mapped):
            self.uc.mem_unmap(a, LINE)
        self.mapped = {}
        for r, v in zip(KEEP, s[0]):
            self.uc.reg_write(r, v)
        for m, d in zip((SRAM0, SRAM1), s[1]):
            self.uc.mem_write(m[0], d)
        for p, d in zip(self.phys, s[2]):
            ctypes.memmove(p, d, 0x8000)
        self.mpu, self.sys, self.active = json.loads(s[3])
        self.regs, self.tags = dict(s[4]), dict(s[5])
        self.sync()


class Image:
    """A slot image and the plan's addresses in it."""

    def __init__(self, plan):
        self.plan = plan
        self.slot = open(plan["slot"], "rb").read()
        h = self.slot
        need(h[:4] == b"YFW1", "slot magic")
        w = lambda o: struct.unpack_from("<I", h, o)[0]
        self.res = h[w(0x10):w(0x10) + w(0x14)]
        self.load, self.entry = w(0x18), w(0x1C)
        self.first, self.window = h[0x54], h[0x55]
        self.sizes = list(h[0x58:0x67])
        self.store, self.pages = w(0x24), w(0x28) + w(0x2C)
        self.code_pages = w(0x28)

    def bank_bytes(self, link, n):
        """The page store's bytes at a link address."""
        b, off = divmod(link - FAR, STRIDE)
        at = self.store + (self.pages + sum(self.sizes[:b])) * 0x2000 + off
        return self.slot[at:at + n]

    def run_at(self, link):
        return CODE + self.first * 0x2000 + (link - FAR) % STRIDE

    def common_at(self, a):
        return self.store + (a - CODE if a < RO else (self.code_pages + ro_page(a)) * 0x2000 + a % 0x2000)

    def common_bytes(self, a, n):
        at = self.common_at(a)
        return self.slot[at:at + n]

    def belongs(self, base):
        """For [`Player.belongs`], the slot at NOR address `base`. Which
        bank is in the window is `Run.here`'s question."""
        win = CODE + self.first * 0x2000

        def f(va, nor):
            if self.window and win <= va < win + self.window * 0x2000:
                at = nor - base - self.store - self.pages * 0x2000
                pages = [sum(self.sizes[:b]) * 0x2000 + va - win for b, n in enumerate(self.sizes) if va - win < n * 0x2000]
                return at in pages
            return nor - base == self.common_at(va)
        return f


def ro_page(a):
    return (a - RO) // 0x8000 * 2 + (a - RO) % 0x8000 // 0x2000


class Run:
    def __init__(self, player, img, rng):
        self.p, self.i, self.rng = player, img, rng
        self.s = img.plan["symbols"]
        self.ret = self.s["main"] & ~1  # resident; nothing calls it again
        self.done = 0

    def start(self, slot):
        """What stage 2 does (02 §2.2): the resident image into RAM, the
        slot into the boot-info word; then the image's own start-up."""
        p = self.p
        p.load(self.i.load, self.i.res)
        p.belongs = self.i.belongs(SLOTS[slot])
        p.uc.mem_write(BOOT_INFO, struct.pack("<I", 0x42010000 | slot))
        p.uc.reg_write(A.UC_ARM_REG_SP, 0x137000)
        at = p.run([self.s["run"], self.s["reboot"]], self.i.entry)
        need(at == self.s["run"], f"the start-up faulted: {self.record()}")

    def record(self):
        f = struct.unpack("<16I", self.p.uc.mem_read(FAULT, 64))
        return dict(magic=f[0], kind=f[1], pc=f[2], lr=f[3], cfsr=f[6], mmfar=f[8], pager=f[12])

    def scramble(self):
        v = [self.rng.getrandbits(32) for _ in GPR + FP]
        for r, x in zip(GPR + FP, v):
            self.p.uc.reg_write(r, x)
        return v

    def same(self, v, what):
        got = [self.p.uc.reg_read(r) & 0xFFFFFFFF for r in GPR + FP]
        need(got == v, f"{what}: registers changed")

    def call(self, link, back, body=None, fatal=False):
        """Call a banked function as `BLX` does, from code that `back`
        returns to; at its first instruction in the window compare the
        code, run `body`, and return as `BX LR` does."""
        p, w = self.p, self.p.uc.reg_write
        sp = p.uc.reg_read(A.UC_ARM_REG_SP)
        run = self.i.run_at(link)
        v = self.scramble()
        w(A.UC_ARM_REG_LR, back | 1)
        at = p.run([run, self.s["reboot"]], link)
        if fatal:
            need(at == self.s["reboot"], f"{link:#x} did not fault")
            return
        need(at == run, f"call of {link:#x}: {self.record()}")
        self.same(v, f"call of {link:#x}")
        self.here(link)
        lr = p.uc.reg_read(A.UC_ARM_REG_LR)
        if body:
            body(run)
            # The function goes on: its line may have to come in again.
            at = p.run([run, self.s["reboot"]], run)
            need(at == run, f"back in {link:#x}: {self.record()}")
            self.here(link)
            v = self.scramble()
        at = p.run([back & ~1, self.s["reboot"]], lr & ~1)
        need(at == back & ~1, f"return from {link:#x}: {self.record()}")
        self.same(v, f"return from {link:#x}")
        need(p.uc.reg_read(A.UC_ARM_REG_SP) == sp, "stack pointer")
        self.done += 1

    def here(self, link):
        n = min(16, LINE - link % LINE)
        need(bytes(self.p.uc.mem_read(self.i.run_at(link), n)) == self.i.bank_bytes(link, n),
             f"other code than {link:#x}'s in the window")

    def common(self, a):
        """Run into a paged function of the common code: evicts lines."""
        w = self.p.uc.reg_write
        at = self.p.run([a, self.s["reboot"]], a)
        need(at == a, f"common code at {a:#x}: {self.record()}")
        n = min(16, LINE - a % LINE)
        need(bytes(self.p.uc.mem_read(a, n)) == self.i.common_bytes(a, n), f"wrong line at {a:#x}")
        w(A.UC_ARM_REG_LR, self.ret | 1)

    def preempt(self, body):
        """The RT executor's interrupt here; `body` is what it polls."""
        p, r = self.p, self.p.uc.reg_read
        before = [r(x) for x in KEEP]
        p.enter(RT_IRQ, r(A.UC_ARM_REG_PC))
        back = r(A.UC_ARM_REG_LR)
        saved = [(x, r(x)) for x in GPR[4:12] + FP[16:]]  # as its prologue does
        body()
        for x, v in saved:
            p.uc.reg_write(x, v)
        p.uc.reg_write(A.UC_ARM_REG_LR, back)
        p.leave()
        # XPSR apart: the emulator reads its IT bits elsewhere at a block's start.
        now = [r(x) for x in KEEP]
        bad = [i for i, (x, y) in enumerate(zip(before, now)) if x != y and KEEP[i] != A.UC_ARM_REG_XPSR]
        need(not bad, f"the preemption changed registers {bad}")

    def real(self, f, args, back, read=lambda r: r[0]):
        """Run a banked function to its end."""
        p, w = self.p, self.p.uc.reg_write
        self.scramble()
        for r, v in zip(GPR, args):
            w(r, v)
        w(A.UC_ARM_REG_LR, back | 1)
        return self.finish(f, back, read)

    def finish(self, pc, back, read):
        at = self.p.run([back, self.s["reboot"]], pc)
        need(at == back, f"ran into a fault: {self.record()}")
        return read([self.p.uc.reg_read(x) & 0xFFFFFFFF for x in GPR])


def fnv64(b):
    h = 0xCBF29CE484222325
    for c in b:
        c = c + 32 if 65 <= c <= 90 else ord("/") if c == 92 else c
        h = (h ^ c) * 0x100000001B3 & 0xFFFFFFFFFFFFFFFF
    return h


def sha1_state(blocks):
    """SHA-1's five words after whole blocks (FIPS 180-4)."""
    rol = lambda x, n: (x << n | x >> 32 - n) & 0xFFFFFFFF
    h = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0]
    for o in range(0, len(blocks), 64):
        w = list(struct.unpack_from(">16I", blocks, o))
        for t in range(16, 80):
            w.append(rol(w[t - 3] ^ w[t - 8] ^ w[t - 14] ^ w[t - 16], 1))
        a, b, c, d, e = h
        for t in range(80):
            f, k = ((b & c | ~b & d, 0x5A827999), (b ^ c ^ d, 0x6ED9EBA1),
                    (b & c | b & d | c & d, 0x8F1BBCDC), (b ^ c ^ d, 0xCA62C1D6))[t // 20]
            a, b, c, d, e = (rol(a, 5) + (f & 0xFFFFFFFF) + e + k + w[t]) & 0xFFFFFFFF, a, rol(b, 30), c, d
        h = [(x + y) & 0xFFFFFFFF for x, y in zip(h, (a, b, c, d, e))]
    return h


def sha256_state(blocks):
    """SHA-256's eight words after whole blocks (FIPS 180-4). Its constants
    are the first 32 bits of the fractions of the primes' roots."""
    m = 0xFFFFFFFF
    ror = lambda x, n: (x >> n | x << 32 - n) & m
    primes = [p for p in range(2, 312) if all(p % q for q in range(2, p))]

    def frac(p, e):
        lo, hi = 0, p << 32
        while hi - lo > 1:
            mid = (lo + hi) // 2
            lo, hi = (mid, hi) if mid ** e <= p << 32 * e else (lo, mid)
        return lo & m
    h, k = [frac(p, 2) for p in primes[:8]], [frac(p, 3) for p in primes[:64]]
    for o in range(0, len(blocks), 64):
        w = list(struct.unpack_from(">16I", blocks, o))
        for t in range(16, 64):
            a, b = w[t - 15], w[t - 2]
            w.append((w[t - 16] + (ror(a, 7) ^ ror(a, 18) ^ a >> 3) + w[t - 7] + (ror(b, 17) ^ ror(b, 19) ^ b >> 10)) & m)
        a, b, c, d, e, f, g, i = h
        for t in range(64):
            x = i + (ror(e, 6) ^ ror(e, 11) ^ ror(e, 25)) + (e & f ^ ~e & m & g) + k[t] + w[t]
            y = (ror(a, 2) ^ ror(a, 13) ^ ror(a, 22)) + (a & b ^ a & c ^ b & c)
            a, b, c, d, e, f, g, i = (x + y) & m, a, b, c, (d + x) & m, e, f, g
        h = [(x + y) & m for x, y in zip(h, (a, b, c, d, e, f, g, i))]
    return h


def functions(run):
    """{name: function that runs it and checks the answer} for the plan's
    real functions. The data lies in the stack's free part, 8 KB below."""
    uc = run.p.uc
    buf = (uc.reg_read(A.UC_ARM_REG_SP) & ~0xF) - 0x2000
    data = bytes(run.rng.randrange(256) for _ in range(130))
    s = run.s

    def games():
        uc.mem_write(buf, data)
        return (s["games_crc32"], (buf, len(data)), lambda r: r[0], zlib.crc32(data))

    def pictures():
        # JFIF's colours to RGB: the three bytes come in r0.
        y, cb, cr = 90, 40, 200
        rgb = (y + ((91881 * (cr - 128) + 32768) >> 16),
               y + ((-22554 * (cb - 128) - 46802 * (cr - 128) + 32768) >> 16),
               y + ((116130 * (cb - 128) + 32768) >> 16))
        want = int.from_bytes(bytes(min(max(v, 0), 255) for v in rgb), "little")
        return (s["pictures_ycc"], (y, cb, cr), lambda r: r[0] & 0xFFFFFF, want)

    def books():
        uc.mem_write(buf, b"OEBPS\\Text/Chapter-01.XHTML")
        return (s["books_name_hash"], (buf, 27), lambda r: r[1] << 32 | r[0], fnv64(b"OEBPS\\Text/Chapter-01.XHTML"))

    def auth():
        # `Sha1`: 64 B of buffer (its last byte the fill), blocks, 5 words.
        h = sha1_state(b"")
        uc.mem_write(buf, bytes(64) + bytes(8) + struct.pack("<5I", *h))
        uc.mem_write(buf + 0x100, data)
        want = (tuple(sha1_state(data[:128])), 2, data[128:], len(data) - 128)

        def read(_):
            m = bytes(uc.mem_read(buf, 92))
            return (struct.unpack_from("<5I", m, 72), struct.unpack_from("<Q", m, 64)[0], m[:len(data) - 128], m[63])
        return (s["auth_sha1_update"], (buf, buf + 0x100, len(data)), read, want)

    def system():
        # `Sha256`, which checks an update: 64 B of buffer, 8 words, blocks.
        uc.mem_write(buf, bytes(64) + struct.pack("<8I", *sha256_state(b"")) + bytes(8))
        uc.mem_write(buf + 0x100, data)
        want = (tuple(sha256_state(data[:128])), 2, data[128:], len(data) - 128)

        def read(_):
            m = bytes(uc.mem_read(buf, 104))
            return (struct.unpack_from("<8I", m, 64), struct.unpack_from("<Q", m, 96)[0], m[:len(data) - 128], m[63])
        return (s["system_sha256_update"], (buf, buf + 0x100, len(data)), read, want)

    fs = {"games": games, "pictures": pictures, "books": books, "auth": auth, "system": system}
    assert sha256_state(b"abc" + b"\x80" + bytes(59) + b"\x18") == list(
        struct.unpack(">8I", hashlib.sha256(b"abc").digest()))
    assert sha1_state(b"abc" + b"\x80" + bytes(59) + b"\x18") == list(
        struct.unpack(">5I", hashlib.sha1(b"abc").digest()))
    return fs


def main():
    plan = json.load(open(sys.argv[1]))
    rng = random.Random(plan["seed"])
    img = Image(plan["banked"])
    nor = bytearray(b"\xFF" * 0x800000)
    nor[SLOTS[0]:SLOTS[0] + len(img.slot)] = img.slot
    old = Image(plan["unbanked"]) if plan.get("unbanked") else None
    if old:
        need(old.window == 0 and not any(old.sizes), "the second image has banks")
        nor[SLOTS[1]:SLOTS[1] + len(old.slot)] = old.slot
    p, t0 = Player(nor), time.monotonic()
    run = Run(p, img, rng)

    def say(what):
        print(f"{time.monotonic() - t0:5.1f} s  {what}; {p.count['faults']} faults, {p.count['lines']} lines loaded", flush=True)
        p.count.update(faults=0, lines=0)

    # 1. Start.
    run.start(0)
    say("start: _start to the executor")
    up = p.save()

    # 2. Every function of every bank from thread mode, and back.
    by_bank = [[f for f in plan["banked"]["functions"] if (f - FAR) // STRIDE == b] for b in range(15)]
    by_bank = [f for f in by_bank if f]
    everything = [f for b in by_bank for f in b]
    rng.shuffle(everything)
    for f in everything:
        run.call(f, run.ret)
    say(f"calls: {len(everything)} functions of {len(by_bank)} banks called and returned")

    # 3. Real work in the banks.
    fs = functions(run)
    for name, make in fs.items():
        f, args, read, want = make()
        got = run.real(f, args, run.ret, read)
        need(got == want, f"{name}: {got} for {want}")
    say(f"work: {', '.join(fs)} give the host's results")

    # 4. The RT executor's interrupt after the n-th instruction of that work,
    # while it uses other banks and evicts lines.
    common = plan["banked"]["common"]
    points = 0
    for name, make in fs.items():
        others = [f for f in everything if (f - FAR) // STRIDE != (make()[0] - FAR) // STRIDE]
        total = None
        n = 0
        while total is None or n < total:
            f, args, read, want = make()
            p.count["insns"] = 0
            p.break_in = n
            w = p.uc.reg_write
            run.scramble()
            for r, v in zip(GPR, args):
                w(r, v)
            w(A.UC_ARM_REG_LR, run.ret | 1)
            at = p.run([run.ret, run.s["reboot"]], f)
            if at == run.ret:
                total, p.break_in = n, None
                break
            need(at != run.s["reboot"], f"{name}: {run.record()}")

            def poll():
                for _ in range(rng.randrange(1, 4)):
                    run.call(rng.choice(others), run.ret)
                    run.common(rng.choice(common))
            run.preempt(poll)
            got = run.finish(at, run.ret, read)
            need(got == want, f"{name}, preempted after {n} instructions: {got} for {want}")
            points += 1
            n += 1 if n < 60 else rng.randrange(1, 90)
    say(f"preemption: {points} points inside the work")

    # 5. Random nesting of thread mode and the RT executor.
    def nest(left, back, level):
        f = rng.choice(everything)

        def body(at):
            for _ in range(rng.randrange(0, 3)):
                k = rng.randrange(4)
                if k == 0 and level == 0:
                    p.uc.reg_write(A.UC_ARM_REG_PC, at | 1)
                    run.preempt(lambda: nest(left - 1, run.ret, 1) if left > 1 else None)
                elif k == 1:
                    run.common(rng.choice(common))
                elif left > 1:
                    nest(left - 1, at, level)

        run.call(f, back, body)

    before = run.done
    for _ in range(plan["rounds"]):
        nest(DEPTH, run.ret, 0)
    say(f"random: {run.done - before} nested calls in {plan['rounds']} rounds")

    # 6. As deep as the pager keeps, and one deeper.
    def deep(k, back):
        f = by_bank[k % 2][k % len(by_bank[k % 2])]
        run.call(f, back, (lambda at: deep(k + 1, at)) if k + 1 < DEPTH else None)

    deep(0, run.ret)
    say(f"depth: {DEPTH} changes nested, all returned")

    def too_deep(k, back):
        f = by_bank[k % 2][0]
        if k == DEPTH:
            run.call(f, back, fatal=True)
            raise StopIteration
        run.call(f, back, lambda at: too_deep(k + 1, at))

    def expect(what, address, cause):
        r = run.record()
        need(r["magic"] == 0x544C4146 and r["kind"] == 4 and r["pc"] == address and r["cfsr"] == cause,
             f"{what}: record {r}")
        print(f"fault: {what}: record pc={r['pc']:#x} cfsr={r['cfsr']:#x} pager={r['pager']:#x}")

    p.restore(up)
    try:
        too_deep(0, run.ret)
    except StopIteration:
        pass
    expect("one change too many", by_bank[DEPTH % 2][0], 1)

    # 7. Jumps that nothing makes: a gate out of turn, a bank that is not.
    for what, target in (("a gate with nothing to return from", GATE),
                         ("past the gate in turn", None), ("a bank that does not exist", FAR + 14 * STRIDE),
                         ("behind a bank's last page", FAR + img.sizes[0] * 0x2000)):
        p.restore(up)
        if target is None:
            f = by_bank[0][0]
            p.uc.reg_write(A.UC_ARM_REG_LR, run.ret | 1)
            need(p.run([img.run_at(f)], f) == img.run_at(f), "call before the wrong return")
            target = GATE + 4
        need(p.run([run.s["reboot"]], target) == run.s["reboot"], what)
        expect(what, target, 1)
    p.count.update(faults=0, lines=0)

    # 8. The other slot's image has no banks: RAM keeps what the banked one
    # left, as after a warm reboot; then back.
    if old:
        p.restore(up)
        run.call(by_bank[0][0], run.ret)
        other = Run(p, old, rng)
        for r in (p, ):
            r.active, r.sys, r.mpu = [], {}, [[0, 0] for _ in range(8)]
        p.sync()
        other.start(1)
        for a in rng.sample(old.plan["common"], 300):
            other.common(a)
        say("other slot: the image without banks started, 300 paged functions entered")
        up2 = p.save()
        need(p.run([other.s["reboot"]], by_bank[0][0]) == other.s["reboot"], "a link address without banks")
        r = other.record()
        # Not `cfsr`: images before PG-4 record it as 0 (docs/regressions.md).
        need(r["pc"] == by_bank[0][0], f"record {r}")
        print(f"fault: a bank's address in the image without banks: record pc={r['pc']:#x} cfsr={r['cfsr']:#x}")
        p.restore(up2)
        p.active, p.sys, p.mpu = [], {}, [[0, 0] for _ in range(8)]
        p.sync()
        p.count.update(faults=0, lines=0)
        run.start(0)
        for f in everything[:300]:
            run.call(f, run.ret)
        say("back: the banked image started again, 300 calls")
    else:
        print("other slot: not run (no --unbanked image)")
    print("PASS")


if __name__ == "__main__":
    try:
        main()
    except Wrong as e:
        print(f"FAIL: {e}")
        sys.exit(1)
