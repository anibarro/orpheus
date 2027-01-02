//! Build or exercise the ATS2851 prototype.

use std::fs;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, ensure};
use object::read::elf::{ElfFile32, ProgramHeader};
use object::{Architecture, Object, ObjectKind, ObjectSection, ObjectSegment, ObjectSymbol, SegmentFlags};
use object::{LittleEndian, elf};
use sha2::{Digest, Sha256};

use crate::{
    args::{Args, num},
    util,
};

const TOOLCHAIN: &str = "nightly-2026-11-05";
const TARGET: &str = "mipsel-unknown-none";
const XIP_START: &str = "ats2851_xip_start";
const MODULE_EXTENSIONS: [(&str, &str); 27] = [
    ("Bond journal", "ats2851_module_bonds_api"),
    ("Bond changes pending", "ats2851_module_bonds_pending"),
    ("Shutdown bond flush enable", "ats2851_module_enable_shutdown_bond_flush"),
    ("Cyclic ADC", "ats2851_module_adc_api"),
    ("Managed cyclic ADC", "ats2851_module_adc_start_managed"),
    ("Checked ADC poll", "ats2851_module_adc_poll_checked"),
    ("HCI inbox", "ats2851_module_hci_rx_api"),
    ("HCI inbox pending", "ats2851_module_hci_rx_pending"),
    ("HCI inbox runnable", "ats2851_module_hci_rx_runnable"),
    ("Reference HCI", "ats2851_reference_hci_api"),
    ("Reference HCI host binding", "ats2851_reference_hci_bind_host"),
    ("Reference HCI host callback", "ats2851_reference_hci_host_received"),
    ("Reference HCI probe", "ats2851_reference_hci_probe"),
    ("Reference HCI handoff", "ats2851_reference_hci_handoff"),
    ("Controller service", "ats2851_reference_hci_service"),
    ("Reference runtime tick", "ats2851_reference_runtime_tick"),
    ("Reference protocol deadline", "ats2851_reference_runtime_next_deadline"),
    ("Reference Timer0 wakeup", "ats2851_reference_runtime_arm_timer0"),
    ("Reference runtime wakeup", "ats2851_reference_runtime_arm_wakeup"),
    ("Clocked runtime wakeup", "ats2851_reference_runtime_arm_clocked_wakeup"),
    ("Clocked runtime wakeup with poll interval", "ats2851_reference_runtime_arm_clocked_wakeup_bounded"),
    ("Timer0 and IRQ", "ats2851_probe_irq_api"),
    ("Reference Timer1 clock", "ats2851_reference_timer1_api"),
    ("Managed reference runtime tick", "ats2851_reference_runtime_tick_managed"),
    ("Runtime RAM layout", "ats2851_reference_runtime_layout"),
    ("Timed runtime RAM layout", "ats2851_reference_runtime_layout_timed"),
    ("UART FIFO", "ats2851_module_uart_api"),
];
const NOR_CAPTURE_INIT: (&str, &str) = ("NOR capture init", "ats2851_probe_nor_capture_init");
const NOR_CAPTURE_EXTENSIONS: [(&str, &str); 4] = [
    ("NOR array read", "ats2851_probe_nor_read"),
    ("NOR capture step", "ats2851_probe_nor_capture_step"),
    ("Verified NOR capture step", "ats2851_probe_nor_capture_step_verified"),
    ("Reference NOR array read", "ats2851_probe_nor_reference_read"),
];
const NOR_EXTENSIONS: [(&str, &str); 8] = [
    NOR_CAPTURE_EXTENSIONS[0],
    ("NOR mapping", "ats2851_probe_nor_mapping"),
    NOR_CAPTURE_INIT,
    NOR_CAPTURE_EXTENSIONS[1],
    NOR_CAPTURE_EXTENSIONS[2],
    ("NOR boot services", "ats2851_probe_nor_boot"),
    NOR_CAPTURE_EXTENSIONS[3],
    ("Reference NOR device", "ats2851_probe_nor_device"),
];
const CONTROLLER_CONFIG_EXTENSIONS: [(&str, &str); 3] = [
    ("Controller start", "ats2851_reference_controller_start"),
    ("Controller stop", "ats2851_reference_controller_stop"),
    ("Controller ROM inspection", "ats2851_reference_controller_rom"),
];
const ADC_EXTENSIONS: [(&str, &str); 1] = [("ADC signal statistics", "ats2851_probe_adc_signal")];
const ADC_STREAM_EXTENSIONS: [(&str, &str); 4] = [
    ("Checked ADC poll", "ats2851_probe_adc_stream_poll_checked"),
    ("ADC DMA rate sample", "ats2851_probe_adc_stream_rate_sample"),
    ("ADC DMA rate bounds", "ats2851_probe_adc_stream_rate_estimate"),
    ADC_EXTENSIONS[0],
];
const LAYOUT_EXTENSIONS: [(&str, &str); 1] =
    [("Timed runtime RAM layout", "ats2851_reference_runtime_layout_timed")];
