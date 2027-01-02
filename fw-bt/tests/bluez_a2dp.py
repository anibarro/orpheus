"""Drive Rust Classic audio and AVRCP against a BlueZ sink."""

import argparse
import asyncio
from contextlib import suppress
import logging
import socket
import struct

from dbus_next import BusType, Variant
from dbus_next.aio import MessageBus
from dbus_next.errors import DBusError, InterfaceNotFoundError
from dbus_next.service import ServiceInterface, method

from peer_pipe import Pipe, uart_packet

SINK_UUID = "0000110b-0000-1000-8000-00805f9b34fb"
SOURCE_UUID = "0000110a-0000-1000-8000-00805f9b34fb"
TARGET_UUID = "0000110c-0000-1000-8000-00805f9b34fb"
CONTROLLER_UUID = "0000110e-0000-1000-8000-00805f9b34fb"
ADAPTER = "org.bluez.Adapter1"
TRANSPORT = "org.bluez.MediaTransport1"
PLAYER = "org.bluez.MediaPlayer1"
PROPERTIES = "org.freedesktop.DBus.Properties"
AGENT_PATH = "/orpheus_test/agent"
ENDPOINT_PATH = "/orpheus_test/sbc_sink"
# Joint stereo, 16 blocks, 8 subbands and loudness. Bitpool range 2–53,
# with encoded frames using 53 at the default media MTU.
SBC_FORMAT = {
    44100: (bytes.fromhex("21 15 02 35"), bytes.fromhex("01 9c bd 35")),
    48000: (bytes.fromhex("11 15 02 35"), bytes.fromhex("01 9c fd 35")),
}
INITIAL_RTP = (7, 100, 0x01020304)
RECONNECTED_RTP = (8, 0x9E377A1D, 0x01020305)


class Agent(ServiceInterface):
    def __init__(self):
        super().__init__("org.bluez.Agent1")

    @method()
    def RequestConfirmation(self, device: "o", passkey: "u"):
        pass

    @method()
    def RequestAuthorization(self, device: "o"):
        pass

    @method()
    def AuthorizeService(self, device: "o", uuid: "s"):
        pass

    @method()
    def Cancel(self):
        pass

    @method()
    def Release(self):
        pass


class SinkEndpoint(ServiceInterface):
    def __init__(self):
        super().__init__("org.bluez.MediaEndpoint1")
        self.configured = asyncio.Queue()

    @method()
    def SetConfiguration(self, transport: "o", properties: "a{sv}"):
        self.configured.put_nowait((transport, properties))

    @method()
    def ClearConfiguration(self, transport: "o"):
        pass

    @method()
    def Release(self):
        pass


async def interface(bus, path, name):
    obj = bus.get_proxy_object("org.bluez", path, await bus.introspect("org.bluez", path))
    return obj.get_interface(name)


async def receive_hci(pipe, reader):
    while data := await reader.read(61):
        logging.debug("receive H4 bytes (%d bytes)", len(data))
        await pipe.turn("h4 " + data.hex())
    raise EOFError("BlueZ H4 socket closed")


async def send_hci(pipe, writer, reused_key, short_write):
    prefix = bytearray()
    while True:
        _, text = await pipe.work.get()
        protocol, _, data = text.partition(" ")
        if protocol not in ("h4", "h4-more"):
            raise RuntimeError(f"unexpected firmware radio output {text}")
        chunk = bytes.fromhex(data)
        prefix.extend(chunk[:3 - len(prefix)])
        logging.debug("send H4 %s (%d bytes)", chunk[:4].hex(), len(chunk))
        writer.write(chunk)
        await writer.drain()
        if protocol == "h4-more":
            short_write.set()
        else:
            if prefix == b"\x01\x0b\x04":  # HCI Link Key Request Reply
                reused_key.set()
            prefix.clear()


