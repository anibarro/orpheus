"""Replay the decoded AGPTEK startup and call a Rust probe in its CPU context."""

from argparse import ArgumentParser
from hashlib import sha256
from pathlib import Path
from struct import pack, pack_into, unpack, unpack_from
from zlib import crc32

from unicorn import UC_ARCH_MIPS, UC_HOOK_CODE, UC_HOOK_MEM_READ, UC_HOOK_MEM_WRITE, UC_MODE_MIPS32
from unicorn import UC_TLB_VIRTUAL, Uc
from unicorn import mips_const as m


BOOT_SHA256 = "66601ccd3220f62679a3a785b4a0ad2ef213ac6467f39a71ebdd298159e29fc5"
SYSTEM_SHA256 = "905ba02520baa8ae219d992d894e24accbe06856b4ffbf5588ee3bbf958b76af"
PARAMS_SHA256 = "2104ab3be01a0ce2a156b0f151575c488b59b1835c27efb49e847ba9d02b0b56"
SRAM = 0xbfc20000
SRAM_BYTES = 0x30000
POISON = b"\xa5"
BOOT_ARGS = (0x12345678, 0x76543210, 0xabcd, 0xef00)
PROBE_BASE = 0x81000000
ROM_DIRECTORY = 0xbfc4d100  # Emulator fixture address.
RETURN = pack("<2I", 0x03e00008, 0)  # jr ra; nop
PARAM_WINDOW = 0xbe000000
PRIMARY_PARAMS = 0x1000
MIRROR_PARAMS = 0x3000
PRIMARY_SYSTEM = 0x4000
MIRROR_SYSTEM = 0xfe000
BOOT_RECORD = 0xbfc20ee0


def check(condition, label):
    if not condition:
        raise RuntimeError(label)


def read_verified(path, digest):
    data = path.read_bytes()
    if sha256(data).hexdigest() != digest:
        raise ValueError(f"{path} does not match the decoded AGPTEK startup reference")
    return data


def read_image(path, digest):
    data = read_verified(path, digest)
    return data, unpack_from("<I", data, 8)[0], unpack_from("<I", data, 0x20)[0]


def read_mapping_probe(path):
    elf = path.read_bytes()
    check(len(elf) >= 52 and elf.startswith(b"\x7fELF\x01\x01\x01"), "expected ELF32 little-endian mapping probe")
    check(unpack_from("<H", elf, 18)[0] == 8, "expected MIPS mapping probe")
    entry = unpack_from("<I", elf, 24)[0]
    data = path.with_suffix(".bin").read_bytes()
    check(PROBE_BASE <= entry <= PROBE_BASE + len(data) - 4 and entry % 4 == 0, "mapping probe entry outside image")
    check(len(data) <= 0x800, "mapping probe must fit before the emulator's read callback")
    return data, entry


def new_cpu(model):
    cpu = Uc(UC_ARCH_MIPS, UC_MODE_MIPS32)
    cpu.ctl_set_cpu_model(model)
    # Use the reference's virtual addresses directly. The emulator supplies
    # storage for these addresses and does not model the Actions bus decoder.
    cpu.ctl_tlb_mode(UC_TLB_VIRTUAL)
    cpu.mem_map(SRAM, SRAM_BYTES)
    cpu.mem_write(SRAM, POISON * SRAM_BYTES)
    return cpu


def run_until(cpu, entry, boundary):
    reached = False

    def stop(uc, _address, _size, _data):
        nonlocal reached
        reached = True
        uc.emu_stop()

    hook = cpu.hook_add(UC_HOOK_CODE, stop, begin=boundary, end=boundary)
    try:
        cpu.emu_start(entry, 0, count=250_000)
    finally:
        cpu.hook_del(hook)
    check(reached, f"startup did not reach {boundary:#010x}")


def args(cpu):
    return tuple(cpu.reg_read(m.UC_MIPS_REG_A0 + i) for i in range(4))


