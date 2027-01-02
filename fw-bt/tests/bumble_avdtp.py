"""Drive the integrated UART-to-Classic backend against a Bumble virtual sink."""

import argparse
import asyncio
from contextlib import contextmanager, suppress

from bumble import a2dp, avc, avctp, avdtp, avrcp, controller, device, hci, keys, l2cap, link, pairing


from peer_pipe import Pipe, uart_packet


class SourceController(controller.Controller):
    """Fill the virtual controller's HCI gaps for inquiry and security."""

    encryption_key_size = 16

    def __init__(self, name, **kwargs):
        super().__init__(name, **kwargs)
        self.lmp_features &= ~hci.LmpFeatureMask.BR_EDR_NOT_SUPPORTED
        self.lmp_features |= (
            hci.LmpFeatureMask.LMP_3_SLOT_PACKETS
            | hci.LmpFeatureMask.LMP_5_SLOT_PACKETS
            | hci.LmpFeatureMask.ENCRYPTION
            | hci.LmpFeatureMask.ENHANCED_DATA_RATE_ACL_2_MBPS_MODE
            | hci.LmpFeatureMask.ENHANCED_DATA_RATE_ACL_3_MBPS_MODE
            | hci.LmpFeatureMask.LMP_3_SLOT_ENHANCED_DATA_RATE_ACL_PACKETS
            | hci.LmpFeatureMask.LMP_5_SLOT_ENHANCED_DATA_RATE_ACL_PACKETS
            | hci.LmpFeatureMask.SECURE_SIMPLE_PAIRING_CONTROLLER_SUPPORT
            | hci.LmpFeatureMask.RSSI_WITH_INQUIRY_RESULTS
            | hci.LmpFeatureMask.EXTENDED_INQUIRY_RESPONSE
            | hci.LmpFeatureMask.PAUSE_ENCRYPTION
        )
        self.acl_data_packet_length = 64
        self.total_num_acl_data_packets = 2
        self.reset_count = 0
        self.inquiry_mode = 0
        self.inquiry_peer = None
        self.shortened_inquiry_name = False
        self.rejected_inquiry_mode = False

    def on_hci_reset_command(self, command):
        assert not self.classic_connections
        self.reset_count += 1
        self.inquiry_mode = 0
        self.event_mask = 0
        self.lmp_features &= ~hci.LmpFeatureMask.SECURE_SIMPLE_PAIRING_HOST_SUPPORT
        return super().on_hci_reset_command(command)

    def on_hci_command_packet(self, command):
        if isinstance(command, hci.HCI_Write_Inquiry_Mode_Command) and not self.rejected_inquiry_mode:
            self.rejected_inquiry_mode = True
            self._send_hci_command_status(hci.HCI_ErrorCode.UNKNOWN_HCI_COMMAND_ERROR, command.op_code)
            return
        super().on_hci_command_packet(command)

    def on_hci_write_inquiry_mode_command(self, command):
        self.inquiry_mode = command.inquiry_mode
        return hci.HCI_StatusReturnParameters(hci.HCI_ErrorCode.SUCCESS)

    def on_hci_inquiry_command(self, command):
        assert command.lap == 0x9e8b33
        assert self.inquiry_peer is not None
        self._send_hci_command_status(hci.HCI_ErrorCode.SUCCESS, command.op_code)
        if self.inquiry_mode == 0:
            assert self.reset_count == 1
            assert self.event_mask & (1 << (hci.HCI_INQUIRY_RESULT_EVENT - 1))
            self.send_hci_packet(hci.HCI_Inquiry_Result_Event(
                bd_addr=[self.inquiry_peer], page_scan_repetition_mode=[1],
                reserved_0=[0], reserved_1=[0], class_of_device=[0x140424], clock_offset=[0x1234],
            ))
        else:
            assert self.inquiry_mode == 2
            assert self.event_mask & (1 << (hci.HCI_EXTENDED_INQUIRY_RESULT_EVENT - 1))
            eir = b"\x03\x08Si" if self.shortened_inquiry_name else b"\x05\x09Sink"
            self.send_hci_packet(hci.HCI_Extended_Inquiry_Result_Event(
                num_responses=1, bd_addr=self.inquiry_peer, page_scan_repetition_mode=1,
                reserved=0, class_of_device=0x140424, clock_offset=0x1234, rssi=-60,
                extended_inquiry_response=eir.ljust(240, b"\x00"),
            ))
            if not self.shortened_inquiry_name:
                assert self.event_mask & (1 << (hci.HCI_INQUIRY_RESULT_WITH_RSSI_EVENT - 1))
                self.send_hci_packet(hci.HCI_Inquiry_Result_With_RSSI_Event(
                    bd_addr=[self.inquiry_peer], page_scan_repetition_mode=[1],
                    reserved=[0], class_of_device=[0x140424], clock_offset=[0x1234], rssi=[-62],
                ))
        self.send_hci_packet(hci.HCI_Inquiry_Complete_Event(0))

    def on_hci_create_connection_command(self, command):
        assert self.lmp_features & hci.LmpFeatureMask.SECURE_SIMPLE_PAIRING_HOST_SUPPORT
        assert self.event_mask & (1 << (hci.HCI_IO_CAPABILITY_REQUEST_EVENT - 1))
        assert command.packet_type == 0xcc10
        return super().on_hci_create_connection_command(command)

    def on_hci_authentication_requested_command(self, command):
        connection = self.find_classic_connection_by_handle(command.connection_handle)
        assert connection is not None
        self._send_hci_command_status(hci.HCI_ErrorCode.SUCCESS, command.op_code)
        self.send_hci_packet(hci.HCI_Link_Key_Request_Event(connection.peer_address))

    def on_hci_set_connection_encryption_command(self, command):
        connection = self.find_classic_connection_by_handle(command.connection_handle)
        assert command.encryption_enable == 1
        assert connection is not None and connection.ssp_state.authenticated
        self._send_hci_command_status(hci.HCI_ErrorCode.SUCCESS, command.op_code)
        self.send_hci_packet(hci.HCI_Encryption_Change_Event(
            status=0, connection_handle=connection.handle,
            encryption_enabled=hci.HCI_Encryption_Change_Event.Enabled.E0_OR_AES_CCM,
        ))

    def on_hci_read_encryption_key_size_command(self, command):
        connection = self.find_classic_connection_by_handle(command.connection_handle)
        assert connection is not None and connection.ssp_state.authenticated
        return hci.HCI_Read_Encryption_Key_Size_ReturnParameters(
            status=hci.HCI_ErrorCode.SUCCESS, connection_handle=connection.handle,
            key_size=self.encryption_key_size,
        )


