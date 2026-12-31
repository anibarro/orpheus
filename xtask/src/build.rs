//! Firmware and bring-up image builds (device workspace in `fw/`).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::args::Args;
use crate::buildstate;
use crate::util::{cargo, out_dir, root, run};

pub struct Built {
    pub elf: PathBuf,
    pub bin: PathBuf,
    pub load_addr: u32,
    pub size: usize,
}

/// Build package `pkg` (binary `bin`) in the device workspace and write the
/// flat image next to the ELF in `target/orpheus/` (RAM-only images).
pub fn build_fw(pkg: &str, bin: &str, release: bool, features: Option<&str>) -> Result<Built> {
    let building = buildstate::begin(bin, None)?;
    let elf = cargo_build(pkg, bin, release, features)?;
    let (bytes, load_addr) = flatten(&elf)?;
    let bin_path = out_dir().join(format!("{bin}.bin"));
    std::fs::write(&bin_path, &bytes)?;
    let elf_copy = out_dir().join(format!("{bin}.elf"));
    std::fs::copy(&elf, &elf_copy)?;
    building.done(buildstate::inputs(bin, release)?)?;
    Ok(Built { elf: elf_copy, bin: bin_path, load_addr, size: bytes.len() })
}

/// `cargo build` of package `pkg` (binary `bin`) in the device workspace;
/// returns the ELF cargo produced.
pub fn cargo_build(pkg: &str, bin: &str, release: bool, features: Option<&str>) -> Result<PathBuf> {
    run(&mut cargo_command(pkg, bin, release, features)?)?;
    Ok(crate::savedlink::profile_dir(release).join(bin))
}

/// The command of [`cargo_build`].
pub fn cargo_command(pkg: &str, bin: &str, release: bool, features: Option<&str>) -> Result<Command> {
    let fw = root().join("fw");
    let mut c = cargo();
    c.current_dir(&fw).args(["build", "--package", pkg, "--bin", bin]);
    if release {
        c.arg("--release");
    }
    if let Some(f) = features {
        c.args(["--features", f]);
    }
    // Short source paths in panic locations: they are linker-generated
    // strings in the resident image (≈ 14.6 KB with full paths). Cargo
    // concatenates this array with the rustflags of `fw/.cargo/config.toml`.
    let cargo_home = std::env::var("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cargo"));
    c.arg("--config").arg(format!(
        "target.thumbv7em-none-eabihf.rustflags=[\"--remap-path-prefix={}=o\",\"--remap-path-prefix={}=c\",\"--cfg\",\"{}\"]",
        root().display(),
        cargo_home.display(),
        crate::samebytes::MARK
    ));
    // Do not leak the host build's environment into the cross build.
    for (k, _) in std::env::vars() {
        if k.starts_with("CARGO_") && k != "CARGO_HOME" {
            c.env_remove(k);
        }
    }
    crate::samebytes::wrap(&mut c)?;
    Ok(c)
}

/// Flat binary of all loadable segments with file contents, from the lowest
/// physical address.
pub fn flatten(elf: &Path) -> Result<(Vec<u8>, u32)> {
    let data = std::fs::read(elf).with_context(|| format!("read {}", elf.display()))?;
    use object::read::elf::{ElfFile32, ProgramHeader};
    let file = ElfFile32::<object::Endianness>::parse(&*data)?;
    let endian = file.endian();
    let mut segs: Vec<(u64, &[u8])> = Vec::new();
    for ph in file.elf_program_headers() {
        if ph.p_type(endian) != object::elf::PT_LOAD {
            continue;
        }
        let d = ph.data(endian, &*data).map_err(|()| anyhow::anyhow!("bad segment"))?;
        if d.is_empty() {
            continue;
        }
        // Load (physical) address: differs from the run address for code
        // copied at run time (stage 2's trampoline).
        segs.push((u64::from(ph.p_paddr(endian)), d));
    }
    if segs.is_empty() {
        bail!("{}: no loadable data", elf.display());
    }
    segs.sort_by_key(|s| s.0);
    let base = segs[0].0;
    let end = segs.iter().map(|(a, d)| a + d.len() as u64).max().unwrap_or(base);
    if end - base > 8 * 1024 * 1024 {
        bail!("{}: segments span {:#x} bytes; wrong layout?", elf.display(), end - base);
    }
    let mut out = vec![0u8; (end - base) as usize];
    for (a, d) in segs {
        let o = (a - base) as usize;
        out[o..o + d.len()].copy_from_slice(d);
    }
    Ok((out, u32::try_from(base)?))
}

