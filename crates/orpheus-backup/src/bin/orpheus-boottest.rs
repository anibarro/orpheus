//! `orpheus-boottest`: Orpheus' boot record tried from the flash of a player
//! with its original firmware, and the original put back
//! (`orpheus_host::writetest`, `boot_*`). The only program of this package
//! that holds the boot record's writer.

use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use orpheus_host::adfu::Link;
use orpheus_host::native::{Nusb, wait_gone};
use orpheus_host::nor::{Payloads, Sector0Permit};
use orpheus_host::transport::block_on;
use orpheus_host::writetest::{Booted, boot_back, boot_put, boot_seen};
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};

#[path = "../player.rs"]
#[allow(dead_code)]
mod player;

const MONITOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/monitor.bin"));
const NORREAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norread.bin"));
const NORWRITE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norwrite.bin"));
const NORWRITE0: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norwrite0.bin"));
const STAGE1: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stage1.bin"));
const STAGE2: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stage2.bin"));

const HELP: &str = "\
orpheus-boottest: write Orpheus' boot record, restart the player with it, and
put the original boot record back from the backup.

  sudo ./orpheus-boottest --write-the-boot-record backup.bin
  sudo ./orpheus-boottest --put-back backup.bin     only the last step

The chip has no key that forces its recovery mode. If it starts the new boot
record and that hangs, the player does not start until its case is opened.
Keep the player connected until this program says that it is done.";

const P: Payloads<'static> = Payloads::Rom {
    monitor: Some(MONITOR),
    norread: NORREAD,
    norwrite: NORWRITE,
    norwrite0: Some(NORWRITE0),
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--write-the-boot-record", file] => run(file, true),
        ["--put-back", file] => run(file, false),
        _ => {
            println!("{HELP}");
            std::process::exit(i32::from(!args.iter().any(|a| a == "-h" || a == "--help")));
        }
    };
    if let Err(e) = done {
        eprintln!("\nerror: {e:#}");
        eprintln!("Leave the player connected and send everything this program printed.");
        std::process::exit(1);
    }
}

/// Print each new percentage.
fn shown() -> impl FnMut(&str, u64, u64) {
    let mut last = (String::new(), 0);
    move |what: &str, n: u64, all: u64| {
        let now = (what.to_string(), 100 * n / all.max(1));
        if now != last {
            print!("\r  {what}: {} %   ", now.1);
            let _ = std::io::stdout().flush();
            last = now;
        }
    }
}

/// Restart it; false if it stays in the mode it is in.
fn restart(mut link: Link<Nusb>) -> bool {
    println!("\nRestarting the player.");
    block_on(link.reset());
    drop(link);
    wait_gone(ADFU_VID, ADFU_PID, Duration::from_secs(20))
}

fn run(file: &str, put: bool) -> Result<()> {
    if [MONITOR, NORREAD, NORWRITE, NORWRITE0, STAGE1, STAGE2].iter().any(|i| i.is_empty()) {
        bail!("this build has no player code in it: build it with `cargo xtask backup-tool`");
    }
    let backup = std::fs::read(file).with_context(|| format!("read {file}"))?;
    // The flag on the command line is the owner's yes to this very step.
    let permit = Sector0Permit::new(&backup, true).context("the backup is not of the whole chip")?;
    player::to_recovery()?;
    let mut link = player::open()?;
    println!("The player is in recovery mode.");
    let mut seen = Ok(Booted::Yes);
    if put {
        block_on(boot_put(&mut link, &P, &backup, (STAGE1, STAGE2), &permit, &mut shown()))
            .context("the new boot record is not in place; if anything was written, --put-back undoes it")?;
        println!("\nThe new boot record is in place and was read back.");
        if !restart(link) {
            bail!("the player did not restart; the new boot record is in its flash: run --put-back");
        }
        link = player::open().context(
            "it did not come back after the restart. The new boot record is in its flash. Press the \
             reset pinhole once; if recovery mode appears, --put-back undoes it",
        )?;
        seen = block_on(boot_seen(&mut link, STAGE1, STAGE2));
        match &seen {
            Ok(Booted::Yes) => {
                println!("It started from the new boot record, found no Orpheus, and is in recovery mode.");
            }
            Ok(Booted::NotStarted) => {
                println!("It is in recovery mode, but the new boot record left no sign that it ran.");
            }
            Err(e) => println!("It is in recovery mode, but its memory could not be checked: {e:#}"),
        }
        println!("Putting the original boot record back.");
    }
    let n = block_on(boot_back(&mut link, &P, &backup, &permit, &mut shown()))
        .context("the original boot record may not be back: run --put-back, and do not unplug the player")?;
    println!("\nThe original is back ({n} blocks written): below 0x7e0000 the flash is as in the backup.");
    if !restart(link) {
        println!("It is still in recovery mode: unplug it, press the reset pinhole, and switch it on.");
    }
    if seen? == Booted::NotStarted {
        bail!("the chip did not start the new boot record");
    }
    println!("Passed.");
    Ok(())
}
