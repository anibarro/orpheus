"""Run the emitted ATS2851 flat images with modeled Classic and NOR devices."""

from argparse import ArgumentParser
from hashlib import sha256
from pathlib import Path
from random import Random
from selectors import DefaultSelector, EVENT_READ
import subprocess
from tempfile import TemporaryDirectory
from time import monotonic


TOOL_DIR = Path(__file__).resolve().parent
INCLUDE = TOOL_DIR.parents[1] / "fw-bt" / "include"
CLANG = [
    "clang", "--target=mipsel-unknown-none", "-mabi=o32", "-march=mips32r2",
    "-msoft-float", "-mno-abicalls", "-fno-pic", "-G0",
]


def write_trace(path):
    turns = []
    data = bytearray()
    for line in (TOOL_DIR / "runtime-check.hex").read_text().splitlines():
        tokens = line.partition("#")[0].split()
        if not tokens:
            continue
        action, *payload = tokens
        if action == "poll" and not payload:
            kind, packet = "TRACE_POLL", b""
        else:
            packet, = (bytes.fromhex(value) for value in payload)
            if action == "uart":
                kind = "TRACE_UART"
            elif action == "h4" and packet[0] in (2, 4):
                kind, packet = str(packet[0]), packet[1:]
            else:
                raise ValueError(f"invalid trace turn: {line}")
        turns.append(f"    {{{kind}, {len(data)}, {len(packet)}}},\n")
        data.extend(packet)
    with path.open("w") as output:
        output.write("enum { TRACE_POLL, TRACE_UART };\n")
        output.write("struct trace_turn { unsigned kind, offset, count; };\n")
        output.write("static const uint8_t trace_bytes[] = {\n")
        for index in range(0, len(data), 16):
            output.write("    " + ", ".join(f"0x{byte:02x}" for byte in data[index:index + 16]) + ",\n")
        output.write("};\nstatic const struct trace_turn trace[] = {\n")
        output.writelines(turns)
        output.write("};\n")


def symbols(elf):
    output = subprocess.check_output(["llvm-nm", "--defined-only", elf], text=True)
    return {name: int(value, 16) for value, _, name in map(str.split, output.splitlines())}


def link_harness(work, objects, image_symbols, definitions, *link_options):
    harness = work / "harness.o"
    test = work / "check.elf"
    subprocess.run(["ld.lld", "-m", "elf32ltsmip", "-r", *objects, "-o", harness], check=True)
    undefined = subprocess.check_output(["llvm-nm", "--undefined-only", harness], text=True)
    for line in undefined.splitlines():
        _, name = line.split()
        if name not in definitions:
            definitions[name] = image_symbols[name]

    subprocess.run([
        "ld.lld", "-m", "elf32ltsmip", "-static", "--entry=_start", *link_options,
        *(f"--defsym={name}={value:#x}" for name, value in definitions.items()),
        harness, "-o", test,
    ], check=True)
    return test


def run_harness(work, objects, image_symbols, definitions, blob, label):
    test = link_harness(work, objects, image_symbols, definitions)
    for cpu in ("24Kc", "74Kf"):
        result = subprocess.run(
            ["qemu-mipsel-static", "-cpu", cpu, test], input=blob, stdout=subprocess.PIPE, timeout=10,
        )
        if result.returncode:
            raise RuntimeError(f"{label} {cpu} failed with check {result.returncode}")
        if len(result.stdout) != 4:
            raise RuntimeError(f"{label} {cpu} did not return a stack watermark")
        used = int.from_bytes(result.stdout, "little")
        print(f"{label} {cpu} passed, stack watermark {used} bytes", flush=True)