def prepare_boot(model, boot):
    data, base, entry = boot
    cpu = new_cpu(model)
    cpu.mem_write(base, data)
    for index, value in enumerate(BOOT_ARGS):
        cpu.reg_write(m.UC_MIPS_REG_A0 + index, value)

    # These three addresses belong to this emulator fixture. The boot
    # instruction sequence chooses the table slot in the archived image.
    descriptor, fill_leaf = 0xbfc4d000, 0xbfc4d200
    cpu.mem_map(0xc00a0000, 0x1000)
    cpu.mem_write(0xc00a0120, pack("<I", descriptor))
    cpu.mem_write(descriptor, pack("<I", ROM_DIRECTORY))
    cpu.mem_write(ROM_DIRECTORY + 0x1c, pack("<I", fill_leaf))
    cpu.mem_write(fill_leaf, RETURN)
    milestones = []

    def check_mips16_entry(uc, _address, size, _data):
        check(size == 2 and args(uc) == BOOT_ARGS, "boot MIPS16e arguments")
        check(uc.reg_read(m.UC_MIPS_REG_SP) == 0xbfc4bff0, "boot entry stack")
        check(uc.reg_read(m.UC_MIPS_REG_RA) == 0xbfc38500, "boot MIPS32 return address")
        check(uc.mem_read(0xbfc39000, 0x190) == bytes(0x190), "boot BSS initialization")
        check(uc.mem_read(0xbfc39190, 16) == POISON * 16, "boot BSS boundary")
        milestones.append("MIPS16e entry")

    def fill(uc, _address, _size, _data):
        check(args(uc) == (0xbfc20ee0, 0, 32, ROM_DIRECTORY), "first boot service arguments")
        check(uc.mem_read(0xbfc39004, 4) == pack("<I", 0xbfc20ee0), "boot service buffer pointer")
        # Model the inferred fill operation. Actual ROM code is unavailable.
        uc.mem_write(0xbfc20ee0, bytes(32))
        milestones.append("ROM dispatch")

    cpu.hook_add(UC_HOOK_CODE, check_mips16_entry, begin=0xbfc38750, end=0xbfc38750)
    cpu.hook_add(UC_HOOK_CODE, fill, begin=fill_leaf, end=fill_leaf)
    return cpu, entry, milestones


def check_boot(model, boot):
    cpu, entry, milestones = prepare_boot(model, boot)
    run_until(cpu, entry, 0xbfc38c1c)
    check(milestones == ["MIPS16e entry", "ROM dispatch"], "boot milestones")
    check(cpu.mem_read(0xbfc20ee0, 32) == pack("<I", BOOT_ARGS[3]) + bytes(28), "boot argument record")
    check(cpu.mem_read(0xbfc20edf, 1) == POISON, "boot record start boundary")
    check(cpu.mem_read(0xbfc20f00, 1) == POISON, "boot record end boundary")


def check_selected_mapping(cpu, probe, record_bytes, selected):
    data, entry = probe
    cpu.mem_map(PROBE_BASE, 0x1000)
    cpu.mem_write(PROBE_BASE, data)
    reader, request, reply, done = (PROBE_BASE + offset for offset in (0x800, 0x900, 0x940, 0xc00))
    cpu.mem_write(reader, pack("<I", 0x8ca20000) + RETURN)  # lw v0,0(a1); jr ra; nop
    cpu.mem_write(request, pack("<4I", PARAM_WINDOW, record_bytes, 0, 0x200000))
    cpu.mem_write(reply - 4, POISON * 36)
    cpu.mem_write(done, bytes(4))
    registers = cpu.mem_read(0xc00a0090, 0x80)
    stack = cpu.reg_read(m.UC_MIPS_REG_SP)
    for index, value in enumerate((0, reader, request, reply)):
        cpu.reg_write(m.UC_MIPS_REG_A0 + index, value)
    cpu.reg_write(m.UC_MIPS_REG_RA, done)
    run_until(cpu, entry, done)
    status = cpu.reg_read(m.UC_MIPS_REG_V0)
    if selected is None:
        check(status == 0xfffffffe, "Rust probe accepted an unmapped parameter window")
        expected = POISON * 28
    else:
        check(status == 0, "Rust probe rejected the selected parameter window")
        expected = pack("<7I", 0, 0x1e000000, 0x200000, selected, selected, record_bytes, 0)
    check(cpu.mem_read(reply - 4, 36) == POISON * 4 + expected + POISON * 4, "Rust mapping reply")
    check(cpu.reg_read(m.UC_MIPS_REG_SP) == stack, "Rust mapping probe stack restoration")
    check(cpu.mem_read(0xc00a0090, 0x80) == registers, "Rust probe changed NOR mapping registers")