const TIMER_RATE_EXTENSIONS: [(&str, &str); 2] = [
    ("Timer1 frequency bounds", "ats2851_probe_timer_rate_estimate"),
    ("CP0 Count", "ats2851_probe_cp0_count"),
];
const ADC_FIFO_EXTENSIONS: [(&str, &str); 4] = [
    ("ADC clock apply", "ats2851_probe_adc_apply_clock"),
    ("ADC channel control", "ats2851_probe_adc_set_channels"),
    ("ADC analog control", "ats2851_probe_adc_analog_api"),
    ("ADC route planning", "ats2851_probe_adc_plan_routes"),
];

struct RamProgram {
    entry: &'static str,
    probe: Option<&'static str>,
}

impl RamProgram {
    fn select(probe: Option<Option<String>>) -> Result<Self> {
        let Some(probe) = probe else {
            return Ok(Self { entry: "ats2851_module_api", probe: None });
        };
        let (probe, entry) = match probe.as_deref() {
            Some("hello") => ("hello", "ats2851_probe_hello"),
            Some("cpu") => ("cpu", "ats2851_probe_cpu"),
            Some("exception") => ("exception", "ats2851_probe_exception"),
            Some("irq") => ("irq", "ats2851_probe_irq_api"),
            Some("irq-routing") => ("irq-routing", "ats2851_probe_irq_routing"),
            Some("hci") => ("hci", "ats2851_probe_hci"),
            Some("layout") => ("layout", "ats2851_reference_runtime_layout_checked"),
            Some("sram-check") => ("sram-check", "ats2851_probe_sram"),
            Some("uart") => ("uart", "ats2851_probe_run_uart"),
            Some("adc") => ("adc", "ats2851_probe_capture_adc"),
            Some("adc-fifo") => ("adc-fifo", "ats2851_probe_adc_fifo_api"),
            Some("adc-setup") => ("adc-setup", "ats2851_probe_adc_configure_analog"),
            Some("adc-stream") => ("adc-stream", "ats2851_probe_adc_stream_api"),
            Some("nor") => ("nor", "ats2851_probe_nor_info"),
            Some("nor-capture") => ("nor-capture", NOR_CAPTURE_INIT.1),
            Some("nor-compare") => ("nor-compare", "ats2851_probe_nor_compare"),
            Some("nor-mapping") => ("nor-mapping", "ats2851_probe_nor_mapping"),
            Some("bond-journal") => ("bond-journal", "ats2851_module_bonds_api"),
            Some("radio-clock") => ("radio-clock", "ats2851_probe_radio_clock_api"),
            Some("controller-config") => ("controller-config", "ats2851_probe_controller_config"),
            Some("sbc-bench") => ("sbc-bench", "ats2851_probe_sbc_bench"),
            Some("timer") => ("timer", "ats2851_probe_timer_api"),
            Some("timer-rate") => ("timer-rate", "ats2851_probe_timer_rate_sample"),
            Some("watchdog") => ("watchdog", "ats2851_probe_watchdog_api"),
            _ => anyhow::bail!(
                "--ram-probe expects hello, cpu, exception, irq, irq-routing, hci, layout, sram-check, uart, adc, adc-fifo, adc-setup, adc-stream, nor, nor-capture, nor-compare, nor-mapping, bond-journal, radio-clock, controller-config, sbc-bench, timer, timer-rate or watchdog"
            ),
        };
        Ok(Self { entry, probe: Some(probe) })
    }

    fn extensions(&self) -> &'static [(&'static str, &'static str)] {
        match self.probe {
            None => &MODULE_EXTENSIONS,
            Some("adc") => &ADC_EXTENSIONS,
            Some("adc-fifo") => &ADC_FIFO_EXTENSIONS,
            Some("adc-stream") => &ADC_STREAM_EXTENSIONS,
            Some("controller-config") => &CONTROLLER_CONFIG_EXTENSIONS,
            Some("layout") => &LAYOUT_EXTENSIONS,
            Some("nor") => &NOR_EXTENSIONS,
            Some("nor-capture") => &NOR_CAPTURE_EXTENSIONS,
            Some("timer-rate") => &TIMER_RATE_EXTENSIONS,
            Some(_) => &[],
        }
    }
}

