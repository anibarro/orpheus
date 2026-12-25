# ATS2851 firmware prototype

The Rust responder implements the YM03's legacy serial framing and local
commands. It accepts the stock ATJ2157 driver's discovery, connection, volume
and metadata requests through a radio backend interface. The serial RAM probe
uses a backend that finishes discovery empty and reports connection failure.

Release builds use `opt-level = "z"` for `ats2851-prototype`, `orpheus-bt`
and `orpheus-proto`. The SBC crates and the compiler's memory routines use
the release default `"s"`.

[`module::Module`](src/module.rs) combines the legacy UART responder, the
Classic source and the HCI transport in one allocation-free `no_std` runtime.
The board supplies monotonic milliseconds, UART bytes, complete HCI packets
and interleaved PCM. `Output` accepts complete UART frames and HCI packets.
The module retries refused UART frames in order, and `receive_uart` returns
the byte count accepted so the board can retry the suffix. Poll even when
UART has no input or TX is busy. The HCI transport continues to run while
the responder waits for UART TX. A staging overflow is reported to the
board for recovery. The module announces UART readiness after controller
startup and accepts cold-start commands once Ready is queued. A fallback
identity probe received during startup stays with the caller for retry.
The module reports a connection once the AVDTP media channel is ready.
`Module::new` can be evaluated at compile time, including its SBC endpoint
validation, so a board with a fixed configuration can place the runtime in
static storage. The board supplies a fresh RTP seed before using the radio.

[`module::UartSender`](src/module.rs) stages one legacy output frame. Enqueue
the bytes from `Output::uart`, then drain them with `write_pending` or advance
by the byte count accepted by the UART. A busy sender keeps the unwritten
suffix and leaves the next frame with `Module` for retry. Complete any frame
already on the wire before staging a new one. If only the controller resets,
use `discard_unstarted` to drop a staged frame whose bytes are all still
pending. Drain a partially sent frame before accepting the new Ready. Use
`reset` once both ends of the UART have established a fresh frame boundary.