async def verify_remote(bus, device_path, pipe):
    control = await interface(bus, device_path, "org.bluez.MediaControl1")
    assert await control.get_connected()
    player_path = await control.get_player()
    player = await interface(bus, player_path, PLAYER)
    props = await interface(bus, player_path, PROPERTIES)

    title = "Été dans le brouillard"
    await pipe.uart(0x31, b"\x00")
    await pipe.uart(0x31, b"\x01\x00\xd7")
    for index, (field, width) in enumerate(zip((title, "Album", "Genre", "Artist"), (72, 52, 20, 52))):
        await pipe.uart(0x31, bytes([index + 2]) + field.encode().ljust(width, b"\x00"))
    await pipe.uart(0x31, b"\xff")
    while True:
        track = (await props.call_get_all(PLAYER)).get("Track")
        if track is not None and track.value.get("Title") == Variant("s", title):
            break
        await asyncio.sleep(.05)
    attrs = {key: value.value for key, value in track.value.items()}
    assert attrs["Artist"] == "Artist" and attrs["Album"] == "Album" and attrs["Genre"] == "Genre"
    assert attrs["Duration"] == 215_000

    await player.call_next()
    await pipe.expect(1, b"\x4b")
    print("BlueZ read the AVRCP track and the player received the Next key over UART")


async def verify_volume(transport, pipe):
    async def read_volume():
        await pipe.uart(0x25)
        opcode, payload = await pipe.uart_events.get()
        assert opcode == 0x25 and len(payload) == 1 and payload[0] <= 127, (opcode, payload)
        return payload[0]

    initial = await transport.get_volume()
    assert 0 <= initial <= 127
    assert await read_volume() == initial

    levels = [(85 if initial != 85 else 84, 42), (94, 61)]
    for player_level, sink_level in levels:
        await pipe.uart(0x26, bytes([player_level]))
        while await transport.get_volume() != player_level:
            await asyncio.sleep(.05)
        while await read_volume() != player_level:
            await asyncio.sleep(.05)

        await transport.set_volume(sink_level)
        await pipe.expect(0x26, bytes([sink_level]))
        assert await read_volume() == sink_level
    print("BlueZ and the player exchanged AVRCP absolute volume twice in both directions")


async def receive_sbc(media, rx_mtu, sample_rate, index, skipped_samples, seed=INITIAL_RTP):
    packet = await asyncio.get_running_loop().sock_recv(media, rx_mtu)
    assert len(packet) == 13 + 119
    sequence, timestamp, ssrc = seed
    assert packet[:12] == struct.pack(
        ">BBHII", 0x80, 96, sequence + index, timestamp + index * 128 + skipped_samples, ssrc
    )
    assert packet[12:16] == SBC_FORMAT[sample_rate][1]


async def stream_audio(pipe, media, rx_mtu, sample_rate, packets, skipped_samples=0):
    for index in packets:
        assert await pipe.turn("pcm") == {"pcm": "256"}
        await receive_sbc(media, rx_mtu, sample_rate, index, skipped_samples)


async def verify_h4_backpressure(pipe, media, rx_mtu, sample_rate, index, short_write):
    assert await pipe.turn("h4-budget 17") == {}
    for _ in range(2):
        assert await pipe.turn("pcm") == {"pcm": "256"}
    await short_write.wait()
    await pipe.uart(6, b"\x02")
    await pipe.expect(6, b"ATS2851\x00")
    try:
        await asyncio.wait_for(asyncio.get_running_loop().sock_recv(media, rx_mtu), .05)
    except TimeoutError:
        pass
    else:
        raise AssertionError("BlueZ received audio before the H4 frame finished transmitting")
    assert await pipe.turn("h4-unlimited") == {}
    for sent in range(index, index + 2):
        await receive_sbc(media, rx_mtu, sample_rate, sent, 0)
    print("BlueZ received both SBC packets in order after a short H4 write and TX stall")