def check_image(work, image, rate, xip, journal=None, external_bonds=False):
    mode = "XIP" if xip else "RAM"
    options = ["-DXIP"] if xip else []
    if external_bonds:
        mode = "XIP external bonds"
        options.append("-DEXTERNAL_BONDS")
    fixture = work / "runtime-check.o"
    runtime = work / "loader-runtime.o"
    bond_nor = work / "loader-bond-nor.o"
    spi_nor = work / "loader-spi-nor.o"
    stack = work / "loader-stack.o"
    cache = work / "loader-cache.o"
    loader = work / "loader.o"
    blob = image.with_suffix(".flash.bin" if xip else ".bin").read_bytes()
    if not blob:
        raise ValueError(f"{mode} image is empty")

    c_flags = [
        *CLANG, *options, "-ffreestanding", "-fno-stack-protector",
        "-O2", "-Wall", "-Wextra", "-Werror", "-I", work, "-I", INCLUDE,
    ]
    subprocess.run([
        *c_flags, f"-DSAMPLE_RATE={rate}", "-c", TOOL_DIR / "runtime-check.c", "-o", fixture,
    ], check=True)
    subprocess.run([
        *c_flags, "-c", INCLUDE.parent / "loader/runtime.c", "-o", runtime,
    ], check=True)
    subprocess.run([
        *c_flags, "-c", INCLUDE.parent / "loader/bond_nor.c", "-o", bond_nor,
    ], check=True)
    subprocess.run([
        *c_flags, "-c", INCLUDE.parent / "loader/spi_nor.c", "-o", spi_nor,
    ], check=True)
    subprocess.run([
        *CLANG, "-c", INCLUDE.parent / "loader/stack.S", "-o", stack,
    ], check=True)
    subprocess.run([
        *CLANG, "-c", INCLUDE.parent / "loader/cache.S", "-o", cache,
    ], check=True)
    subprocess.run([
        *CLANG, *options, "-c", TOOL_DIR / "runtime-check.S", "-o", loader,
    ], check=True)
    image_symbols = symbols(image)
    definitions = {
        "image_base": 0x01400000 if xip else 0x01000000,
        "image_window": (len(blob) + 4095) & ~4095,
        "image_size": len(blob),
    }
    if xip:
        if journal is None:
            raise ValueError("the XIP check requires a RAM journal companion")
        ram_base = image_symbols["__ats2851_xip_ram_base"]
        resident_with_guard = image_symbols["__ats2851_xip_ram_end"] - ram_base + 1
        definitions["ram_base"] = ram_base
        definitions["ram_window"] = (resident_with_guard + 4095) & ~4095
        journal_blob = journal.with_suffix(".bin").read_bytes()
        journal_base = 0x01a00000
        journal_symbols = symbols(journal)
        journal_entry = journal_symbols["ats2851_module_bonds_api"]
        if journal_symbols["ATS2851_RAM_BASE"] != journal_base:
            raise ValueError("RAM journal was linked for a different base")
        if not journal_base <= journal_entry < journal_base + len(journal_blob):
            raise ValueError("RAM journal entry is outside the companion image")
        definitions.update(
            journal_base=journal_base,
            journal_window=(len(journal_blob) + 4095) & ~4095,
            journal_size=len(journal_blob),
            journal_staging=0x01b00000,
            journal_bonds_api=journal_entry,
        )
        blob += journal_blob
    run_harness(work, [loader, fixture, runtime, bond_nor, spi_nor, stack, cache],
                image_symbols, definitions, blob, f"{mode} {rate} Hz")


def read_reference_system(system):
    decoded = system.read_bytes()
    if sha256(decoded).hexdigest() != "905ba02520baa8ae219d992d894e24accbe06856b4ffbf5588ee3bbf958b76af":
        raise ValueError("expected the decoded AGPTEK 2022-12-21 zephyr.bin")
    return decoded


def assemble_reference_nor_wrapper(work, system):
    decoded = read_reference_system(system)
    # The 16-byte function at linked address 0xbf018ea4 calls only the modeled read slot.
    wrapper = decoded[0x18ea4:0x18eb4]
    payload = ", ".join(f"{byte:#04x}" for byte in wrapper)
    source = work / "reference-nor-wrapper.S"
    source.write_text(
        ".text\n.p2align 2\n.globl reference_nor_wrapper\n.type reference_nor_wrapper,@object\n"
        f"reference_nor_wrapper:\n.byte {payload}\n"
        ".size reference_nor_wrapper, .-reference_nor_wrapper\n"
    )
    result = source.with_suffix(".o")
    subprocess.run([*CLANG, "-c", source, "-o", result], check=True)
    return result


def read_mipssim_serial(cpu, test, loads, memory, limit, finished):
    command = [
        "qemu-system-mipsel", "-M", "mipssim", "-cpu", cpu, "-m", memory, "-display", "none",
        "-no-reboot", "-monitor", "none", "-serial", "stdio", "-kernel", test,
    ]
    for artifact, address in loads:
        command.extend(["-device", f"loader,file={artifact},addr={address:#x},force-raw=on"])
    with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as process:
        try:
            deadline = monotonic() + 30
            reply = bytearray()
            with DefaultSelector() as serial:
                serial.register(process.stdout, EVENT_READ)
                while len(reply) < limit and serial.select(max(0, deadline - monotonic())):
                    data = process.stdout.read1(min(65536, limit - len(reply)))
                    if not data:
                        break
                    reply.extend(data)
                    if finished(reply):
                        break
            return bytes(reply)
        finally:
            process.kill()


