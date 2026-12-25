# ATS2851 firmware inspection and Rust toolchain

The AGPTEK `ats2851_dvb` reference firmware uses little-endian MIPS32
Release 2 and MIPS16e. The YM03 uses the same SoC. The YM03's installed
build, startup environment and board configuration remain to be verified.
See the [firmware investigation](../../docs/STATUS.md#2026-11-29--bt-firmware-investigation-d-6)
for the evidence, sources and reference partition map.

## Inspect and decode the reference firmware

The inspector validates the AOTA header, data and directory entries.
An optional output directory preserves the stored package payloads.
The decode mode accepts the AGPTEK 2022-12-21 reference package and
checks every decoded partition against the verified reference checksums.
Both modes require a new directory when writing files.

```sh
cd tools/ats2851-toolchain
image=../../local/ats2851/agptek-20221221/btupg.hex
output=$(mktemp -d)
cargo run --locked --offline --bin inspect-aota -- "$image"
cargo run --locked --offline --bin inspect-aota -- --decode-reference "$image" "$output/decoded"
```

The reference decoder uses the Actions DVB block transform. It recovers
the starting state from the known zero-padding block at boot partition
offset `0xc80`, then resets that state at each 32-byte boundary. Each
decoded byte feeds the next state. The inspector runs on the host with
no vendor runtime or device connection.

## Inspect NOR captures and parameter records

Run from `tools/ats2851-toolchain`. Use the byte capacity from the NOR
geometry check and two independently captured files. The reference uses
`0x200000` bytes. Use the measured value for a YM03 capture.

### Capture from the reference UART shell

On Linux, use the Python collector with a confirmed Actions debug UART
and an idle `shell> ` console. It uses 3 Mbaud, 8N1 and the reference
shell's `kernel flash xspi_nor read` command. The YM03's wired 115200
baud host UART uses the binary Bluetooth protocol. The BT8 debug UART
pinout and installed shell build still need confirmation.

```sh
python3 read_nor_shell.py "$debug_uart" "$first_dump" --capacity "$nor_bytes" --length "$nor_bytes"
python3 read_nor_shell.py "$debug_uart" "$second_dump" --capacity "$nor_bytes" --length "$nor_bytes"
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest -v test_read_nor_shell
```

Each invocation reads the requested range twice, varying command order
and boundaries where the range permits. The collector checks each row's
address, hex columns and ASCII preview. It saves a new binary file only
after both passes agree and prints its SHA-256. Compare the independent
files using `--check-nor-readback` below. The tests use a host
pseudoterminal and cover a 2 MiB capture and interrupted or invalid
responses.

### Decode a RAM probe capture

If the board loader emits Intel HEX, convert each exclusive serial log
to a new binary file. Use the offset and byte count passed to the probe.
The decoder checks the record checksums, the exact contiguous span, and
the EOF record before creating the output. A gap, duplicate record,
truncation or data after EOF is an error.
[Intel HEX record types](https://downloads.ti.com/docs/esd/SPNU118W/intel-mcs-86-object-format-intel-option-stdz0792937.html)

```sh
cargo run --locked --offline --bin inspect-aota -- \
  --decode-nor-hex 0 "$nor_bytes" "$first_serial_log" "$first_dump"
cargo run --locked --offline --bin inspect-aota -- \
  --decode-nor-hex 0 "$nor_bytes" "$second_serial_log" "$second_dump"
```

For an interrupted capture, keep each log and run the resume check in
capture order. It checks the complete records in every log and ignores
an unfinished final record. Use the reported offset and length for a
new probe and encoder session, then save that output to a separate log.
If only the EOF record was lost, the tool reports a one-byte replay.

```sh
cargo run --locked --offline --bin inspect-aota -- \
  --resume-nor-hex 0 "$nor_bytes" "$interrupted_log"
cargo run --locked --offline --bin inspect-aota -- \
  --assemble-nor-hex 0 "$nor_bytes" "$first_dump" "$interrupted_log" "$resumed_log"
```

You can start a continuation at an earlier offset and reread the overlap.
The assembler requires every overlapping byte to match, contiguous
coverage of the full span, and an EOF record in the log that reaches
the final byte. Keep flash contents stable across the logs that make up
one read. Acquire an independent second read before comparing the two
binary dumps.

### Compare and inspect both captures

```sh
cargo run --locked --offline --bin inspect-aota -- \
  --check-nor-readback "$nor_bytes" "$first_dump" "$second_dump"
sha256sum "$first_dump" "$second_dump"
```

The inspector checks both file sizes, compares every byte, and rejects a
uniform result. It reports the first mismatch offset. It also checks any
plaintext `ACPT` table found at a 4 KiB boundary, verifies the following
`FVER` record, and confirms that the table describes its own location.
Each valid copy reports its board, version and partition ranges. The
command prints partition metadata and leaves the capture files untouched.

An encoded capture can pass the byte comparison with no plaintext table
found. In that case, validate an independently obtained decoded system
parameter block separately. The parser handles the reference's `0x180`-byte
ACPT and `0x80`-byte FVER layouts. [Reference image evidence](../../docs/STATUS.md#2026-11-29--bt-firmware-investigation-d-6)

```sh
cargo run --locked --offline --bin inspect-aota -- \
  --inspect-params 0x200000 ../../local/ats2851/agptek-20221221/decoded/param.bin
```

After the `NOR mapping` probe reports a linear window, use its physical
offset and length to check the candidate XIP image range against both dumps.
Use the erase size verified for every sector the range touches. The command
checks that all intersected sectors stay in one linear NOR SYSTEM payload,
that the plaintext ACPT copies agree on that partition, and that every byte
in those sectors reads as `0xff`. Range ends in the output are exclusive.

```sh
cargo run --locked --offline --bin inspect-aota -- \
  --check-xip-range "$nor_bytes" "$first_dump" "$second_dump" \
  "$flash_offset" "$image_bytes" "$erase_bytes"
```

This checks the captured bytes and partition boundaries. Execution timing,
ownership of the range and boot recovery still require board evidence.

## Build a Rust object and run it in QEMU

The pinned Rust nightly needs `rust-src`. The check also uses
`llvm-mc`, `ld.lld` and `qemu-mipsel-static`. The MIPS16e build uses
GNU `mipsel-linux-gnu-as`. The assembly harness checks the o32 call
boundary, little-endian loads, byte swaps and 32-bit wraparound.

```sh
cd tools/ats2851-toolchain
build=$(mktemp -d)
cargo rustc --locked --offline --release -Z build-std=core \
  --target mipsel-unknown-none --target-dir "$build" --lib -- \
  -C target-cpu=mips32r2 "--emit=obj=$build/codegen.o"
llvm-mc -triple=mipsel-unknown-none -mcpu=mips32r2 -mattr=+soft-float,+noabicalls \
  -filetype=obj emulate-check.s -o "$build/harness.o"
ld.lld -m elf32ltsmip -static -e _start -o "$build/check.elf" "$build/harness.o" "$build/codegen.o"
qemu-mipsel-static -cpu 24Kc "$build/check.elf"
```

For compressed code, the pinned Rust compiler warns that `+mips16` is
unstable and forwards it to LLVM. Its integrated assembler emitted
incorrect MIPS16e encodings for this sample. Emit assembly and use GNU
`as`, which also marks the compressed function in its ELF symbol table.
The harness starts in MIPS32 mode and sets the low bit of the call target
to enter MIPS16e mode.

```sh
cargo rustc --locked --offline --release -Z build-std=core \
  --target mipsel-unknown-none --target-dir "$build" --lib -- \
  -C target-cpu=mips32r2 -C target-feature=+mips16 "--emit=asm=$build/codegen-mips16.s"
mipsel-linux-gnu-as -mabi=32 -mips32r2 -msoft-float -EL \
  -o "$build/codegen-mips16.o" "$build/codegen-mips16.s"
llvm-mc -triple=mipsel-unknown-none -mcpu=mips32r2 -mattr=+soft-float,+noabicalls \
  -defsym=COMPRESSED=1 -filetype=obj emulate-check.s -o "$build/harness-mips16.o"
ld.lld -m elf32ltsmip -static -e _start -o "$build/check-mips16.elf" \
  "$build/harness-mips16.o" "$build/codegen-mips16.o"
qemu-mipsel-static -cpu 24Kc "$build/check-mips16.elf"
```

Both QEMU checks return zero after three passing vectors. They exercise
the generated code and ABI in Linux user mode. Module startup, hardware
drivers, the vendor stack and OTA integration remain open.

## Verify the RAM image handoff

The o32 routine in [`loader/cache.S`](../../fw-bt/loader/cache.S) uses the
CPU's `SYNCI_Step` to cover the copied range and finishes with the memory
and instruction hazard barriers. Link it into established loader code.
Use it for stores and execution through the same virtual address, with
unlocked cache lines. Run all other code outside the synchronized lines.
This covers the local CPU's instruction fetches. The same source provides
`ats2851_loader_dma_rx_sync` for receive buffers in the primary data cache.
It reads the line size from `Config1.DL` and uses `Hit Writeback Invalidate`
only on complete lines. The board supplies address mappings and handles
any outer caches. [MIPS32 instruction set, SYNCI](https://hades.mech.northwestern.edu/images/1/16/MIPS32_Architecture_Volume_II-A_Instruction_Set.pdf#page=404) · [MIPS32 instruction set, CACHE](https://cgi.cse.unsw.edu.au/~dp1092/24T3/resources/MIPS32-II-r5.04.pdf) · [MIPS32 privileged architecture, Config1](https://www.cs.umd.edu/class/fall2023/cmsc411/resources/MIPS_Vol3.pdf)

Run from the workspace root. The C test starts with a stub at the linked
entry, copies the real flat image from staging RAM, verifies the `hello`
reply, and then replaces its entry with another stub. These addresses
belong to QEMU's MIPSsim machine.
The test also checks DMA range errors, writes two successive patterns
through the uncached RAM alias, and reads them in halves through the
cached alias after synchronization. Live data cache and DMA timing need
separate verification on the target.

```sh
base=0x810000f0
cargo xtask bt-controller --ram-image --ram-probe hello --ram-base "$base" --ram-bytes 0x1000
image=target/orpheus/ats2851/ram-hello-${base#0x}-00001000/mipsel-unknown-none/release/ats2851-probe
entry=$(llvm-readelf -h "$image" | awk '/Entry point address/ { print $NF }')
bytes=$(wc -c < "$image.bin")
work=$(mktemp -d)
clang --target=mipsel-unknown-none -mabi=o32 -march=mips32r2 -msoft-float \
  -mno-abicalls -fno-pic -c fw-bt/loader/cache.S -o "$work/cache.o"
clang --target=mipsel-unknown-none -mabi=o32 -march=mips32r2 -msoft-float \
  -mno-abicalls -fno-pic -G0 -ffreestanding -fno-stack-protector -O2 \
  -I fw-bt/include -DIMAGE_BASE="$base" -DIMAGE_BYTES="$bytes" \
  -c tools/ats2851-toolchain/loader-check.c -o "$work/check.o"
ld.lld -m elf32ltsmip -static --entry=_start -Ttext=0x80200000 \
  --defsym=ats2851_probe_hello="$entry" "$work/check.o" "$work/cache.o" -o "$work/check.elf"
timeout 3s qemu-system-mipsel -M mipssim -cpu 24Kc -m 64M -display none \
  -no-reboot -monitor none -serial stdio -kernel "$work/check.elf" \
  -device "loader,file=$image.bin,addr=0x01300000,force-raw=on"
```

The test prints `P0` and then waits for the emulator to be stopped. Use
`-cpu M14Kc` or rebuild with `base=0xa1801230` for the other tested cases.

## Replay the archived startup and Rust CPU probe

Run from the workspace root with Python and Unicorn 2.1.4. The replay
checks the decoded AGPTEK boot and system fingerprints before execution.
[Unicorn 2.1.4](https://pypi.org/project/unicorn/2.1.4/)

```sh
cargo xtask bt-controller --ram-image --ram-probe cpu --ram-base 0x81000000 --ram-bytes 0x1000
reference=local/ats2851/agptek-20221221/decoded
probe=target/orpheus/ats2851/ram-cpu-81000000-00001000/mipsel-unknown-none/release/ats2851-probe.bin
python3 -B tools/ats2851-toolchain/reference-startup-check.py \
    "$reference/mbrec.bin" "$reference/zephyr.bin" "$probe"
```

The boot replay runs the original MIPS32 and MIPS16e instructions
through the first call using the ROM directory at `0xc00a0120`. A model
implements the inferred 32-byte fill service. The archived boot code
then stores its fourth entry argument at the start of that buffer.

The system replay runs the original SRAM copy and BSS clear. It stops
before writing zero to `0xc00b0010`, then calls the Rust CPU probe from
separate emulator RAM with the stack and CP0 context left by the
reference. Both 24Kc and 74Kf report the expected EBase and preserve the
stack across repeated calls. The emulated RAM ranges and ROM directory
use test mappings. Live BT8 startup and the RAM-entry mechanism still
need target evidence.

Pass the decoded `param.bin` to exercise parameter selection and the
boot-to-system handoff. Add the standalone mapping probe ELF to read the
parameter window the boot code leaves behind. Keep its matching flat
image next to the ELF.

```sh
cargo xtask bt-controller --ram-image --ram-probe nor-mapping --ram-base 0x81000000 --ram-bytes 0x1000
mapping=target/orpheus/ats2851/ram-nor-mapping-81000000-00001000/mipsel-unknown-none/release/ats2851-probe
python3 -B tools/ats2851-toolchain/reference-startup-check.py \
    "$reference/mbrec.bin" "$reference/zephyr.bin" "$probe" \
    --params "$reference/param.bin" --mapping-probe "$mapping"
```

The fixture models the NOR window and cache completion. The archived
instructions check both ACPT and FVER checksums. They select the primary
copy for equal versions, select the mirror for a damaged primary or a
newer valid mirror, and reach the error-reporting entry when both are
invalid. The standalone probe reports the selected offset and leaves its
output untouched when the mapping is disabled.

The handoff replay uses both system locations from the reference table.
The boot image maps the preferred slot, checks its header, copies 1,092
bytes through a modeled ROM service, remaps the slot and calls the copied
entry at `0xbf000030`. The replay reaches system SRAM initialization and
runs the Rust CPU probe in that CPU context. A newer mirror parameter
record selects the mirror system slot. A bad primary system header falls
back to the mirror while retaining the primary parameter record. Two bad
system headers leave the system window disabled and reach boot error
reporting.

For the handoff cases, the emulator performs five archived MIPS16e delay
slot stores in hooks and executes the original jumps with NOP delay
slots. This works around duplicated callee entry and a CPU exception
observed with Unicorn 2.1.4. The replay uses decoded window contents and
models cache completion, the scratch register acknowledgment and the
ROM copy. The physical BT8 slot layout and startup context still need
target evidence.

## Verify the SRAM scratch probe

The freestanding C fixture calls the flat probe through the o32 interface.
It checks malformed and aliased report arguments, exercises a 76-byte
range and a one-word range, and verifies the original bytes and guard
words after both calls. Use these MIPSsim addresses from the workspace root.

```sh
base=0x81300000
cargo xtask bt-controller --ram-image --ram-probe sram-check --ram-base "$base" --ram-bytes 0x2000
image=target/orpheus/ats2851/ram-sram-check-${base#0x}-00002000/mipsel-unknown-none/release/ats2851-probe
entry=$(llvm-readelf -h "$image" | awk '/Entry point address/ { print $NF }')
work=$(mktemp -d)
CCACHE_DISABLE=1 clang --target=mipsel-unknown-none -mabi=o32 -march=mips32r2 \
  -msoft-float -mno-abicalls -fno-pic -G0 -ffreestanding -fno-stack-protector -O2 \
  -I fw-bt/include -c tools/ats2851-toolchain/sram-check.c -o "$work/check.o"
ld.lld -m elf32ltsmip -static --entry=_start -Ttext=0x80200000 \
  --defsym=ats2851_probe_sram="$entry" "$work/check.o" -o "$work/check.elf"
timeout 3s qemu-system-mipsel -M mipssim -cpu 24Kc -m 64M -display none \
  -no-reboot -monitor none -serial stdio -kernel "$work/check.elf" \
  -device "loader,file=$image.bin,addr=0x01300000,force-raw=on"
```

The fixture prints `P0`. Repeat with `-cpu M14Kc` and with
`base=0xa1300000` to exercise the alternate CPU model and uncached image
placement. Rust host tests in `sram_probe.rs` also inject a stuck bit,
mirrored addresses and an interrupted restoration.

## Verify mapped flash startup

This system QEMU check calls the split image's XIP startup entry. It
compares the writable bytes with the flash data and BSS requirements,
checks that both adjacent SRAM bytes survive, and initializes the module
at 44.1 and 48 kHz. These addresses belong to QEMU's MIPSsim machine.

```sh
cargo xtask bt-controller --xip-image --flash-base 0x81400000 --flash-bytes 0x20000 \
  --ram-base 0x81800000 --ram-bytes 0x200
image=target/orpheus/ats2851/xip-81400000-00020000-81800000-00000200/mipsel-unknown-none/release/ats2851-probe
work=$(mktemp -d)
symbol() { llvm-nm --defined-only "$image" | awk -v name="$1" '$3 == name { print "0x" $1 }'; }
ram_base=$(symbol __ats2851_xip_ram_base)
copy_source=$(symbol __ats2851_xip_copy_source)
copy_end=$(symbol __ats2851_xip_copy_end)
ram_end=$(symbol __ats2851_xip_ram_end)
clang --target=mipsel-unknown-none -mabi=o32 -march=mips32r2 -msoft-float \
  -mno-abicalls -fno-pic -G0 -ffreestanding -fno-stack-protector -O2 \
  -I fw-bt/include -DRAM_BASE="$ram_base" -DCOPY_SOURCE="$copy_source" \
  -DCOPY_BYTES="$((copy_end - ram_base))" -DRAM_BYTES="$((ram_end - ram_base))" \
  -c tools/ats2851-toolchain/xip-check.c -o "$work/xip-check.o"
ld.lld -m elf32ltsmip -static --entry=_start -Ttext=0x80200000 \
  --defsym=ats2851_xip_start="$(symbol ats2851_xip_start)" \
  --defsym=ats2851_module_api="$(symbol ats2851_module_api)" \
  "$work/xip-check.o" -o "$work/xip-check.elf"
timeout 3s qemu-system-mipsel -M mipssim -cpu 24Kc -m 64M -display none \
  -no-reboot -monitor none -serial stdio -kernel "$work/xip-check.elf" \
  -device "loader,file=$image.flash.bin,addr=0x01400000,force-raw=on"
```

The test prints `P0` or a numbered failure and waits for the emulator to
be stopped. It also runs with `-cpu 74Kf` and `-cpu M14Kc`.

## Verify the flat runtime images

Run `cargo xtask bt-controller --check-runtime` from the workspace root
with Python 3, Clang, LLD, LLVM nm, and `qemu-mipsel-static`. The command
builds the RAM image and both XIP variants and runs their o32 interfaces
at 44.1 and 48 kHz on the QEMU 24Kc and 74Kf CPU models. The XIP code is mapped
read-only and executable. The test checks the SRAM copy, zero fill, and
guard byte before opening a stream.

The command also runs the standalone `nor-capture` RAM image in a 4 KiB
slot on both CPU models. The C harness verifies all 2 MiB of a modeled
flash through raw SPI with 4,096-byte and 1,023-byte scratch buffers, and
through the reference driver adapter with a 1,023-byte buffer. It checks
rejection of successful short reads, buffer boundaries and delivery
retries without another flash read. It also drives the loader's Intel
HEX sink across a 64 KiB boundary and checks resumed partial writes.
It runs all captures on a separate
2 KiB stack through `ats2851_loader_call_on_stack` and reports the deepest
stack write across the probe and its synchronous callbacks. Board driver
and interrupt stack use need measurement on the target.

To run just the capture replay with the archived AGPTEK read wrapper,
build the compact image and pass the decoded `zephyr.bin` from the
reference extraction above. Run these commands from the workspace root.

```sh
cargo xtask bt-controller --ram-image --ram-probe nor-capture --ram-base 0x01000000 --ram-bytes 0x1000
capture=target/orpheus/ats2851/ram-nor-capture-01000000-00001000/mipsel-unknown-none/release/ats2851-probe
CCACHE_DISABLE=1 python3 -B tools/ats2851-toolchain/runtime-check.py \
    --nor-capture "$capture" --reference-nor local/ats2851/agptek-20221221/decoded/zephyr.bin
```

The optional replay checks the archive fingerprint and links its
16-byte MIPS16e read wrapper into the temporary harness. The driver
backend models the NOR contents and short reads that the wrapper reports
as successful. Omitting `--reference-nor` uses the model for both layers.

#### Verify the NOR capture RAM handoff

With `qemu-system-mipsel` on `PATH`, run the same capture replay through
the freestanding loader on MIPSsim. The fixture copies the flat binary
from staging RAM into a cacheable KSEG0 slot, calls
`ats2851_loader_sync_code`, and runs the probe through the o32 interfaces
on a separate capture stack. It then reads a 2 MiB modeled NOR image
with the probe and sends the Intel HEX records over the emulated UART.
The runner invokes `inspect-aota` on the received log and compares the
binary dump with the original image. Both 24Kc and 74Kf report the result
and stack watermark after the complete stream.

```sh
cargo xtask bt-controller --ram-image --ram-probe nor-capture --ram-base 0x810000f0 --ram-bytes 0x1000
capture=target/orpheus/ats2851/ram-nor-capture-810000f0-00001000/mipsel-unknown-none/release/ats2851-probe
CCACHE_DISABLE=1 python3 -B tools/ats2851-toolchain/runtime-check.py --nor-capture "$capture" --nor-system
```

Append `--reference-nor local/ats2851/agptek-20221221/decoded/zephyr.bin`
to stream the image through the archived read wrapper instead of the
modeled raw SPI interface. The RAM addresses and UART belong to MIPSsim.
The loader entry, live cache behavior and NOR binding on BT8 require
target verification.

#### Verify the reference HCI ABI

With `qemu-system-mipsel` on `PATH`, build the all-RAM runtime and pass
the decoded AGPTEK system image. Run from the workspace root.

```sh
cargo xtask bt-controller --ram-image --ram-base 0x81000000 --ram-bytes 0x20000
runtime=target/orpheus/ats2851/ram-81000000-00020000/mipsel-unknown-none/release/ats2851-probe
CCACHE_DISABLE=1 python3 -B tools/ats2851-toolchain/runtime-check.py \
    --reference-hci "$runtime" local/ats2851/agptek-20221221/decoded/zephyr.bin
```

The fixture checks the archive fingerprint and extracts the MIPS16e
dispatcher, receive wrapper, and worker instructions into temporary
files. Their literal pools bind to emulated callbacks and controller
state. It checks send refusal and acceptance, Reset completion,
single-callback service, and the four read-only HCI information commands.
It checks a late completion after timeout, preservation of a wrong-opcode
packet, and ownership after a failed Command Status or short Command
Complete. A Hardware Error during a probe reports an inbox fault and
preserves outstanding-command ownership for recovery. The successful
probe finishes with zero credits and transfers
the report and same inbox to Classic startup. The replay checks that the
host waits for a separate credit grant before Reset, then waits again
when Reset completes with zero credits. It checks all startup commands
through the player's Ready frame. The replay reports a stack watermark
on 24Kc and 74Kf. The fixture uses MIPSsim addresses. BT8 controller
dependencies and timing need target verification.

#### Controller runtime scenarios

The loader replay starts with the zero-credit handoff from a completed
diagnostic report. It exercises guarded idle and publishes a command
credit as the idle guard takes effect. The loader requests another turn,
drains the grant and sends Reset. A second run withholds the grant until
Timer0 expires. The loader requests controller recovery and leaves the
neighbor interrupt enabled. A third run grants credit at 800 ms and
holds the transport busy. Timer0 keeps its original deadline, leaving
200 ms before the loader requests recovery.

The managed capture replay fills the ACL path and holds transmit credits.
A Hardware Error callback makes the inbox runnable and starts DMA shutdown
before any queued ACL is delivered. The replay checks that the pending
half-buffer is left uncopied and the ring reaches `STOPPED`.
The peer-disconnect replay queues an ordinary event and ACL credits ahead
of Disconnection Complete. The foreground drains the events in order,
discards the closed link's ACL and stops capture while the controller
stays online.

The loader stack helper runs the foreground replay on the planned 16 KiB
stack. The check verifies the callee and return value, rejects malformed
stack arguments and reuse of the active stack, and prints the depth of the
lowest byte written in each run. It requires at least 1 KiB of untouched
space at the bottom. The watermark covers the simulated foreground replay
and its synchronous callbacks.

The loader startup helper plans the arena and initializes the firmware at
its returned state addresses. The capture test rejects a reserved timer
region, a wrapping DMA bus address and a gated Timer1 before retrying
startup. It then binds the initialized inbox to the reference host
callback and routes the synthetic Classic peer trace through that callback
and the player UART. The test checks SBC output from the mapped capture
ring, both DMA halves, a completion received before
counter reload, and an overrun that needs a fresh capture interval. It
also verifies interrupt enable restoration, delayed DMA shutdown after a
controller fault, a latched reset when standalone HCI service rejects a
controller reply, an immediate UART response to a split Ready frame after
restart, and disposal of queued audio when the peer suspends or closes the
stream. The sink's Suspend is acknowledged while the player UART is held.
The test releases the UART, checks the deferred replies, and resumes
playback before the media close. A separate replay refuses media fragments
while acknowledging L2CAP Echo replies and verifies that the media timeout
issues HCI Disconnect after five seconds. The replay takes that wakeup
from the exported protocol deadline query. Another replay checks that a
silent startup reaches its missing HCI reply timeout without input. It
uses two modeled Timer0 interrupts at 24 MHz to span the one-second wait
and verifies that the adjacent interrupt enable stays set. Timer1 samples
carry the runtime across counter wrap. The replay also checks that clock
loss requires reinitialization before timestamps resume. With protocol
work idle, it drives Timer0 through more than one Timer1 counter period
and checks the accumulated clock time.
The quiet startup case also uses the loader helper, with the ADC disabled.
The managed capture replay links the board-side runtime helper separately
and calls into the flat image. It drives shutdown after an HCI fault
through Timer0 with the DMA interrupt masked, checks that recovery waits
for `STOPPED` and that the adjacent Timer0 interrupt enable survives, then
verifies that the software restart sends a fresh HCI Reset. It also
checks that a gated Timer1 clock reports an error and that a controller-only
restart preserves the UART frame boundary.
The loader idle case injects an HCI event during Timer0 setup and another
as the board takes the idle guard. It verifies another foreground pass in
both cases. A pending board wake also skips the idle hook. A latched inbox
fault still allows Timer0 to wake the foreground while DMA stops.
The UART restart case fills the modeled TX FIFO partway through Ready and
finishes the frame on a four-millisecond service poll without a UART IRQ.
The clocked wakeup checks that protocol timeouts, DMA shutdown checks and
Timer1 refresh can each take priority over the poll interval.
The loader retries a Timer0 setup with two ignored reload writes and
leaves a timer already owned by another caller running. The Timer1 rebase
case checks backwards time, a blocked Timer0 mask write and an unavailable
Timer1. It then drains a queued HCI event and reaches the original pending
Reset timeout after rebasing onto a new counter value.
The capture recovery case verifies that recovery waits for `STOPPED`,
keeps the host callback detached through reset and clock rebase, and
retries a failed reattach after a single completed reset. A fresh callback
event is delivered on the first turn back.
The bond journal case commits the key produced by the pairing trace to
simulated NOR through the loader adapter and SPI backend. It checks a
missing write-enable latch, a rejected command, a bounded BUSY timeout,
and readiness polling after an interrupted write. The model accepts 4 KiB erases
at the two approved offsets, programs 256-byte pages and rejects writes
outside the expected page spans. The setup rejects a protected erase
unit and verifies that a failed body page leaves the marker erased.
The replay clears runtime RAM before each cold boot and checks the
player's paired list after restore, after an interrupted Forget commit,
and after a verified deletion. The shutdown replay holds its completion
frame for dirty bonds after the final HCI Reset, releases it after a
verified save, and uses the original deadline after an interrupted write.
An injected read error blocks startup,
and saving an identical table leaves the flash model untouched.
Pairing and Forget mark the table pending. The check carries a pending
pairing through controller recovery, keeps a deletion pending after an
interrupted save, and verifies that a save or cold restore clears it.
Repeating Forget for an absent peer leaves the table clean.
For XIP, the loader maps the companion RAM image and uses its journal
table on the main runtime state. The loader rejects a mismatched build
ID at startup and before acquiring the save guard. The compact XIP build
refuses persistence without the companion, before issuing any SPI
transfer. The placement replay checks an unmapped candidate range,
conflicts through MIPS aliases, and a truncated or misplaced journal
table. The XIP replay stages the companion away from its execution slot
and uses the loader to copy, synchronize and open the journal. It checks
source alias overlap, entry bounds, a failed cache sync and a wrong build
ID. The save replay verifies that the loader keeps the startup table
while the guard is held. The SPI model removes access to the XIP mapping
during array transfers and NOR busy periods. A timed-out erase
returns through the RAM journal path while XIP access is still revoked.
The save guard holds mapping users through the timeout and a failed
readiness check. After recovery it retries the commit, then retries a
failed release while preserving the commit result and flash operations.
The runtime scheduler defers while a capture interval is live, an HCI
event is waiting, or a Reset deadline falls within the flash budget.
It also skips the clean journal without touching NOR.
[Synthetic trace](runtime-check.hex) · [Runtime test](runtime-check.c)

A separate cold-start check sends the player's fallback probe before HCI
initialization and verifies that Ready precedes its acknowledgment. It
then checks the factory model, settings, startup and empty paired-list
replies byte for byte. [Factory UART transcript](../../docs/hw/bluetooth.md#41-start-b65-0x10fa00--b70-0x10fa14-b66-0x10fa04-verified-in-code)

Two consecutive UART name requests are acknowledged before the HCI lookups
complete. The check delays each lookup by three seconds and verifies both
UART name replies in order. A separate extended inquiry sends a complete
name and a shortened one. The shortened result prompts a lookup, and the
UART returns the saved prefix after the simulated HCI failure.
A nameless repeat for the peer with a complete name is suppressed until a
new inquiry begins.
An inquiry burst with seventeen reports for one device checks that repeats
leave room for a second device and preserve the later complete name.

The check also issues Connect while a name lookup awaits HCI Command
Status. It verifies that paging waits for the lookup's cancel and
completion. It then issues Forget during paging, delays dispatch of the
cancel, and reports a late successful connection. The runtime must
disconnect the late link and service the Connect that arrived during
teardown once the controller releases the old link.

## Verify the software exception probe

Run from the workspace root with Clang, LLD, LLVM readelf and the MIPS
system emulator. The loader test in [`exception-check.c`](exception-check.c)
exercises the actual flat image. These addresses are for QEMU's MIPSsim
machine.

```sh
cargo xtask bt-controller --ram-image --ram-probe exception \
  --ram-base 0x81000000 --ram-bytes 0x1000
image=target/orpheus/ats2851/ram-exception-81000000-00001000/mipsel-unknown-none/release/ats2851-probe
entry=$(llvm-readelf -h "$image" | awk '/Entry point address/ { print $NF }')
work=$(mktemp -d)
clang --target=mipsel-unknown-none -mabi=o32 -march=mips32r2 -msoft-float \
  -mno-abicalls -fno-pic -G0 -ffreestanding -fno-stack-protector -O2 \
  -I fw-bt/include -c tools/ats2851-toolchain/exception-check.c -o "$work/check.o"
ld.lld -m elf32ltsmip -static --entry=_start -Ttext=0x80200000 \
  --defsym=ats2851_probe_exception="$entry" "$work/check.o" -o "$work/check.elf"
timeout 3s qemu-system-mipsel -M mipssim -cpu 24Kc -m 64M -display none \
  -no-reboot -monitor none -serial stdio -kernel "$work/check.elf" \
  -device "loader,file=$image.bin,addr=0x01000000,force-raw=on"
```

The test prints `P0` after success, or `F` followed by a check number.
The guest then waits for the timeout to stop QEMU. Run it with `-cpu M14Kc`
for the additional supported model.