class VirtualRadio:
    def __init__(self, pipe, source, receiver, receiver_address):
        self.pipe = pipe
        self.source = source
        self.receiver = receiver
        self.receiver_address = receiver_address
        self.addr = bytes(receiver_address).hex()
        self.commands = set()
        self.command_trace = []
        self.inquiry_hint = False
        self.raw_handle = None
        self.raw_packet_size = 0
        self.raw_tx_fragments = 0
        self.raw_rx_fragments = 0
        self.raw_completions = 0
        self.retired_control_cid = None
        self.held_completions = None
        self.credits_exhausted = asyncio.Event()
        source.set_packet_sink(self)
        self.processed_sdus = {channel: asyncio.Queue() for channel in ("signaling", "control")}
        self.ssp_connections = 0
        self.bond_reuses = 0
        self.security_errors = []
        self.discovery_errors = []
        self.acl_stalls = 0
        self.controller_faults = 0

    def enqueue(self, text):
        self.pipe.work.put_nowait(("event", text))

    def hold_acl_completions(self):
        assert self.held_completions is None
        self.held_completions = []
        self.credits_exhausted.clear()

    def release_acl_completions(self):
        if self.raw_handle is not None:
            for text, _ in self.held_completions:
                self.enqueue(text)
        self.held_completions = None

    async def run(self):
        while True:
            kind, text = await self.pipe.work.get()
            if kind == "event":
                await self.pipe.turn("h4 " + text)
            elif kind == "profile":
                channel, data = text
                self.processed_sdus[channel].put_nowait(data)
            else:
                await self.request(text.split())

    async def sdu(self, channel, predicate):
        while True:
            data = await self.processed_sdus[channel].get()
            if predicate(data):
                return data

    def on_packet(self, data):
        packet = hci.HCI_Packet.from_bytes(data)
        if isinstance(packet, (hci.HCI_Command_Complete_Event, hci.HCI_Command_Status_Event)):
            if packet.command_opcode in self.commands:
                self.commands.remove(packet.command_opcode)
                self.enqueue(bytes(packet).hex())
                return
        if isinstance(packet, (hci.HCI_Inquiry_Result_Event, hci.HCI_Inquiry_Result_With_RSSI_Event,
                               hci.HCI_Extended_Inquiry_Result_Event)):
            self.inquiry_hint = True
            self.enqueue(bytes(packet).hex())
            return
        if isinstance(packet, (hci.HCI_Inquiry_Complete_Event, hci.HCI_Remote_Name_Request_Complete_Event)):
            self.enqueue(bytes(packet).hex())
            return
        if isinstance(packet, (
            hci.HCI_Link_Key_Request_Event, hci.HCI_Link_Key_Notification_Event,
            hci.HCI_IO_Capability_Request_Event, hci.HCI_IO_Capability_Response_Event,
            hci.HCI_User_Confirmation_Request_Event, hci.HCI_Simple_Pairing_Complete_Event,
            hci.HCI_Authentication_Complete_Event, hci.HCI_Encryption_Change_Event,
        )):
            if isinstance(packet, hci.HCI_Link_Key_Notification_Event):
                # Bumble reports P-256 authenticated for all its virtual SSP
                # associations. This fixture models the headless Just Works type.
                self.ssp_connections += 1
                packet = hci.HCI_Link_Key_Notification_Event(
                    packet.bd_addr, packet.link_key,
                    hci.LinkKeyType.UNAUTHENTICATED_COMBINATION_KEY_GENERATED_FROM_P_192,
                )
            self.enqueue(bytes(packet).hex())
            return
        if isinstance(packet, hci.HCI_Connection_Complete_Event):
            if packet.status == 0:
                self.raw_handle = packet.connection_handle
                self.raw_packet_size = self.source.acl_data_packet_length
            self.enqueue(bytes(packet).hex())
        if isinstance(packet, hci.HCI_Disconnection_Complete_Event):
            self.enqueue(bytes(packet).hex())
            if packet.status == 0 and packet.connection_handle == self.raw_handle:
                self.raw_handle = None
        if self.raw_handle is not None:
            if isinstance(packet, hci.HCI_AclDataPacket) and packet.connection_handle == self.raw_handle:
                # Bumble's virtual controller delivers whole incoming PDUs.
                # Apply the configured HCI limit in the fixture in this direction.
                if len(packet.data) > self.raw_packet_size:
                    assert packet.pb_flag == 2
                    for offset in range(0, len(packet.data), self.raw_packet_size):
                        data = packet.data[offset:offset + self.raw_packet_size]
                        fragment = hci.HCI_AclDataPacket(self.raw_handle, 1 if offset else 2, 0, len(data), data)
                        self.raw_rx_fragments += bool(offset)
                        self.enqueue(bytes(fragment).hex())
                else:
                    self.enqueue(bytes(packet).hex())
                self.observe_profile(packet)
                return
            if isinstance(packet, hci.HCI_Number_Of_Completed_Packets_Event):
                assert packet.connection_handles == [self.raw_handle]
                count = sum(packet.num_completed_packets)
                self.raw_completions += count
                text = bytes(packet).hex()
                if self.held_completions is None:
                    self.enqueue(text)
                else:
                    self.held_completions.append((text, count))
                    credits = sum(count for _, count in self.held_completions)
                    assert credits <= self.source.total_num_acl_data_packets
                    if credits == self.source.total_num_acl_data_packets:
                        self.credits_exhausted.set()
                return

    def observe_profile(self, packet):
        assert packet.pb_flag == 2
        pdu = l2cap.L2CAP_PDU.from_bytes(packet.data)
        channels = self.receiver.l2cap_channel_manager.channels
        for handle in self.receiver.connections:
            for channel in channels.get(handle, {}).values():
                if channel.destination_cid == pdu.cid:
                    name = {avdtp.AVDTP_PSM: "signaling", avctp.AVCTP_PSM: "control"}.get(channel.psm)
                    if name is not None:
                        self.pipe.work.put_nowait(("profile", (name, pdu.payload)))
                    return

    async def request(self, parts):
        match parts:
            case ["h4", data] if data.startswith("01"):
                packet = hci.HCI_Command.from_bytes(bytes.fromhex(data))
                assert not self.commands
                self.commands.add(packet.op_code)
                self.command_trace.append(packet.op_code)
                if isinstance(packet, hci.HCI_Reset_Command):
                    self.inquiry_hint = False
                if isinstance(packet, (hci.HCI_Remote_Name_Request_Command, hci.HCI_Create_Connection_Command)):
                    assert packet.bd_addr == self.receiver_address
                    hint = (1, 0x9234) if self.inquiry_hint else (2, 0)
                    assert (packet.page_scan_repetition_mode, packet.clock_offset) == hint
                if isinstance(packet, hci.HCI_Link_Key_Request_Reply_Command):
                    bond = await self.receiver.keystore.get(str(self.source.public_address))
                    assert bond is not None and bond.link_key is not None
                    assert packet.link_key == bond.link_key.value, "reconnect used a different link key"
                    self.bond_reuses += 1
                self.source.on_packet(bytes(packet))
            case ["h4", data] if data.startswith("02"):
                packet = hci.HCI_AclDataPacket.from_bytes(bytes.fromhex(data))
                assert packet.connection_handle == self.raw_handle
                if packet.pb_flag != 1 and self.retired_control_cid is not None:
                    cid = int.from_bytes(packet.data[2:4], "little")
                    assert cid != self.retired_control_cid, "stale AVRCP traffic after channel close"
                self.raw_tx_fragments += packet.pb_flag == 1
                self.source.on_packet(bytes(packet))
            case ["discovery_failed", *error]:
                self.discovery_errors.append(" ".join(error))
            case ["security_failed", *error]:
                self.security_errors.append(" ".join(error))
            case ["acl_stalled"]:
                self.acl_stalls += 1
            case ["controller_fault"]:
                self.controller_faults += 1
            case _:
                raise AssertionError(f"unexpected transport request {parts}")