def check_reference_hci(work, image, system):
    decoded = read_reference_system(system)
    image_symbols = symbols(image)
    if image_symbols["ATS2851_RAM_BASE"] != 0x81000000:
        raise ValueError("build the reference HCI replay's full RAM image at 0x81000000")
    runtime = work / "reference-runtime.bin"
    runtime.write_bytes(image.with_suffix(".bin").read_bytes())
    loads = [(runtime, 0x01000000)]
    # Keep instructions and literal pools at their original offsets in
    # the emulated reference window.
    for start, end in ((0x2c390, 0x2c474), (0x788e8, 0x789f8), (0x8374c, 0x837b8)):
        fragment = work / f"reference-{start:x}.bin"
        fragment.write_bytes(decoded[start:end])
        loads.append((fragment, 0x0f000000 + start))
    # Model four leaf calls outside the replayed ranges with one MIPS16e
    # "li v0,0; jrc ra" stub at each original offset.
    leaf = work / "reference-leaf-stub.bin"
    leaf.write_bytes(bytes.fromhex("006aa0e8"))
    for offset in (0x581e0, 0x5822c, 0x585c0, 0x7831c):
        loads.append((leaf, 0x0f000000 + offset))
    check = work / "reference-hci-check.o"
    subprocess.run([
        *CLANG, "-ffreestanding", "-fno-stack-protector", "-O2", "-Wall", "-Wextra", "-Werror",
        "-I", INCLUDE, "-c", TOOL_DIR / "reference-hci-check.c", "-o", check,
    ], check=True)
    stack = work / "loader-stack.o"
    subprocess.run([*CLANG, "-c", INCLUDE.parent / "loader/stack.S", "-o", stack], check=True)
    test = link_harness(work, [check, stack], image_symbols, {}, "-Ttext=0x80200000")
    for cpu in ("24Kc", "74Kf"):
        reply = read_mipssim_serial(cpu, test, loads, "256M", 6, lambda data: data.endswith(b"\n"))
        if len(reply) != 6 or not reply.startswith(b"P") or not reply.endswith(b"\n"):
            raise RuntimeError(f"reference HCI {cpu} failed: UART reply {reply!r}")
        used = int(reply[1:5], 16)
        print(f"Reference HCI {cpu} passed, stack watermark {used} bytes", flush=True)


def run_nor_system(work, objects, image_symbols, definitions, blob, label):
    check = work / "nor-handoff-check.o"
    cache = work / "loader-cache.o"
    subprocess.run([
        *CLANG, "-ffreestanding", "-fno-stack-protector", "-O2", "-Wall", "-Wextra", "-Werror",
        "-I", INCLUDE, "-c", TOOL_DIR / "nor-handoff-check.c", "-o", check,
    ], check=True)
    subprocess.run([*CLANG, "-c", INCLUDE.parent / "loader/cache.S", "-o", cache], check=True)
    test = link_harness(work, [*objects, check, cache], image_symbols, definitions, "-Ttext=0x80200000")
    staged = work / "staged.bin"
    staged.write_bytes(blob)
    nor = work / "modeled-nor.bin"
    contents = Random(2851).randbytes(0x200000)
    nor.write_bytes(contents)
    # Leave room for HEX record overhead in addition to the doubled payload.
    max_reply = 3 * len(contents)
    loads = [(staged, 0x01300000), (nor, 0x02000000)]

    def complete(reply):
        # The fixture ends the stream with a single P/F status line.
        return reply[-1:] == b"\n" and reply[-7:-5] in (b"\nP", b"\nF")

    for cpu in ("24Kc", "74Kf"):
        reply = read_mipssim_serial(cpu, test, loads, "64M", max_reply, complete)
        if reply[-7:-5] != b"\nP" or not reply.endswith(b"\n"):
            raise RuntimeError(
                f"{label} system handoff {cpu} failed after {len(reply)} UART bytes: {reply[-80:]!r}"
            )
        used = int(reply[-5:-1], 16)
        log = work / f"{cpu}.hex"
        decoded = work / f"{cpu}.bin"
        log.write_bytes(memoryview(reply)[:-6])
        subprocess.run([
            "cargo", "run", "--quiet", "--locked", "--offline", "--bin", "inspect-aota", "--",
            "--decode-nor-hex", "0", str(len(contents)), log, decoded,
        ], cwd=TOOL_DIR, check=True, timeout=45)
        readback = decoded.read_bytes()
        if len(readback) != len(contents):
            raise RuntimeError(f"{label} {cpu} returned {len(readback)} bytes, expected {len(contents)}")
        if readback != contents:
            offset = next(i for i, (a, b) in enumerate(zip(readback, contents)) if a != b)
            raise RuntimeError(f"{label} {cpu} returned different NOR data at {offset:#x}")
        print(f"{label} system handoff {cpu} passed, UART dump matched, stack watermark {used} bytes", flush=True)