pub fn cmd(args: &mut Args) -> Result<String> {
    let audio = args.flag("audio");
    let peer = args.flag("peer");
    let peer_mips = args.flag("peer-mips");
    let peer_bluez = args.flag("peer-bluez");
    let runtime_check = args.flag("check-runtime");
    let ram_image = args.flag("ram-image");
    let xip_image = args.flag("xip-image");
    let external_bonds = args.flag("external-bonds");
    let ram_probe = args.flag_or_value("ram-probe");
    let ram_base = args.flag_or_value("ram-base");
    let ram_bytes = args.flag_or_value("ram-bytes");
    let flash_base = args.flag_or_value("flash-base");
    let flash_bytes = args.flag_or_value("flash-bytes");
    let h4_socket = args.flag_or_value("h4-socket");
    let adapter = args.flag_or_value("adapter");
    let sample_rate = args.flag_or_value("sample-rate");
    let emulate = args.flag("mips");
    let verbose = args.flag("verbose");
    ensure!(
        args.next_positional().is_none()
            && [audio, peer, peer_mips, peer_bluez, runtime_check, ram_image, xip_image]
                .into_iter()
                .filter(|mode| *mode)
                .count()
                <= 1
            && (ram_image || xip_image || (ram_base.is_none() && ram_bytes.is_none()))
            && (ram_image || ram_probe.is_none())
            && (!external_bonds || xip_image)
            && (xip_image || (flash_base.is_none() && flash_bytes.is_none()))
            && (peer_bluez
                || (h4_socket.is_none()
                    && adapter.is_none()
                    && sample_rate.is_none()
                    && !emulate
                    && !verbose)),
        "usage: cargo xtask bt-controller [--audio|--peer|--peer-mips|--peer-bluez --adapter PATH --h4-socket PATH [--sample-rate 44100|48000] [--mips] [--verbose]|--check-runtime|--ram-image [--ram-probe NAME] --ram-base ADDRESS --ram-bytes BYTES|--xip-image [--external-bonds] --flash-base ADDRESS --flash-bytes BYTES --ram-base ADDRESS --ram-bytes BYTES]"
    );
    let target = util::out_dir().join("ats2851");
    if ram_image || xip_image {
        let base = num(&ram_base.flatten().context("image build requires --ram-base ADDRESS")?)?;
        let bytes = num(&ram_bytes.flatten().context("image build requires --ram-bytes BYTES")?)?;
        let program = RamProgram::select(ram_probe)?;
        if xip_image {
            let flash = Window {
                base: num(&flash_base.flatten().context("--xip-image requires --flash-base ADDRESS")?)?,
                bytes: num(&flash_bytes.flatten().context("--xip-image requires --flash-bytes BYTES")?)?,
            };
            return build_xip_image(&target, flash, Window { base, bytes }, &program, external_bonds)
                .map(|image| image.summary);
        }
        return build_ram_image(&target, base, bytes, &program).map(|image| image.summary);
    }
    if runtime_check {
        return check_runtime(&target);
    }
    if peer_bluez {
        let adapter = adapter.flatten().context("--peer-bluez requires --adapter PATH")?;
        let h4_socket = h4_socket.flatten().context("--peer-bluez requires --h4-socket PATH")?;
        let sample_rate = sample_rate.as_ref().map_or(Some("44100"), |rate| rate.as_deref());
        let sample_rate = sample_rate
            .filter(|rate| matches!(*rate, "44100" | "48000"))
            .context("--sample-rate expects 44100 or 48000")?;
        return check_bluez(&target.join("avdtp"), &adapter, &h4_socket, sample_rate, emulate, verbose);
    }
    if peer || peer_mips {
        return check_peer(&target.join("avdtp"), peer_mips);
    }
    if audio {
        let target = target.join("audio");
        build(&target, audio)?;
        return check_audio(&target);
    }
    build(&target, audio)?;
    let input = read_hex(include_str!("../../fw-bt/fixtures/legacy-input.hex"))?;
    let expected = read_hex(include_str!("../../fw-bt/fixtures/legacy-output.hex"))?;
    compare(&mut host(&target), &input, &expected)?;
    compare(&mut mips(&target, "ats2851-probe"), &input, &expected)?;
    Ok(format!("host and MIPS32r2 QEMU matched all {} response bytes", expected.len()))
}

fn check_peer(target: &Path, emulate: bool) -> Result<String> {
    let workspace = util::root().join("fw-bt");
    let peer = build_peer(target, emulate)?;
    for sample_rate in ["44100", "48000"] {
        util::run(
            Command::new("python3")
                .arg("-B")
                .arg(workspace.join("tests/bumble_avdtp.py"))
                .args(["--sample-rate", sample_rate])
                .arg(peer.get_program())
                .args(peer.get_args()),
        )?;
    }
    let platform = if emulate { "MIPS32r2 QEMU" } else { "host" };
    Ok(format!("virtual Classic peer passed at 44.1 and 48 kHz on {platform}"))
}

fn check_runtime(target: &Path) -> Result<String> {
    let program = RamProgram::select(None)?;
    let bond_journal = RamProgram::select(Some(Some("bond-journal".into())))?;
    let nor_capture = RamProgram::select(Some(Some("nor-capture".into())))?;
    let ram = build_ram_image(target, 0x0100_0000, 0x2_0000, &program)?;
    let flash = Window { base: 0x0140_0000, bytes: 0x2_0000 };
    let writable = Window { base: 0x0180_0000, bytes: 0x200 };
    let xip = build_xip_image(target, flash, writable, &program, false)?;
    let compact = build_xip_image(target, flash, writable, &program, true)?;
    let journal = build_ram_image(target, 0x01a0_0000, 0x2000, &bond_journal)?;
    let capture = build_ram_image(target, 0x0100_0000, 0x1000, &nor_capture)?;
    util::run(
        Command::new("python3")
            .env("CCACHE_DISABLE", "1")
            .arg(util::root().join("tools/ats2851-toolchain/runtime-check.py"))
            .args([ram.elf, xip.elf, journal.elf])
            .arg("--external-bonds")
            .arg(compact.elf)
            .arg("--nor-capture")
            .arg(capture.elf),
    )?;
    Ok("RAM and XIP runtime, bond journal and standalone NOR capture passed in QEMU".into())
}