@contextmanager
def cross_avrcp_open(manager):
    forward = manager.on_control_frame
    requests = []
    refused = asyncio.Event()
    closed = asyncio.Event()

    def on_frame(connection, cid, frame):
        if isinstance(frame, l2cap.L2CAP_Connection_Request) and frame.psm == avctp.AVCTP_PSM:
            requests.append(frame)
            if len(requests) == 1:
                # The normal Bumble server will accept the player's request.
                # Put the sink's competing request on the link first.
                assert 0x00f0 not in manager.channels[connection.handle]
                manager.send_control_frame(connection, cid, l2cap.L2CAP_Connection_Request(
                    identifier=0xa3, psm=avctp.AVCTP_PSM, source_cid=0x00f0,
                ))
        elif isinstance(frame, l2cap.L2CAP_Connection_Response) and frame.identifier == 0xa3:
            assert frame.source_cid == 0x00f0 and frame.destination_cid == 0
            assert frame.result == frame.Result.CONNECTION_REFUSED_NO_RESOURCES_AVAILABLE, (
                f"crossed AVRCP request result {frame.result}"
            )
            refused.set()
            return
        elif isinstance(frame, l2cap.L2CAP_Disconnection_Request) and requests:
            channel = manager.find_channel(connection.handle, frame.destination_cid)
            if channel is not None and channel.psm == avctp.AVCTP_PSM:
                assert frame.source_cid == requests[0].source_cid and not closed.is_set()
                forward(connection, cid, frame)
                assert channel.state == l2cap.ClassicChannel.State.CLOSED
                closed.set()
                return
        forward(connection, cid, frame)

    manager.on_control_frame = on_frame
    try:
        yield requests, refused, closed
    finally:
        manager.on_control_frame = forward