async def verify_uart_backpressure(pipe, media, rx_mtu, sample_rate, index):
    assert await pipe.turn("uart-budget 3") == {}
    assert await pipe.turn("uart " + uart_packet(6, b"\x02").hex()) == {}
    assert pipe.uart_bytes == b"\xaa\x00\x02"
    assert pipe.uart_events.empty()
    await stream_audio(pipe, media, rx_mtu, sample_rate, [index])
    assert await pipe.turn("uart-unlimited") == {}
    await pipe.expect(0, b"\x06")
    await pipe.expect(6, b"ATS2851\x00")
    print("BlueZ received audio while the UART held a partial acknowledgment")


async def hold_capture_backlog(pipe, sample_rate):
    assert await pipe.turn("hold-capture") == {"capture": f"{sample_rate} 2"}
    assert await pipe.turn("media-hold") == {}
    for _ in range(2):
        assert await pipe.turn("pcm") == {"pcm": "256"}
    assert await pipe.turn("pcm 94") == {"pcm": "94"}


async def verify_capture_gap(pipe, media, rx_mtu, sample_rate, index):
    await hold_capture_backlog(pipe, sample_rate)
    assert await pipe.turn("capture-gap 0") == {"gap": "unchanged"}
    assert await pipe.turn("capture-gap 512") == {"gap": "renewed"}
    assert await pipe.turn("held-gap 512") == {"gap": "stale"}
    assert await pipe.turn("held-pcm") == {"pcm": "stale"}
    assert await pipe.turn("capture-state") == {"capture": f"{sample_rate} 2"}
    assert await pipe.turn("media-release") == {}
    skipped_samples = 2 * 128 + 47 + 512
    await stream_audio(pipe, media, rx_mtu, sample_rate, [index], skipped_samples)
    print(f"BlueZ received continuous RTP sequence numbers and an extra {skipped_samples} sample frames after a capture gap")
    return skipped_samples


async def submit_fresh_frame(pipe, media, rx_mtu, sample_rate):
    assert await pipe.turn("capture-state") == {"capture": f"{sample_rate} 2"}
    assert await pipe.turn("held-pcm") == {"pcm": "stale"}
    assert await pipe.turn("pcm 162") == {"pcm": "162"}
    try:
        await asyncio.wait_for(asyncio.get_running_loop().sock_recv(media, rx_mtu), .05)
    except TimeoutError:
        pass
    else:
        raise AssertionError("previous capture backlog reached the new capture interval")
    assert await pipe.turn("pcm 94") == {"pcm": "94"}


async def verify_suspend_and_disconnect(transport, device, pipe, sample_rate, skipped_samples):
    assert await pipe.turn("media-release") == {}
    for _ in range(3):
        await asyncio.sleep(.025)
        assert await transport.get_state() == "idle"
        assert await pipe.turn("capture-state") == {"capture": "off"}
        assert await pipe.turn("held-pcm") == {"pcm": "stale"}

    # BlueZ sends Start when a sink client acquires the suspended transport.
    fd, rx_mtu, _ = await transport.call_acquire()
    with socket.socket(fileno=fd) as media:
        media.setblocking(False)
        await submit_fresh_frame(pipe, media, rx_mtu, sample_rate)
        skipped_samples += 2 * 128
        await receive_sbc(media, rx_mtu, sample_rate, 175, skipped_samples)
        await stream_audio(pipe, media, rx_mtu, sample_rate, range(176, 350), skipped_samples)
        print(f"BlueZ received 350 ordered SBC packets at {sample_rate} Hz across sink Suspend and Start")
        await hold_capture_backlog(pipe, sample_rate)
        assert await pipe.turn("uart-hold") == {}
        identity_query = uart_packet(6, b"\x02")
        assert await pipe.turn("uart " + identity_query.hex()) == {}
        await device.call_disconnect()