pub fn cmd_build(args: &mut Args) -> Result<String> {
    // The firmware is a paged image: cargo links pass 1, pagelink the rest
    // (target/orpheus/firmware.yfw, resident.bin, pages.bin, layout.json).
    let mut forwarded = vec!["--bin".to_string(), args.value("bin").unwrap_or_else(|| "firmware".into())];
    if args.flag("debug") {
        forwarded.push("--debug".into());
    }
    for key in ["features", "layout"] {
        if let Some(v) = args.value(key) {
            forwarded.push(format!("--{key}"));
            forwarded.push(v);
        }
    }
    let out = crate::pagelink::cmd(&mut Args::from_vec(forwarded))?;
    // The ymon payloads share the HAL and have small fixed regions: build
    // them too, so a HAL change that no longer fits fails here and not at
    // the next `dev stage` (2026-11-25: the profiler's vector overflowed
    // the NOR programmer's .bss by 232 B and staging failed).
    for p in PAYLOADS {
        build_fw(p, p, true, None)?;
    }
    Ok(format!("{out}; payloads {} ok", PAYLOADS.len()))
}

/// The RAM payloads (`fw/payloads/`): the NOR programmer under ymon, and
/// the reader and the two writers the boot ROM starts itself.
pub const PAYLOADS: [&str; 6] = [
    "payload-monitor",
    "payload-norprog",
    "payload-norread",
    "payload-norwrite",
    "payload-norwrite0",
    "payload-ramtest",
];

/// A payload the boot ROM starts, checked against its place in RAM.
pub(crate) fn rom_payload(name: &str) -> Result<Vec<u8>> {
    use orpheus_proto::{monitor, norread, norwrite};
    let p = build_fw(name, name, true, None)?;
    let (at, end) = match name {
        "payload-monitor" => (monitor::BASE, monitor::LOAD_END),
        "payload-norread" => (norread::LOAD, norread::ARGS),
        _ => (norwrite::LOAD, norwrite::LOAD_END),
    };
    if p.load_addr != at || p.load_addr as usize + p.size > end as usize {
        bail!("{name} lies at {:#x}+{:#x}", p.load_addr, p.size);
    }
    Ok(std::fs::read(&p.bin)?)
}

/// Stage 1 as the boot record sector 0 gets.
pub fn stage1() -> Result<Vec<u8>> {
    let b = build_fw("stage1", "stage1", true, None)?;
    if b.load_addr != orpheus_proto::bootrec::RUN {
        bail!("stage 1 links at {:#x}", b.load_addr);
    }
    let rec = orpheus_proto::bootrec::pack(&std::fs::read(&b.bin)?).context("stage 1 does not fit")?;
    Ok(rec.to_vec())
}

/// Stage 2's whole 1 KiB record with its sum.
pub fn stage2() -> Result<Vec<u8>> {
    let b = build_fw("stage2", "stage2", true, None)?;
    if b.load_addr != orpheus_proto::layout::STAGE2_LOAD {
        bail!("stage 2 links at {:#x}, expected 0x102400", b.load_addr);
    }
    let rec = orpheus_proto::bootrec::seal_stage2(&std::fs::read(&b.bin)?)
        .with_context(|| format!("stage 2 image invalid ({} bytes)", b.size))?;
    Ok(rec.to_vec())
}

/// `install-files`: everything an install needs besides the firmware, all
/// built from this repository, in `target/orpheus/install/`.
pub fn cmd_install_files(_args: &mut Args) -> Result<String> {
    let dir = out_dir().join("install");
    std::fs::create_dir_all(&dir)?;
    let mut out = String::from("ok,");
    for (name, data) in [
        ("monitor.bin", rom_payload("payload-monitor")?),
        ("norread.bin", rom_payload("payload-norread")?),
        ("norwrite.bin", rom_payload("payload-norwrite")?),
        ("norwrite0.bin", rom_payload("payload-norwrite0")?),
        ("ramtest.bin", rom_payload("payload-ramtest")?),
        ("stage1.bin", stage1()?),
        ("stage2.bin", stage2()?),
    ] {
        std::fs::write(dir.join(name), &data)?;
        out += &format!(" {name} {} B", data.len());
    }
    Ok(format!("{out} in {}", dir.display()))
}

