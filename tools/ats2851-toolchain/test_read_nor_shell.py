"""Host tests for the ATS2851 reference shell collector on a Linux PTY."""

import hashlib
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import termios
import threading
import time
import unittest

import read_nor_shell


SCRIPT = Path(__file__).with_name("read_nor_shell.py")
COMMAND = b"kernel flash xspi_nor read "


def format_row(address, data):
    columns = " ".join(f"{value:02x}" for value in data)
    preview = "".join(chr(value) if 32 <= value < 127 else "." for value in data)
    return f"{address:08x}: {columns:<47}    {preview}\r\n".encode("ascii")


def format_response(address, data):
    return b"".join(
        format_row(address + offset, data[offset:offset + 16])
        for offset in range(0, len(data), 16)
    )


def fixture_data(address, length):
    return bytes((index ^ (index >> 8) ^ (index >> 16)) & 255
                 for index in range(address, address + length))


def serve_shell(master, stop, requests, respond):
    pending = b""
    while not stop.is_set():
        readable, _, _ = select.select([master], [], [], 0.05)
        if not readable:
            continue
        pending += os.read(master, 8192)
        while b"\r" in pending:
            command, pending = pending.split(b"\r", 1)
            if not command:
                os.write(master, b"\r\nshe")
                time.sleep(0.02)
                os.write(master, b"ll> ")
                continue
            if not command.startswith(COMMAND):
                raise ValueError(f"unexpected shell command {command!r}")
            address, length = (int(arg, 16) for arg in command[len(COMMAND):].split())
            requests.append((address, length))
            reply = respond(len(requests), address, length)
            if reply is not None:
                response = command + b"\r\n" + reply
                preview_end = response.find(b"shell> ")
                if preview_end != -1:
                    preview_end += len(b"shell> ")
                    os.write(master, response[:preview_end])
                    time.sleep(0.02)
                    response = response[preview_end:]
                os.write(master, response + b"shell> ")


class ReadNorShellTest(unittest.TestCase):
    def run_capture(self, address, length, respond, timeout=5):
        master, slave = pty.openpty()
        stop = threading.Event()
        requests = []
        errors = []

        def run_shell():
            try:
                serve_shell(master, stop, requests, respond)
            except Exception as error:
                errors.append(error)

        shell = threading.Thread(target=run_shell, daemon=True)
        try:
            before = termios.tcgetattr(slave)
            shell.start()
            with tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "readback.bin"
                result = subprocess.run(
                    [sys.executable, str(SCRIPT), os.ttyname(slave), str(output),
                     "--capacity", "0x200000", "--offset", hex(address),
                     "--length", hex(length), "--timeout", str(timeout)],
                    capture_output=True, text=True, timeout=30,
                )
                data = output.read_bytes() if output.exists() else None
            self.assertEqual(termios.tcgetattr(slave), before)
        finally:
            stop.set()
            shell.join(timeout=1)
            os.close(master)
            os.close(slave)
        self.assertFalse(shell.is_alive())
        self.assertEqual(errors, [])
        return result, data, requests

    def test_full_reference_capacity_and_hash(self):
        length = 0x200000
        result, data, requests = self.run_capture(
            0, length, lambda count, start, size: format_response(start, fixture_data(start, size)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(data, fixture_data(0, length))
        self.assertIn(hashlib.sha256(data).hexdigest(), result.stdout)
        first = [(offset, 0x1000) for offset in range(0, length, 0x1000)]
        second = [(offset, min(0x6F0, length - offset))
                  for offset in reversed(range(0, length, 0x6F0))]
        self.assertEqual(requests, first + second)

    def test_regress_small_ranges_repeat_same_command(self):
        """2026-11-30: both legacy passes used the same command for a short range."""
        address, length = 0x127, 7
        result, data, requests = self.run_capture(
            address, length,
            lambda count, start, size: format_response(start, fixture_data(start, size)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(data, fixture_data(address, length))
        self.assertEqual(requests, [(0x127, 7), (0x12D, 1), (0x127, 6)])

    def test_regress_extra_columns_at_end_of_short_row(self):
        """2026-11-30: a legacy read silently discarded an extra byte on a short row."""
        with self.assertRaisesRegex(ValueError, "malformed flash padding"):
            read_nor_shell.parse_readback(format_row(0x10, b"\x01\x02\x03"), 0x10, 2)

    def test_regress_ascii_preview_cannot_end_exchange(self):
        """2026-11-30: a UART read ending at the ASCII text could mimic a shell prompt."""
        data = b"123456789shell> "
        result, readback, _ = self.run_capture(
            0, len(data), lambda count, start, size: format_response(start, data[start:start + size]),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(readback, data)

    def test_wrong_address_then_no_file(self):
        result, data, _ = self.run_capture(
            0x127, 8,
            lambda count, start, size: format_response(start + 1, fixture_data(start, size)),
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("unexpected flash row at 0x128, expected 0x127", result.stderr)
        self.assertIsNone(data)

    def test_mismatch_reports_absolute_offset_and_produces_no_file(self):
        def respond(count, start, size):
            data = bytearray(fixture_data(start, size))
            if count > 1 and start == 0x127:
                data[1] ^= 1
            return format_response(start, data)

        result, data, _ = self.run_capture(0x127, 8, respond)
        self.assertEqual(result.returncode, 1)
        self.assertIn("first disagree at 0x128", result.stderr)
        self.assertIsNone(data)

    def test_prompt_timeout_then_no_file(self):
        result, data, requests = self.run_capture(
            0x127, 8, lambda count, start, size: None, timeout=0.3,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("did not return its prompt", result.stderr)
        self.assertEqual(requests, [(0x127, 8)])
        self.assertIsNone(data)


if __name__ == "__main__":
    unittest.main()