def prepare_nor_boot(model, boot, primary, mirror):
    cpu, entry, milestones = prepare_boot(model, boot)
    for address in (0xc0000000, 0xc0001000, 0xc0090000, 0xc0110000, 0xc0140000, PARAM_WINDOW):
        cpu.mem_map(address, 0x1000)

    # Drive the normal NOR branch in the model.
    cpu.mem_write(0xc0110000, pack("<I", 1 << 12))
    cpu.mem_write(0xc0090118, pack("<I", 1 << 5))
    delay_leaf = 0xbfc4d208
    cpu.mem_write(ROM_DIRECTORY + 0x28, pack("<I", delay_leaf))
    cpu.mem_write(delay_leaf, RETURN)
    contents = {PRIMARY_PARAMS: primary, MIRROR_PARAMS: mirror}
    erased_page = b"\xff" * 0x1000
    cpu.mem_write(PARAM_WINDOW, erased_page)
    mapped = []

    def map_parameters(uc, _access, _address, size, value, _data):
        check(size == 4, "parameter window offset width")
        if value == 0:
            uc.mem_write(PARAM_WINDOW, erased_page)
            return
        check(uc.mem_read(0xc00a0090, 4) == pack("<I", 0x1e000001), "parameter window control")
        check(value in contents, f"unexpected parameter offset {value:#x}")
        uc.mem_write(PARAM_WINDOW, contents[value])
        mapped.append(value)

    def finish_cache_operation(uc, _access, address, size, _value, _data):
        check(size == 4, "cache status read width")
        uc.mem_write(address, bytes(4))

    cpu.hook_add(UC_HOOK_MEM_WRITE, map_parameters, begin=0xc00a0094, end=0xc00a0094)
    cpu.hook_add(UC_HOOK_MEM_READ, finish_cache_operation, begin=0xc0140004, end=0xc0140004)
    return cpu, entry, milestones, mapped


def check_parameter_selection(model, boot, primary, mirror, selected, mapping_probe):
    cpu, entry, milestones, mapped = prepare_nor_boot(model, boot, primary, mirror)
    expected_reads = [PRIMARY_PARAMS, MIRROR_PARAMS]
    if selected is None:
        run_until(cpu, entry, 0xbfc389cc)  # Entry to error reporting.
        check(cpu.mem_read(0xc00a0090, 8) == bytes(8), "parameter window left disabled after rejection")
    else:
        run_until(cpu, entry, 0xbfc38894)  # Chosen parameter window is active.
        expected_reads.append(selected)
        check(cpu.mem_read(0xc00a0094, 4) == pack("<I", selected), "selected NOR offset")
        check(cpu.reg_read(m.UC_MIPS_REG_A3) == int(selected == MIRROR_PARAMS), "selected copy flag")
        expected = primary if selected == PRIMARY_PARAMS else mirror
        check(cpu.mem_read(PARAM_WINDOW, len(expected)) == expected, "selected parameter record")
    check(mapped == expected_reads, f"parameter window sequence {mapped!r}")
    check(milestones == ["MIPS16e entry", "ROM dispatch"], "parameter selection startup milestones")
    if mapping_probe is not None:
        check_selected_mapping(cpu, mapping_probe, len(primary), selected)


def newer_params(params):
    newer = bytearray(params)
    pack_into("<I", newer, 0x184, unpack_from("<I", params, 0x184)[0] + 1)
    pack_into("<I", newer, 0x1fc, crc32(newer[0x180:0x1fc]))
    return bytes(newer)