async def verify(command, sample_rate):
    bus = link.LocalLink()

    source_controller = SourceController("Source", link=bus, public_address="F0:F0:F0:F0:F0:01")
    sink_controller = controller.Controller("Sink", link=bus, public_address="F0:F0:F0:F0:F0:02")
    source_controller.inquiry_peer = sink_controller.public_address
    sink_controller.acl_data_packet_length = 64
    sink_controller.total_num_acl_data_packets = 2
    receiver = device.Device.with_hci("Sink", sink_controller.public_address, sink_controller, sink_controller)
    receiver.classic_enabled = True
    receiver.classic_sc_enabled = False
    receiver.keystore = keys.MemoryKeyStore()
    receiver.pairing_config_factory = lambda _: pairing.PairingConfig(sc=False, mitm=False)
    listener = avdtp.Listener.for_device(receiver)
    received_media = asyncio.Queue()
    endpoints = []
    searches = []
    capability_requests = []
    serve_search = receiver.sdp_server.on_sdp_service_search_attribute_request

    def observe_search(request):
        assert [item.value for item in request.attribute_id_list.value] == [1, 4]
        assert request.maximum_attribute_byte_count == 24
        searches.append((request.transaction_id, bool(request.continuation_state[0])))
        serve_search(request)

    receiver.sdp_server.on_sdp_service_search_attribute_request = observe_search

    class SpeakerVolume(avrcp.Delegate):
        async def set_absolute_volume(self, volume):
            self.volume = volume & ~1

    volume = SpeakerVolume(supported_events=[avrcp.EventId.VOLUME_CHANGED])
    volume.volume = 40
    remote = avrcp.Protocol(volume)
    remote.listen(receiver)

    @listener.on(listener.EVENT_CONNECTION)
    def on_connection(protocol):
        assert receiver.sdp_server.channel.state == l2cap.ClassicChannel.State.CLOSED

        def observe_avdtp(pdu):
            if pdu[0] & 0x0f == 0 and pdu[1] in (0x02, 0x0c):
                capability_requests.append(pdu[1])
            protocol.on_pdu(pdu)

        protocol.l2cap_channel.sink = observe_avdtp
        endpoints.clear()
        # The first sink only offers the other rate. The second offers both.
        other_rate = 0x10 if sample_rate == 44100 else 0x20
        for rate_mask in (other_rate, 0x30):
            endpoint = protocol.add_sink(avdtp.MediaCodecCapabilities(
                media_type=avdtp.AVDTP_AUDIO_MEDIA_TYPE,
                media_codec_type=a2dp.A2DP_SBC_CODEC_TYPE,
                media_codec_information=a2dp.SbcMediaCodecInformation.from_bytes(
                    bytes([rate_mask | 1, 0x15, 2, 0x35])
                ),
            ))
            endpoint.on(endpoint.EVENT_RTP_PACKET, received_media.put_nowait)
            endpoints.append(endpoint)

    await receiver.power_on()
    await receiver.set_connectable(True)
    process = await asyncio.create_subprocess_exec(*command, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE)
    pipe = Pipe(process)
    radio = VirtualRadio(pipe, source_controller, receiver, sink_controller.public_address)
    try:
        async with asyncio.TaskGroup() as group:
            worker = group.create_task(radio.run())
            try:
                await exercise_player(
                    pipe, radio, source_controller, receiver, listener, remote, volume, endpoints, received_media,
                    sample_rate
                )
                layout = await pipe.turn("layout")
            finally:
                worker.cancel()
    finally:
        process.stdin.close()
        try:
            status = await asyncio.wait_for(process.wait(), 1)
        except (TimeoutError, asyncio.CancelledError):
            with suppress(ProcessLookupError):
                process.kill()
            await process.wait()
            raise
        finally:
            await receiver.power_off()
    assert status == 0
    module_bytes = int(layout["layout"])
    assert module_bytes > 0
    if "stack" in layout:
        stack = int(layout["stack"])
        assert stack > 0
        print(f"MIPS32r2 Bumble harness stack touched {stack} bytes")
    assert radio.raw_tx_fragments > 0 and radio.raw_rx_fragments > 0 and radio.raw_completions > 0
    assert searches == [(1, False), *([(1, False), (2, True)] * 4)]
    assert capability_requests == [0x0c] * 6 + [0x02] * 2
    common = [hci.HCI_AUTHENTICATION_REQUESTED_COMMAND]
    pair = [hci.HCI_LINK_KEY_REQUEST_NEGATIVE_REPLY_COMMAND,
            hci.HCI_IO_CAPABILITY_REQUEST_REPLY_COMMAND, hci.HCI_USER_CONFIRMATION_REQUEST_REPLY_COMMAND]
    reuse = [hci.HCI_LINK_KEY_REQUEST_REPLY_COMMAND]
    encrypt = [hci.HCI_SET_CONNECTION_ENCRYPTION_COMMAND, hci.HCI_READ_ENCRYPTION_KEY_SIZE_COMMAND]
    finish = [*encrypt, hci.HCI_DISCONNECT_COMMAND]
    startup = [
        hci.HCI_RESET_COMMAND,
        hci.HCI_READ_LOCAL_SUPPORTED_FEATURES_COMMAND,
        hci.HCI_READ_BD_ADDR_COMMAND,
        hci.HCI_SET_EVENT_MASK_COMMAND,
        hci.HCI_WRITE_SIMPLE_PAIRING_MODE_COMMAND,
        hci.HCI_WRITE_INQUIRY_MODE_COMMAND,
        hci.HCI_READ_BUFFER_SIZE_COMMAND,
    ]
    start = [*startup, hci.HCI_INQUIRY_COMMAND, hci.HCI_REMOTE_NAME_REQUEST_COMMAND]
    assert radio.command_trace == [
        *start,
        *([hci.HCI_CREATE_CONNECTION_COMMAND, *common, *pair, *finish] * 2),
        hci.HCI_RESET_COMMAND, *start,
        hci.HCI_CREATE_CONNECTION_COMMAND, *common, *reuse, *encrypt,
        *startup,
        *([hci.HCI_CREATE_CONNECTION_COMMAND, *common, *reuse, *finish] * 2),
        hci.HCI_RESET_COMMAND, *start,
        hci.HCI_RESET_COMMAND, *start,
        hci.HCI_CREATE_CONNECTION_COMMAND, *common, *pair, *finish,
        hci.HCI_RESET_COMMAND,
    ]
    assert radio.ssp_connections == 3
    assert radio.bond_reuses == 3
    assert radio.acl_stalls == 1
    assert radio.controller_faults == 1
    assert source_controller.reset_count == 9
    assert not source_controller.classic_connections
    print(
        "Rust ran the source from HCI startup to shutdown, including bond reuse and a torn Forget commit. "
        "Standard inquiry worked after a Command Status rejected Write Inquiry Mode, "
        "and a remote lookup resolved a shortened name from extended inquiry. "
        "Rust SDP handled a missing sink and discovered AVDTP 1.3 and 1.2. "
        "The source recovered from delayed ACL completions and disconnected when completions stopped. "
        "An in-place restart recovered from a controller fault and reused the RAM bond. "
        f"UART drove A2DP at {sample_rate} Hz and AVRCP through Rust L2CAP and HCI ACL "
        f"({radio.raw_tx_fragments} TX and {radio.raw_rx_fragments} RX continuations, "
        f"{radio.raw_completions} completed packets). Module state: {module_bytes} bytes"
    )


