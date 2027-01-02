# ATS2851 Bluetooth controller firmware plan

Build an in-repository Rust firmware for the ATS2851 on the YM03's BT8
daughterboard. The first usable release restores the player's Bluetooth audio
and controls over its existing UART and analogue audio feed. Subsequent
personalities can use the same hardware for a presenter, wireless MIDI,
diagnostics, and a module-backed authenticator. Whether the authenticator can
provide hardware-backed isolation depends on what the module can prove about
boot, storage and user confirmation.

The project can build the protocol, profiles and tests while module access is
being established. The earliest hardware work is readback and recovery on
the spare. The largest technical dependency is access to the radio and
baseband. A host stack can validate profiles on a replaceable HCI controller
while that work proceeds. The replacement milestone requires those profiles
to run through the ATS2851 with the project's own firmware.

## 1. Hardware and reference behavior

| Evidence | Consequence for development |
|---|---|
| The spare's module is marked BT8 and ATS2851. The connected YM03 reported ATS2851, firmware code `0x00010101`, UART protocol bytes `01 00`, and Bluetooth LMP subversion `0x0201`. | Capture behavior on this firmware as the compatibility baseline. |
| The wired link is ATJ2157 UART1 at 115200 8N1, with GPIO38 TX, GPIO39 RX, GPIO20 enable and GPIO31 held low by the player. The factory BT8 also sent complete Ready and identity replies with GPIO31 driven high in a bench test. Stock frames use `AA` sync, a length, command or event, and a checksum. | Keep the legacy wire format and power sequencing for the first firmware. Verify the BT8 signal path before using GPIO31 for flow control. The ATJ2157 continues to run the UI, music library, USB and playback. |
| The module takes analogue audio after the host's volume stage. The stock unit streams to an A2DP sink, forwards headset controls and reconnects to the last device. SDP also advertises HID, sink and hands-free records. | Build the source audio path and AVRCP behavior first. Each additional advertised role needs a working data path and an interoperability test. |
| The AGPTEK `ats2851_dvb` update decoded into boot, Zephyr, parameter and asset partitions. Its build code is `0x00070700`. Its executable uses little-endian MIPS32r2 with MIPS16e and its partition table describes a 2 MiB NOR. | Use the reference to identify instruction modes and locate candidates for startup, registers and storage. Bind live addresses and flash ranges to the actual YM03 revision. |
| The AGPTEK Bluetooth host registers `H:ACTS`. It sends HCI packets to the linked controller code by function call and receives them through a callback. | Use the existing packet-oriented Rust interface as the porting boundary. Establish the YM03 build's entry points and the dependencies of its controller init and scheduler. [Reference call chain](../STATUS.md#2026-11-29--ats2851-uart-registers-and-internal-hci) |
| A controlled flash-read attempt returned zero bytes over the wired UART. The reference's flash shell uses a separate UART at 3 Mbaud. The four round pads on the spare lack confirmed assignments and voltage measurements. | Identify the pads with receive-only capture and electrical measurements before attempting a direct console read. A module dump and independent recovery are still open. |