async def connect_sink(bus, sink, pipe, addr, sample_rate):
    await pipe.uart(3, addr)
    await pipe.expect(2, b"\x05\x00" + addr)
    await pipe.expect(2, b"\x00\x00" + addr)
    await pipe.expect(2, b"\x02\x00" + addr)

    path, properties = await sink.configured.get()
    assert properties["UUID"].value == SINK_UUID
    assert properties["Codec"].value == 0  # SBC
    assert properties["Configuration"].value == SBC_FORMAT[sample_rate][0]
    return properties["Device"].value, await interface(bus, path, TRANSPORT)


async def acquire_sink(pipe, transport):
    await pipe.uart(5, b"\x14\x00")
    while await transport.get_state() != "pending":
        await asyncio.sleep(.05)
    return await transport.call_try_acquire()


async def wait_sink_delay(pipe, tenths_ms):
    expected = "off" if tenths_ms is None else str(tenths_ms)
    async with asyncio.timeout(2):
        while (await pipe.turn("sink-delay")) != {"delay": expected}:
            await asyncio.sleep(.01)


async def exercise(bus, sink, pipe, address, sample_rate, reused_key, short_write):
    addr = bytes.fromhex(address.replace(":", ""))[::-1]
    assert await pipe.turn(f"boot {sample_rate}") == {}
    await pipe.expect(0x23, b"")
    await pipe.uart(0, b"\x0f\x0c\x03")
    while True:
        event, params = await pipe.uart_events.get()
        if event == 4:
            raise AssertionError(f"inquiry missed the BlueZ adapter {address}")
        if event == 3 and params.startswith(addr):
            break
    await pipe.expect(4, b"")

    device_path, transport = await connect_sink(bus, sink, pipe, addr, sample_rate)
    device = await interface(bus, device_path, "org.bluez.Device1")
    assert await device.get_paired()
    device_props = await interface(bus, device_path, PROPERTIES)
    uuids = await device_props.call_get("org.bluez.Device1", "UUIDs")
    assert {SOURCE_UUID, TARGET_UUID, CONTROLLER_UUID}.issubset(uuids.value)
    await wait_sink_delay(pipe, 0)

    fd, rx_mtu, _ = await acquire_sink(pipe, transport)
    with socket.socket(fileno=fd) as media:
        media.setblocking(False)
        await stream_audio(pipe, media, rx_mtu, sample_rate, range(80))
        await transport.set_delay(1375)
        await wait_sink_delay(pipe, 1375)
        print("BlueZ reported a 137.5 ms sink delay during playback")
        await verify_h4_backpressure(pipe, media, rx_mtu, sample_rate, 80, short_write)
        await verify_uart_backpressure(pipe, media, rx_mtu, sample_rate, 82)
        skipped_samples = await verify_capture_gap(pipe, media, rx_mtu, sample_rate, 83)
        await stream_audio(pipe, media, rx_mtu, sample_rate, range(84, 175), skipped_samples)
        await verify_remote(bus, device_path, pipe)
        await verify_volume(transport, pipe)
        await hold_capture_backlog(pipe, sample_rate)
        await transport.call_release()

    await verify_suspend_and_disconnect(transport, device, pipe, sample_rate, skipped_samples)
    await wait_sink_delay(pipe, None)
    assert pipe.uart_events.empty()
    assert await pipe.turn("uart-release") == {}
    await pipe.expect(0, b"\x06")
    await pipe.expect(6, b"ATS2851\x00")
    await pipe.expect(2, b"\x03\x00" + addr)
    await pipe.expect(2, b"\x01\x00" + addr)
    assert not await device.get_connected() and await device.get_paired()
    assert await pipe.turn("capture-state") == {"capture": "off"}
    assert await pipe.turn("sink-delay") == {"delay": "off"}
    assert await pipe.turn("media-release") == {}

    reused_key.clear()
    reconnected_path, transport = await connect_sink(bus, sink, pipe, addr, sample_rate)
    assert reconnected_path == device_path and await device.get_connected()
    assert reused_key.is_set(), "reconnect did not reply with the stored link key"
    await wait_sink_delay(pipe, 0)
    fd, rx_mtu, _ = await acquire_sink(pipe, transport)
    with socket.socket(fileno=fd) as media:
        media.setblocking(False)
        await submit_fresh_frame(pipe, media, rx_mtu, sample_rate)
        await receive_sbc(media, rx_mtu, sample_rate, 0, 0, RECONNECTED_RTP)
        print("BlueZ reconnected using the stored bond and received audio with a new RTP seed")
        await pipe.uart(0x24)
    await pipe.expect(2, b"\x03\x00" + addr)
    await pipe.expect(0x29, b"\x01")
    await pipe.expect(0x24, b"")