async def exercise_player(pipe, radio, source_controller, receiver, listener, remote, volume, endpoints,
                          received_media, sample_rate):
    addr = bytes(radio.receiver_address)
    capture_format = {"capture": f"{sample_rate} 2"}
    sbc_frequency_bit = 0x40 if sample_rate == 48000 else 0

    async def link_status(status):
        await pipe.expect(2, bytes([status, 0]) + addr)

    async def connect():
        await pipe.uart(3, addr)
        await link_status(5)
        await link_status(0)
        await link_status(2)
        assert not endpoints[0].in_use
        assert endpoints[1].stream.state == avdtp.State.OPEN

    async def audio(on):
        await pipe.uart(5, bytes([0x14 if on else 0x15, 0]))
        await radio.sdu("signaling", lambda data: data[0] & 3 == 2 and data[1] == (7 if on else 9))

    async def control_response(code, pdu):
        return await radio.sdu("control", lambda data: data[3:4] == bytes([code]) and data[9:10] == bytes([pdu]))

    async def scan(extended=True, shortened=False):
        source_controller.shortened_inquiry_name = shortened
        await pipe.uart(0, b"\x0f\x0c\x03")
        name = b"Sink" if extended and not shortened else b""
        await pipe.expect(3, addr + bytes.fromhex("00240414") + name)
        await pipe.expect(4, b"")
        await pipe.uart(2, addr)
        await pipe.expect(5, addr + b"Sink")

    async def shutdown(control_open):
        await pipe.uart(0x24)
        if control_open:
            await link_status(3)
        await pipe.expect(0x29, b"\x01")
        await pipe.expect(0x24, b"")

    async def restart(bonded, torn=False, shortened=False):
        assert await pipe.turn("torn-save-bonds" if torn else "save-bonds") == {}
        await shutdown(False)
        assert await pipe.turn("reboot") == {}
        await pipe.expect(0x23, b"")
        await pipe.uart(0x2a, b"\xff")
        if bonded:
            await pipe.expect(0x2a, bytes([1, 0]) + addr + b"Sink")
        assert pipe.uart_events.empty()
        await scan(shortened=shortened)

    assert await pipe.turn(f"boot {sample_rate}") == {}
    await pipe.expect(0x23, b"")
    assert await pipe.turn("uart-hold") == {}
    identity = uart_packet(6, b"\x02")
    assert await pipe.turn("uart " + (identity + identity).hex()) == {"accepted": str(len(identity))}
    assert pipe.uart_events.empty()
    assert await pipe.turn("uart-release") == {}
    await pipe.expect(0, b"\x06")
    await pipe.expect(6, b"ATS2851\x00")
    await pipe.uart(6, b"\x02")
    await pipe.expect(6, b"ATS2851\x00")
    await scan(extended=False)
    source_controller.encryption_key_size = 6
    await pipe.uart(3, addr)
    await link_status(5)
    await link_status(4)
    assert radio.security_errors == ["KeySize(6)"]
    assert not radio.discovery_errors
    await pipe.uart(0x2a, b"\xff")
    assert pipe.uart_events.empty()

    source_controller.encryption_key_size = 16
    await pipe.uart(3, addr)
    await link_status(5)
    await link_status(4)
    assert radio.discovery_errors == ["Protocol(NoAudioSink)"]
    assert not endpoints

    await restart(bonded=True, shortened=True)
    receiver.sdp_service_records = {0x10001: a2dp.make_audio_sink_service_sdp_records(0x10001)}
    await connect()
    manager = receiver.l2cap_channel_manager
    connection, = receiver.connections.values()
    echo = asyncio.get_running_loop().create_future()
    manager.on_l2cap_echo_response = lambda _, _cid, response: echo.set_result(response)
    probe = bytes(range(128))
    manager.send_control_frame(connection, 1, l2cap.L2CAP_Echo_Request(identifier=0xa1, data=probe))
    response = await echo
    assert response.identifier == 0xa1 and response.data == probe
    assert await pipe.turn("pcm") == {"pcm": "0"}
    await audio(True)

    await control_response(0x0f, 0x31)
    await pipe.uart(0x25)
    await pipe.expect(0x25, b"\x28")
    await pipe.uart(0x26, b"\x55")
    await control_response(0x09, 0x50)
    assert volume.volume == 84
    await pipe.uart(0x25)
    await pipe.expect(0x25, b"\x54")
    for changed in (61, 37):
        volume.volume = changed
        remote.notify_volume_changed(changed)
        await pipe.expect(0x26, bytes([changed]))
        await control_response(0x0f, 0x31)

    for pressed in (True, True, False):
        response = await remote.send_key_event(avc.PassThroughFrame.OperationId.FORWARD, pressed)
        assert response.response == avc.ResponseFrame.ResponseCode.ACCEPTED
    await pipe.expect(1, b"\x4b")
    assert pipe.uart_events.empty()

    assert await remote.get_supported_events() == [avrcp.EventId.PLAYBACK_STATUS_CHANGED, avrcp.EventId.TRACK_CHANGED]
    tracks = remote.monitor_track_changed()
    assert await anext(tracks) == avrcp.TrackChangedEvent.NO_TRACK
    title = "Été dans le brouillard · piste de test"
    await pipe.uart(0x31, b"\x00")
    await pipe.uart(0x31, b"\x01\x00\xd7")
    for index, (field, width) in enumerate(zip((title, "Album", "Genre", "Artist"), (72, 52, 20, 52))):
        await pipe.uart(0x31, bytes([index + 2]) + field.encode().ljust(width, b"\x00"))
    await pipe.uart(0x31, b"\xff")
    assert await anext(tracks) == 0
    await tracks.aclose()
    attributes = await remote.get_element_attributes(0, [])
    assert {int(attr.attribute_id): attr.attribute_value for attr in attributes} == {1: title, 2: "Artist", 3: "Album", 6: "Genre", 7: "215000"}
    status = await remote.get_play_status()
    assert status.song_length == 215_000 and status.song_position == 0xFFFFFFFF
    assert status.play_status == avrcp.PlayStatus.PLAYING
    playback = remote.monitor_playback_status()
    assert await anext(playback) == avrcp.PlayStatus.PLAYING

    sequence, timestamp = 7, 100
    latest_sbc_frame = None

    async def receive_media(format_byte=0xbd, bitpool=0x35, frame_size=119, samples_per_frame=128):
        nonlocal sequence, timestamp, latest_sbc_frame
        header = bytes([0x9c, format_byte | sbc_frequency_bit, bitpool])
        packet = await received_media.get()
        assert packet.sequence_number == sequence
        assert packet.timestamp == timestamp
        assert packet.payload_type == 96 and packet.ssrc == 0x01020304
        frames = packet.payload[0]
        assert 1 <= frames <= 5
        assert len(packet.payload) == 1 + frames * frame_size
        for offset in range(1, len(packet.payload), frame_size):
            assert packet.payload[offset:offset + 3] == header
        latest_sbc_frame = packet.payload[-frame_size:]
        sequence += 1
        timestamp += frames * samples_per_frame
        return frames

    assert await pipe.turn("uart-hold") == {}
    assert await pipe.turn("uart " + identity.hex()) == {}
    assert pipe.uart_events.empty()
    radio.hold_acl_completions()
    assert await pipe.turn("pcm 94") == {"pcm": "94"}
    assert received_media.empty()
    assert await pipe.turn("pcm 162") == {"pcm": "162"}
    await radio.credits_exhausted.wait()
    assert received_media.empty()
    for _ in range(8):
        assert await pipe.turn("pcm") == {"pcm": "256"}
    assert await pipe.turn("pcm 162") == {"pcm": "162"}
    # The ADC ABI returns status, accepted samples and remaining samples.
    assert await pipe.turn("dma-start") == {"dma": "0"}
    assert await pipe.turn("dma first") == {"dma": "2 94 162"}
    assert await pipe.turn("hold-capture") == capture_format
    assert await pipe.turn("held-pcm") == {"pcm": "0"}
    assert await pipe.turn("dma poll") == {"dma": "2 0 162"}
    assert await pipe.turn("tick 4900") == {}
    radio.release_acl_completions()

    delivered = 0
    while delivered < 10:
        delivered += await receive_media()
    assert delivered == 10
    reference_frame = latest_sbc_frame
    assert await pipe.turn("dma poll") == {"dma": "1 162 0"}
    assert await pipe.turn("pcm 94") == {"pcm": "94"}
    assert await receive_media() == 1
    assert latest_sbc_frame == reference_frame  # Periodic waveform spans the two DMA submissions.
    assert pipe.uart_events.empty()
    assert await pipe.turn("uart-release") == {}
    await pipe.expect(0, b"\x06")
    await pipe.expect(6, b"ATS2851\x00")

    # Fill the ACL media queue and the codec's pending packet, then let
    # signaling suspend audio while both packets are still unsent.
    assert await pipe.turn("media-hold") == {}
    for _ in range(2):
        assert await pipe.turn("pcm") == {"pcm": "256"}
    assert await pipe.turn("pcm 94") == {"pcm": "94"}
    await audio(False)
    assert await anext(playback) == avrcp.PlayStatus.PAUSED
    await playback.aclose()
    assert await pipe.turn("capture-state") == {"capture": "off"}
    assert await pipe.turn("dma second") == {"dma": "4 0 0"}
    assert await pipe.turn("dma-start") == {"dma": "-2"}
    assert await pipe.turn("pcm") == {"pcm": "0"}
    assert await pipe.turn("media-release") == {}
    assert received_media.empty()

    stream = endpoints[1].stream
    rate_mask = 0x20 if sample_rate == 44100 else 0x10
    codec_info = bytes([rate_mask | 1, 0x25, 0x23, 0x23])
    codec = avdtp.MediaCodecCapabilities(
        media_type=avdtp.AVDTP_AUDIO_MEDIA_TYPE,
        media_codec_type=a2dp.A2DP_SBC_CODEC_TYPE,
        media_codec_information=a2dp.SbcMediaCodecInformation.from_bytes(codec_info),
    )
    remote_seid = stream.remote_endpoint.seid
    result = await stream.protocol.send_command(avdtp.Reconfigure_Command(remote_seid, [codec]))
    assert isinstance(result, avdtp.Reconfigure_Response)
    configured = await stream.protocol.get_configuration(remote_seid)
    assert avdtp.ServiceCapabilities.serialize_capabilities(configured) == bytes.fromhex("010007060000") + codec_info

    await audio(True)
    assert await pipe.turn("held-pcm") == {"pcm": "stale"}
    timestamp += 2 * 128  # Discarded samples use time but no sequence numbers.
    for _ in range(2):
        assert await pipe.turn("pcm 192") == {"pcm": "192"}
        assert await receive_media(0xad, 0x23, frame_size=66, samples_per_frame=96) == 1
    print("Bumble reconfigured SBC bitpool and block count after Suspend, with continuous RTP on Start")

    assert await pipe.turn("pcm 94") == {"pcm": "94"}
    assert await pipe.turn("hold-capture") == capture_format
    assert await pipe.turn("uart-budget 3") == {}
    assert await pipe.turn("uart " + identity.hex()) == {}
    assert pipe.uart_bytes == b"\xaa\x00\x02"
    assert await pipe.turn("h4 04100101") == {}  # HCI Hardware Error
    assert await pipe.turn("h4 04050400010008") == {}  # Late Disconnection Complete
    assert await pipe.turn("capture-state") == {"capture": "off"}
    assert await pipe.turn("held-pcm") == {"pcm": "stale"}
    connection, = receiver.connections.values()
    lost_link = asyncio.get_running_loop().create_future()
    connection.once(connection.EVENT_DISCONNECTION, lost_link.set_result)
    sink_controller = source_controller.link.find_classic_controller(radio.receiver_address)
    source_controller.on_classic_disconnected(radio.receiver_address, 0x08)
    sink_controller.on_classic_disconnected(source_controller.public_address, 0x08)
    assert await lost_link == 0x08
    assert not source_controller.classic_connections
    assert await pipe.turn("recover") == {}
    async with asyncio.timeout(2):
        while await pipe.turn("controller-state") != {"controller": "ready"}:
            await asyncio.sleep(.001)
    assert await pipe.turn("uart " + uart_packet(0x2b, addr).hex()) == {}
    assert pipe.uart_bytes == b"\xaa\x00\x02"
    assert pipe.uart_events.empty()
    assert await pipe.turn("uart-unlimited") == {}
    await pipe.expect(0, b"\x06")
    await pipe.expect(0x23, b"")
    print("Bumble recovered the controller while the player UART finished an earlier acknowledgment")
    await pipe.uart(6, b"\x02")
    await pipe.expect(6, b"ATS2851\x00")
    await pipe.uart(0x30, b"\x01\x01")
    await pipe.uart(0x2a, b"\xff")
    await pipe.expect(0x2a, bytes([1, 0]) + addr + b"Sink")
    await connect()
    status = await remote.get_play_status()
    assert status.play_status == avrcp.PlayStatus.STOPPED and status.song_length == 0xffffffff
    assert await pipe.turn("pcm") == {"pcm": "0"}
    await audio(True)
    assert await pipe.turn("capture-state") == capture_format
    assert await pipe.turn("held-pcm") == {"pcm": "stale"}
    assert received_media.empty()
    assert await pipe.turn("dma-start") == {"dma": "0"}
    assert await pipe.turn("dma first") == {"dma": "1 256 0"}
    packet = await received_media.get()
    assert (packet.sequence_number, packet.timestamp, packet.ssrc) == (101, 20_000, 0x05060708)

    assert await pipe.turn("dma block-stop") == {"dma": "0 0 0"}
    assert await pipe.turn("dma both") == {"dma": "-5 0 0"}
    assert await pipe.turn("dma-start") == {"dma": "-3"}
    assert await pipe.turn("dma poll") == {"dma": "-8 0 0"}
    assert await pipe.turn("dma allow-stop") == {"dma": "4 0 0"}
    assert await pipe.turn("dma-start") == {"dma": "-4"}
    assert received_media.empty()
    assert await pipe.turn("capture-gap 256") == {"gap": "renewed"}
    assert await pipe.turn("dma-start") == {"dma": "0"}
    for expected_seq, expected_time, half in [(102, 20_384, "first"), (103, 20_512, "second")]:
        assert await pipe.turn(f"dma {half}") == {"dma": "1 256 0"}
        packet = await received_media.get()
        assert (packet.sequence_number, packet.timestamp) == (expected_seq, expected_time)

    assert await pipe.turn("dma-stop") == {"dma": "0"}
    assert await pipe.turn("dma poll") == {"dma": "4 0 0"}
    assert await pipe.turn("dma-start") == {"dma": "-4"}
    assert await pipe.turn("capture-gap 1") == {"gap": "renewed"}
    assert await pipe.turn("dma block-start") == {"dma": "4 0 0"}
    assert await pipe.turn("dma-start") == {"dma": "3"}
    assert await pipe.turn("dma-start") == {"dma": "-3"}
    assert await pipe.turn("dma poll") == {"dma": "4 0 0"}
    assert await pipe.turn("dma allow-start") == {"dma": "4 0 0"}
    assert await pipe.turn("capture-gap 1") == {"gap": "renewed"}
    assert await pipe.turn("dma-start") == {"dma": "0"}
    assert await pipe.turn("dma block-copy") == {"dma": "0 0 0"}
    assert await pipe.turn("dma first") == {"dma": "-9 0 0"}
    assert received_media.empty()
    assert await pipe.turn("dma-start") == {"dma": "-3"}
    assert await pipe.turn("dma poll") == {"dma": "4 0 0"}
    assert await pipe.turn("dma-start") == {"dma": "-4"}
    print("Bumble received staged DMA audio and verified recovery from overrun and a partial copy failure")

    await pipe.uart(4, b"\x00")
    await link_status(3)
    await link_status(1)
    assert not endpoints[1].in_use
    assert await pipe.turn("dma poll") == {"dma": "4 0 0"}

    await connect()
    await audio(True)
    await control_response(0x0f, 0x31)
    radio.hold_acl_completions()
    assert await pipe.turn("pcm") == {"pcm": "256"}
    await radio.credits_exhausted.wait()
    assert await pipe.turn("tick 4800") == {}
    assert pipe.uart_events.empty()
    zero_completion = hci.HCI_Number_Of_Completed_Packets_Event([radio.raw_handle], [0])
    assert await pipe.turn("h4 " + bytes(zero_completion).hex()) == {}
    assert await pipe.turn("tick 200") == {}
    await link_status(3)
    await link_status(1)
    radio.release_acl_completions()
    assert received_media.empty()

    await pipe.uart(0x2a, b"\xff")
    await pipe.expect(0x2a, bytes([1, 0]) + addr + b"Sink")
    await pipe.uart(0x2b, addr)
    await pipe.uart(0x2a, b"\xff")
    assert pipe.uart_events.empty()
    await restart(bonded=True, torn=True)
    await pipe.uart(0x2b, addr)
    await restart(bonded=False)
    receiver.sdp_service_records = {0x10001: a2dp.make_audio_sink_service_sdp_records(0x10001, (1, 2))}
    media_mtu = 48
    minimum_bitpool = 30
    server = manager.servers[avdtp.AVDTP_PSM]

    @server.on(server.EVENT_CONNECTION)
    def limit_media_mtu(channel):
        # The listener registers the signaling server when that channel opens.
        if channel.connection.handle in listener.servers:
            channel.mtu = media_mtu

    @listener.on(listener.EVENT_CONNECTION)
    def require_fragmentation(_protocol):
        capabilities = endpoints[1].capabilities
        codec = capabilities[1].media_codec_information
        codec.minimum_bitpool_value = minimum_bitpool
        capabilities[1] = avdtp.MediaCodecCapabilities(
            capabilities[1].media_type, capabilities[1].media_codec_type, codec
        )

    with cross_avrcp_open(manager) as (requests, refused, closed):
        await pipe.uart(3, addr)
        await link_status(5)
        await link_status(0)
        await refused.wait()
        await closed.wait()
        assert remote.avctp_protocol is None
        assert not endpoints[0].in_use and endpoints[1].stream.state == avdtp.State.OPEN
        connection, = receiver.connections.values()
        await audio(True)
        assert await pipe.turn("pcm") == {"pcm": "256"}
        before_retry = [await received_media.get() for _ in range(3)]
        assert [len(bytes(packet)) for packet in before_retry] == [48, 48, 16]
        assert len(requests) == 1 and pipe.uart_events.empty()

        assert await pipe.turn("tick 1000") == {}
        await link_status(2)
        await control_response(0x0f, 0x31)
        assert len(requests) == 2
        assert requests[0].source_cid != requests[1].source_cid
        assert requests[0].identifier != requests[1].identifier
        assert list(receiver.connections.values()) == [connection]
        control_channels = [
            channel for channel in manager.channels[connection.handle].values()
            if channel.psm == avctp.AVCTP_PSM
        ]
        assert control_channels == [remote.avctp_protocol.l2cap_channel]
    print("Bumble crossed AVRCP opens, closed the provisional channel and received audio during the retry")
    stream = endpoints[1].stream
    configured = await stream.protocol.get_configuration(stream.remote_endpoint.seid)
    rate = 0x20 if sample_rate == 44100 else 0x10
    codec_info = bytes([rate | 1, 0x15, minimum_bitpool, 53])
    assert avdtp.ServiceCapabilities.serialize_capabilities(configured) == bytes.fromhex("010007060000") + codec_info

    # An L2CAP Echo reply takes both ACL credits. Stage a volume command at
    # the source while output is blocked, then close only the AVRCP channel.
    connection, = receiver.connections.values()
    radio.hold_acl_completions()
    echo = asyncio.get_running_loop().create_future()
    probe = bytes(range(68))
    manager.send_control_frame(connection, 1, l2cap.L2CAP_Echo_Request(identifier=0xa2, data=probe))
    response = await echo
    assert response.identifier == 0xa2 and response.data == probe
    await radio.credits_exhausted.wait()
    await pipe.uart(0x26, b"\x55")
    channel = remote.avctp_protocol.l2cap_channel
    radio.retired_control_cid = channel.source_cid
    closing = asyncio.create_task(channel.disconnect())
    await link_status(3)
    radio.release_acl_completions()
    await closing

    assert await pipe.turn("pcm") == {"pcm": "256"}
    packets = [await received_media.get() for _ in range(3)]
    assert [len(bytes(packet)) for packet in packets] == [48, 48, 16]
    assert [packet.payload[0] for packet in packets] == [0xc3, 0x82, 0xa1]
    assert [packet.sequence_number for packet in packets] == [
        (packets[0].sequence_number + index) & 0xffff for index in range(3)
    ]
    assert all(packet.timestamp == packets[0].timestamp for packet in packets)
    assert packets[0].sequence_number == (before_retry[-1].sequence_number + 1) & 0xffff
    assert packets[0].timestamp == (before_retry[0].timestamp + 128) & 0xffffffff
    frame = b"".join(packet.payload[1:] for packet in packets)
    assert len(frame) == 73 and frame[:3] == bytes([0x9c, 0xbd | sbc_frequency_bit, minimum_bitpool])
    print("Bumble reassembled a bitpool-30 SBC frame from three packets on a 48-byte media channel")
    print("Bumble closed AVRCP with an unsent command and resumed ACL output for audio")

    # Bumble can reuse the CID after the earlier disconnect is complete.
    radio.retired_control_cid = None
    # Bind AVRCP on L2CAP Open so the first SDU has a sink while the
    # coroutine initiating the connection is still resuming.
    channels = manager.channels[connection.handle]
    cid = manager.find_free_br_edr_cid(channels)
    assert cid is not None
    channel = l2cap.ClassicChannel(
        manager, connection, 1, avctp.AVCTP_PSM, cid, l2cap.ClassicChannelSpec(avctp.AVCTP_PSM)
    )
    channels[cid] = channel
    remote._on_avctp_connection(channel)
    await channel.connect()
    await link_status(2)
    await control_response(0x0f, 0x31)
    response = await remote.send_key_event(avc.PassThroughFrame.OperationId.FORWARD, True)
    assert response.response == avc.ResponseFrame.ResponseCode.ACCEPTED
    await pipe.expect(1, b"\x4b")
    print("Bumble reopened AVRCP from the sink and delivered Next during playback")
    await shutdown(True)
    assert not endpoints[1].in_use


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sample-rate", type=int, choices=[44100, 48000], default=44100)
    parser.add_argument("command", nargs=argparse.REMAINDER, help="peer executable and any arguments")
    args = parser.parse_args()
    if not args.command:
        parser.error("a peer executable is required")
    asyncio.run(asyncio.wait_for(verify(args.command, args.sample_rate), 15))
