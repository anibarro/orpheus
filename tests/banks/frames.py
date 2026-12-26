#!/usr/bin/env python3
"""Changes of code bank per drawn frame (docs/plan/02-architecture.md §3.7).

    cargo build -p orpheus-sim && cargo xtask build
    python3 tests/banks/frames.py [CASES] [--top N]

Needs valgrind and arm-none-eabi-nm. CASES (tests/banks/cases.txt) has one
case a line: `name | script to the screen | script that is counted`. Each is
run in the simulator under callgrind without and with the counted part; the
difference of the call counts is that part's.

Which bank a function is in comes from its address in
target/orpheus/firmware.elf. One the firmware inlined counts where its
callers are, if they agree. The card task's picture jobs are counted as jobs:
each is one change into the bank `pictures` (the wallpaper's: none) and one
after each rest of a long one. A call from outside a bank into it is one change
there and one back. Not seen: code only the firmware has, and what the host's
compiler inlines differently. The limit is about 20 changes a frame.
"""

import argparse
import collections
import json
import os
import re
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SIM = os.path.join(ROOT, "target/debug/orpheus-sim")
ELF = os.path.join(ROOT, "target/orpheus/firmware.elf")
LAYOUT = os.path.join(ROOT, "target/orpheus/layout.json")
HOST = "orpheus_sim::"
# The simulator's stand-ins for the card task's picture jobs, which the
# firmware has in the bank `pictures`: one change a job, `JOB` counts them.
CARD = ("orpheus_sim::pictures::", "orpheus_sim::photos::")
JOB = ">::show_picture"


def norm(n):
    """The firmware's name of a function of the simulator."""
    return (n.replace("orpheus_sim::apps::HostServices", "firmware::services::Fw")
             .replace("orpheus_fs::host::OverlayDisk", "yoton_bsp::card::Card"))


def firmware():
    """{function: name of its bank or 'common'}"""
    with open(LAYOUT) as f:
        banks = [b["name"] for b in json.load(f)["pages"]["banks"]]
    out = {}
    nm = subprocess.run(["arm-none-eabi-nm", "-C", ELF], capture_output=True, text=True, check=True)
    for line in nm.stdout.splitlines():
        m = re.match(r"(\w+) [tTwW] (.*)", line)
        if m:
            a = int(m[1], 16) & ~1
            out[m[2]] = banks[(a - 0x400000) // 0x40000] if 0x400000 <= a < 0x7C0000 else "common"
    return out


def run(script, tmp):
    """(screen, frames drawn, {(caller, callee): calls})"""
    cg = os.path.join(tmp, "callgrind")
    r = subprocess.run(["valgrind", "--tool=callgrind", f"--callgrind-out-file={cg}", "--compress-strings=yes",
                        SIM, "--script", script, "--out", tmp], capture_output=True, text=True, cwd=ROOT)
    m = re.search(r"screen: (.*?)  frames: (\d+)", r.stdout)
    if not m:
        sys.exit(f"{script}\n{r.stdout}{r.stderr[-800:]}")
    names, calls, cur, callee = {}, collections.Counter(), None, None

    def name(s):
        k = re.match(r"\((\d+)\)(?: (.*))?$", s)
        if k[2]:
            names[k[1]] = re.sub(r"'\d+$", "", k[2])  # a recursion's level
        return names[k[1]]

    with open(cg) as f:
        for line in f:
            line = line.rstrip("\n")
            if line.startswith("fn="):
                cur = name(line[3:])
            elif line.startswith("cfn="):
                callee = name(line[4:])
            elif line.startswith("calls="):
                calls[cur, callee] += int(line[6:].split()[0])
    return m[1], int(m[2]), calls


def places(calls, fw):
    """{function of the simulator: where the firmware has it}"""
    callers = collections.defaultdict(set)
    for a, b in calls:
        if a != b:
            callers[b].add(a)
    k, unknown = {}, []
    for f in sorted(set(callers) | {a for a, _ in calls}):
        if any(c in f for c in CARD):
            k[f] = "pictures"
        elif norm(f) in fw:
            k[f] = fw[norm(f)]
        elif HOST in f and norm(f) == f:
            k[f] = "common"
        else:
            unknown.append(f)
    for _ in range(12):
        changed = False
        for f in unknown:
            known = [c for c in callers[f] if c in k]
            at = {k[c] for c in known if HOST not in norm(c)} or {k[c] for c in known}
            v = at.pop() if len(at) == 1 else "common" if at else None
            if v and k.get(f) != v:
                k[f] = v
                changed = True
        if not changed:
            break
    return k


def main():
    ap = argparse.ArgumentParser(description="Changes of code bank per drawn frame.")
    ap.add_argument("cases", nargs="?", default=os.path.join(ROOT, "tests/banks/cases.txt"))
    ap.add_argument("--top", type=int, default=3, help="calls to show per case")
    args = ap.parse_args()
    fw = firmware()
    with open(args.cases) as f:
        cases = [c.strip() for c in f if c.strip() and not c.startswith("#")]
    for case in cases:
        name, to, counted = (x.strip() for x in case.split("|"))
        with tempfile.TemporaryDirectory() as tmp:
            _, f0, c0 = run(to, tmp)
            screen, f1, c1 = run(f"{to} {counted}", tmp)
        k = places(c1, fw)
        diff, per, top = c1 - c0, collections.Counter(), collections.Counter()
        for (a, b), v in diff.items():
            x, y = k.get(a, "common"), k.get(b, "common")
            # The simulator's own code, and the books' desk, which the
            # firmware runs in the card task and not in a frame.
            if y == "common" or x == y or HOST in norm(b) or "Desk>::step_with" in b:
                continue
            per[y] += v
            top[y, a, b] += v
        frames = f1 - f0
        loops = sum(v for (_, b), v in diff.items() if b.endswith("orpheus_sim::Host>::after_step"))
        each = " ".join(f"{b} {v / max(frames, 1):.1f}/frame {v / max(loops, 1):.1f}/loop" for b, v in per.items())
        jobs = sum(v for (_, b), v in diff.items() if b.endswith(JOB))
        print(f"{name}: {screen}, {frames} frames, {loops} loops: {each or 'no change of bank'}"
              + (f"; {jobs} picture jobs of the card task" if jobs else ""), flush=True)
        for (y, a, b), v in top.most_common(args.top):
            print(f"    {v:6} {y}: {a[:80]} -> {b[:90]}")


if __name__ == "__main__":
    main()