def check_parameter_copies(model, boot, params, mapping_probe):
    bad_table = bytearray(params)
    bad_table[0x17c] ^= 1
    bad_version = bytearray(params)
    bad_version[0x1fc] ^= 1
    for primary, mirror, selected in (
        (params, params, PRIMARY_PARAMS),
        (bytes(bad_table), params, MIRROR_PARAMS),
        (bytes(bad_version), params, MIRROR_PARAMS),
        (params, newer_params(params), MIRROR_PARAMS),
        (bytes(bad_table), bytes(bad_version), None),
    ):
        check_parameter_selection(model, boot, primary, mirror, selected, mapping_probe)


def model_delay_stores(cpu):
    # In this Unicorn replay MIPS16e JALs with a word store in the delay
    # slot can enter the callee twice or fault on its first instruction.
    # Perform the stores with caller registers just before the original
    # JAL. The destinations are ordinary SRAM and the calls set only RA.
    stores = (
        (0xbfc38862, 0xd20a, m.UC_MIPS_REG_V0, m.UC_MIPS_REG_SP, 40),
        (0xbfc38880, 0xd30a, m.UC_MIPS_REG_V1, m.UC_MIPS_REG_SP, 40),
        (0xbfc38894, 0xd9e0, m.UC_MIPS_REG_A3, m.UC_MIPS_REG_S1, 0),
        (0xbfc3889c, 0xd840, m.UC_MIPS_REG_V0, m.UC_MIPS_REG_S0, 0),
        (0xbfc38676, 0xd204, m.UC_MIPS_REG_V0, m.UC_MIPS_REG_SP, 16),
    )

    def store(uc, _address, _size, operation):
        source, base, offset = operation
        destination = uc.reg_read(base) + offset
        check(SRAM <= destination <= SRAM + SRAM_BYTES - 4, "delay store outside boot SRAM")
        uc.mem_write(destination, pack("<I", uc.reg_read(source)))

    for call, opcode, source, base, offset in stores:
        check(cpu.mem_read(call + 4, 2) == pack("<H", opcode), "archived delay store opcode")
        cpu.mem_write(call + 4, pack("<H", 0x6500))  # MIPS16e NOP in the emulator copy.
        cpu.hook_add(UC_HOOK_CODE, store, (source, base, offset), begin=call, end=call)


