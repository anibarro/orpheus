#!/usr/bin/env python3
"""ALSA tests of the USB sound card (UAC-5, docs/plan/06-connectivity.md §2.7).

Drives the player's sound card (firmware feature `usb-audio`) through
`aplay`, `arecord` and `amixer`, and reads its counters with
`cargo xtask dev cmd 'usb audio stats'`. Nothing in the headphone jack that
shares ground with the computer (07 §7). `mic` records the room: the file is
deleted unless --keep. Needs alsa-utils; no other Python package.

    alsa_test.py info                  the card as ALSA sees it
    alsa_test.py formats               every rate and width, both directions
    alsa_test.py loop [--rate R]       a tone out and back (card started with
                                       `usb audio loop`): clicks, level, noise
    alsa_test.py volume                the computer's volume and mute on the player
    alsa_test.py keys                  the player's volume keys on the computer
    alsa_test.py mic                   the microphone's noise floor
    alsa_test.py drift --minutes 60    full duplex: gaps, ring fill, feedback

The exit code is 1 if a check failed. One client of the player at a time.
"""

import argparse
import array
import math
import os
import re
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PLAY_RATES, CAPTURE_RATES = (44100, 48000), (16000, 48000)
FAILED = []


def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what, flush=True)
    if not ok:
        FAILED.append(what)


def find_card():
    """(number, proc directory) of the player's card, by USB id."""
    for name in sorted(os.listdir("/proc/asound")):
        d = f"/proc/asound/{name}"
        try:
            with open(f"{d}/usbid") as f:
                if f.read().strip() == "1209:0001":
                    return name.removeprefix("card"), d
        except OSError:
            pass
    sys.exit("no sound card 1209:0001: start it on the player (or `usb audio`)")


def stats():
    """`usb audio stats` as a dictionary of integers."""
    r = subprocess.run(
        ["cargo", "xtask", "dev", "cmd", "usb audio stats", "--wait", "0"],
        cwd=ROOT, capture_output=True, text=True, timeout=300,
    )
    s = {k: int(v) for k, v in re.findall(r"(\w+)=(-?\d+)", r.stdout)}
    if "out" not in s:
        sys.exit(f"no stats from the player: {r.stdout[-300:]}{r.stderr[-300:]}")
    return s


def delta(a, b):
    keys = ("out", "in", "fb", "odd", "fail", "dry", "full", "skipped")
    return {k: b.get(k, 0) - a.get(k, 0) for k in keys}


def bits(fmt):
    return 16 if fmt == "S16_LE" else 24


def tone(path, rate, fmt, seconds, freq=997.0, peak=0.5):
    """A stereo sine as raw samples."""
    top = peak * (32767 if fmt == "S16_LE" else 2**31 - 1)
    # One second holds whole periods of a whole-numbered frequency.
    out = array.array("h" if fmt == "S16_LE" else "i")
    for n in range(rate):
        v = round(top * math.sin(2 * math.pi * freq * n / rate))
        if fmt == "S24_3LE":
            v &= ~0xFF
        out.extend((v, v))
    raw = out.tobytes()
    if fmt == "S24_3LE":
        raw = b"".join(raw[i + 1:i + 4] for i in range(0, len(raw), 4))
    with open(path, "wb") as f:
        for _ in range(seconds):
            f.write(raw)


def formats_of(proc):
    """The 24-bit format's ALSA name (3-byte slots in USB Audio 1.0)."""
    with open(f"{proc}/stream0") as f:
        return ["S16_LE", "S24_3LE" if "S24_3LE" in f.read() else "S32_LE"]


def alsa(tool, card, rate, fmt, channels, path, seconds=None):
    c = [tool, "-q", "-D", f"hw:{card},0", "-t", "raw", "-f", fmt, "-r", str(rate), "-c", str(channels)]
    if seconds:
        c += ["-d", str(seconds)]
    return subprocess.Popen(c + [path], stderr=subprocess.PIPE, text=True)


def finish(p, what):
    err = p.communicate()[1].strip()
    check(p.returncode == 0 and "run" not in err, f"{what}{': ' + err if err else ''}")