fn build_peer(target: &Path, emulate: bool) -> Result<Command> {
    if emulate {
        build_mips(target, &["--example", "avdtp_peer"], true)?;
        Ok(mips(target, "examples/avdtp_peer"))
    } else {
        Ok(Command::new(build_host_peer(target)?))
    }
}

fn build_host_peer(target: &Path) -> Result<std::path::PathBuf> {
    util::run(
        util::nightly_cargo(TOOLCHAIN)
            .current_dir(util::root().join("fw-bt"))
            .args(["build", "--locked", "--example", "avdtp_peer", "--target-dir"])
            .arg(target),
    )?;
    Ok(target.join("debug/examples/avdtp_peer"))
}

fn check_bluez(
    target: &Path,
    adapter: &str,
    h4_socket: &str,
    sample_rate: &str,
    emulate: bool,
    verbose: bool,
) -> Result<String> {
    let peer = build_peer(target, emulate)?;
    let mut command = Command::new("python3");
    command.arg("-B").arg(util::root().join("fw-bt/tests/bluez_a2dp.py")).args([
        "--adapter",
        adapter,
        "--h4-socket",
        h4_socket,
        "--sample-rate",
        sample_rate,
    ]);
    if verbose {
        command.arg("--verbose");
    }
    util::run(command.arg(peer.get_program()).args(peer.get_args()))?;
    let platform = if emulate { "MIPS32r2 QEMU" } else { "host" };
    Ok(format!("virtual BlueZ Classic peer passed on {platform} at {sample_rate} Hz"))
}

fn build(target: &Path, audio: bool) -> Result<()> {
    let mut host_build = util::nightly_cargo(TOOLCHAIN);
    host_build
        .current_dir(util::root().join("fw-bt"))
        .args(["build", "--locked", "--release", "--bin", "ats2851-replay", "--target-dir"])
        .arg(target);
    if audio {
        host_build.args(["--features", "audio-check"]);
    }
    util::run(&mut host_build)?;
    let features = if audio { "qemu-user,audio-check" } else { "qemu-user" };
    build_mips(target, &["--features", features, "--bin", "ats2851-probe"], audio)
}

fn build_mips(target: &Path, artifact: &[&str], stack_sizes: bool) -> Result<()> {
    let mut mips_build = mips_build(target, artifact);
    mips_build.args(["-C", "link-arg=-e_start"]);
    if stack_sizes {
        mips_build.args(["-Z", "emit-stack-sizes"]);
    }
    util::run(&mut mips_build)
}

fn mips_build(target: &Path, artifact: &[&str]) -> Command {
    let mut mips_build = util::nightly_cargo(TOOLCHAIN);
    mips_build
        .current_dir(util::root().join("fw-bt"))
        .args([
            "rustc",
            "--locked",
            "--release",
            "-Z",
            "build-std=core",
            "-Z",
            "build-std-features=compiler-builtins-mem",
            "--target",
            TARGET,
            "--no-default-features",
        ])
        .args(artifact)
        .arg("--target-dir")
        .arg(target)
        .args(["--", "-C", "target-cpu=mips32r2"]);
    mips_build
}

#[derive(Debug)]
struct BuiltImage {
    elf: PathBuf,
    summary: String,
}

struct ModuleBuild {
    packed_boot: Vec<u8>,
    bond_build_id: [u8; 16],
}

fn build_ram_image(target: &Path, base: u32, bytes: u32, program: &RamProgram) -> Result<BuiltImage> {
    let window = Window { base, bytes };
    window.physical_range().context("invalid RAM image slot")?;
    if program.probe == Some("exception") {
        ensure!(
            (0x8000_0000..0xc000_0000).contains(&base),
            "the exception image slot must be wholly in MIPS kseg0 or kseg1"
        );
    }

    let module_build = matches!(program.probe, None | Some("bond-journal"))
        .then(|| prepare_module_build(target))
        .transpose()?;
    let target = match program.probe {
        None => target.join(format!("ram-{base:08x}-{bytes:08x}")),
        Some(probe) => target.join(format!("ram-{probe}-{base:08x}-{bytes:08x}")),
    };
    let elf = link_image(&target, window, None, program, module_build.as_ref(), false)?;
    let elf_data = fs::read(&elf).with_context(|| format!("read {}", elf.display()))?;
    let (points, data) = flat_ram_image(&elf_data, window, program)?;
    let bin = elf.with_extension("bin");
    write_image(&bin, &data)?;
    let summary = format!(
        "RAM image {} bytes at {base:#010x}, {}, {} bytes free in image slot{}\nELF {}\nBIN {}",
        data.len(),
        points.entry_at(base),
        bytes as usize - data.len(),
        points.extensions_at(base),
        elf.display(),
        bin.display(),
    );
    Ok(BuiltImage { elf, summary })
}

#[derive(Clone, Copy)]
struct Window {
    base: u32,
    bytes: u32,
}