def check_system_handoff(model, boot, system, params, mirror, images, preferred, sequence, probe):
    data, base, system_entry = system
    cpu, entry, milestones, parameter_maps = prepare_nor_boot(model, boot, params, mirror)
    model_delay_stores(cpu)
    cpu.mem_map(0xc0120000, 0x1000)
    image_bytes = (len(data) + 0xfff) & ~0xfff
    cpu.mem_map(base, image_bytes)
    disabled = POISON * image_bytes
    cpu.mem_write(base, disabled)
    system_maps = []
    header_copies = []

    def map_system(uc, _access, _address, size, value, _data):
        check(size == 4, "system window offset width")
        control = unpack("<I", uc.mem_read(0xc00a0098, 4))[0]
        if value == 0:
            check(control == 0, "system window disabled")
            uc.mem_write(base, disabled)
            return
        check(control == 0x1f000001, "system window control")
        check(value in images, f"unexpected system offset {value:#x}")
        uc.mem_write(base, images[value])
        system_maps.append(value)

    def acknowledge_scratch(uc, _access, address, size, _value, _data):
        check(size == 4 and uc.mem_read(address, 4) == pack("<I", 0xa596), "scratch write latch")
        uc.mem_write(address, pack("<I", 0x5a69))

    def copy_header(uc, _address, _size, _data):
        destination, source, length, directory = args(uc)
        check((source, length, directory) == (base, 1092, ROM_DIRECTORY), "system header copy arguments")
        check(SRAM <= destination <= SRAM + SRAM_BYTES - length, "system header copy destination")
        header = bytes(uc.mem_read(source, length))
        check(header == data[:length], "system header copy content")
        uc.mem_write(destination, header)
        uc.reg_write(m.UC_MIPS_REG_V0, destination)
        header_copies.append(destination)

    copy_leaf = 0xbfc4d210
    cpu.mem_write(ROM_DIRECTORY + 0x20, pack("<I", copy_leaf))
    cpu.mem_write(copy_leaf, RETURN)
    cpu.hook_add(UC_HOOK_CODE, copy_header, begin=copy_leaf, end=copy_leaf)
    cpu.hook_add(UC_HOOK_MEM_WRITE, map_system, begin=0xc00a009c, end=0xc00a009c)
    cpu.hook_add(UC_HOOK_MEM_READ, acknowledge_scratch, begin=0xc0120004, end=0xc0120004)

    failed = images[sequence[-1]][:8] != data[:8]
    boundary = 0xbfc388e8 if failed else system_entry
    run_until(cpu, entry, boundary)
    check(parameter_maps == [PRIMARY_PARAMS, MIRROR_PARAMS, preferred], "handoff parameter window sequence")
    check(milestones == ["MIPS16e entry", "ROM dispatch"], "handoff boot ROM milestones")
    check(system_maps == sequence, f"system window sequence {system_maps!r}")
    check(cpu.mem_read(BOOT_RECORD + 4, 4) == pack("<I", preferred), "handoff parameter offset in boot record")
    check(cpu.mem_read(0xbfc39000, 4) == pack("<I", int(preferred == MIRROR_PARAMS)),
          "selected parameter copy flag at handoff")
    if failed:
        check(not header_copies, "system header copied after both slots failed")
        check(cpu.mem_read(0xc00a0098, 8) == bytes(8), "system window left active after rejection")
        return

    check(len(header_copies) == 1, "system header copied once before remapping")
    check(cpu.mem_read(header_copies[0] + 0x20, 4) == pack("<I", system_entry), "copied system entry")
    check(cpu.mem_read(0xc00a009c, 4) == pack("<I", sequence[-1]), "system NOR offset at entry")
    check(args(cpu) == (1, 0, 0, 0), "system entry o32 arguments")
    check(cpu.reg_read(m.UC_MIPS_REG_RA) == 0xbfc3873f, "system entry return address")
    check_system(model, system, probe, cpu)


def check_system_slots(model, boot, system, params, probe):
    data = system[0]
    bad_primary = bytes(4) + data[4:]
    bad_mirror = data[:4] + bytes(4) + data[8:]
    primary, backup = PRIMARY_SYSTEM, MIRROR_SYSTEM
    for mirror, preferred, first, second, sequence in (
        (params, PRIMARY_PARAMS, data, data, [primary, primary]),
        (newer_params(params), MIRROR_PARAMS, data, data, [backup, backup]),
        (params, PRIMARY_PARAMS, bad_primary, data, [primary, primary, backup, backup]),
        (params, PRIMARY_PARAMS, bad_primary, bad_mirror, [primary, primary, backup]),
    ):
        images = {primary: first, backup: second}
        check_system_handoff(model, boot, system, params, mirror, images, preferred, sequence, probe)