def check_nor_capture(work, image, reference=None, system=False):
    fixture = work / "nor-capture-check.o"
    loader = work / "loader.o"
    stack = work / "loader-stack.o"
    hex_sink = work / "loader-nor-hex.o"
    blob = image.with_suffix(".bin").read_bytes()
    image_symbols = symbols(image)
    if not 0 < len(blob) <= 4096:
        raise ValueError("NOR capture image must fit in one 4 KiB slot")
    base = image_symbols["ATS2851_RAM_BASE"]
    if system and not 0x81000000 <= base <= 0x81300000 - 4096:
        raise ValueError("system NOR capture image needs a 4 KiB slot between 0x81000000 and 0x81300000")
    objects = [fixture, stack, hex_sink]
    flags = ["-DNOR_SYSTEM"] if system else []
    label = "NOR capture"
    if reference:
        objects.append(assemble_reference_nor_wrapper(work, reference))
        flags.append("-DREFERENCE_NOR")
        label += " with reference MIPS16e read wrapper"
    for source, obj in [(TOOL_DIR / "nor-capture-check.c", fixture), (INCLUDE.parent / "loader/nor_hex.c", hex_sink)]:
        subprocess.run([
            *CLANG, *flags, "-ffreestanding", "-fno-stack-protector", "-O2", "-Wall", "-Wextra", "-Werror",
            "-I", INCLUDE, "-c", source, "-o", obj,
        ], check=True)
    subprocess.run([*CLANG, "-c", INCLUDE.parent / "loader/stack.S", "-o", stack], check=True)
    definitions = {
        "image_base": base,
        "image_window": 4096,
        "image_size": len(blob),
    }
    if system:
        run_nor_system(work, objects, image_symbols, definitions, blob, label)
    else:
        subprocess.run([*CLANG, "-c", TOOL_DIR / "runtime-check.S", "-o", loader], check=True)
        run_harness(work, [loader, *objects], image_symbols, definitions, blob, label)


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("ram", nargs="?", type=Path, help="all-RAM ELF linked at 0x01000000")
    parser.add_argument("xip", nargs="?", type=Path, help="XIP ELF linked at 0x01400000 with RAM at 0x01800000")
    parser.add_argument("journal", nargs="?", type=Path, help="RAM journal ELF linked at 0x01a00000")
    parser.add_argument("--external-bonds", type=Path, help="XIP ELF using only the RAM journal")
    parser.add_argument("--nor-capture", type=Path, help="standalone NOR capture ELF in a 4 KiB slot")
    parser.add_argument("--reference-nor", type=Path, help="decoded reference zephyr.bin for --nor-capture")
    parser.add_argument("--nor-system", action="store_true", help="run --nor-capture through the MIPSsim RAM loader")
    parser.add_argument("--reference-hci", type=Path, nargs=2, metavar=("RAM_ELF", "ZEPHYR_BIN"),
                        help="replay HCI with an all-RAM image at 0x81000000 and the decoded reference")
    images = parser.parse_args()
    runtime = (images.ram, images.xip, images.journal)
    if (any(runtime) or images.external_bonds) and not all(runtime):
        parser.error("the runtime check requires ram, xip and journal ELFs together")
    if not images.ram and not images.nor_capture and not images.reference_hci:
        parser.error("supply runtime ELFs, --nor-capture or --reference-hci")
    if images.reference_nor and not images.nor_capture:
        parser.error("--reference-nor requires --nor-capture")
    if images.nor_system and not images.nor_capture:
        parser.error("--nor-system requires --nor-capture")
    with TemporaryDirectory(prefix="ats2851-runtime-") as temp:
        work = Path(temp)
        if images.ram:
            write_trace(work / "runtime-trace.inc")
            for rate in (44100, 48000):
                check_image(work, images.ram, rate, xip=False)
                check_image(work, images.xip, rate, xip=True, journal=images.journal)
                if images.external_bonds:
                    check_image(work, images.external_bonds, rate, xip=True, journal=images.journal, external_bonds=True)
        if images.nor_capture:
            check_nor_capture(work, images.nor_capture, images.reference_nor, images.nor_system)
        if images.reference_hci:
            check_reference_hci(work, *images.reference_hci)


if __name__ == "__main__":
    main()