/// `boot-emu`: run those very files on an emulated Cortex-M4 with a
/// simulated flash chip (`tests/boot/emu.py`; needs `pip install unicorn`).
/// `--compare FILE`: another stage 1 beside ours, from the same states.
pub fn cmd_boot_emu(args: &mut Args) -> Result<String> {
    let other = args.value("compare");
    cmd_install_files(args)?;
    let mut c = std::process::Command::new("python3");
    // The mask ROM's own code, where the owner's dump of it is at hand.
    let rom = crate::dev::DUMPS.join("rom.bin");
    if std::env::var_os("ORPHEUS_ROM").is_none() && rom.exists() {
        c.env("ORPHEUS_ROM", rom);
    }
    run(c.arg(root().join("tests/boot/emu.py")).arg(out_dir().join("install")).args(other))?;
    Ok("ok".into())
}

/// The backup program and the memory test (`orpheus-ramtest`), each with the
/// code it loads inside, static for a musl target
/// (`--target aarch64-unknown-linux-musl`: a Raspberry Pi).
pub fn cmd_backup_tool(args: &mut Args) -> Result<String> {
    let size = rom_payload("payload-norread")?.len();
    cmd_install_files(args)?;
    let files = out_dir().join("install");
    let mut c = cargo();
    c.current_dir(root()).args(["build", "--release", "--package", "orpheus-backup"]);
    c.args(["--config", "profile.release.strip=true"]).env("ORPHEUS_NORREAD", files.join("norread.bin"));
    c.env("ORPHEUS_MONITOR", files.join("monitor.bin")).env("ORPHEUS_NORWRITE", files.join("norwrite.bin"));
    c.env("ORPHEUS_RAMTEST", files.join("ramtest.bin")).env("ORPHEUS_STAGE1", files.join("stage1.bin"));
    c.env("ORPHEUS_STAGE2", files.join("stage2.bin")).env("ORPHEUS_NORWRITE0", files.join("norwrite0.bin"));
    let target = args.value("target");
    let mut dir = root().join("target");
    if let Some(t) = &target {
        c.args(["--target", t]);
        dir.push(t);
        if t.ends_with("-musl") {
            c.env(format!("CARGO_TARGET_{}_LINKER", t.to_uppercase().replace('-', "_")), "rust-lld");
        }
    }
    run(&mut c)?;
    let suffix = target.map_or(String::new(), |t| format!("-{t}"));
    let out = out_dir().join(format!("orpheus-backup{suffix}"));
    for name in
        ["orpheus-backup", "orpheus-ramtest", "orpheus-recovery", "orpheus-writetest", "orpheus-boottest"]
    {
        std::fs::copy(dir.join("release").join(name), out_dir().join(format!("{name}{suffix}")))?;
    }
    Ok(format!("ok, {} (reader {size} bytes)", out.display()))
}

pub fn cmd_bringup(args: &mut Args) -> Result<String> {
    let release = !args.flag("debug");
    let name = args.positional("bring-up image name")?;
    let b = build_bringup(&name, release)?;
    Ok(format!("ok, {} ({} bytes at {:#x})", b.bin.display(), b.size, b.load_addr))
}

pub fn build_bringup(name: &str, release: bool) -> Result<Built> {
    let pkg = format!("bringup-{name}");
    let b = build_fw(&pkg, &pkg, release, None)?;
    let max = orpheus_proto::mem::RAM_IMAGE_MAX as usize;
    if b.load_addr != orpheus_proto::mem::IMAGE_BASE {
        bail!("{pkg} loads at {:#x}, expected {:#x}", b.load_addr, orpheus_proto::mem::IMAGE_BASE);
    }
    if b.size > max {
        bail!("{pkg} is {} bytes; RAM images must stay below ymon ({max} bytes)", b.size);
    }
    Ok(b)
}