def check_system(model, system, probe, cpu=None):
    data, base, entry = system
    if cpu is None:
        cpu = new_cpu(model)
        cpu.mem_map(base, (len(data) + 0xfff) & ~0xfff)
        cpu.mem_write(base, data)
    relocated = False

    def check_relocation(uc, _address, _size, _data):
        nonlocal relocated
        check(uc.reg_read(m.UC_MIPS_REG_SP) == 0xbfc2d100, "system relocation stack")
        check(uc.mem_read(0xbfc206c8, 0x800) == b"\xaa" * 0x800, "system pattern fill")
        check(uc.mem_read(0xbfc206c7, 1) == POISON, "pattern start boundary")
        check(uc.mem_read(0xbfc20ec8, 1) == POISON, "pattern end boundary")
        check(uc.mem_read(0xbfc21000, 0x43bc) == data[0xc14a8:0xc5864], "system data relocation")
        check(uc.mem_read(0xbfc253bc, 4) == POISON * 4, "alignment gap before BSS")
        check(uc.mem_read(0xbfc253c0, 0x617c) == bytes(0x617c), "system BSS initialization")
        check(uc.mem_read(0xbfc2b53c, 16) == POISON * 16, "system BSS boundary")
        relocated = True

    cpu.hook_add(UC_HOOK_CODE, check_relocation, begin=0xbf073e68, end=0xbf073e68)
    run_until(cpu, entry, 0xbf0736d4)
    check(relocated, "system relocation milestone")
    check(cpu.reg_read(m.UC_MIPS_REG_V1) == 0xc00b0010, "first interrupt-mask write address")
    check(cpu.reg_read(m.UC_MIPS_REG_V0) == 0, "first interrupt-mask write value")
    check(cpu.reg_read(m.UC_MIPS_REG_CP0_STATUS) == 0x10000000, "system CP0 status")

    # Call the actual flat Rust image from separate emulated RAM while
    # preserving the stack and CP0 context left by the reference.
    cpu.mem_map(PROBE_BASE, 0x1000)
    cpu.mem_write(PROBE_BASE, probe)
    reply, return_address = PROBE_BASE + 0x800, PROBE_BASE + 0xc00
    cpu.mem_write(return_address, bytes(4))
    stack = cpu.reg_read(m.UC_MIPS_REG_SP)

    def probe_context():
        cpu.mem_write(reply - 4, POISON * 40)
        cpu.reg_write(m.UC_MIPS_REG_A0, reply)
        cpu.reg_write(m.UC_MIPS_REG_RA, return_address)
        run_until(cpu, PROBE_BASE, return_address)
        check(cpu.reg_read(m.UC_MIPS_REG_V0) == 0, "Rust probe return status")
        check(cpu.reg_read(m.UC_MIPS_REG_SP) == stack, "Rust probe stack restoration")
        check(cpu.mem_read(reply - 4, 4) == POISON * 4, "Rust reply start boundary")
        check(cpu.mem_read(reply + 32, 4) == POISON * 4, "Rust reply end boundary")
        return cpu.mem_read(reply, 32)

    report = probe_context()
    check(probe_context() == report, "Rust probe changed observed CPU context")
    version, prid, status, cause, ebase, _config0, _config1, observed_stack = unpack("<8I", report)
    check(version == 1 and status == 0x10000000 and cause == 0, "Rust CPU probe context")
    check(ebase & ~0xfff == 0xbfc21000 and observed_stack == stack, "Rust CPU probe EBase and stack")
    return prid


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("boot", type=Path, help="decoded AGPTEK mbrec.bin")
    parser.add_argument("system", type=Path, help="decoded AGPTEK zephyr.bin")
    parser.add_argument("probe", type=Path, help="flat Rust CPU probe linked at 0x81000000")
    parser.add_argument("--params", type=Path, help="also replay boot selection using decoded AGPTEK param.bin")
    parser.add_argument("--mapping-probe", type=Path, help="Rust NOR mapping probe ELF linked at 0x81000000")
    paths = parser.parse_args()
    if paths.mapping_probe and not paths.params:
        parser.error("--mapping-probe requires --params")
    boot = read_image(paths.boot, BOOT_SHA256)
    system = read_image(paths.system, SYSTEM_SHA256)
    params = read_verified(paths.params, PARAMS_SHA256) if paths.params else None
    probe = paths.probe.read_bytes()
    check(0 < len(probe) <= 0x800, "CPU probe must fit before the emulated reply page offset")
    mapping_probe = read_mapping_probe(paths.mapping_probe) if paths.mapping_probe else None
    for name, model in (("24Kc", m.UC_CPU_MIPS32_24KC), ("74Kf", m.UC_CPU_MIPS32_74KF)):
        check_boot(model, boot)
        prid = check_system(model, system, probe)
        print(f"{name} PRId {prid:#010x} passed boot dispatch, system relocation and Rust CPU probe")
        if params is not None:
            check_parameter_copies(model, boot, params, mapping_probe)
            detail = " and Rust mapping checks" if mapping_probe is not None else ""
            print(f"{name} passed all five parameter selection cases{detail}")
            check_system_slots(model, boot, system, params, probe)
            print(f"{name} passed all four system-slot cases including startup from the selected slot")


if __name__ == "__main__":
    main()