impl Window {
    fn physical_range(self) -> Result<Range<u64>> {
        ensure!(
            self.base.is_multiple_of(16) && self.bytes != 0,
            "image windows need aligned bases and positive sizes"
        );
        let base = u64::from(self.base);
        let end = base + u64::from(self.bytes);
        let (bias, limit) = match self.base {
            0..=0x7fff_ffff => (0, 0x8000_0000),
            0x8000_0000..=0x9fff_ffff => (0x8000_0000, 0xa000_0000),
            0xa000_0000..=0xbfff_ffff => (0xa000_0000, 0xc000_0000),
            _ => (0, 1 << 32),
        };
        ensure!(end <= limit, "image window crosses a MIPS address segment");
        Ok(base - bias..end - bias)
    }
}

fn build_xip_image(
    target: &Path,
    flash: Window,
    ram: Window,
    program: &RamProgram,
    external_bonds: bool,
) -> Result<BuiltImage> {
    let code = flash.physical_range()?;
    let writable = ram.physical_range()?;
    ensure!(code.end <= writable.start || writable.end <= code.start, "flash and RAM windows overlap");
    let module_build = prepare_module_build(target)?;
    let mode = if external_bonds { "xip-external-bonds" } else { "xip" };
    let target = target
        .join(format!("{mode}-{:08x}-{:08x}-{:08x}-{:08x}", flash.base, flash.bytes, ram.base, ram.bytes));
    let elf = link_image(&target, ram, Some(flash), program, Some(&module_build), external_bonds)?;
    let elf_data = fs::read(&elf).with_context(|| format!("read {}", elf.display()))?;
    let XipImage { points, data, ram_source, ram_copy, ram_resident } =
        flat_xip_image(&elf_data, flash, ram, program)?;
    let bin = elf.with_extension("flash.bin");
    write_image(&bin, &data)?;
    let persistence =
        if external_bonds { "\nPersistence requires the matching bond-journal RAM image" } else { "" };
    let summary = format!(
        "Flash image {} bytes at {:#010x}, {}{}\nWritable RAM {ram_resident} bytes at {:#010x}\nRAM initialization: copy {ram_copy} bytes from {ram_source:#010x}, zero the following {} bytes{persistence}\nELF {}\nBIN {}",
        data.len(),
        flash.base,
        points.entry_at(flash.base),
        points.extensions_at(flash.base),
        ram.base,
        ram_resident - ram_copy,
        elf.display(),
        bin.display(),
    );
    Ok(BuiltImage { elf, summary })
}

fn link_image(
    target: &Path,
    ram: Window,
    flash: Option<Window>,
    program: &RamProgram,
    module_build: Option<&ModuleBuild>,
    external_bonds: bool,
) -> Result<PathBuf> {
    let script = util::root().join(if flash.is_some() { "fw-bt/link/xip.ld" } else { "fw-bt/link/ram.ld" });
    let mut build = mips_build(target, &["--features", "ram-probe", "--bin", "ats2851-probe"]);
    build.args([
        "-C",
        &format!("link-arg=--entry={}", program.entry),
        "-C",
        &format!("link-arg=-T{}", script.display()),
        "-C",
        &format!("link-arg=--defsym=ATS2851_RAM_BASE={}", ram.base),
        "-C",
        &format!("link-arg=--defsym=ATS2851_RAM_BYTES={}", ram.bytes),
        "-C",
        "link-arg=-zmax-page-size=4096",
    ]);
    if let Some(flash) = flash {
        build.args([
            "--cfg",
            "ats2851_xip",
            "-C",
            &format!("link-arg=--undefined={XIP_START}"),
            "-C",
            &format!("link-arg=--defsym=ATS2851_FLASH_BASE={}", flash.base),
            "-C",
            &format!("link-arg=--defsym=ATS2851_FLASH_BYTES={}", flash.bytes),
        ]);
    }
    for (_, symbol) in program.extensions() {
        build.args(["-C", &format!("link-arg=--undefined={symbol}")]);
    }
    if external_bonds {
        build.args(["--cfg", "ats2851_external_bonds"]);
    }
    if let Some(module_build) = module_build {
        let scratch = BuildScratch::new(target)?;
        let build_id = scratch.0.join("bond-build-id");
        fs::write(&build_id, module_build.bond_build_id)
            .with_context(|| format!("write {}", build_id.display()))?;
        build.env("ATS2851_BOND_BUILD_ID", &build_id).args(["--cfg", "ats2851_bond_build_id"]);
        if program.probe.is_none() {
            let boot = scratch.0.join("module-boot.packed");
            fs::write(&boot, &module_build.packed_boot)
                .with_context(|| format!("write {}", boot.display()))?;
            build.env("ATS2851_PACKED_BOOT", &boot).args(["--cfg", "ats2851_packed_boot"]);
        }
        util::run(&mut build)?;
    } else {
        util::run(&mut build)?;
    }

    Ok(target.join(TARGET).join("release/ats2851-probe"))
}

fn write_image(path: &Path, data: &[u8]) -> Result<()> {
    let scratch = BuildScratch::new(path.parent().context("image output has no parent directory")?)?;
    let part = scratch.0.join("image.part");
    fs::write(&part, data)
        .and_then(|()| fs::rename(&part, path))
        .with_context(|| format!("write {}", path.display()))
}