[`uart`](src/uart.rs) implements bounded reads and writes against the FIFO
registers observed in the ATS2851 reference image. Connect `write_fifo` to
`UartSender::write_pending`. The writer samples the board's busy callback
before each byte is queued, and the written count records FIFO acceptance.
The stock YM03 sent full startup and identity frames with player GPIO31
driven high. Verify the BT8 connection before using this GPIO for flow
control. `configure_8n1` supplies the reference UART register values once
board code has set up the pin mux and 24 MHz clock.
[Register evidence](../docs/STATUS.md#2026-11-29--ats2851-uart-registers-and-internal-hci)

`Native::requires_reset` stays set after a fatal controller fault, even after
the board reads the failure reason. Once the board has reset the same controller
and drained its old I/O, `Module::restart_after_controller_reset` starts a new
session in place. It preserves RAM bonds and drops UART commands and replies
still queued in `Module`, link state, metadata and PCM. UART input is
discarded until the new Ready frame is accepted. The caller supplies a fresh
RTP seed. Physical reset timing and I/O quiescence belong to the board adapter.

For a byte-stream HCI connection, [`classic::h4`](src/classic/h4.rs)
frames Classic HCI commands, events and ACL packets. Use `Receiver::feed`
with a short read or a batch, deliver `Receiver::packet` to `Module`, then
release it with `consume` before feeding the remaining bytes. A framing
fault stops receive processing until the adapter establishes a fresh
transport boundary. For TX, `Sender::enqueue` accepts one complete packet
into a 681-byte buffer. Pass the accepted byte count to `advance` after
each write, or use `write_pending` with a nonblocking byte sink. Both
retain any suffix across polls. A successful enqueue is the
point at which `Output::hci` reports acceptance. Clear H4 staging when the
transport and controller are reset. The AGPTEK ATS2851 reference uses
in-process HCI calls and a receive callback. It supplies a lead for the
YM03 controller adapter. The actual YM03 entry points and reset sequence
remain open.
[Bluetooth Core, UART transport](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host-controller-interface/uart-transport-layer.html)

The player driver repeats UART setup and reads the paired list on the new
Ready. With auto-reconnect enabled, it can resume an interrupted connection
even if the old link reported Disconnected first. It checks that the last
device is still paired and uses the configured retry budget. A resumed link
gets the player's current volume and playback state again.

[`classic::native::Native`](src/classic/native.rs) implements
[`classic::transport::Radio`](src/classic/transport.rs) using GAP, security,
ACL flow control, L2CAP and SDP. Signaling, profile data and events use bounded
queues. The transport preserves room for terminal events when inquiry traffic
fills the queue. Incoming signaling and profile payloads and outgoing reliable
packets are copied directly into their preallocated queue slots. The transport
stores up to eight bonds in memory. A board can preload and
read keys individually or use `save_bonds` and `restore_bonds` with a
497-byte versioned image. The image preserves bond order and names, and
checks lengths, supported key types, unique addresses and a CRC-32 on restore.
[`classic::native::bond_store`](src/classic/native/bond_store.rs) commits that
image across two independently erasable banks. The next generation is written
and checked before a separate commit marker is programmed. An interrupted
commit leaves the previous bank readable. The board owns addresses, geometry,
access and scheduling. The journal reuses two 513-byte buffers for scanning
and verification. Flash operations are synchronous at this interface.
Both banks contain private link keys in cleartext. An older snapshot can hold
a forgotten key until its bank is reused. The YM03 controller binding and
physical NOR adapter remain open.

[`classic::gap::Gap`](src/classic/gap.rs) runs BR/EDR inquiry, remote-name
requests and outgoing connection setup and teardown over HCI. Cold startup
resets the controller, reads its features and address, configures events,
enables Secure Simple Pairing and reads the ACL buffer limits. GAP obeys
command credits and uses recent inquiry results to supply paging hints.
If the controller reports optional inquiry mode as unsupported through
Command Status or Command Complete, startup continues with standard inquiry.
The UART backend queues up to eight distinct name lookups after inquiry.
It submits them to GAP in order and starts each completion timer when the
transport accepts that request. A shortened advertised name prompts a full
lookup and remains available if the controller reports a failed lookup.
For the player's eight result slots, a later nameless report in the same
inquiry leaves any complete name in place. Repeats still in the radio
event queue update the existing entry without occupying another slot.
Connect cancels an active lookup before paging and defers queued lookups
until connection setup finishes.
A late paging success after cancel triggers disconnect before the link
reaches the profiles. The UART backend retains one Connect during teardown
and starts it after reporting the previous outcome. Shutdown waits for link
closure and a final acknowledged HCI
Reset. Startup and shutdown commands have a one-second wait for TX acceptance
in addition to the acknowledgment deadline. A credit grant keeps the same
dispatch deadline until the transport accepts the command. The board can
distinguish a command credit stall from refusal by its HCI transport.
[Bluetooth Core, HCI](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host-controller-interface/host-controller-interface-functional-specification.html)

[`classic::security::Security`](src/classic/security.rs) authenticates
an outgoing BR/EDR link through a host-managed SSP key or user-authorized
Just Works pairing. It shares the GAP command window and reports readiness
after encryption and key-length checks. The caller provides the peer's
saved key and can take a newly negotiated key once the link is ready.
[Bluetooth Core, BR/EDR pairing](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/br-edr-controller/message-sequence-charts.html)

[`classic::hci`](src/classic/hci.rs) implements packet-based ACL flow control for
one established BR/EDR link. It reads the controller's buffer limits from
Read Buffer Size, fragments and reassembles Basic L2CAP packets, and tracks
transmit credits through completion and disconnect events. The caller
supplies the connection handle and exchanges complete HCI packets with the
controller. A data SDU that follows pending L2CAP signaling waits in the
same input queue, so configuration and close events reach the profile in
arrival order. Pending inbound AVDTP signaling holds unstarted media until
the profile services it. Control traffic and ACL continuations still advance.
When a media channel closes, `Native` drops queued audio whose first ACL
fragment is still unsent. It also discards staged control traffic for a
closed L2CAP channel before its first fragment. A partially transmitted
PDU retains its fragment order until completion or controller teardown.
Orderly link teardown drains staged L2CAP replies and waits up to 100 ms
for ACL completions before sending HCI Disconnect.
`Native` disconnects a link after five seconds with eligible ACL work
pending and no accepted packet or nonzero completion. Queued audio has
its own five-second deadline that resets when a media fragment is
accepted. The deadline is checked when the packet can send. A temporary
AVDTP hold preserves it while control traffic proceeds. These timeouts
still need physical controller validation.
[Bluetooth Core, HCI](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host-controller-interface/host-controller-interface-functional-specification.html)

[`classic::l2cap::Channels`](src/classic/l2cap.rs) opens and accepts Basic
L2CAP channels for SDP, AVDTP signaling and media, and AVCTP. It configures
transmit and receive MTUs independently, handles disconnect and timeout,
and preserves signaling replies under transport backpressure. The link
owner decides which inbound services to accept. The fixed-channel
signaling queue can hold a full four-packet inbox burst.
Incoming Connection Responses match the outstanding signaling
identifier. A successful response must also match the source CID
and supply an available dynamic destination CID. A Configuration
Request received before that CID pair exists gets an Invalid CID reply.
The requester collects every continued Configuration Response before
applying the result. A failure in an earlier response prevents the
channel from opening when the final response arrives. Initial channel
configuration has a 120-second limit that also bounds continued and
Pending responses.
[Bluetooth Core, L2CAP](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host/logical-link-control-and-adaptation-protocol-specification.html)

[`classic::sdp::Discovery`](src/classic/sdp.rs) opens an SDP channel on an
authenticated ACL link and discovers an Audio Sink that advertises AVDTP.
It reassembles continued SDP responses in a 1 KiB buffer, verifies the
service class and protocol stack, and closes SDP before opening AVDTP
signaling. The advertised version selects the capabilities command.
The [SDP server](src/classic/sdp/server.rs) listens on a separate channel
on that authenticated link. It publishes the A2DP Audio Source, AVRCP
Target for playback control and metadata, and AVRCP 1.4 Controller for
absolute volume. The fixed records' attributes are encoded at build time.
The server answers all three SDP query types and bounds continued attribute
replies by the peer MTU and requested byte limit.
If an MTU reduction leaves an oversized SDP reply staged, the transport
closes the discovery channel and rearms its listener. The peer can retry
the query while the audio connection stays active.
[Bluetooth Core, SDP](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host/service-discovery-protocol--sdp--specification.html) ·
[A2DP v1.4.1](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html)

From the repository root, run `cargo xtask bt-controller` with the pinned
nightly, `rust-src` and `qemu-mipsel-static` installed. It compares the host and
MIPS32r2 executables against the same UART fixtures in `fixtures/`. The fixtures
cover stock-style framing and the prototype's diagnostic build and no-radio
responses. Run `cargo test --locked -p orpheus-bt` for the host driver test and
`cargo test --locked --manifest-path fw-bt/Cargo.toml` for the serial I/O,
audio packet, GAP, security, HCI ACL, L2CAP, SDP, AVDTP, AVRCP and module
integration tests.

`a2dp::SbcConfiguration` selects an SBC format from the sink's codec information
and the source's PCM rate, channel count and media MTU. `a2dp::SbcSource` uses
`nanoaudio-sbc` to encode interleaved i16 PCM directly into the RTP packet
buffer. `a2dp::SbcPacketizer` packs whole pre-encoded frames. The runtime can
split an oversized SBC frame across media packets in the same buffer, with
one RTP timestamp per frame and one sequence number per packet. The PCM
FIFO accepts blocks smaller than one SBC frame and holds
2,048 interleaved samples (about 21 ms of 48 kHz stereo).

[`adc::ClockPlan`](src/adc.rs) provides the clock values for all four SBC
capture rates. [`adc::clock::configure`](src/adc/clock.rs) applies the plan
to a stopped capture path after a board-supplied PLL stability check. The
board owns the clock tree, analogue input routing and gain.
[Reference ADC evidence](../docs/STATUS.md#2026-11-29--ats2851-adc-clock-settings)

[`adc::dma::Transfer`](src/adc/dma.rs) arms one 16-bit ADC DMA block. The
board supplies a dedicated channel and the buffer's DMA bus address, and
handles cache coherence. `take_events` acknowledges the channel's half
and completion flags together if both arrived before the handler ran.
The board resolves the old completion before rearming. The channel and
interrupt mapping come from the AGPTEK reference and await a live BT8 check.
[Reference DMA evidence](../docs/STATUS.md#2026-11-29--ats2851-one-shot-adc-dma)

After polling input, the board uses `Module::capture` to learn the current
sample rate, channel count and capture interval. It attaches that interval
when arming DMA and retains it with a completed block or unconsumed suffix.
`Module::submit_capture` returns the accepted sample count for the current
interval and `None` for blocks to discard. A full FIFO returns `Some(0)`.
Stop DMA when capture becomes inactive and discard old board buffers before
replacing the module instance. `Module::push_pcm` is for synchronous input.
The runtime retries encoded packets when the radio is busy and clears queued
PCM on pause, disconnect and link loss. A pause reclaims RTP sequence numbers
for packets discarded before their first ACL fragment. Their encoded sample
duration stays in the RTP timestamp, and the SBC analysis filter is cleared.
A partially sent packet keeps its number.
After a capture overrun, call `Module::report_capture_gap` before submitting
later audio. Pass the frames per channel lost or dropped by the adapter.
The module drops its queued PCM and unstarted media packets, resets the SBC
analysis filter and advances the RTP sample clock for the skipped audio.
Use the returned interval for fresh DMA. Older blocks and repeated gap
reports from the previous interval are rejected.
When the sink suspends playback, the media channel stays open and the
source waits for the sink's Start or a fresh UART audio-start command.
Audio can continue while a UART reply waits if the radio has no events that
the responder must process first. On-chip capture needs ADC and DMA bring-up.
[A2DP v1.4.1](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html) ·
[RFC 3550](https://www.rfc-editor.org/rfc/rfc3550.html)

Run `cargo xtask bt-controller --audio` with FFmpeg installed. It compares
the packets from the host and MIPS32r2 audio harnesses at 44.1 and 48 kHz,
checks the RTP headers, decodes the extracted SBC with FFmpeg, and checks
each channel against the input. The MIPS audio ELF includes stack-size
metadata for inspection with `llvm-readelf --stack-sizes`.

The freestanding MIPS build uses compact o32 `memcpy`, `memmove` and
`memset`. Both copy entries share the forward path. After aligning the
destination, that path uses an aligned load or the little-endian
`LWL` and `LWR` pair for each full word. The runtime fixture checks both
copy directions, all alignments, zero length, fill-byte conversion, and
the bytes outside each destination.
[Memory routines](src/memory.s) · [MIPS32 Instruction Set](https://pages.hmc.edu/jspjut/class/f2013/e155/docs/MIPS32InstructionSet.pdf)

`avdtp::Source` implements signaling for one local SBC source endpoint. It
discovers and configures a compatible sink or accepts a peer's configuration,
then manages media channel setup, start, suspend, close and abort. It accepts
fragmented signaling replies and requires the media channel to be open before
streaming. If a valid peer Start or Suspend arrives while the same local
command is pending, the source accepts the peer's command and retires the
local transaction. On accepting a peer Close or Abort, the source stops
capture and drops unsent media while it waits for the peer to release the
media channel.
Outgoing configuration retains the sink's minimum bitpool and
uses the selected quality setting as the upper bound. When the media channel
opens, the source chooses the highest bitpool in that range that fits one
complete frame in the peer's MTU. When even the minimum bitpool needs
fragmentation, it uses that minimum and splits each frame across packets.
If the peer changes an open media channel's L2CAP MTU, the source retires
unsent packets built for the old limit and packetizes subsequent frames
with the new limit. It keeps the negotiated codec and RTP stream. An
L2CAP PDU already in flight finishes before the Configuration Response.
Its caller supplies L2CAP SDUs and channel
events. The sink can reconfigure SBC within the current PCM format and
channel MTU while the stream is in AVDTP's Open state and no local command
is pending. The source rebuilds the encoder and retains the RTP sequence,
timestamp and SSRC.
The source negotiates delay reporting with AVDTP 1.3 peers. The board can
read the latest reported sink delay in tenths of a millisecond via
`Module::sink_delay_tenths_ms`. A stream without a report returns `None`,
and teardown clears the previous value. This covers sink buffering,
decoding and rendering. Content protection remains open.
[AVDTP 1.3](https://www.bluetooth.com/specifications/specs/a-v-distribution-transport-protocol-1-3/) · [A2DP v1.4.1 §4.3](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html)

`avrcp::Session` accepts the five legacy player keys, serves track attributes
and playback status, and subscribes to the sink's volume notifications. The
runtime accepts a peer-initiated control channel once the link is secured,
including during SDP discovery, and listens again after it closes. The
player sees ControlUp once A2DP is ready. When connection requests cross,
the runtime refuses the second channel, closes a successful outgoing
candidate, and schedules a fresh request after a pseudorandom 100–1,000 ms
delay. It can accept the peer's retry while waiting.
[AVRCP 1.6.3 §4.1.1](https://files.bluetooth.com/wp-content/uploads/2024/10/AVRCP_v1.6.3.pdf#page=26)

The UART responder supplies committed metadata and absolute-volume commands.
The UART uses the factory player's title, album, genre and artist order.
The responder maps these to the corresponding AVRCP attributes. Stock module
output over AVRCP still needs a live check. [Stock sender evidence](../docs/STATUS.md#2026-11-29--factory-ym03-uart-metadata-order)
The player currently provides the filename title and duration at track start
and reconnect, plus indexed artist, album and genre when available. An empty
update clears the prototype's current AVRCP track.
New AVRCP replies use the control channel's current MTU. If an MTU
reduction leaves an oversized reply queued, the transport closes AVCTP
after acknowledging the change and A2DP stays connected. L2CAP PDUs
already in flight finish first. Rust tests check fragmentation down to
an MTU of 48 and reassemble the metadata byte for byte.
[AVRCP 1.6.3](https://www.bluetooth.com/specifications/specs/a-v-remote-control-profile1-6-3/) ·
[AVCTP 1.4](https://www.bluetooth.com/specifications/specs/a-v-control-transport-protocol-1-4/)

Run `cargo xtask bt-controller --peer` on the host or
`cargo xtask bt-controller --peer-mips` under MIPS32r2 QEMU. Both use
Bumble 0.0.236 from the `python3` environment. The MIPS run also needs the
pinned nightly, `rust-src` and `qemu-mipsel-static`. UART commands initiate the
virtual connection, resolve the remote name, manage playback and shut down
the radio.
Rust drives the source controller from initial HCI Reset through playback
and final HCI Reset. The example forwards UART, HCI and PCM to the same
`Module` a board adapter would use. Both runs advance a clock by one
millisecond per input line and report the module's state size. `Module`
occupies 23,064 bytes on MIPS32r2, excluding stack and board I/O buffers.
The MIPS peer uses one writable static module slot and copies a single
read-only initial state before configuring the requested rate. The HCI
inbox also has its own static slot. Its `layout` report reads a stack
watermark from the QEMU entry stack. The full Bumble runs at 44.1 and
48 kHz touched 11,184 bytes with HCI and ADC DMA staging through the RAM
interfaces.
The watermark reports the deepest observed stack write, including fixture
frames. MCU interrupts and drivers need separate measurement on the board.
The fixture temporarily blocks UART TX and checks response retry and input
resumption on both builds.
Bumble's host stack runs on the sink side. The fixture
supplies extended inquiry results, cached-key acceptance, encryption status,
and key size where the virtual controller lacks them. The test checks a
short-key refusal, saves a bond to simulated storage, restarts the module
and verifies reuse of the same key. It restores the previous bond after an
interrupted Forget commit, then retries Forget and verifies fresh pairing
after the committed deletion. Rust runs SDP and opens
separate AVDTP signaling, media and AVCTP control channels. The test covers
a peer without an Audio Sink record and peers advertising AVDTP 1.3 and 1.2.
The controller exposes two 64-byte ACL buffers. The fixture fragments
oversized incoming PDUs because Bumble's virtual controller delivers them
whole. It also holds both ACL completions and a UART response, fills the PCM
FIFO, then releases ACL completions and checks that the sink receives the
whole audio burst with continuous RTP timestamps before UART resumes. A
second stall verifies ACL disconnect and ignores a zero-packet completion. An
injected HCI hardware fault tests restart in place while the player UART is
paused partway through an acknowledgment. On release the old acknowledgment
finishes and the new Ready follows. The fixture checks that a pending reply
and a Forget sent during restart were dropped, then resumes audio with the
existing bond and a fresh RTP seed. The reconnect uses the default paging
parameters before any inquiry on the restarted controller. The sink
exercises headset keys, metadata, playback notifications and volume. Physical
flash persistence and over-the-air encryption verification remain open.
The sink also reconfigures SBC after Suspend, checks Get Configuration, and
receives the new frame format after Start with the existing RTP stream.
The fixture crosses the initial AVRCP requests, checks that the older
candidate is closed, and receives SBC audio before the retry. The new
control channel opens on the same ACL connection and RTP remains continuous.
It closes AVRCP with a command queued, reopens the channel from the sink
while audio is playing, and delivers a Next key over UART.
The test uses the negotiated MTU because this Bumble version expects an
extra PID in AVCTP continuation packets. [Bumble](https://google.github.io/bumble/)

The independent Classic peer test uses Linux and BlueZ as the sink. Run it in a
disposable Linux guest with system D-Bus, `bluetoothd`, `hci_vhci`,
BlueZ's `btvirt` test utility and Python with `dbus-next`. Start
`btvirt -B -l1 -s`, then pass the guest's virtual adapter and H4 socket.

```sh
cargo xtask bt-controller --peer-bluez \
  --adapter /org/bluez/hci0 --h4-socket /tmp/bt-server-bredr
```

The default source rate is 44.1 kHz. Pass `--sample-rate 48000` for the
48 kHz session, and `--mips` to run the source with `qemu-mipsel-static`
using the pinned nightly and `rust-src` to build it.

The test uses a headless pairing agent and registers an SBC sink endpoint.
The endpoint reports delay at setup and updates it during playback. The
fixture reads it from the module and checks that a reconnect starts with
the new stream's report.
It passes H4 bytes from the socket to Rust in reads of up to 61 bytes so the
same framer handles short reads and packet boundaries.
During playback it forwards 17 bytes of one outgoing H4 frame, stalls
further writes, and queues a second audio packet. The UART answers a query
during the stall, and BlueZ receives both packets in order after TX resumes.
It then stalls the legacy UART mid-acknowledgment and verifies that audio
continues and the acknowledgment and identity reply resume in order.
It starts Rust discovery and pairing over UART, checks the BlueZ device's
pairing state, discovered SDP services and negotiated SBC rate. It checks
350 SBC headers, packet sizes and RTP headers through the BlueZ media transport.
The packets span sink-initiated Suspend and Start. The fixture holds back two
encoded packets, verifies that their discard leaves sequence numbers
consecutive, and checks the sample-clock gap and rejection of stale PCM.
While streaming, the fixture also reports a capture overrun with the same
backlog and verifies that both the missing and discarded sample frames
advance the RTP timestamp without interrupting playback.
The test publishes UTF-8 track metadata over UART, checks the fields
in BlueZ's media player, and verifies that the player's Next command reaches
the UART. It also checks the initial volume and two changes in each
direction, including a sink notification after AVRCP resubscription. BlueZ
then disconnects while audio is queued. A new UART Connect reuses the bond
and starts audio with a fresh RTP seed and capture interval before UART
shutdown.
[BlueZ A2DP tests](https://github.com/bluez/bluez/blob/master/doc/functional-a2dp.rst)

The callback-based `ram-probe` entry point is `ats2851_probe_run`. Its caller supplies an
initialized o32 stack and blocking serial read and write callbacks. A read of
zero ends the session, and a negative callback result indicates an I/O error.
The `qemu-user` feature provides a Linux syscall shim for the replay test.

### Build a RAM image

From the workspace root, select a diagnostic and an explicit RAM slot.
The address in this example is a QEMU placement.

```sh
cargo xtask bt-controller --ram-image --ram-probe hello --ram-base 0x01801230 --ram-bytes 0x2000
```

The diagnostic options are `hello`, `cpu`, `exception`, `irq`,
`irq-routing`, `hci`, `layout`, `sram-check`, `uart`, `adc`,
`adc-fifo`, `adc-setup`, `adc-stream`, `nor`, `nor-capture`, `nor-compare`, `bond-journal`,
`radio-clock`, `controller-config`, `sbc-bench`,
`timer`, `timer-rate`, and `watchdog`.
Omit `--ram-probe` to build the Bluetooth runtime and its loader interfaces.
The tool writes an ELF and `ats2851-probe.bin`, and reports the load base,
entry addresses and image size. The base must be 16-byte aligned and the
slot must stay on one side of each MIPS direct-map boundary. Load the
flat file at that address, synchronize the target's instruction and data
caches, and call the reported entry using an initialized o32 stack. Keep
the stack, any runtime state and I/O buffers outside the image slot.

For CPU copies through the execution address, link [`loader/cache.S`](loader/cache.S)
into the loader and use `ats2851_loader_sync_code` from
[`ats2851_loader.h`](include/ats2851_loader.h) before calling the entry.
Keep the helper and any active interrupt handlers outside the affected
cache lines. The same file provides `ats2851_loader_dma_rx_sync` for
cached receive DMA buffers. The board supplies their CPU and DMA mappings
and any outer-cache maintenance.
[System-emulator handoff test](../tools/ats2851-toolchain/README.md#verify-the-ram-image-handoff)

### RAM hello

Use `--ram-probe hello` to check image placement, calling convention and
reply writeback before configuring a peripheral. The entry reads its tag
from the image and writes it to the caller's reply along with version `1`
and the caller's challenge. A null or misaligned reply returns `1`.
Success returns `0`.

```c
#include <stdint.h>

struct ats2851_hello_reply {
    uint8_t tag[8]; /* ATS2851 followed by a zero byte */
    uint32_t version;
    uint32_t challenge;
};

int32_t ats2851_probe_hello(uint32_t challenge, struct ats2851_hello_reply *reply);
```

### CPU context RAM probe

Use `--ram-probe cpu` and call `ats2851_probe_cpu` from privileged MIPS32r2
code using the o32 calling convention. The probe reports PRId, Status,
Cause, EBase, Config0, Config1 if present, and the stack pointer sampled
in the probe. The loader supplies aligned writable storage for the
32-byte versioned record in [`ats2851_cpu_probe.h`](include/ats2851_cpu_probe.h).
The operation reads CP0 and writes the reply. A null or misaligned reply
returns `1`, and success returns `0`.

Use the observed context and the
[reference startup ranges](../docs/STATUS.md#2026-11-29--ats2851-reference-startup-and-cpu-probe)
to check the loader handoff before testing an interrupt or enabling DMA.
The AGPTEK ranges describe that build's occupied memory. The YM03 needs
its own verified writable ranges and loader entry path.

### SRAM layout RAM probe

Use `--ram-probe layout` to check a proposed runtime placement before
loading the full image. The o32 entry
`ats2851_reference_runtime_layout_checked` takes the same request and
report as `Runtime RAM layout` and a list of live board reservations.
Supply the proposed arena and linked SRAM image extent, including BSS.
For an XIP build, use the writable segment's SRAM extent. Include any
live controller data, stacks, boot data, and loader storage that must
survive the handoff.

The probe checks the used arena and whole image against every reservation
through the MIPS cached and uncached aliases. It accesses only the
request, reservation list and report. The board supplies the verified
SRAM bounds and handles DMA mapping and cache policy.
[Request, status and report definitions](include/ats2851_reference_hci.h)

### SRAM scratch RAM probe

Use `--ram-probe sram-check` after establishing an executable RAM handoff.
Call `ats2851_probe_sram` with a board-owned scratch range through its
uncached kseg1 address. Align the base and size to four bytes. Quiesce
other users, clear dirty cached aliases, and keep the image, stack and
40-byte report physically outside the range.

The probe runs walking-one and walking-zero patterns at the first word,
then checks distinct patterns at power-of-two offsets and the last word.
It restores and rereads the sampled words. The report identifies the
first data or address mismatch and any failed restoration. Coverage
applies to the sampled words in the supplied range.
[C interface](include/ats2851_sram_probe.h) ·
[System emulator check](../tools/ats2851-toolchain/README.md#verify-the-sram-scratch-probe)

### Software exception RAM probe

Use `--ram-probe exception` for a quiescent, privileged MIPS32r2 loader
after verifying the load range and CPU context. Reserve an executable
slot wholly in kseg0 or kseg1 and synchronize the instruction cache
after loading. The linker page-aligns the probe's vector within the
slot. A non-page-aligned base may therefore need more than one page.

Call `ats2851_probe_exception` with aligned writable storage for the
reply in [`ats2851_exception_probe.h`](include/ats2851_exception_probe.h).
The probe requires normal kernel context with EXL and ERL clear and
with ESS, PSS and CSS set to zero. Keep the loader out of debug and
quiesce external exception sources while the probe runs. It masks
maskable interrupts, installs and checks a temporary EBase, executes
`break`, and returns through the general exception vector. It restores
Status, EBase and EPC. Cause records the generated exception.

Success reports a breakpoint with EPC at the instruction that triggered
it. A rejected argument, context or vector returns its status without
writing a reply. An unexpected exception through the temporary handler
returns its raw Cause and EPC with status `ATS2851_EXCEPTION_UNEXPECTED`.
[System-emulator test](../tools/ats2851-toolchain/README.md#verify-the-software-exception-probe)

### Timer0 and interrupt-controller RAM probe

Use `--ram-probe irq` and call `ats2851_probe_irq_api` from
[`ats2851_irq_probe.h`](include/ats2851_irq_probe.h). The loader supplies
synchronous register reads and writes. `snapshot` returns both pending
and enable words. A source is active when its bit is set in both.
The board owns the CPU interrupt routing and serializes updates to the
shared enable banks.

Initialize the reported state and enable the timer clock before arming
Timer0. Use 1 through `0xffffff` clock ticks and a positive readback
attempt limit. The probe refuses a Timer0 already running or enabled for
interrupts and uses source 4 for its own one-shot. `take_timer0` reports
one expiry after readback confirms the route is masked and the timer's
local pending bit is clear. After a setup timeout, call `cancel_timer0`
to release the timer. After a timeout servicing an expiry, retry
`take_timer0` to report it once. Keep the clock and state available until
the timer is idle.
Timer1 remains available for the monotonic clock.

`set_dma_route` changes the controller enable bit for DMA channel 0–7.
Channels 0–4 use sources 18–22 and channels 5–7 use sources 39–41.
When using cyclic DMA capture, the interrupt handler can mask that
source and schedule the foreground. The capture path owns the local
half and completion flags. Reenable the route when the foreground can
service the next event.
[Source and register evidence](../docs/STATUS.md#2026-11-29--ats2851-timer0-and-dma-interrupt-routing)

#### Read-only CPU and routing snapshot

Build `--ram-probe irq-routing` and call `ats2851_probe_irq_routing` from
privileged MIPS32r2 code. The loader supplies a synchronous read callback
and a separate, aligned 56-byte report from
[`ats2851_irq_probe.h`](include/ats2851_irq_probe.h). Use the verified
register access path and keep the interrupt configuration stable while
sampling. The probe reads the enable and pending banks, all six routing
words and CP0 Status. It samples CP0 Cause before and after the controller
reads so the loader can see if the observable pending state changed.
The report is a sequence of reads. It leaves the registers and interrupt
state untouched.

For source `n`, use bank `n / 32` and bit `n % 32`. That bit in the three
routing words gives selector bits 0, 1 and 2, in that order. Compare the
raw selector with the CPU pending bits from Cause while testing one owned
source, such as Timer0. The BT8 output-to-CPU mapping requires a live check.

### Timer1 RAM probe

Use `--ram-probe timer`. The entry `ats2851_probe_timer_api` returns the
versioned table in [`ats2851_timer_probe.h`](include/ats2851_timer_probe.h).
The loader configures Timer1 with its rate measured or otherwise verified on
the board. Call `init` with that rate, an initial millisecond epoch, and
exclusive state with the size and alignment reported by the table. The probe
checks that Timer1 is enabled with a full-range reload and returns `2` if
that setup is missing.

Call `sample` to get the raw down-counter and monotonic `now_ms`. Reuse that
clock across runtime UART, HCI, polling and controller restart. Sample at
intervals shorter than `2^32 / ticks_per_second` seconds. Keep Timer1 running
with the same clock rate and full-range reload between calls. Initialize a
new baseline after a known timer reset or clock change. A sample that
detects a disabled gate or stopped or reconfigured counter returns `2` and
requires initialization before another timestamp can be returned.

Both runtime images expose `ats2851_reference_timer1_api` for the same
clock with loader-supplied register reads. Initialize its reported state
once and sample before each runtime tick. Sample again before scheduling
Timer0 to account for time spent in the foreground pass.

### Timer1 rate check

Build `--ram-probe timer-rate`. Call its sample entry twice with a stable,
up-counting reference and verified Timer1 register reads. Each sample
brackets the Timer1 read with two reference readings. Schedule the
samples less than half a wrap apart on both counters.

Pass the snapshots and the verified reference frequency in Hz to the
`Timer1 frequency bounds` entry. Its lower and upper bounds account for
the reference read windows and whole-tick rounding. Use the optional
`CP0 Count` callback in privileged mode after establishing its tick rate
at the selected CPU clock.
[Rate probe ABI](include/ats2851_timer_probe.h)

### Watchdog RAM probe

Use `--ram-probe watchdog`. The entry `ats2851_probe_watchdog_api` returns
the versioned table in [`ats2851_watchdog_probe.h`](include/ats2851_watchdog_probe.h).
`snapshot` returns the raw control register so the loader can inspect the
clock selector, enable bit, expiry mode and pending IRQ.

`feed` requests a single reload of an enabled watchdog and preserves the
clock selector and expiry mode. It writes zero to the write-one-to-clear
expiry bit to leave any pending IRQ for its handler. A disabled watchdog
returns `ATS2851_WATCHDOG_DISABLED`. The board owns the watchdog schedule
and serializes feeds with watchdog configuration and interrupt handling.

### HCI RAM probe

Build `--ram-probe hci` to check a controller binding before starting the
Bluetooth runtime. [`ats2851_hci_probe.h`](include/ats2851_hci_probe.h)
defines the entry and the 44-byte report. The caller supplies exclusive
access to an initialized controller and at least one HCI command credit.
The exchange callback sends one command and returns the corresponding
complete HCI event within the supplied time limit. Packets start at the
HCI header. The callback owns delivery of unrelated events and any late
reply after a transport error. Preserve command ownership until an in-flight
exchange has settled before handing the binding back to another host.

The probe sends Read Local Version Information, Read Local Supported
Features, Read Buffer Size and Read BD_ADDR. Each has zero parameters.
The report keeps successful replies in HCI byte order and records the
opcode where it stopped, the HCI status and the last observed command
credit count. A zero credit count between steps stops the probe. Keep any
captured controller address local. [Bluetooth Core, HCI §7.4](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host-controller-interface/host-controller-interface-functional-specification.html)
[Reference controller dependencies](../docs/STATUS.md#2026-11-29--ats2851-reference-controller-dependencies)

### Reference HCI runtime adapter

The runtime image reports a `Reference HCI` entry for the table in
[`ats2851_reference_hci.h`](include/ats2851_reference_hci.h). Bind `send`
to the verified dispatcher for the controller build. It verifies the
HCI packet length before dispatch and returns one on acceptance, zero to
retain the packet, or a negative error. A negative result requires
controller reset before another packet can be sent. The runtime advances
only on acceptance and retains its command and ACL deadlines. If UART
and HCI share an outer callback context, pass the binding field from
that context to `send`.

Initialize the regular HCI inbox and use `receive` from the board's
controller callback. Supply the readable extent of the borrowed buffer.
The adapter copies the complete event or ACL packet into the inbox and
latches a transport fault on truncation. A complete HCI Hardware Error
latches the need for controller reset even when the packet slots are
full. It requests foreground service immediately so capture can stop
while ACL is still deferred. Drain the inbox in the foreground. The
board owns the callback ABI, dispatcher readiness and scheduling.
[Bluetooth Core, HCI §7.7.16](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host-controller-interface/host-controller-interface-functional-specification.html)
[Reference dispatcher evidence](../docs/STATUS.md#2026-11-29--ats2851-reference-hci-adapter)

For the verified AGPTEK receive wrapper, use the runtime's
`Reference HCI host binding` and `Reference HCI host callback` entries.
Attach the initialized inbox, then install the callback in the board's
host callback slot. The controller configuration's `receive_entry`
points to the stock receive wrapper, which supplies the exact packet
size and HCI type to the Rust callback. The callback copies events and
ACL packets before returning. SCO is outside the A2DP runtime's scope.
Quiesce callbacks and foreground inbox users when changing the binding.
The board must verify both receive entry points and own the slot before
substituting the callback. Use `ATS2851_HCI_HOST_ATTACH_SINGLE_CALLBACK`
when the board verifies that all receive callbacks run through the worker
and each step delivers at most one. Reuse the chosen mode when attaching
again after recovery.
[Reference receive evidence](../docs/STATUS.md#2026-11-29--ats2851-reference-hci-host-callback)

The runtime's `Reference HCI probe` runs the four read-only HCI
information commands described above using the dispatcher, worker and
inbox directly. Run it with exclusive HCI command ownership and a
known initial credit before starting the Rust Bluetooth host. Keep
controller IRQs active. The caller sets a worker-call budget per command.
The report preserves the HCI results, dispatch attempt count, worker
count and reason for a transport failure. The probe consumes a matching
Command Complete or failed Command Status. Other packets at the head
stay queued in FIFO order. A consumed terminal response clears
`reply_pending` even if the probe rejects the return data. If the flag
is set, settle the outstanding command before reusing the controller or
the inbox. The last probe response can report zero credits even after all
four commands complete.
[Bluetooth Core, HCI §4.4](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host-controller-interface/host-controller-interface-functional-specification.html)
[Integrated diagnostic evidence](../docs/STATUS.md#2026-11-29--ats2851-reference-hci-diagnostics)

After a successful probe, call the image's `Reference HCI handoff` entry
with the newly initialized module state and the report from that live
controller. For the loader runtime helper, use `instance.binding.module`.
Keep the same inbox binding and call the handoff before the first runtime
turn or delivery of newer HCI events. The runtime uses the reported credit
count and waits for a controller grant or the startup timeout if it is
zero. Keep servicing the controller and IRQs during that wait.

The same image reports a `Controller service` entry. It runs a
board-verified, nonblocking controller worker with a step budget and
drains up to one inbox capacity before each step and after the last.
It yields when a drain fills the L2CAP input queue. With a verified
single-callback binding, a later pass can run the worker while ACL input
is deferred if the inbox has a free slot for its callback. This lets the
worker deliver a completion event that restores ACL transmit credits.
Run it alongside the module, UART and ADC foreground polls. Choose the
budget for the board's timing requirements. The board owns controller
initialization and IRQ wakeup. The worker and inbox progress is a
snapshot and a callback can enqueue more work after the call returns.
[Reference worker evidence](../docs/STATUS.md#2026-11-29--ats2851-reference-controller-service)

The system QEMU replay runs the archived dispatcher, worker and receive
wrapper together with the current RAM runtime and checks the four
diagnostic replies. It hands off the same inbox to the Rust host, checks
the waits for command credit before and after Reset, and verifies the
player UART Ready frame after controller initialization.
[Reference HCI replay](../tools/ats2851-toolchain/README.md#verify-the-reference-hci-abi)

Use the runtime's `Reference runtime tick` entry to run these foreground
stages together. It drains HCI and services the controller, polls the
player UART and module, drains any HCI callbacks delivered by that poll,
then services the optional ADC ring once. An accepted HCI send, input
delivered after the module poll, PCM accepted from the ADC, or queued
UART work that can proceed requests another tick, even if the worker
previously observed an empty queue. A DMA completion observed before
counter reload requests one immediate retry. If the counter is still at
zero, the wakeup helper uses `adc_poll_ms`, capped below the time it takes
DMA to fill one half-buffer. A full UART receive slice also requests a
follow-up when there may be more input. A stalled UART needs its normal
wakeup or periodic poll.
After either runtime tick, `ats2851_reference_runtime_next_deadline`
reports the earliest armed protocol timeout in the loader's monotonic
clock. Use it to arm a foreground wakeup even when there is no bus
traffic. Service any ready work or earlier device interrupt first, and
query again afterward. The query covers HCI procedures, security,
L2CAP, SDP, AVDTP, AVRCP, link teardown and queued audio. The board
continues to own controller worker, UART and DMA servicing.
If the board can reserve Timer0, initialize the alarm through
`ats2851_probe_irq_api` from the same image and use
`ats2851_reference_runtime_arm_timer0` with the measured Timer0 frequency.
On expiry, use `take_timer0`, sample the monotonic clock, and run the
foreground tick again. Waits beyond the 24-bit reload limit wake early
and can be armed again. `DUE` asks for an immediate tick and `IDLE`
leaves the protocol alarm disarmed. Keep servicing earlier device IRQs
and immediate work.
Use `ats2851_reference_runtime_arm_wakeup` with the tick binding to
include pending DMA shutdown and reload checks. Supply the board's
recheck interval in milliseconds, or zero for an immediate pass. The
adapter can schedule a DMA recheck even after an HCI fault has cleared
the protocol timers.
When using the Timer1 sampler, use
`ats2851_reference_runtime_arm_clocked_wakeup` after a fresh sample. It
includes a refresh deadline at half the counter period even when there
are no protocol or DMA deadlines. Sample at every timer wakeup before
rearming.
Check the controller, UART and ADC statuses in the report. Once ADC
shutdown starts, continue polling from the foreground or a timer while
DMA interrupts are masked. Keep the ring reserved until the ADC reports
`STOPPED` and device writes have quiesced. The loader supplies the
monotonic clock and IRQ handling.
[Combined runtime checks](../docs/STATUS.md#2026-11-29--ats2851-reference-runtime-tick)

The [loader runtime helper](include/ats2851_loader_runtime.h) combines
these calls for a board with both timers available. Compile
[`loader/runtime.c`](loader/runtime.c) into the loader and resolve its
ATS2851 imports against the loaded firmware image. Provide the C toolchain's
`memcpy` in the loader link if the compiler emits a call. After loading the
image and initializing its linked SRAM, call `ats2851_loader_runtime_start` with the
board's RAM arena, reservations, measured timer rates, RTP seed and I/O
callbacks. It plans and initializes the runtime states, then returns an
instance that must stay at the same address. For managed stereo capture,
the board translates the planned CPU ring to a contiguous DMA address and
handles cache coherence before arming and copying a half. Leave the ADC
configuration and DMA fields empty for UART and HCI bring-up alone.
Supply `bond_flash` with a read callback to restore the bond journal
before enabling controller callbacks. `bonds_restored` reports whether
startup loaded a committed record, which can contain an empty table.

Configure Timer1 and the player UART before calling the startup helper.
Keep controller callbacks quiesced until the inbox is initialized. If the
verified board uses the reference host callback, attach the returned inbox
before installing the callback and enabling delivery. Reserve the active
loader stack even when providing room for a separate runtime stack.
Link [`loader/stack.S`](loader/stack.S) to run an o32 foreground entry on
`instance.layout.runtime.stack`. Pass its base and length to
`ats2851_loader_call_on_stack`. The helper restores the loader's original
stack when the entry returns. Size the planned stack for the foreground
entry and its callbacks, including any interrupts that share it.

Call `ats2851_loader_runtime_turn` from the foreground on startup and
after device wakeups. Run another turn on `AGAIN`. On `WAIT`, use
`ats2851_loader_runtime_wait` with the board's IRQ guard, pending-work
check and idle hook. It rechecks the HCI inbox and board wake sources
under the guard. Deferred ACL alone allows sleep. A deliverable credit
completion requests another foreground turn. The idle hook must preserve
a wake that becomes pending between the last check and sleep.
When a source such as UART needs polling,
set `service_poll_ms` to add a Timer0 wake after that interval. An earlier
controller, runnable profile, DMA or clock maintenance deadline still
takes priority. A full UART reply queue defers profile deadlines to a
UART wake or service poll. Zero leaves the normal deadline and IRQ
schedule in place. Keep Timer0 acknowledgment in the foreground and
check the observation for UART and ADC status.

After a Timer0 setup failure, retry the turn when the board can access
the timer again. The loader retries cleanup of an alarm it partially
configured. If Timer1 loses its configuration, restore the timer and call
`ats2851_loader_runtime_rebase_clock` with the last observation and an
updated baseline in the same time domain. The helper cancels the owned
alarm before initializing Timer1. Resume the runtime on `AGAIN` so
outstanding protocol deadlines continue from the rebased time.

`RECOVER_CONTROLLER` means Timer0 is disarmed and the ADC ring is stopped
or absent. Call `ats2851_loader_runtime_recover` with the observation, a
zeroed recovery record and a fresh RTP seed. The board hooks confirm DMA
write quiescence and stop old callback delivery, reset the controller, then
enable delivery again after the loader has restarted the runtime. Poll
the same recovery record on `RECOVERY_PENDING`. If a phase fails, resolve
the reported error and retry that phase. The loader samples Timer1 at the
software restart. A clock failure there can use the same clock rebase
helper before retrying recovery. Resume foreground turns when recovery
returns `AGAIN`.

A board that sequences reset itself can call `ats2851_loader_runtime_restart`
with the current monotonic time and a fresh RTP seed while callbacks are
quiesced. Both entry points accept `0` to finish any partially transmitted
UART frame before the new Ready, or `1` after establishing a fresh frame
boundary at both ends. With a latched UART fault, preserving the old
boundary returns `ATS2851_UART_ERROR` from the software restart. Once the
board establishes a fresh UART boundary, pass `1` to retry recovery from
that phase.

Use `Managed reference runtime tick` to arm the ADC when an A2DP
capture interval opens. Supply the configured ADC mask, DMA channel,
bus address and size of the reserved ring, and an `arm_allowed`
callback. The callback confirms that the board can safely arm the ring,
including after it has stopped. The managed tick reports `ARM_WAIT`
while waiting for clearance and `ARMED` when it starts the ring. PCM
submission starts on a later tick. When a ring reaches `STOPPED` and the
module still has an active capture interval, the managed tick requests
another pass. While permission is withheld, the C loader uses a nonzero
`adc_poll_ms` to schedule another arm attempt. After a capture fault and
ring shutdown, the old interval reports `CAPTURE_GAP` before calling
`arm_allowed`. Give the module a fresh capture interval and verify that
device writes have quiesced before arming again.
The polling path checks for a stopped DMA channel and overrun while PCM
is backpressured. A valid pending half stays on the ring until staging
is free. A terminal fault drops the last reported `remaining` samples.
Include those samples when reporting a measured capture gap, in frames
per channel.
[Managed capture checks](../docs/STATUS.md#2026-11-29--ats2851-managed-runtime-capture)

### Radio clock RAM probe

Build `--ram-probe radio-clock` to use the table in
[`ats2851_radio_clock_probe.h`](include/ats2851_radio_clock_probe.h).
`snapshot` reads the four clock and reset words. Verify the register map
on the target, quiesce the controller and mask its IRQs before applying
the reference sequence. `start` asserts reset, enables clock fields,
releases reset and applies the two clock control values. It calls the
loader's bounded delay callback with 100 µs between the control writes.
The callback returns one when the delay has elapsed.

`start` returns the saved settings on success. A failed write or wait
triggers an attempt to restore them. `restore` holds the controller in
reset while restoring its clock fields. After `RESTORE_FAILED`, keep
the IRQs masked and inspect the clock and reset state before retrying.
Controller memory, scheduling and RF initialization come after this
clock step and still require BT8 evidence.
[Reference register sequence](../docs/STATUS.md#2026-11-29--ats2851-reference-radio-clock-sequence)

### Controller configuration RAM probe

Build `--ram-probe controller-config` to assemble the 36-byte AGPTEK
controller record. Pass the module address in display order, the verified
receive callback address with its instruction-set bit, and the board's
initialized ACL pool slot count. Pass zero for normal operation in the
`test_mode` field. The probe writes the record to caller memory.
The board owns initialization and scheduling of the verified controller
build and supplies its memory map before invoking it.
[Input and output structures](include/ats2851_controller_config_probe.h) · [Reference memory layout](../docs/STATUS.md#2026-11-29--ats2851-reference-controller-configuration)

The same image reports `Controller start`, `Controller stop` and
`Controller ROM inspection` entries. The ROM inspector parses a capture
beginning at `0xbfc80000` and reports the API copy range, slot count and
three words used by the AGPTEK patch setup. This build requires at least
505 slots to apply all its overrides. The ROM check reads only the
supplied snapshot.

The lifecycle entries require board-verified functions and a stable
ready-byte address. Start packs the config and checks the observed
transition from 0 to 1. Stop checks the transition back to 0 and returns
`BUSY` if the controller declines shutdown while still ready. Retain
the board's state and callbacks on `BUSY` so service can resume before
retrying. Validate the binding and recover ownership on an inconsistent
result. The board supplies the IRQ path, memory and callback lifetime.
[Reference lifecycle and ROM evidence](../docs/STATUS.md#2026-11-29--ats2851-reference-lifecycle-and-rom)

### UART RAM probe

Use `--ram-probe uart`.

`ats2851_probe_run_uart` uses the UART FIFO directly and serves the same
legacy protocol. The loader supplies an initialized o32 stack, sets up the
clock and pad mux, configures the UART, and gives the probe exclusive use of
that FIFO. The `poll` callback returns zero when the player can receive,
a positive value when it is busy, or a negative value to stop. It runs
while the RX FIFO is empty or TX is blocked, so it can enforce a deadline.

```c
#include <stdint.h>

struct ats2851_uart_control {
    void *context;
    int32_t (*poll)(void *context);
};

int32_t ats2851_probe_run_uart(uint32_t index,
                              const struct ats2851_uart_control *control);
```

Use index `0` for UART0 or `1` for UART1. A stop while awaiting RX returns
`0`. An invalid index, control pointer or callback returns `1`. A UART
error or a stop during TX returns `2`. The loader waits for any bytes already
queued and establishes a fresh wire boundary before reusing the UART.
Board execution needs the verified YM03 RAM layout, loader and wiring.
[Controller plan](../docs/plan/10-bluetooth-controller.md)

### ADC RAM probe

Use `--ram-probe adc`.

`ats2851_probe_capture_adc` captures one raw PCM block through the DMA
controller and leaves it in loader-owned RAM. The loader configures and
starts the ADC, clears stale samples, clocks the DMA engine and gives the
probe exclusive use of a channel and serialized access to the DMA IRQ
registers. The destination is a DMA bus address, backed by a coherent or
uncached buffer of `2 * frames * channels` bytes.

```c
#include <stdint.h>

struct ats2851_adc_capture {
    uint32_t channel;
    uint32_t destination;
    uint32_t frames;
    uint32_t channels;
    uint32_t poll_limit;
};

int32_t ats2851_probe_capture_adc(const struct ats2851_adc_capture *args);
```

Use a positive even frame count, one or two channels and a positive poll
limit. The probe masks this channel's interrupts and polls the running bit.
The same poll limit applies independently to capture and to the stop that
follows a timeout. It counts register reads during each wait.

| Status | Meaning |
|---:|---|
| 0 | Capture stopped with no bytes remaining. The destination holds one block of interleaved signed little-endian 16-bit PCM. |
| 1 | Invalid arguments |
| 2 | Channel already running |
| 3 | Capture timed out and the channel reported idle after the stop request |
| 4 | Channel reported idle with bytes remaining |
| 5 | Channel still reported active after the stop request |

The loader keeps the buffer reserved until device writes have quiesced,
including recovery after status 5.

Both `adc` and `adc-stream` export `ADC signal statistics` with the o32
interface in [`ats2851_adc_signal.h`](include/ats2851_adc_signal.h). Use a
successful one-shot capture after synchronizing it for CPU access, or
pass a staging buffer from a cyclic poll that returned `READY_FIRST`
or `READY_SECOND`.
The function reads signed little-endian samples and returns extrema, sum,
sum of squares and counts at each PCM rail for each channel. The stereo
result also includes the sum of the products of paired samples.

Use floating-point division on the host to compute each channel's DC
offset as `sum / frames` and AC RMS as
`sqrt(square_sum / frames - (sum / frames)^2)`. Capture
silence, then play a known signal on each input in turn. The channel with
the higher AC RMS identifies the active input. Comparing RMS on both
channels gives the relative level of any bleed. The extrema and rail
counts show peak levels and full-scale saturation.

### ADC FIFO and clock RAM probe

Use `--ram-probe adc-fifo` and call `ats2851_probe_adc_fifo_api` from
[`ats2851_adc_fifo_probe.h`](include/ats2851_adc_fifo_probe.h).
`snapshot` reads the PLL and ADC clock settings and, when the ADC gate
is on, the digital control, FIFO control and status words. It leaves
PCM in the FIFO. `plan_clock` uses those clock words to compute PLL and
divider settings for 16, 32, 44.1 or 48 kHz. The image also reports an
`ADC clock apply` entry for `ats2851_probe_adc_apply_clock`. Stop capture
and DMA, then pass the desired rate and a bounded PLL stability callback.
The probe enables an available PLL when needed and switches the ADC clock
after the callback confirms stability. It verifies the write and attempts
to restore the prior clock on failure. After a failed restore, verify the
clock tree before starting capture. The loader owns the clock tree, pin
routing and analog bias.

The same image reports an `ADC analog control` entry for
`ats2851_probe_adc_analog_api`. Its `snapshot` reads the ADC clock, both
converter control words, input selection and common control. A loader
that can run alongside stock playback could use this snapshot to record
the active input settings. With the module gate on, both digital channels
stopped and the ADC source stable, `set_clocks(1)` enables the FIR and CIC
filter clocks and then the analog ADC clock. `set_clocks(0)` clears those
three gates.
`set_gain` sets a raw code from 0 to 15 on one converter. Leave route and
bias setup to the loader. The gain in dB depends on the selected path and
its other gain stages. After an analog restore failure, verify the
registers before starting capture.

The `ADC route planning` entry for `ats2851_probe_adc_plan_routes`
computes `ADC_INPUT_CTL` and `ADC_CTL` from two AGPTEK logical source
codes. Pass zero for both register words to reproduce the reference's
shutdown baseline. The reference applies the first selection followed by
the second and some settings accumulate. The planner performs no MMIO.

| Code | First source | Second source |
|---:|---|---|
| 0 | Skip these writes | Skip these writes |
| 1, 2, 3 | First converter in the corresponding group | Second converter in the corresponding group |
| 4 | Both selections in group 1 | Both selections in group 2 |
| 5 | Special settings in group 1 | Special settings in group 2 |
| 6 | Both selections in group 3 | Skip these writes |
| 7 | Special settings in group 3 | Invalid |
| 8 | Skip these writes | Invalid |

The table covers the reference's routing register writes. The binding
between those source codes and physical YM03 inputs still needs evidence
from the BT8. Converter startup, bias and path gain are separate settings.

For a cyclic transfer, keep the analogue channels stopped and their
clock gate enabled. Call `prepare_dma` to cycle the FIFO enable and set
the reference DMA mode. Configure the analog inputs, arm DMA, and call
`enable_dma_requests`. Call `ats2851_probe_adc_set_channels` through the
`ADC channel control` entry with a mask of `1`, `2`, or `3` to enable
sampling. Verify the board's channel order before using that mask to
label speaker channels.

To stop, call `stop` to clear FIFO enable, then set the channel mask to
zero. Stop DMA and confirm it has quiesced before releasing its buffer.
Clear the analog path clocks if the loader owns them. Keep the ADC gate
on until the channel disable reads back. The probe checks bit 24 in
`0xc0001008` before accessing ADC registers. Clock changes require the FIFO
and both digital channels to be stopped.

### Analog ADC setup RAM probe

Use `--ram-probe adc-setup` to call `ats2851_probe_adc_configure_analog`
from [`ats2851_adc_fifo_probe.h`](include/ats2851_adc_fifo_probe.h).
Pass the verified board routing words, common analog control word,
converter mask, raw gain codes and sample rate. The `adc-fifo` probe can
plan the two routing words for the reference firmware's logical inputs.
The setup probe requires the ADC module gate and a stable source at the
configured rate. Stop the FIFO, DMA, digital channels and analog path
clocks before calling it. The supported rates are 16, 32, 44.1 and 48 kHz.

The probe programs the converter startup, enables the path clocks, and
applies routing and gain. After the board's analog settling interval,
prepare the FIFO, arm DMA and enable the digital channels. A write error
restores earlier changes in reverse order. Keep capture stopped and
verify the register state after `ATS2851_ADC_ANALOG_RESTORE_FAILED`.

### Cyclic ADC RAM probe

A Rust board adapter can use [`CaptureDma`](src/adc/capture.rs) to feed
the ring directly into `Module`. It owns space for one staged half and
retries a partially accepted suffix before copying the next half. Call it
after servicing module inputs and whenever DMA or PCM queue state advances.
It stops when the capture interval ends. After a DMA fault, poll to
`Stopped` and establish a fresh capture interval before rearming. The
board supplies the DMA bus buffer, ADC configuration, and cache-coherent
copy. Bumble exercises this adapter with modeled registers on the host and
in MIPS32r2 QEMU.

The runtime image reports a `Managed cyclic ADC` entry for
`ats2851_module_adc_start_managed` in [`ats2851_module.h`](include/ats2851_module.h).
Initialize the ring state with the cyclic ADC table. Configure and settle
the ADC at the rate reported by the module, then pass the converter mask.
The managed entry prepares the FIFO, arms DMA, verifies that DMA is
running and enables sampling. `poll` and `request_stop` use the same table
and register callbacks. The board holds the ADC gate and path clocks and
owns the FIFO, DMA channel and ring throughout capture and shutdown.

Keep the ring reserved on `STOP_PENDING` from start or `STOP_UNVERIFIED`
from poll. Continue polling until `STOPPED` and confirm device writes have
quiesced. Managed shutdown verifies that FIFO requests and ADC channels
are disabled. A failed start after arming, explicit stop, or DMA fault
requires a fresh capture interval before rearming. Use a new interval
from the module or report a measured gap with its `gap` callback.

Use the runtime's `Checked ADC poll` entry with a callback that returns
zero after synchronizing and copying the entire DMA half. With managed
start, set the legacy `io.copy_half` field to null when using checked
polling. A nonzero callback result reports `ATS2851_ADC_COPY_FAILED`,
discards the staging buffer and initiates shutdown. Poll to `STOPPED`
and obtain a fresh capture interval before arming again.

For a ring in primary data cache, link [`loader/cache.S`](loader/cache.S)
and use [`ats2851_loader.h`](include/ats2851_loader.h). In privileged
MIPS32r2 context, query `ats2851_loader_data_cache_line_bytes`. Align the
CPU base and each half's byte count to that size when it is positive.
Call `ats2851_loader_dma_rx_sync` on the entire ring before arming DMA,
then on the completed half inside the copy callback before reading it.
Copy into separate staging. Keep the ring CPU-read-only while DMA owns
it, including access through other aliases. A zero line size needs only
barriers. Resolve unknown geometry or invalid alignment before arming the
ring. The board verifies DMA visibility through the memory controller and
handles outer caches and alternate mappings.

Use `--ram-probe adc-stream`. `ats2851_probe_adc_stream_api` returns the
o32 table in [`ats2851_adc_stream_probe.h`](include/ats2851_adc_stream_probe.h).
The board configures the ADC, owns the DMA channel and supplies a live ring
with two equal halves. `frames` counts the total PCM frames across both
halves. Poll when either DMA event is pending. If the board uses an IRQ to
schedule the poll, leave this channel's acknowledgments to the probe.

The copy callback uses the board's DMA-safe reads and cache maintenance to
copy the indicated half into separate staging storage. It must finish before
DMA next reaches that half. Publish the staged copy only when `poll` returns
`READY_FIRST` or `READY_SECOND`. A missed event, a coalesced pair of events
or a boundary during the copy returns `OVERRUN` and initiates a stop. An
unexpected idle channel returns `CHANNEL_STOPPED` and initiates a stop.
The standalone image also reports a `Checked ADC poll` entry. Use it
with a callback that returns zero only after a full copy. On
`ATS2851_ADC_STREAM_COPY_FAILED`, discard the staging buffer and poll for
shutdown. After a fault or an explicit `request_stop`, keep polling until
`STOPPED` and keep the ring reserved until device writes have quiesced.

To measure the capture rate, use the `ADC DMA rate sample` entry on an
active ring. Serialize sampling with the poll and stop calls. Supply
ordered DMA and Timer1 register reads. On `ATS2851_ADC_STREAM_RATE_RETRY`,
service the DMA events and resample. Take two samples in the same capture
generation, less than half a wrap apart on both counters. Pass them to
`ADC DMA rate bounds` with Timer1's frequency in Hz, measured using the
[Timer1 rate check](#timer1-rate-check). Use an interval spanning many DMA
halves to average out FIFO and DMA bursts. The result bounds the average
rate of whole interleaved PCM frames delivered by DMA, in frames per second.

When starting the ring for Bluetooth, take the channel count and generation
from the runtime's `capture` call. Only submit a confirmed staging copy to
`pcm` after the DMA `poll` returns. Keep the generation from the callback
with every PCM block or retained suffix. Stop the ring and discard staging
when capture becomes inactive or the generation changes. After an overrun,
use `gap` if the board knows the missing frame count, then start with the new
generation. An ambiguous loss requires a new capture interval before delivery
resumes. The live ADC, interrupt and cache behavior remain board checks.

### SBC timing RAM probe

Build `--ram-probe sbc-bench` and call `ats2851_probe_sbc_bench` using
[`ats2851_sbc_probe.h`](include/ats2851_sbc_probe.h). Pass the negotiated
SBC format or the peer's offer, the intended media MTU, and one packet's
worth of interleaved PCM. Use complete SBC frames and request 1–64
packets. The probe keeps filter state across packets and reports the
selected codec information, output size, last-packet CRC-32, and first,
minimum, maximum and total elapsed CP0 Count ticks.

The probe reads Count and its reported CPU clocks per tick in privileged
MIPS32r2 mode. Timing covers SBC encoding and RTP packet construction.
It includes CPU stalls and any interrupts during those calls. DMA, HCI
and the checksum run outside the timed interval. Compare the maximum
ticks times the reported resolution against the measured CPU clock times
`pcm_frames_per_packet / sample_rate_hz`. QEMU checks the ABI and output.
Measure live timing and interrupt headroom on the BT8.
[MIPS32 Count register](https://cse.sc.edu/~jbakos/611/mips/MIPS32_Volume_III.pdf) · [MIPS32 RDHWR instruction](https://s3-eu-west-1.amazonaws.com/downloads-mips/documents/MD00086-2B-MIPS32BIS-AFP-05.04.pdf)

### Read-only NOR RAM probe

Use `--ram-probe nor`.

[`ats2851_nor_probe.h`](include/ats2851_nor_probe.h) defines
`ats2851_probe_nor_info`. The loader supplies a configured single-lane SPI
bus with exclusive access to the flash. The callback sends the command
bytes and receives the requested data under one chip-select assertion. It
returns zero after both phases complete. The probe issues Read JEDEC ID
(`0x9f`) and Read SFDP (`0x5a`).
[Winbond SPI NOR command reference](https://www.winbond.com/upload/technical-support/f0f72951-b845-42ea-9010-faaeab26872f.pdf)

On success, the record contains the three ID bytes packed into the low
24 bits, capacity in bytes, address support, page size when provided, and
each basic-table erase size and opcode. The ID remains available when a
successful identification is followed by missing or invalid SFDP. A
sector-map flag means the device publishes a map of where erase types
apply. Selecting journal banks requires the board's actual flash layout.
[SFDP table layout](https://pigweed.googlesource.com/third_party/github/zephyrproject-rtos/zephyr/%2B/refs/heads/main/drivers/flash/jesd216.h)

The same image reports a second entry labeled `NOR array read` for
`ats2851_probe_nor_read`. Pass the verified geometry and the same bus,
then call it with explicit offsets and up to 4 KiB of writable RAM at a
time. It sends one `0x03` Read Data command per call in the flash's already
configured three-byte address mode. The operation checks both capacity
and address width. If a transfer fails, recover the bus and retry the same
offset.

For a complete capture, use `NOR capture init` with one 1 to 4,096-byte
scratch buffer. Init checks the entire requested span. Use `Verified NOR
capture step` throughout the capture to compare each block against a
second read in chunks of up to 256 bytes. Different buffer fills expose
reads that report success without filling the destination. The step
returns `ATS2851_NOR_CAPTURE_MISMATCH` before offering a mismatched block.
The single-read `NOR capture step` is also available for a bus that
already verifies its transfers.

Each step offers a complete block with its flash offset. The step
advances `next` once the output callback accepts it. Busy and output
errors leave the block staged for delivery. An SPI failure or mismatch
leaves `next` at the offset to retry after bus recovery. Save `next`
after output acceptance to resume at that offset. Start a fresh capture
for the second read and compare the files with the NOR inspector. The
YM03 still needs a verified SPI transfer adapter and RAM loader.
[Capture inspection](../tools/ats2851-toolchain/README.md#inspect-nor-captures-and-parameter-records)

For serial capture, link [`loader/nor_hex.c`](loader/nor_hex.c) into the
board loader and initialize the encoder from
[`ats2851_loader_nor_hex.h`](include/ats2851_loader_nor_hex.h) with the
same offset and length as the probe. Pass
`ats2851_loader_nor_hex_sink` and the encoder context to each capture
step. The board's write callback reports how many bytes it appended to
the exclusive output stream. Retry busy and failed writes with the same
cursor, encoder and stream. The sink retains a partially sent record
and accepts the flash block only after sending all its records. Each
call makes at most one write attempt.

After the probe returns `OK`, call `ats2851_loader_nor_hex_finish` until
it returns positive, then let the UART drain. Record the output without
console prompts or local echo and decode it with `inspect-aota`. An
interrupted log can supply the first missing byte to `--resume-nor-hex`.
Initialize a fresh probe cursor and encoder for the remaining range and
record that output separately. The host can also validate a continuation
that starts earlier and rereads the overlap.
[Decode and compare captures](../tools/ats2851-toolchain/README.md#inspect-nor-captures-and-parameter-records)

For array reads through an already initialized stock flash driver, the
`Reference NOR array read` entry can serve as the capture bus callback.
Use an `ats2851_reference_nor` binding with the verified device pointer,
its public read slot and independently measured capacity. Keep the
instruction-mode bit in the function pointer. The callback uses two
aligned 256-byte work buffers. It reads each chunk with different initial
fills and accepts it only when both copies agree. Use the raw SPI callback
for JEDEC ID or SFDP.
[Reference wrapper evidence](../docs/STATUS.md#2026-11-30--ats2851-checks-reads-through-the-reference-flash-driver)

Build `nor-capture` when the loader already has verified flash geometry
and a working read callback. The address below is a QEMU placement.

```sh
cargo xtask bt-controller --ram-image --ram-probe nor-capture --ram-base 0x01000000 --ram-bytes 0x1000
```

The ELF entry is `ats2851_probe_nor_capture_init`. Use the verified step
with the raw SPI callback or the single-read step with the reference
adapter, which verifies each chunk itself. The caller supplies the bus,
scratch buffer, sink and initialized o32 stack. Use the full `nor` image
to acquire geometry from JEDEC ID and SFDP over a verified SPI bus.

Use `Reference NOR device` to find the initialized `xspi_nor` record
in a verified Zephyr registry. Supply readable extents for the registry,
mapped image, driver state and backend operation table. The report gives
the device pointer, the public read slot for the adapter and the backend
read slot for comparison. A duplicate name, out-of-range pointer or
changing binding returns an error.
[Reference registry addresses](../docs/STATUS.md#2026-11-30--ats2851-finds-the-reference-nor-device)

The `NOR mapping` entry resolves an execution address to its flash offset.
Build `--ram-probe nor-mapping` for a standalone image of this entry.
Give `ats2851_probe_nor_mapping` the CPU address and length of the image
and the allowed flash range from a verified partition table. The callback
reads the reference mapping registers at `0xc00a0090` through `0xc00a010c`.
The mapping must stay stable during the call. The report gives the winning
slot, its encoded base and size, and the physical span. For example, the
reference boot code stores `0x1f000001` for a 2 MiB window at CPU address
`0xbf000000`. Raw `--xip-image` output requires a mapping with
`interleaved` equal to zero. Compare the resulting physical range against
two independent NOR readbacks with `--check-xip-range` before choosing
an image location. [Inspector commands](../tools/ats2851-toolchain/README.md#inspect-nor-captures-and-parameter-records)

Use `--ram-probe nor-compare` to check a live linear window. Give its
entry the same mapping request for up to 4 KiB, measured NOR geometry,
and callbacks for the array, mapped bytes and registers. The array
callback must restore the window before returning. The probe checks the
mapping before and after each mapped read. On a mismatch it reports the
matched prefix length and both byte values, which locate the discrepancy
in the CPU window and flash array. Keep the separate NOR image live if
using its reference-driver callback.
[Comparison interface](include/ats2851_nor_probe.h)

Use the `NOR boot services` entry to capture the pointer chain used by the
AGPTEK reference. Supply verified readable ranges for its descriptor and
service directory. The entry reports the raw words at directory offsets
`0x54` and `0x58` along with the SPI control and status registers. It
checks the pointers and both service words a second time before
publishing the report. The captured words include the addresses and
instruction modes needed to compare the BT8 with the reference.
[NOR probe interface](include/ats2851_nor_probe.h)

### Bluetooth runtime RAM interface

[`ats2851_module.h`](include/ats2851_module.h) defines the loader ABI for
the UART and Classic Bluetooth runtime. Call `ats2851_module_api` with the
MIPS o32 calling convention and check the returned table's version. Provide
exclusive writable RAM of at least `state_bytes` with `state_align` alignment.
Call `init` with a fresh RTP seed and a stereo capture rate of 44100 or 48000 Hz.
Both rates share one packed boot template. The build extracts the
target-compiled initial state and packs its nonzero bytes. Initialization
restores the state directly in the caller's storage and configures AVDTP
and PCM there.
Keep the state at the same address and serialize calls. Pass monotonic
milliseconds from the same clock to `poll`, `uart`, `hci` and `restart`.
Call `poll` regularly even when input is idle.

Pass complete HCI events and ACL packets to `hci`. The HCI callback receives
whole commands and ACL packets. Pass the packet kind in its own argument and
begin the byte buffer with the corresponding HCI header. Each output callback
must copy or enqueue the entire borrowed buffer before returning `1`. Return
`0` for backpressure. An HCI callback returns a negative value for a fault
that requires controller reset. Call the runtime outside the callbacks.
`uart` returns the number of input bytes consumed. Keep any unconsumed suffix
for retry. Input and output buffers must stay outside the module state.

After polling pending input, `capture` returns `1` with the active format and
generation, or `0` when capture should stop. Tag each DMA block when starting
the transfer. `pcm` accepts signed interleaved 16-bit samples and returns the
number consumed across all channels. Retain any suffix with its original
generation and discard it if that generation expires. Use `gap` to report lost
frames per channel before supplying later samples. A positive gap expires the
old generation. Read `capture` again before arming DMA for the new one.

`ATS2851_RESET_REQUIRED` tells the loader to reset the controller and discard
its old HCI packets and PCM. Finish any UART frame already on the wire or
establish a new frame boundary before calling `restart` with a fresh seed.
The runtime keeps its in-memory bond table across `restart`. Wait for the new
Ready frame before sending further UART commands.

Build a fixed-address ELF and flat image from the workspace root with an
explicit image slot. These addresses are examples for QEMU.

```sh
cargo xtask bt-controller --ram-image --ram-base 0x01000000 --ram-bytes 0x20000
```

The command reports the runtime, HCI inbox, UART FIFO, cyclic ADC and
bond journal entry addresses and offsets. The flat image contains the
file bytes of each loadable segment at its linked offset and zeroes for
padding and zero-initialized storage. The ELF carries the segment and symbol
information and its entry points to the main runtime API.

Reserve separate space for the live runtime state, stack and board I/O
buffers. A YM03 loader still needs a verified memory map and controller
entry points, plus access to the UART and ADC.

The `Runtime RAM layout` entry accepts a board-owned RAM arena and
the linked image's SRAM range. It reports aligned regions for the module,
HCI inbox, UART, optional ADC and DMA ring, and an o32 stack. It checks
overlap through the MIPS cached and uncached aliases. Supply the actual
flat-image size, including its zero-initialized storage. Choose stack
space for the loader's call path and DMA alignment for the board's
cache policy. The board still reserves the controller and interrupt
memory and translates the ring's CPU address to its DMA bus address.
Use `ats2851_reference_runtime_layout_timed` to reserve Timer0 alarm and
Timer1 clock state in the same arena. Pass the board's existing
reservations, then initialize the two reported regions through their
timer APIs. The timed layout entry is also available in the standalone
layout probe before loading the full runtime.
[SRAM budget and loader checks](../docs/STATUS.md#2026-11-29--ats2851-runtime-ram-layout)

### Runtime with mapped flash

The split build links code and constants at the mapped flash address,
with a separate writable SRAM address. This example uses QEMU addresses.

```sh
cargo xtask bt-controller --xip-image --flash-base 0x01400000 --flash-bytes 0x20000 \
    --ram-base 0x01800000 --ram-bytes 0x200
```

Place `ats2851-probe.flash.bin` at the reported flash mapping. The blob
includes the initial values for writable data. With both regions mapped,
call the reported `XIP startup` entry using the o32 ABI. It initializes
the linked SRAM segment and returns the same table as `ats2851_module_api`.
Call it once before using the table or enabling callbacks into the image.

A loader that initializes SRAM itself can copy the reported bytes, zero
the reported tail, and use the normal ELF entry. The ELF records the copy
source as the writable segment's physical address, its SRAM destination
as the virtual address, and the copy and resident sizes as the segment's
file and memory sizes. Use the writable segment as the image range for
`Runtime RAM layout`. The XIP layout planner also reserves the flash blob,
including the SRAM initialization bytes. It checks the used arena,
writable image, and any RAM companion against that span through the MIPS
cached and uncached aliases.
Allocate the arena, DMA buffers and stack separately. The YM03 needs a
verified flash mapping, partition and loader before a hardware run.
[Split-image startup check](../tools/ats2851-toolchain/README.md#verify-mapped-flash-startup)

Run `cargo xtask bt-controller --check-runtime` to verify the RAM and both
XIP builds with synthetic HCI, UART, and DMA events in QEMU. The same
command verifies the standalone NOR capture image against a modeled NOR.
[Test coverage and dependencies](../tools/ats2851-toolchain/README.md#verify-the-flat-runtime-images)

### UART FIFO runtime RAM interface

`ats2851_module_uart_api` returns the optional FIFO table in
[`ats2851_module.h`](include/ats2851_module.h). Initialize a separate
state with the reported size and alignment and select UART 0 or 1.
The board clocks and configures the UART and supplies synchronous
register access, a busy callback, and an HCI send callback. A board
without usable busy signaling can supply a callback that returns zero.
The HCI callback returns a positive value after accepting the whole
packet, zero for backpressure, or a negative value for a controller fault.

Call the FIFO table's `poll` after draining inbound HCI. It services the
runtime as well as UART RX and TX. Each call reads at most 64 RX bytes,
retains any suffix the runtime cannot yet accept, and samples host-busy
before each FIFO write. The reported TX count is bytes accepted by the
FIFO. Hardware errors are acknowledged and reported in `wire_errors`.
A latched error pauses the UART path while HCI service continues.
Once Ready has been sent, the Classic profile can service peer signaling
while UART output is blocked if the existing staging buffer has room for
another profile pass. New reports follow the deferred replies in wire order.

For a controller-only restart, call `prepare_restart(state, 0)` before
the main table's `restart`. The FIFO adapter finishes an old frame
that already started and drains stale RX before completing Ready.
The combined tick requests a follow-up after Ready so an immediate player
response can be serviced.
Use `prepare_restart(state, 1)` after restoring a fresh wire boundary,
such as after a UART error. That clears the staged frames and the
latched wire error. Verify the module-side UART assignment and the
number of bytes that can still arrive after a busy transition on the
installed prototype. [Stock GPIO31 capture](../docs/STATUS.md#2026-11-29--ym03-bluetooth-gpio31-and-uart-flow-control)

### Controller callback RAM interface

`ats2851_module_hci_rx_api` returns a versioned table from
[`ats2851_module.h`](include/ats2851_module.h). Initialize separate state
using its reported size and alignment before installing the board's
controller callback. The table queues four complete HCI packets, with
up to 680 bytes per packet. The reference receive function calls the
registered callback with packet pointer, byte count and packet kind, in
that order. The board supplies the callback that passes them to `enqueue`.
Use kinds `ATS2851_HCI_EVENT` and `ATS2851_HCI_ACL` with header bytes at the
start of the packet.

`enqueue` takes a copy before returning. It can run while the foreground
is polling the module or submitting an outbound HCI packet. Use one
callback producer and one foreground consumer. In the foreground,
service `drain_one` to move received packets through the module before
advancing UART and PCM. It returns one for a delivered packet and zero
when the inbox is empty or its next ACL packet is waiting for profile
queue space. A Number Of Completed Packets event can pass deferred ACL
to restore transmit credits. When a successful Disconnection Complete
for the active link is queued, the inbox can drain earlier HCI events
and the disconnection before deferred ACL. The host can then discard
the closed link's ACL packets. The inbox keeps controller event order.
Poll the module to free room. Use
`ats2851_module_hci_rx_runnable` for an idle check and
`ats2851_module_hci_rx_pending` to check for any queued packet or fault. Keep
inbound packets on the inbox path for the session.
[Bluetooth Core, HCI §7.7.5](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/host-controller-interface/host-controller-interface-functional-specification.html)

Malformed input, overflow or overlapping calls on the same side latch
a transport fault. When the foreground observes that fault, the module
retires capture and requests a controller reset. The same reset applies
if the module rejects an event or ACL packet after it leaves the inbox.
The first such call reports `REJECTED` unless the controller already
requires reset. Quiesce controller callbacks, discard old transport
data, reset the inbox and restart the module with a new RTP seed. The
actual YM03 callback registration and controller startup and reset paths
still need a board binding.

### Cyclic ADC runtime RAM interface

`ats2851_module_adc_api` returns a separate versioned table from
[`ats2851_module.h`](include/ats2851_module.h). Allocate and initialize its
own state with the advertised byte size and alignment. Use it with the same
initialized module state for the capture lifecycle. The ADC state stages
up to 512 interleaved samples in one half. Size the complete DMA ring in
frames across both halves. The board supplies the separate ring, selects
the DMA channel and configures the ADC from the current capture format.
If reinitializing the module, stop the ring and finish polling it first,
then initialize both states before starting capture again.

Supply synchronous register access and a cache-coherent copy callback.
The callback receives half 0 or 1 and fills the entire staging slice
before returning. Use the same ring and channel for all callbacks until
stopped. Serialize access with the module and DMA interrupt handling.
When interrupt delivery schedules a poll, leave that channel's event
acknowledgment to the interface.

Poll the module first, then service the ADC table when DMA or PCM queue
state advances. The ADC table submits verified audio directly to the
module and retains a partially accepted suffix. The counts are samples
across all channels for that call and are zero for idle and fault statuses.
The ADC table stops automatically if the capture interval ends. After a
fault or `request_stop`, poll until `ATS2851_ADC_STOPPED` and keep the ring
reserved until writes have quiesced. The stop masks the selected channel's
DMA interrupts while it drains. Once the channel is idle, the table
acknowledges its pending events and restores its previous interrupt enable
bits. After a fault, use a confirmed gap or a new stream to establish a
fresh capture interval before rearming.

### Bond journal RAM interface

`ats2851_module_bonds_api` returns a separate versioned table defined in
[`ats2851_module.h`](include/ats2851_module.h). Use the same runtime state
for this table and `ats2851_module_api`. After `init` and before polling,
call `restore` with a read callback. It returns `1` after loading the
newest valid record or `0` if neither bank contains a valid record.
The loader startup helper performs this step when given `bond_flash`.
`ATS2851_LOADER_START_BONDS` reports a restore error. Resolve the storage
error before retrying startup with the same journal.

The board owns two independently erasable flash banks. In each, reserve
separately programmable storage for the body and marker, using the table's
reported sizes. `read` fills both buffers. `program` receives `BODY` or
`MARKER` so the adapter can select the corresponding storage. A successful
callback returns zero after the read completes or the write or erase is
durable. Callbacks use their buffers only during the call. Run journal
operations where the board can wait for flash, and serialize them with
runtime polling and input.

The [loader NOR adapter](include/ats2851_loader_bond_nor.h) builds these
callbacks from the verified geometry and board read, erase and page
program operations. Pass the allowed physical range, protected ranges
and the two erase unit offsets to `ats2851_loader_bond_nor_init`. Verify
that the selected erase type applies at both offsets in the device's
sector map. The adapter validates both units, splits body writes at page
boundaries and places the marker on its own page. Pass the returned
`flash` table to loader startup or journal save. The board can supply only
read for startup and provide the full table for saves. For XIP, the board
must keep code and interrupt handling safe until array reads resume
after a program or erase.

The [loader SPI NOR backend](include/ats2851_loader_spi_nor.h) implements
these operations for the verified three-byte, single-lane command set.
Supply chip-select transfers, a status poll budget, and any delay between
polls. Pass its `io` table to the NOR adapter. The backend checks the
write-enable latch and checks for completion even when the write transfer
reports an error. An array read waits for the chip to be ready first.
The journal verifies the bytes after program and erase.
[Winbond W25Q80BV command reference](https://www.winbond.com/upload/technical-support/f0f72951-b845-42ea-9010-faaeab26872f.pdf)

For writes to the same device that holds XIP code, execute the write
caller, transfer hooks and permitted interrupt handlers from RAM or
independent memory. After a BUSY timeout or an unresolved transfer error,
reestablish array readiness before resuming mapped execution. The BT8
SPI controller binding and RAM write path still need verification.

Build the RAM journal companion from the same firmware sources and
toolchain as the XIP image. This example uses the QEMU address.

```sh
cargo xtask bt-controller --ram-image --ram-probe bond-journal \
    --ram-base 0x01a00000 --ram-bytes 0x2000
```

Set `bond_image` in the startup configuration to the companion's
board-verified executable RAM base and full flat-image size. After loading
the main image, call `ats2851_loader_runtime_plan` before copying the
companion. The planner checks the used arena, main image, companion and
board reservations, including MIPS aliases. Put the companion in
`bond_image` and other live regions in `reserved`.

Use `ats2851_loader_runtime_load_bond_image` with the staged companion and
its reported entry offset. It checks the plan, copies the flat image,
synchronizes code through the execution address, then calls the entry and
verifies the table. Pass `ats2851_loader_sync_code` for primary cache
synchronization or the board's equivalent.

Supply the returned table as `bond_api` for startup and use it for
scheduled saves. Startup checks that the entire table and
both operation addresses are inside the companion extent. The runtime
keeps the selected table for saves. The companion shares the runtime's Rust
state layout, so build and deploy the two images together. The v2 bond
table carries a build ID derived from the common pre-link object. Startup
and scheduled saves reject a different build before accessing the journal.
Previously built companions need to be rebuilt for this ABI. In QEMU, the
companion restores and saves the XIP runtime's bonds while the SPI model
revokes access to the main flash mapping.

When deploying the RAM companion, build the XIP image with
`--external-bonds` to leave the journal code out of mapped flash. The
following command uses the QEMU memory map.

```sh
cargo xtask bt-controller --xip-image --external-bonds \
    --flash-base 0x01400000 --flash-bytes 0x20000 \
    --ram-base 0x01800000 --ram-bytes 0x200
```

The image's bond table still reports the journal record sizes. Its `save`
and `restore` entries return `ATS2851_BOND_EXTERNAL_REQUIRED`. Supply the
RAM companion's extent and table whenever enabling persistence on this build.
The standard XIP build includes its own journal code.

Use `ats2851_loader_bond_save_step` from RAM to keep access to the flash
mapping serialized across a save and its recovery. Supply board hooks
to quiesce mapping users, check array readiness, and restore access.
The SPI backend exposes `ats2851_loader_spi_nor_wait_ready` for the
readiness hook. It waits for an idle array and, with a write callback,
clears and verifies any write-enable latch left by a failed transfer.
After a status-transfer fault immediately following write enable, the
SPI backend attempts that cleanup before returning the error.
The SPI array reader also compares a second pass in 256-byte chunks
before returning data to the journal. Include those transfers in the
board's flash service budget.
Keep the save record and its original module, journal, flash and guard
bindings live through `PENDING`. Retry with the same pointers after
resolving a guard error. `DONE` means access has been restored and
`journal_status` contains the result of the save. Start a fresh record to
retry a failed journal commit.

For saves during normal runtime, use `ats2851_loader_runtime_save_bonds`
with the latest successful foreground observation and the board's flash
service budget. It skips a clean table and defers for live capture,
pending controller work, or a protocol deadline within that budget. The
board's acquire hook checks its other wake sources before granting access.
Resume foreground service on `DEFERRED` or `CLEAN`. Once the guard is
held, finish the save from RAM with the same record.

Set `flush_bonds_on_shutdown = 1` in loader startup when the board provides
the journal and services scheduled saves. After the final HCI Reset,
the module holds the successful UART shutdown reply while a save is
pending. Attempt pending saves on eligible foreground turns while
the reply is held. Run a foreground turn as soon as the save guard releases
to send the reply. If bonds are still dirty when the existing 900 ms deadline
expires, completing the UART shutdown leaves the last committed record
available for the next boot.

Use `ats2851_module_bonds_pending` to check whether pairing, a retained
name or order change, or Forget left work to save. The check reads the
live module state. Schedule `save` with all three callbacks at a time the
board can wait for flash. Carry a pending save through a controller reset
and flush it before orderly power-down. A failed save keeps the flag set
for the retry. Forget cancels a queued or pending connection for the
selected peer so that attempt cannot recreate the bond. `save` returns
`1` after a verified commit or `0` when the current table is already
committed. Negative results distinguish callback
failure, verification failure, conflicting generations and restore during
an active link. Retrying `save` rescans flash, including when a callback
reported an error after the commit marker reached storage. The board
schedules saves and allocates the flash addresses.