[Firmware investigation](../STATUS.md#2026-11-29--bt-firmware-investigation-d-6) ·
[Readback attempt](../STATUS.md#2026-11-29--ym03-bluetooth-nor-readback-attempt-d-6) ·
[Hardware evidence](01-hardware.md#audio-radio-sensor-bluetooth)

Actions lists a 234 MHz CPU, 203 KB RAM, 16 Mbit SPI NOR, two UARTs, USB
full-speed and audio interfaces. Treat those as chip capabilities. Measure
available SRAM, NOR geometry, clocks and populated signal paths on the YM03
before budgeting the target. The player's USB connector has so far exposed
the ATJ2157 interface. [Actions ATS2851 specifications](https://www.actionstech.com/index.php?id=3575&siteId=4)

## 2. Repository and firmware architecture

Put the proposed device workspace at `fw-bt/`, alongside `fw/`. Give it a
separate lockfile and Rust toolchain pin so the main Cortex-M4 workspace keeps
its stable toolchain. Start with `nightly-2026-11-05` and the verified
`mipsel-unknown-none` MIPS32r2, o32 soft-float code generation. Build
`core` from source, record the ELF ABI and inspect link maps, reset entry,
exception vectors and any compiler helper symbols. Compare rebuilt images
from clean build directories. Use MIPS32 instructions for new code initially.
Document any CPU-specific
instructions in Rust startup code and verify them in disassembly. The
existing QEMU check proves code generation and calling convention. The
loader, IRQ model and real peripherals need separate hardware checks.
[Rust platform support](https://doc.rust-lang.org/rustc/platform-support.html) ·
[ATS2851 toolchain checks](../../tools/ats2851-toolchain/README.md)

| Layer | Proposed implementation and ownership |
|---|---|
| Startup and HAL | Rust reset and exception handling, clock and power states, timer, watchdog, interrupts, UART, NOR, ADC and RF interfaces. Keep volatile register access in the HAL with a source or measurement for each used field. Keep the BT8 board wiring and analogue gain policy in its board support crate. |
| Real-time controller | Use bounded, statically allocated work for radio and audio deadlines. Keep slot scheduling and DMA completions independent of UART, flash and UI traffic. Start with a small interrupt-driven runtime and measure before adopting an executor. |
| Bluetooth transport | Put an internal HCI boundary between link-layer work and the host stack. Use a physical host-controlled HCI radio for early profile tests and an in-process Rust controller on the ATS2851. |
| Host stack and profiles | Keep protocol state machines in host-testable `no_std` Rust crates. Implement the Classic subset needed for A2DP and AVRCP from the specifications. Evaluate Trouble for the optional BLE host after verifying its controller traits, target build, timers and memory use. Its host interface still needs an LE controller. |
| Orpheus link | Reuse the frame codec and typed protocol where possible. The module needs a responder and service state machine. Existing `orpheus-bt` driver and transmitter code exercise the ATJ2157 side. Add opt-in extensions through a negotiated protocol capability. Legacy traffic and new RPCs get bounded lengths, independent queues where required, and defined reset, timeout and retry behavior. |
| Host tools | Extend `xtask` for reproducible builds, inspection, trace replay and hardware results. Keep bench tools and local evidence under the existing repository conventions. Keep unique factory images, addresses, calibration and bond data local. |

Use Rust for the shipped module application, stack, drivers and any
replaceable controller code. Account for immutable silicon services and
ROM calls in a short dependency inventory with entry points, purpose and
license. Treat a required vendor application, stack blob, patch RAM image
or undocumented ROM Bluetooth controller as a dependency to resolve before
claiming a full Rust Bluetooth stack. A Rust profile running on a vendor
controller is a useful intermediate result with its dependency named.
Follow D-1 for code and asset provenance. Use recorded behavior and public
specifications for the implementation. [Bluetooth Core architecture](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v6.3/out/en/architecture%2C-change-history%2C-and-conventions/architecture.html) ·
[Trouble BLE host](https://github.com/embassy-rs/trouble) ·
[Orpheus license decision](../PLAN.md#5-decisions-that-are-the-users)

### Stock protocol and audio

Replay power-up, ready and identity, inquiry and cancel, remote name, connect,
pair, disconnect and reconnect, paired list and removal, playback state,
volume, metadata and shutdown. Preserve observed ordering, address byte
order, ACK deadlines and event payloads. Treat a checksum ACK and completion
as separate events where the stock trace does. Capture versions and any
stock commands whose effects remain unclear. Give the Rust image its own
build identity while honoring the model inquiry expected by existing hosts.
Keep factory update and restart handling under D-6. A compatible updater can
follow once the new firmware has a verified update and recovery design.
[Existing connectivity design](06-connectivity.md#4-bluetooth)

For audio, characterize the analogue tap, then implement ADC, DMA, bounded
PCM buffering, gain and mute, SBC encode and AVDTP/RTP packetization.
Negotiate sample rate, channel mode and bitpool with the sink. Evaluate the
`no_std` `nanoaudio-sbc` encoder with independent decode and conformance
vectors, and measure its cycles and stack on MIPS. Exercise 44.1 and 48 kHz
with a known stereo signal and verify clipping, channel order, timing,
disconnect mute and the headphone path. Even at the stock protocol's
1.5 Mbaud setting, 8N1 carries at most 150 kB/s per direction before framing.
16-bit stereo at 44.1 kHz requires 176.4 kB/s. Keep analogue input for parity
and evaluate digital audio transport only with a measured physical path
and throughput margin. [A2DP specification](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html) ·
[AVRCP specification](https://www.bluetooth.com/specifications/specs/a-v-remote-control-profile1-6-3/) ·
[SBC crate documentation](https://docs.rs/nanoaudio-sbc/latest/nanoaudio_sbc/)

## 3. Work packages and acceptance

Run the host work alongside bench investigation. These packages describe
controller development and leave the existing M8 transmitter and M9
authenticator work on their current paths.

| Work package | Depends on | Deliverable and pass evidence |
|---|---|---|
| Factory baseline | Existing module | Save sanitized wire traces for startup, scan, pair, play, control, reconnect, forget and shutdown. Capture A2DP and current draw on the same player, sink and signal used for later comparisons. Replay traces against the existing ATJ2157 driver and the proposed responder. |
| Readback and recovery | Access to the spare's pads or a documented module debug or recovery transport | Verify signal voltage and identities, read the entire installed NOR twice, compare hashes and check length and structure against device geometry. Identify per-unit data and archive the original locally. Demonstrate an independent loader and safe power-cycle recovery. Keep the dump investigation open if the available shell or boot path cannot prove complete readback. |
| Rust startup and peripherals | A verified RAM-load or equivalent entry path, plus the reproducible host build | Run a RAM-only Rust image on the spare that reports its build, resets cleanly and exercises exceptions, timer, watchdog and UART. Validate SRAM ranges and clock rates before enabling DMA or analogue peripherals. Bring up NOR reads and ADC with address, sample and interrupt traces. |
| Classic profile implementation | Stock traces and a controllable reference HCI radio or virtual peer | Run the Rust responder and Classic host logic under trace replay, Google Bumble and an independent BlueZ peer. Exercise GAP discovery and pairing, L2CAP, SDP, AVDTP, A2DP and AVCTP/AVRCP. Prove the SBC stream and headset remote, metadata and volume paths. Test credit flow, malformed lengths, timeouts and disconnect while audio is active. [Bumble](https://github.com/google/bumble) |
| ATS2851 radio and baseband | Rust peripheral bring-up and enough public or permissioned register, RF and ROM evidence | Prove clock and calibration control, RX/TX timing and packet handling on a controlled RF bench. Characterize interrupts, DMA, hopping, connection scheduling, retransmission, pairing and encryption at the controller boundary. Demonstrate BR/EDR discovery and a stable encrypted ACL link with a standard peer and measure slot deadline misses under concurrent audio load. Resolve mandatory hardware or firmware dependencies before proceeding to full parity. |
| Integrated stock parity | Classic profiles and the on-chip radio path | Boot the spare into the Rust controller with an authorized test image and pair with BlueZ, a headset and a speaker. Verify stock trace replay, extended playback without dropouts, controls in both directions, retained bonds, reset and reconnect, shutdown and current draw. Compare duration, latency, faults and power with the saved stock baseline. Publish measured flash, stack, DMA, IRQ, queue and SRAM headroom for the supported profiles. |
| Additional radio profiles | Stable Classic transport for Classic HID. Measured LE controller access for BLE. | Prove a Classic HID session with an independent host. Bring up LE advertising, connection timing, and encrypted data, then exercise GAP, SMP, ATT and GATT on at least two independent peers. Verify profile switching and reconnect before trying simultaneous links. |
| Authenticator prototype | Stable UART and NOR access for synthetic OTP entries. The isolation evidence in §4 gates real secrets. | Replay enrollment, use, lock and interrupted writes. Compare HOTP and TOTP against the RFC vectors. Evaluate CTAP separately with synthetic credentials and USB host interoperability tests. |
| Updates and release | Independent recovery, explicit D-6 approval for module writes, and stock parity | Confirm target and partition ranges, preserve factory calibration, verify image authenticity before install, and exercise interruption at each power-loss boundary. Validate boot selection, rollback and authorized restoration on the spare. Derive any dual-slot scheme from the actual ROM selection rules and available NOR. Assess the resulting product's Bluetooth qualification and regional RF obligations before distribution. [Bluetooth qualification process](https://www.bluetooth.com/bluetooth-qualification-process-quick-start-guide/) · [NIST firmware resiliency guidance](https://csrc.nist.gov/pubs/sp/800/193/final) |

The stock baseline, host responder, codec and virtual peer tests can run
without the pads. Native HCI command handling, L2CAP channel setup and SDP
can also be developed and tested against virtual or independent HCI peers.
A RAM hello on the spare is the first proof that Rust can control the
target. A full module replacement remains a research outcome
until controller-level access passes. If the radio depends on unavailable
documentation or a closed runtime, record the precise boundary and evaluate
a documented replacement module as a separate hardware option.

## 4. Authenticator and vault isolation

Prototype a module-backed OTP vault with synthetic entries once UART and
NOR are available. Reuse the algorithm and storage traits in
`orpheus-otp` and keep the ATJ2157 as the UI and USB HID endpoint. Define
operations for enrollment, listing labels, unlock, code generation,
management and lock. Restrict responses to the requested code or operation
result. Keep enrolled seeds inside the module after enrollment and keep
them out of diagnostics. Treat provisioning and any explicit recovery
format as separate trust decisions. Leave existing credential migration
until the intended protection level is demonstrated. [Current Orpheus vault design](06-connectivity.md#5-authenticator) ·
[RFC 4226](https://www.rfc-editor.org/info/rfc4226/) ·
[RFC 6238](https://www.rfc-editor.org/info/rfc6238/)

The legacy UART checksum provides corruption detection. Protect sensitive
operations with an authenticated protocol between trusted endpoints and
bind each approval to the operation, target and session. A relay running
on the ATJ2157 remains subject to the trust limits below.

| Boundary | Exposure and evidence required |
|---|---|
| ATJ2157 and provisioning host | The existing display, buttons, USB and UART relay are controlled by the ATJ2157. It can observe displayed or typed codes, see seeds sent through it during enrollment, and spoof its own prompts and button messages. Test the RPC with arbitrary host messages. Trusted presence or confirmation needs a separate input or other independently authenticated path bound to the specific operation. |
| Wireless peers and radio stack | Keep the vault out of Bluetooth profile handlers. Prove that wireless input cannot invoke vault operations or reach its key material. If ATS2851 privilege or memory protection cannot isolate the radio stack and DMA from the vault, keep the radio off in the authenticator personality and evaluate the remaining shared execution and storage paths. |
| Boot, recovery and storage | Verify how ROM authenticates code and whether debug or recovery can read protected data or run unsigned code. Find a hardware-held secret and an independently validated entropy source. A public chip ID, invertible update encoding or readable NOR cannot provide a sealing key. Exercise signed recovery and enforced firmware/version policy together. |
| Counter, clock and lifecycle | Persist HOTP counter advancement before returning a code, and test torn writes, duplicate requests and power loss. Treat host-provided UTC as untrusted when claiming isolation. Use a trusted time source or authenticated synchronization with freshness and clock-loss handling. Enforce retries across reset, bound secret lifetime and clear transient buffers on lock, reset and mode changes. |
| Physical possession | Test what an owner with bench access can read through the module's UART, USB, ROM loader and NOR interfaces. Establish the effect of reset, recovery and rollback on retry state and stored keys. Physical resistance claims need independent assessment of probing, fault injection and side channels. |

If these gates pass, define the supported enclave threat model before
accepting real secrets. Otherwise the module-backed vault remains an
experimental software vault with passphrase-based at-rest protection and a
trusted player UI. Keep the existing user-facing authenticator wording
accurate. A separate secure element with authenticated boot and trusted
presence wiring is the fallback when the board cannot provide those
properties. [FIDO authenticator security levels](https://fidoalliance.org/security-certification-authenticator-security-levels/)

An optional CTAP2 personality can handle passkey or security-key operations
on the module, with the ATJ2157 relaying CTAP messages over USB HID. Use
synthetic relying parties first. Budget USB endpoint pairs and implement
credential creation and assertions, transport cancellation, user presence,
user verification and reset against a pinned CTAP revision. Treat PIN entry
and user-presence trust as separate from the transport. Test CTAP framing and
WebAuthn flows on representative hosts before considering BLE CTAP and its
platform support. Keep private keys inside the authenticator's proven trust
boundary. [FIDO CTAP 2.3](https://fidoalliance.org/specs/fido-v2.3-ps-20260226/fido-client-to-authenticator-protocol-v2.3-ps-20260226.html)

## 5. Additional personalities and uses

Give each personality an explicit entry in Orpheus, a documented capability
set and a clean exit. Test bond separation when changing roles, verify final
key release on disconnect and sleep, and measure the cost of a second active
profile before enabling concurrency. Default to the stock transmitter
personality. Start optional work with Classic HID and read-only diagnostics.
Both serve existing Orpheus work. Add the phone companion and MIDI after
LE/GATT passes. The vault prototype has its own hardware and security gates.

| Use | Value on the YM03 | Implementation and dependency |
|---|---|---|
| Bluetooth presenter and accessibility switch | Existing keys can send presentation and media shortcuts or switch input to a paired host. | Classic HID after the Classic controller works, then HID over GATT if LE is proven. Reuse `orpheus-hid`. Add relative mouse reports and tilt only after D-10's transport condition and a latency trial. [HID over GATT Profile](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/hogp_v1-2_1777405843/HOGP_v1.2/out/en/index-en.html) |
| Wireless MIDI and sequencer control | Play the on-device synth from a keyboard or send the player's step sequencer and clock to a workstation. | BLE MIDI after LE/GATT bring-up. Measure clock jitter, reconnect and note-off handling before supporting live performance. [BLE MIDI specification](https://midi.org/midi-over-bluetooth-low-energy-ble-midi) |
| Battery-powered diagnostics | Capture battery, reconnect, audio underrun and timing data during unplugged tests. This also supports the existing M13 measurement work. | Start with bounded, read-only notifications to an explicitly paired host. Keep logs free of credentials. Measure the power cost against the unplugged baseline. |
| Phone companion and media control | Browse status, control playback or send a small playlist to the player while the audio path remains independent. | Use a small authenticated GATT service after the diagnostics channel. Require explicit enablement for writes and validate requests on the ATJ2157. Measure before expanding to bulk files. |
| Motion and sensor logging | Use the player's accelerometer as a wireless input or test instrument, with timestamps from the player. | Rate-limit samples through the UART and GATT queues. Measure jitter and battery cost. Keep motion data private until the user enables a paired session. |
| Audio receiver, hands-free and LE Audio | A receiver or headset role could reuse the source player's UI and audio tools if the board can carry audio in the required direction. | Prove a return path from ATS2851 to the player, and a mic path for hands-free. Treat these as optional hardware work. LE Audio additionally needs a proven isochronous controller path and a Rust LC3 implementation that fits measured limits. [LE Audio overview](https://www.bluetooth.com/learn-about-bluetooth/feature-enhancements/le-audio/) |
| Controller for development tools | Let a workstation test endpoint interoperability and capture HCI traces while the module runs a dedicated test personality. | Expose a bounded HCI transport over a proven path. USB requires confirmation that the module's USB pins are accessible. The stock analogue audio path and standard user profiles stay in the regular personality. |

## 6. Verification and next decision

Use host unit tests, recorded UART replay, fuzzing and virtual peers for
protocol behavior. Use CPU emulation for ABI and startup logic and the
spare for timing, faults, recovery, analogue audio, RF and battery
measurements. Test current limits and worst-case queue depth while streaming,
scanning, reconnecting and switching personalities. Keep a per-build report
with protocol compatibility, HIL evidence, binary size and measured
resource headroom. Optional security features require their own power-cut,
malicious-input and recovery tests before deployment.

Start by establishing the spare's readback path under D-6 and building
host-side stock trace fixtures in parallel. Decide the first hardware
implementation after seeing the verified dump and RAM-entry evidence.
Approve any module flash write separately through D-6. Classify release
scope after the radio gate and enable additional personalities
individually as their tests pass.