struct BuildScratch(PathBuf);

impl BuildScratch {
    fn new(parent: &Path) -> Result<Self> {
        fs::create_dir_all(parent)?;
        let instant = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        for attempt in 0..=u32::MAX {
            let path = parent.join(format!(".build-{}-{instant}-{attempt}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
            }
        }
        Err(anyhow!("could not reserve a build directory in {}", parent.display()))
    }
}

impl Drop for BuildScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn prepare_module_build(target: &Path) -> Result<ModuleBuild> {
    // The pre-link object has the same target, features and library types
    // as the runtime and journal, independent of their slot addresses.
    let target = target.join("module-boot-template");
    let scratch = BuildScratch::new(&target)?;
    let path = scratch.0.join("module-boot.o");
    let mut build = mips_build(&target, &["--features", "ram-probe", "--bin", "ats2851-probe"]);
    build.args(["-C", "link-arg=--entry=ats2851_probe_hello", &format!("--emit=obj={}", path.display())]);
    util::run(&mut build)?;
    let data = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let file = object::File::parse(&*data)?;
    ensure!(
        file.architecture() == Architecture::Mips
            && file.is_little_endian()
            && file.kind() == ObjectKind::Relocatable,
        "unexpected boot template object"
    );
    let section = file.section_by_name(".ats2851_boot").context("missing module boot section")?;
    let template =
        file.symbol_by_name("ats2851_module_boot_template").context("missing module boot value")?;
    let raw = section.data()?;
    ensure!(
        template.section_index() == Some(section.index())
            && template.address() == section.address()
            && template.size() == raw.len() as u64,
        "unexpected placement of module boot value"
    );
    ensure!(section.relocations().next().is_none(), "module boot value contains address relocations");
    ensure!(
        !raw.is_empty() && raw.len() <= usize::from(u16::MAX) + 1,
        "module boot value exceeds packed offsets"
    );

    let mut packed = (raw.len() as u32).to_le_bytes().to_vec();
    // Represent only nonzero bytes. The firmware clears the whole
    // destination before applying the ordered (offset, byte) records.
    for (index, &byte) in raw.iter().enumerate() {
        if byte != 0 {
            packed.extend_from_slice(&(index as u16).to_le_bytes());
            packed.push(byte);
        }
    }
    // The object includes the compiled operations that access the shared
    // Rust state, so changes to their offsets also change the build ID.
    let mut bond_build_id = [0; 16];
    bond_build_id.copy_from_slice(&Sha256::digest(&data)[..16]);
    Ok(ModuleBuild { packed_boot: packed, bond_build_id })
}

struct EntryPoints {
    entry: u64,
    extensions: Vec<(&'static str, u64)>,
}

impl EntryPoints {
    fn entry_at(&self, base: u32) -> String {
        format!("entry {:#010x} (offset {:#x})", self.entry, self.entry - u64::from(base))
    }

    fn extensions_at(&self, base: u32) -> String {
        self.extensions
            .iter()
            .map(|(label, address)| {
                format!("\n{label} entry {address:#010x} (offset {:#x})", address - u64::from(base))
            })
            .collect()
    }