async def run_peer(bus, sink, address, h4_path, command, sample_rate):
    reader, writer = await asyncio.open_unix_connection(h4_path)
    try:
        process = await asyncio.create_subprocess_exec(
            *command, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE
        )
        pipe = Pipe(process)
        reused_key = asyncio.Event()
        short_write = asyncio.Event()
        try:
            async with asyncio.TaskGroup() as group:
                read_hci = group.create_task(receive_hci(pipe, reader))
                write_hci = group.create_task(send_hci(pipe, writer, reused_key, short_write))
                try:
                    await exercise(bus, sink, pipe, address, sample_rate, reused_key, short_write)
                    layout = await pipe.turn("layout")
                    if "stack" in layout:
                        stack = int(layout["stack"])
                        assert stack > 0
                        print(f"MIPS32r2 BlueZ harness stack touched {stack} bytes")
                finally:
                    read_hci.cancel()
                    write_hci.cancel()
        finally:
            process.stdin.close()
            try:
                status = await asyncio.wait_for(process.wait(), 2)
                if status != 0:
                    raise RuntimeError(f"Rust peer exited with status {status}")
            except TimeoutError:
                process.kill()
                await process.wait()
                raise
    finally:
        writer.close()
        with suppress(BrokenPipeError, ConnectionResetError):
            await writer.wait_closed()


async def verify(args):
    bus = await MessageBus(bus_type=BusType.SYSTEM, negotiate_unix_fd=True).connect()
    try:
        for attempt in range(50):
            try:
                adapter = await interface(bus, args.adapter, ADAPTER)
                break
            except (DBusError, InterfaceNotFoundError):
                if attempt == 49:
                    raise
                await asyncio.sleep(.1)
        await adapter.set_powered(True)
        address = await adapter.get_address()
        manager = await interface(bus, "/org/bluez", "org.bluez.AgentManager1")
        bus.export(AGENT_PATH, Agent())
        await manager.call_register_agent(AGENT_PATH, "NoInputNoOutput")
        await manager.call_request_default_agent(AGENT_PATH)
        sink = SinkEndpoint()
        bus.export(ENDPOINT_PATH, sink)
        media = await interface(bus, args.adapter, "org.bluez.Media1")
        await media.call_register_endpoint(ENDPOINT_PATH, {
            "UUID": Variant("s", SINK_UUID),
            "Codec": Variant("y", 0),
            "Capabilities": Variant("ay", bytes.fromhex("ff ff 02 35")),
            "DelayReporting": Variant("b", True),
        })
        await adapter.set_pairable(True)
        await adapter.set_discoverable(True)
        await run_peer(bus, sink, address, args.h4_socket, args.command, args.sample_rate)
    finally:
        bus.disconnect()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adapter", required=True, help="isolated BlueZ adapter object path")
    parser.add_argument("--h4-socket", required=True, help="btvirt BR/EDR controller socket")
    parser.add_argument("--sample-rate", type=int, choices=tuple(SBC_FORMAT), default=44100)
    parser.add_argument("--verbose", action="store_true")
    parser.add_argument("command", nargs=argparse.REMAINDER, help="peer executable and any arguments")
    args = parser.parse_args()
    if not args.command:
        parser.error("a peer executable is required")
    if args.verbose:
        logging.basicConfig(level=logging.DEBUG)
    asyncio.run(asyncio.wait_for(verify(args), 30))
