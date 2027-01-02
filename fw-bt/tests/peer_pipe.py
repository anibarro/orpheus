"""Transactions for the Rust UART/HCI peer example."""

import asyncio


class Pipe:
    def __init__(self, process):
        self.process = process
        self.lock = asyncio.Lock()
        self.work = asyncio.Queue()
        self.uart_events = asyncio.Queue()
        self.uart_bytes = bytearray()

    async def turn(self, command):
        async with self.lock:
            if command == "reboot":
                self.uart_bytes.clear()
            self.process.stdin.write((command + "\n").encode("ascii"))
            await self.process.stdin.drain()
            result = {}
            while line := await self.process.stdout.readline():
                if line == b".\n":
                    return result
                kind, value = line.decode("ascii").strip().split(" ", 1)
                if kind == "radio":
                    self.work.put_nowait((kind, value))
                elif kind in ("uart", "uart-more"):
                    self.uart_bytes.extend(bytes.fromhex(value))
                    if kind == "uart":
                        for event in uart_frames(bytes(self.uart_bytes)):
                            self.uart_events.put_nowait(event)
                        self.uart_bytes.clear()
                elif kind == "error":
                    raise RuntimeError(f"Rust peer adapter: {value}")
                else:
                    result[kind] = value
            raise RuntimeError("Rust peer adapter exited during a transaction")

    async def expect(self, opcode, params):
        event = await self.uart_events.get()
        assert event == (opcode, params), f"expected UART {(opcode, params)!r}, got {event!r}"

    async def uart(self, opcode, params=b""):
        assert await self.turn("uart " + uart_packet(opcode, params).hex()) == {}
        await self.expect(0, bytes([opcode]))


def uart_packet(opcode, params):
    payload = bytes([opcode]) + params
    body = len(payload).to_bytes(2, "big") + payload
    return b"\xaa" + body + bytes([-sum(body) & 0xff])


def uart_frames(data):
    while data:
        assert data[0] == 0xaa and len(data) >= 5
        length = int.from_bytes(data[1:3], "big") + 4
        assert length <= len(data) and sum(data[1:length]) & 0xff == 0
        yield data[3], data[4:length - 1]
        data = data[length:]