    fn validate(&self, code: &[Range<u64>]) -> Result<()> {
        let mut entries =
            std::iter::once(self.entry).chain(self.extensions.iter().map(|(_, address)| *address));
        ensure!(
            entries.all(|address| address.is_multiple_of(4) && code.iter().any(|range| range.contains(&address))),
            "image entries must point to file-backed MIPS code"
        );
        Ok(())
    }
}

fn image_entries<'elf>(file: &impl Object<'elf>, program: &RamProgram) -> Result<EntryPoints> {
    ensure!(
        file.architecture() == Architecture::Mips
            && file.is_little_endian()
            && file.kind() == ObjectKind::Executable,
        "expected an executable little-endian MIPS ELF"
    );
    let entry = file.entry();
    let api = file.symbol_by_name(program.entry).with_context(|| format!("missing {}", program.entry))?;
    ensure!(api.address() == entry, "ELF entry does not point to {}", program.entry);
    let mut extensions = Vec::new();
    for &(label, symbol) in program.extensions() {
        let api = file.symbol_by_name(symbol).with_context(|| format!("missing {symbol}"))?;
        extensions.push((label, api.address()));
    }

    Ok(EntryPoints { entry, extensions })
}

fn append_segment(image: &mut Vec<u8>, window: Window, address: u64, mem: u64, data: &[u8]) -> Result<()> {
    let offset = address.checked_sub(window.base.into()).context("load segment is below the image window")?;
    let end = offset.checked_add(mem).context("load segment range overflows")?;
    ensure!(offset >= image.len() as u64, "overlapping or unsorted load segments");
    ensure!(end <= window.bytes.into(), "load segment exceeds the image window");
    ensure!(data.len() as u64 <= mem, "load segment file size exceeds its memory size");
    image.resize(end as usize, 0);
    image[offset as usize..offset as usize + data.len()].copy_from_slice(data);
    Ok(())
}

fn flat_ram_image(elf: &[u8], window: Window, program: &RamProgram) -> Result<(EntryPoints, Vec<u8>)> {
    let file = object::File::parse(elf)?;
    let points = image_entries(&file, program)?;
    let mut image = Vec::new();
    let mut code_ranges = Vec::new();
    for segment in file.segments().filter(|segment| segment.size() != 0) {
        let address = segment.address();
        let data = segment.data()?;
        append_segment(&mut image, window, address, segment.size(), data)?;
        if matches!(segment.flags(), SegmentFlags::Elf { p_flags } if p_flags & object::elf::PF_X != 0) {
            code_ranges.push(address..address + data.len() as u64);
        }
    }
    points.validate(&code_ranges)?;
    Ok((points, image))
}

struct XipImage {
    points: EntryPoints,
    data: Vec<u8>,
    ram_source: u32,
    ram_copy: u32,
    ram_resident: u32,
}

fn flat_xip_image(bytes: &[u8], flash: Window, ram: Window, program: &RamProgram) -> Result<XipImage> {
    let file = ElfFile32::<LittleEndian>::parse(bytes)?;
    let mut points = image_entries(&file, program)?;
    let symbol_address = |name| {
        file.symbol_by_name(name).map(|symbol| symbol.address()).with_context(|| format!("missing {name}"))
    };
    points.extensions.push(("XIP startup", symbol_address(XIP_START)?));
    let mut image = Vec::new();
    let mut code_ranges = Vec::new();
    let mut writable = None;
    for segment in file.elf_program_headers() {
        if segment.p_type(LittleEndian) != elf::PT_LOAD || segment.p_memsz(LittleEndian) == 0 {
            continue;
        }
        let address = segment.p_vaddr(LittleEndian);
        let load = segment.p_paddr(LittleEndian);
        let mem = segment.p_memsz(LittleEndian);
        let size = segment.p_filesz(LittleEndian);
        let flags = segment.p_flags(LittleEndian);
        let data = segment.data(LittleEndian, bytes).map_err(|()| anyhow!("invalid XIP segment data"))?;
        if flags & elf::PF_W != 0 {
            ensure!(flags & elf::PF_X == 0, "writable XIP segment is executable");
            ensure!(address == ram.base && mem <= ram.bytes && size <= mem, "invalid XIP RAM placement");
            ensure!(writable.replace((load, size, mem)).is_none(), "expected one writable XIP segment");
        } else {
            ensure!(load == address && mem == size, "flash-resident segment needs file-backed code or data");
            if flags & elf::PF_X != 0 {
                code_ranges.push(u64::from(address)..u64::from(address) + u64::from(mem));
            }
        }
        if !data.is_empty() {
            append_segment(&mut image, flash, load.into(), size.into(), data)?;
        }
    }
    let (ram_source, ram_copy, ram_resident) = writable.context("missing writable XIP segment")?;
    let ram_base = u64::from(ram.base);
    for (symbol, address) in [
        ("ATS2851_FLASH_BASE", u64::from(flash.base)),
        ("__ats2851_xip_flash_end", u64::from(flash.base) + image.len() as u64),
        ("__ats2851_xip_ram_base", ram_base),
        ("__ats2851_xip_copy_source", u64::from(ram_source)),
        ("__ats2851_xip_copy_end", ram_base + u64::from(ram_copy)),
        ("__ats2851_xip_ram_end", ram_base + u64::from(ram_resident)),
    ] {
        ensure!(symbol_address(symbol)? == address, "XIP symbol {symbol} disagrees with the loadable image");
    }
    points.validate(&code_ranges)?;
    Ok(XipImage { points, data: image, ram_source, ram_copy, ram_resident })
}

fn host(target: &Path) -> Command {
    Command::new(target.join("release/ats2851-replay"))
}

fn mips(target: &Path, executable: &str) -> Command {
    let mut command = Command::new("qemu-mipsel-static");
    command.args(["-cpu", "24Kc"]).arg(target.join(TARGET).join("release").join(executable));
    command
}

fn read_hex(hex: &str) -> Result<Vec<u8>> {
    hex.split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).with_context(|| format!("invalid fixture byte {byte}")))
        .collect()
}

fn process(command: &mut Command, input: &[u8]) -> Result<Vec<u8>> {
    let what = format!("{command:?}");
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("start {what}"))?;
    let mut stdin = child.stdin.take().context("replay stdin")?;
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input));
        let output = child.wait_with_output()?;
        let written = writer.join().map_err(|_| anyhow!("write to {what} panicked"))?;
        ensure!(
            output.status.success(),
            "{what} exited with {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        written.with_context(|| format!("write to {what}"))?;
        Ok(output.stdout)
    })
}

fn compare(command: &mut Command, input: &[u8], expected: &[u8]) -> Result<()> {
    let actual = process(command, input)?;
    ensure!(
        actual == expected,
        "{command:?} returned different UART bytes\nexpected {:02x?}\nreceived {:02x?}",
        expected,
        actual
    );
    Ok(())
}

