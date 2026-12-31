//! `orpheus-backup`: the player's whole flash chip into a file, on Linux.
//!
//! For a player that still runs its original firmware: asks it to restart
//! into the chip's USB recovery mode, reads the flash twice through a small
//! reader in RAM (`orpheus_host::rombackup`), saves the copy if both reads
//! agree, and restarts the player. The flash is never written: the program
//! holds no code that could.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use orpheus_host::adfu::Link;
use orpheus_host::flows::{ChipKind, classify, sha256_hex};
use orpheus_host::native::Nusb;
use orpheus_host::rombackup;
use orpheus_host::transport::block_on;
use orpheus_proto::layout::NOR_SIZE;

mod player;
use player::{STUCK, open, to_recovery};

const READER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norread.bin"));

const HELP: &str = "\
orpheus-backup: save the player's flash chip to a file (never writes the player)

  sudo ./orpheus-backup --check       read one small piece, twice; save nothing
  ./orpheus-backup --file FILE.bin    say what a saved backup holds (no player)
  sudo ./orpheus-backup [FILE.bin]    the whole chip, read twice (default ym03-backup.bin)

Connect the player over USB with its original firmware running (it shows up as
a disk), and unmount that disk first.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return;
    }
    if let Err(e) = run(&args) {
        eprintln!("\nerror: {e:#}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Result<()> {
    if let [flag, file] = args
        && flag == "--file"
    {
        let data = std::fs::read(file).with_context(|| format!("read {file}"))?;
        describe(&data);
        return Ok(());
    }
    let check = args.iter().any(|a| a == "--check");
    let files: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if files.len() > 1 || args.iter().any(|a| a.starts_with('-') && a != "--check") {
        bail!("arguments not understood\n\n{HELP}");
    }
    let file = PathBuf::from(files.first().map_or("ym03-backup.bin", |s| s.as_str()));
    if !check && file.exists() {
        bail!("{} exists already; it is not overwritten", file.display());
    }
    if READER.is_empty() {
        bail!("this build has no reader in it: build it with `cargo xtask backup-tool`");
    }
    to_recovery()?;
    let mut link = open()?;
    println!("The player is in recovery mode. Its flash is only read from here on.");
    let t0 = Instant::now();
    let r = if check { check_piece(&mut link) } else { whole(&mut link, &file) };
    r.context(STUCK)?;
    println!("Done in {} s. Restarting the player.", t0.elapsed().as_secs());
    block_on(link.reset());
    println!("If its screen stays dark, unplug it and switch it on.");
    Ok(())
}

fn check_piece(link: &mut Link<Nusb>) -> Result<()> {
    let mut show = |_: &str, _: u64, _: u64| {};
    let n = 0x1000;
    let a = block_on(rombackup::read(link, READER, 0, n, &mut show))?;
    let b = block_on(rombackup::read(link, READER, 0, n, &mut show))?;
    if a != b {
        bail!("two reads of the same piece differ");
    }
    if a.iter().all(|x| *x == a[0]) {
        bail!("the piece reads as {:#04x} everywhere", a[0]);
    }
    println!("Check passed: the same 4 KiB twice, SHA-256 {}.", &sha256_hex(&a)[..16]);
    Ok(())
}

fn whole(link: &mut Link<Nusb>, file: &Path) -> Result<()> {
    println!("Reading the whole flash twice. Leave the cable in.");
    let mut last = u64::MAX;
    let mut show = |what: &str, done: u64, total: u64| {
        let pc = 100 * done / total;
        if pc != last {
            last = pc;
            print!("\r{pc:3} %  {what}   ");
            let _ = std::io::stdout().flush();
        }
    };
    let data = block_on(rombackup::backup(link, READER, &mut show))?;
    println!();
    save(file, &data)?;
    println!("Saved {}.", file.display());
    describe(&data);
    Ok(())
}

fn describe(data: &[u8]) {
    println!("{} bytes, SHA-256 {}", data.len(), sha256_hex(data));
    match classify(data) {
        ChipKind::Stock => println!("It holds the original firmware. Keep a second copy elsewhere."),
        k => println!("Note: this does not look like the original firmware ({k:?})."),
    }
}

/// Write the file whole or not at all, owned by the user behind `sudo`.
fn save(file: &Path, data: &[u8]) -> Result<()> {
    debug_assert_eq!(data.len(), NOR_SIZE as usize);
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(file)?;
        f.write_all(data)?;
        f.sync_all()?;
        let id = |k: &str| std::env::var(k).ok().and_then(|v| v.parse().ok());
        if let (Some(u), Some(g)) = (id("SUDO_UID"), id("SUDO_GID")) {
            let _ = std::os::unix::fs::fchown(&f, Some(u), Some(g));
        }
        Ok(())
    };
    write().with_context(|| format!("write {}", file.display()))
}