def channels_in(proc):
    with open(f"{proc}/stream0") as f:
        m = re.search(r"Capture:.*?Channels: (\d)", f.read(), re.S)
    return int(m.group(1)) if m else 1


def samples(path, fmt, channels):
    """The left channel as floats of full scale 1."""
    raw = open(path, "rb").read()
    if fmt == "S24_3LE":
        raw = b"".join(b"\0" + raw[i:i + 3] for i in range(0, len(raw) - 2, 3))
    a = array.array("h" if fmt == "S16_LE" else "i")
    a.frombytes(raw[: len(raw) // a.itemsize * a.itemsize])
    scale = 1 / (32768 if fmt == "S16_LE" else 2**31)
    return [x * scale for x in a[::channels]]


def db(x):
    return 20 * math.log10(max(x, 1e-9))


def analyse(x, rate, freq):
    """(peak, dB of what is not the tone, clicks) after the first half second."""
    x = x[rate // 2:]
    # y[n] = 2 cos w · y[n-1] - y[n-2] for a sine: what is left over is noise
    # (amplified) or a click.
    k = 2 * math.cos(2 * math.pi * freq / rate)
    left = [x[n] - k * x[n - 1] + x[n - 2] for n in range(2, len(x))]
    rms = math.sqrt(sum(v * v for v in left) / max(len(left), 1))
    # White noise through this predictor grows by sqrt(1 + k² + 1).
    noise = rms / math.sqrt(2 + k * k)
    clicks = sum(1 for v in left if abs(v) > max(12 * rms, 1e-3))
    return max(map(abs, x), default=0), db(noise), clicks


def do_formats(a, card, proc, tmp):
    ch = channels_in(proc)
    for fmt in formats_of(proc):
        for rate in PLAY_RATES:
            path = f"{tmp}/tone.raw"
            tone(path, rate, fmt, a.seconds)
            s0 = stats()
            finish(alsa("aplay", card, rate, fmt, 2, path), f"play {rate} Hz {bits(fmt)} bit")
            d = delta(s0, stats())
            check(d["out"] >= a.seconds * 1000 - 50, f"  {d['out']} packets")
            check(d["fail"] == d["odd"] == d["dry"] == d["full"] == 0, f"  {d}")
        for rate in CAPTURE_RATES:
            path = f"{tmp}/in.raw"
            s0 = stats()
            finish(alsa("arecord", card, rate, fmt, ch, path, a.seconds), f"record {rate} Hz {bits(fmt)} bit")
            d = delta(s0, stats())
            n = len(samples(path, fmt, ch))
            check(abs(n - rate * a.seconds) <= rate // 100, f"  {n} samples")
            check(d["fail"] == d["skipped"] == 0, f"  {d}")


def do_loop(a, card, proc, tmp):
    ch, fmt = channels_in(proc), formats_of(proc)[0]
    out, back = f"{tmp}/tone.raw", f"{tmp}/loop.raw"
    tone(out, a.rate, fmt, a.seconds + 4)
    p = alsa("aplay", card, a.rate, fmt, 2, out)
    time.sleep(1)
    r = alsa("arecord", card, a.rate, fmt, ch, back, a.seconds)
    finish(r, f"record while playing at {a.rate} Hz")
    finish(p, "play while recording")
    peak, noise, clicks = analyse(samples(back, fmt, ch), a.rate, 997.0)
    check(0.49 < peak < 0.51, f"loopback peak {peak:.3f} (0.5)")
    check(noise < -85, f"loopback noise {noise:.1f} dBFS (16-bit steps: about -101)")
    check(clicks == 0, f"{clicks} clicks")


def mixer(card, *args):
    return subprocess.run(["amixer", "-c", card, *args], capture_output=True, text=True).stdout


def playback_control(card):
    names = re.findall(r"'([^']+)'", mixer(card, "scontrols"))
    for n in names:
        if "Playback" in mixer(card, "sget", n):
            return n
    sys.exit(f"no playback control among {names}")


def do_volume(_a, card, _proc, _tmp):
    c = playback_control(card)
    seen = []
    for percent in (100, 75, 50, 25, 100):
        mixer(card, "sset", c, f"{percent}%", "unmute")
        seen.append(stats()["vol"])
    check(seen[0] == seen[4] == 0xBF, f"full volume is the DAC's 0 dB: {seen}")
    check(seen[0] > seen[1] > seen[2] > seen[3] > 0, "lower steps are lower")
    mixer(card, "sset", c, "mute")
    check(stats()["vol"] == 0, "mute")
    mixer(card, "sset", c, "unmute")
    check(stats()["vol"] == 0xBF, "unmute")


def do_keys(_a, card, _proc, _tmp):
    """The desktop must own the card (its profile on) for this one."""
    c = playback_control(card)
    mixer(card, "sset", c, "50%", "unmute")
    before = stats()["vol"]
    for key, better in (("down", lambda v: v < before), ("up", lambda v: v >= before)):
        subprocess.run(["cargo", "xtask", "dev", "cmd", f"usb audio key {key}", "--wait", "0"], cwd=ROOT,
                       capture_output=True, timeout=300)
        time.sleep(1)
        v = stats()["vol"]
        check(better(v), f"key {key}: volume code {before} -> {v}")


def do_mic(a, card, proc, tmp):
    ch, fmt = channels_in(proc), formats_of(proc)[1]
    path = f"{tmp}/mic.raw"
    finish(alsa("arecord", card, 48000, fmt, ch, path, a.seconds), "record the microphone")
    x = samples(path, fmt, ch)[24000:]
    mean = sum(x) / len(x)
    rms = math.sqrt(sum((v - mean) ** 2 for v in x) / len(x))
    check(rms > 1e-7, f"microphone {db(rms):.1f} dBFS rms, offset {mean:.5f}, peak {max(map(abs, x)):.4f}")


def do_drift(a, card, proc, tmp):
    ch = channels_in(proc)
    path = f"{tmp}/tone.raw"
    tone(path, a.rate, "S16_LE", 60)
    seconds = a.minutes * 60
    play = subprocess.Popen(
        ["aplay", "-q", "-D", f"hw:{card},0", "-t", "raw", "-f", "S16_LE", "-r", str(a.rate), "-c", "2", "-"],
        stdin=subprocess.PIPE, stderr=subprocess.PIPE)
    rec = alsa("arecord", card, 48000, "S16_LE", ch, "/dev/null", seconds)
    data = open(path, "rb").read()
    time.sleep(2)
    first = last = stats()
    fills, t0 = [], time.monotonic()
    os.set_blocking(play.stdin.fileno(), False)
    rest, next_look = memoryview(data), 30.0
    while (now := time.monotonic() - t0) < seconds and play.poll() is None:
        try:
            n = play.stdin.write(rest) or 0
            rest = rest[n:] or memoryview(data)
        except BlockingIOError:
            pass
        time.sleep(0.02)
        if now >= next_look:
            next_look += 30
            last = stats()
            fills.append(last["fill"])
            print(f"      {now:6.0f} s  fill {last['fill']}  ppm {last['ppm']}  {delta(first, last)}", flush=True)
    play.stdin.close()
    play.wait()
    rec.wait()
    d = delta(first, last)
    check(d["dry"] == d["full"] == d["skipped"] == d["fail"] == 0, f"{a.minutes} min: {d}")
    if fills:
        check(max(fills) - min(fills) < 200, f"fill {min(fills)}..{max(fills)} of 384")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=["info", "formats", "loop", "volume", "keys", "mic", "drift"])
    p.add_argument("--rate", type=int, default=48000, choices=PLAY_RATES)
    p.add_argument("--seconds", type=int, default=10)
    p.add_argument("--minutes", type=int, default=5)
    p.add_argument("--keep", metavar="DIR", help="write the raw files here and keep them")
    a = p.parse_args()
    card, proc = find_card()
    print(f"card {card}")
    if a.what == "info":
        print(open(f"{proc}/stream0").read())
        print(mixer(card, "contents"))
        return
    with tempfile.TemporaryDirectory() as tmp:
        if a.keep:
            os.makedirs(a.keep, exist_ok=True)
        globals()[f"do_{a.what}"](a, card, proc, a.keep or tmp)
    print("FAILED" if FAILED else "passed")
    sys.exit(bool(FAILED))


if __name__ == "__main__":
    main()