fn check_audio(target: &Path) -> Result<String> {
    const PCM_FRAMES: usize = 4096;
    let mut summary = Vec::new();
    for (rate, frame_size, frame_format, bitpool) in [(44_100u32, 119, 0xbd, 53), (48_000, 115, 0xfd, 51)] {
        let mut input = rate.to_be_bytes().to_vec();
        let original: Vec<[i16; 2]> = (0..PCM_FRAMES)
            .map(|frame| {
                let time = frame as f64 / f64::from(rate);
                let left = (std::f64::consts::TAU * 701.0 * time).sin() * 12_000.0;
                let right = (std::f64::consts::TAU * 1429.0 * time).sin() * 7_000.0;
                [left as i16, right as i16]
            })
            .collect();
        input.extend(original.iter().flatten().flat_map(|sample| sample.to_le_bytes()));
        let native = process(&mut host(target), &input)?;
        let emulated = process(&mut mips(target, "ats2851-probe"), &input)?;
        ensure!(native == emulated, "host and MIPS produced different audio bytes at {rate} Hz");

        let sbc = extract_sbc(&emulated, frame_size, frame_format, bitpool)?;
        ensure!(sbc.len() == frame_size * (PCM_FRAMES / 128), "incorrect SBC frame count at {rate} Hz");
        let decoded = process(
            Command::new("ffmpeg").args([
                "-v",
                "error",
                "-xerror",
                "-f",
                "sbc",
                "-i",
                "pipe:0",
                "-c:a",
                "pcm_s16le",
                "-f",
                "s16le",
                "pipe:1",
            ]),
            &sbc,
        )?;
        let ratio = verify_channels(&original, &decoded).with_context(|| format!("decode at {rate} Hz"))?;
        summary.push(format!("{rate} Hz: {} replay bytes, stereo correlation {ratio:.6}", emulated.len()));
    }
    Ok(format!("host and MIPS32r2 QEMU matched, FFmpeg decoded both streams\n{}", summary.join("\n")))
}

fn extract_sbc(mut packets: &[u8], frame_size: usize, format: u8, bitpool: u8) -> Result<Vec<u8>> {
    let mut sbc = Vec::new();
    let mut sequence = 0xfffcu16;
    let mut timestamp = 0xffff_fe00u32;
    while !packets.is_empty() {
        let (length, rest) = packets.split_first_chunk::<2>().context("missing packet length")?;
        let length = usize::from(u16::from_be_bytes(*length));
        let (packet, rest) = rest.split_at_checked(length).context("truncated media packet")?;
        packets = rest;
        let (header, frames) = packet.split_first_chunk::<13>().context("truncated media header")?;
        let count = header[12];
        ensure!((1..=3).contains(&count) && length <= 400, "invalid SBC batch size or MTU");
        let mut expected = [0x80, 96, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, count];
        expected[2..4].copy_from_slice(&sequence.to_be_bytes());
        expected[4..8].copy_from_slice(&timestamp.to_be_bytes());
        ensure!(*header == expected, "wrong RTP header for sequence {sequence}");
        ensure!(frames.len() == usize::from(count) * frame_size, "wrong SBC payload length");
        ensure!(
            frames.chunks_exact(frame_size).all(|frame| frame.starts_with(&[0x9c, format, bitpool])),
            "wrong SBC frame header"
        );
        sbc.extend_from_slice(frames);
        sequence = sequence.wrapping_add(1);
        timestamp = timestamp.wrapping_add(u32::from(count) * 128);
    }
    Ok(sbc)
}

fn verify_channels(original: &[[i16; 2]], decoded: &[u8]) -> Result<f64> {
    ensure!(decoded.len() == original.len() * 4, "decoder returned an unexpected PCM length");
    let decoded: Vec<[i16; 2]> = decoded
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
        .collect();
    let reference = &original[256..original.len() - 256];
    let mut best = 0.0f64;
    for delay in 0..160 {
        let candidate = &decoded[256 + delay..256 + delay + reference.len()];
        let mut quality = 1.0f64;
        for channel in 0..2 {
            let (dot, power_in, power_out) = reference.iter().zip(candidate).fold(
                (0.0, 0.0, 0.0),
                |(dot, power_in, power_out), (input, output)| {
                    let a = f64::from(input[channel]);
                    let b = f64::from(output[channel]);
                    (dot + a * b, power_in + a * a, power_out + b * b)
                },
            );
            let gain = (power_out / power_in).sqrt();
            if !(0.8..=1.2).contains(&gain) {
                quality = 0.0;
                break;
            }
            quality = quality.min(dot / f64::sqrt(power_in * power_out));
        }
        best = best.max(quality);
    }
    ensure!(best > 0.95, "stereo content or channel order changed, correlation {best:.4}");
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-29. A flat RAM build accepted a slot that crossed from
    /// kseg0 into kseg1, where its load bytes stopped mapping contiguously.
    #[test]
    fn regress_ram_image_rejects_segment_crossing() {
        let target = std::env::current_exe().unwrap();
        for base in [0x7fff_fff0, 0x9fff_fff0, 0xbfff_fff0] {
            let program = RamProgram::select(Some(Some("hello".into()))).unwrap();
            let error = build_ram_image(&target, base, 0x1000, &program).unwrap_err();
            assert!(
                error.chain().any(|error| error.to_string() == "image window crosses a MIPS address segment"),
                "{base:#010x}: {error:#}"
            );
        }
    }
}
