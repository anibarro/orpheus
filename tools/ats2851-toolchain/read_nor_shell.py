#!/usr/bin/env python3
"""Read an ATS2851 NOR range twice through the Actions UART debug shell."""

import argparse
import hashlib
import math
import os
from pathlib import Path
import re
import select
import termios
import time
import tty


PROMPT = b"shell> "
ROW_ADDRESS = re.compile(rb"^([0-9a-fA-F]{8}):")
HEX_COLUMNS = re.compile(rb"(?: [0-9a-fA-F]{2})+")
PRINTABLE = bytes(value if 32 <= value <= 126 else 46 for value in range(256))


def exchange(port, request, timeout):
    deadline = time.monotonic() + timeout
    pending = memoryview(request)
    while pending:
        remaining = max(0, deadline - time.monotonic())
        _, writable, _ = select.select([], [port], [], remaining)
        if not writable or remaining == 0:
            raise TimeoutError("the debug shell command could not be sent")
        try:
            written = os.write(port, pending)
        except BlockingIOError:
            continue
        if not written:
            raise OSError("UART closed during a command write")
        pending = pending[written:]

    response = bytearray()
    while time.monotonic() < deadline:
        readable, _, _ = select.select([port], [], [], max(0, deadline - time.monotonic()))
        if not readable:
            break
        try:
            block = os.read(port, 8192)
        except BlockingIOError:
            continue
        if not block:
            raise OSError("UART closed while waiting for the debug shell")
        response.extend(block)
        if len(response) > 65536:
            raise ValueError("unexpectedly long UART response")
        if response == PROMPT or response.endswith((b"\n" + PROMPT, b"\r" + PROMPT)):
            return bytes(response)
    raise TimeoutError(
        f"the debug shell did not return its prompt after {request.decode('ascii').strip()!r}"
    )


def parse_readback(response, address, length):
    result = bytearray()
    for line in response.splitlines():
        row = ROW_ADDRESS.match(line)
        if row is None:
            continue
        expected = address + len(result)
        if int(row[1], 16) != expected or len(result) == length:
            raise ValueError(f"unexpected flash row at {int(row[1], 16):#x}, expected {expected:#x}")

        # The Actions formatter prints 16 byte columns, space-padding a
        # short row, then four spaces and its printable ASCII preview.
        width = min(16, length - len(result))
        columns = line[row.end():row.end() + 3 * width]
        if len(columns) != 3 * width or HEX_COLUMNS.fullmatch(columns) is None:
            raise ValueError(f"malformed flash columns at {expected:#x}")
        data = bytes.fromhex(columns.decode("ascii"))
        tail = line[row.end() + len(columns):]
        if tail != b" " * (3 * (16 - width) + 4) + data.translate(PRINTABLE):
            raise ValueError(f"malformed flash padding or ASCII preview at {expected:#x}")
        result.extend(data)
    if len(result) != length:
        raise ValueError(f"received {len(result)} flash bytes, expected {length}")
    return result


def read_range(port, address, length, request_size, timeout, reverse=False):
    result = bytearray(length)
    offsets = range(0, length, request_size)
    for offset in reversed(offsets) if reverse else offsets:
        start = address + offset
        size = min(request_size, length - offset)
        command = f"kernel flash xspi_nor read {start:x} {size:x}\r".encode("ascii")
        result[offset:offset + size] = parse_readback(exchange(port, command, timeout), start, size)
    return result


def capture(port_name, address, length, timeout):
    port = os.open(port_name, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        settings = termios.tcgetattr(port)
        try:
            tty.setraw(port, termios.TCSANOW)
            raw = termios.tcgetattr(port)
            raw[2] |= termios.CLOCAL | termios.CREAD
            raw[2] &= ~(termios.CSTOPB | termios.CRTSCTS)
            raw[4] = raw[5] = termios.B3000000
            termios.tcsetattr(port, termios.TCSAFLUSH, raw)
            exchange(port, b"\r", timeout)
            first = read_range(port, address, length, 0x1000, timeout)
            # Shift the shell's internal 256-byte boundaries and visit
            # higher offsets first to help detect stale driver buffers.
            second_size = min(0x6F0, max(1, length - 1))
            second = read_range(port, address, length, second_size, timeout, reverse=True)
        finally:
            termios.tcsetattr(port, termios.TCSANOW, settings)
    finally:
        os.close(port)

    if first != second:
        mismatch = next(index for index, pair in enumerate(zip(first, second)) if pair[0] != pair[1])
        raise ValueError(f"the two flash reads first disagree at {address + mismatch:#x}")
    return first


def number(value):
    return int(value, 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port")
    parser.add_argument("output", type=Path)
    parser.add_argument("--capacity", type=number, required=True, help="measured NOR size in bytes")
    parser.add_argument("--offset", type=number, default=0)
    parser.add_argument("--length", type=number, required=True)
    parser.add_argument("--timeout", type=float, default=5, help="seconds per shell command")
    args = parser.parse_args()
    if not 0 < args.capacity <= 1 << 32:
        parser.error("capacity must fit the 32-bit NOR address space")
    if args.offset < 0 or args.length <= 0 or args.offset + args.length > args.capacity:
        parser.error("requested range must be within the supplied NOR capacity")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("command timeout must be positive and finite")
    if args.output.exists():
        parser.error("output already exists")

    try:
        data = capture(args.port, args.offset, args.length, args.timeout)
        with args.output.open("xb") as output:
            output.write(data)
    except (OSError, ValueError, termios.error) as error:
        parser.exit(1, f"{error}\n")
    print(f"Read {len(data)} bytes twice, SHA-256 {hashlib.sha256(data).hexdigest()}")


if __name__ == "__main__":
    main()
