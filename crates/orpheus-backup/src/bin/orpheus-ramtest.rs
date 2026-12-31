//! `orpheus-ramtest`: tests on a player with its original firmware, from
//! the player's memory only (`orpheus_host::ramtest`). The program holds no
//! code that could write the flash.

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use orpheus_host::flows::sha256_hex;
use orpheus_host::native::{find, wait_gone};
use orpheus_host::ramtest::{
    Images, Returned, Started, last_report, monitor_answers, monitor_link, return_to_rom, start_record,
};
use orpheus_host::transport::block_on;
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};
use orpheus_proto::layout::{NOR_SIZE, SECTOR};

#[path = "../player.rs"]
mod player;
use player::{STUCK, open, to_recovery};

const MONITOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/monitor.bin"));
const IMAGES: Images<'_> = Images {
    norread: include_bytes!(concat!(env!("OUT_DIR"), "/norread.bin")),
    ramtest: include_bytes!(concat!(env!("OUT_DIR"), "/ramtest.bin")),
    stage1: include_bytes!(concat!(env!("OUT_DIR"), "/stage1.bin")),
};
/// How long the connection is left alone, as a page is while its reader
/// thinks.
const IDLE: Duration = Duration::from_secs(20);

const HELP: &str = "\
orpheus-ramtest: tests from the player's memory (never writes its flash)

  sudo ./orpheus-ramtest [backup.bin]   the connection the web page needs;
                                        with a backup: also compare with it
  sudo ./orpheus-ramtest --boot         the new boot code (the first tests)

Connect the player over USB with its original firmware running (it shows up as
a disk), and unmount that disk first. It takes two or three minutes.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match args[..] {
        [] => connection(None),
        ["--boot"] => boot(),
        [file] if !file.starts_with('-') => connection(Some(file)),
        _ => {
            println!("{HELP}");
            std::process::exit(i32::from(!matches!(args[0], "-h" | "--help")));
        }
    };
    if let Err(e) = r {
        eprintln!("\nerror: {e:#}");
        eprintln!("Please send everything this program printed.");
        std::process::exit(1);
    }
}

fn built() -> Result<()> {
    let all = [MONITOR, IMAGES.ramtest, IMAGES.stage1, IMAGES.norread];
    if all.iter().any(|i| i.is_empty()) {
        bail!("this build has no test code in it: build it with `cargo xtask backup-tool`");
    }
    Ok(())
}

fn connection(backup: Option<&str>) -> Result<()> {
    built()?;
    let backup = backup.map(|f| std::fs::read(f).with_context(|| format!("read {f}"))).transpose()?;
    if backup.as_ref().is_some_and(|b| b.len() != NOR_SIZE as usize) {
        bail!("the backup file must have {NOR_SIZE} bytes");
    }
    to_recovery()?;
    let mut link = open()?;
    let bus = find(ADFU_VID, ADFU_PID).map(|d| d.id());
    println!("The player is in recovery mode. Nothing is written to its flash.");
    println!("Step 1: start the helper in the player's memory and read the whole flash through it.");
    let t0 = Instant::now();
    let mut last = u64::MAX;
    let chip = block_on(monitor_link(&mut link, MONITOR, IMAGES.norread, &mut |_, n, all| {
        let p = 100 * n / all;
        if p != last {
            last = p;
            print!("\r  {p} %");
            let _ = std::io::stdout().flush();
        }
    }));
    println!();
    let chip = chip.context(STUCK)?;
    println!("  read in {} s, SHA-256 {}", t0.elapsed().as_secs(), sha256_hex(&chip));
    let r = block_on(last_report(&mut link)).context(STUCK)?;
    let id = r.jedec.to_le_bytes();
    println!(
        "  flash chip ID {:02X} {:02X} {:02X}, status {:04X}: {}",
        id[0],
        id[1],
        id[2],
        r.status,
        if r.protected() { "write protection is ON" } else { "no write protection" }
    );
    if let Some(b) = backup {
        let s = SECTOR as usize;
        let differ: Vec<usize> =
            (0..b.len()).step_by(s).filter(|a| b[*a..a + s] != chip[*a..a + s]).collect();
        if differ.is_empty() {
            println!("  the same as your backup");
        } else {
            println!(
                "  {} of {} blocks differ from your backup, at {differ:x?} (the original firmware may keep settings there)",
                differ.len(),
                b.len() / s
            );
        }
    }
    println!("Step 2: leave the connection alone for {} s.", IDLE.as_secs());
    std::thread::sleep(IDLE);
    if !block_on(monitor_answers(&mut link)) {
        bail!("the helper answers no more after a pause. {STUCK}");
    }
    println!("Step 3: close the connection and open it again.");
    drop(link);
    std::thread::sleep(Duration::from_secs(2));
    let mut link = open().context(STUCK)?;
    if !block_on(monitor_answers(&mut link)) {
        bail!("the helper does not answer on a new connection. {STUCK}");
    }
    if find(ADFU_VID, ADFU_PID).map(|d| d.id()) != bus {
        bail!("the helper answers, but the player had left the bus in between. {STUCK}");
    }
    println!("All three steps passed: the player stayed connected the whole time.");
    println!("Step 4: restart the player.");
    block_on(link.reset());
    drop(link);
    if wait_gone(ADFU_VID, ADFU_PID, Duration::from_secs(20)) {
        println!("It left recovery mode. If its screen stays dark, unplug it and switch it on.");
    } else {
        println!("It is still in recovery mode. {STUCK}");
    }
    println!("Please send everything this program printed.");
    Ok(())
}

fn boot() -> Result<()> {
    built()?;
    to_recovery()?;
    let mut link = open()?;
    println!("The player is in recovery mode. Nothing is written to its flash.");
    println!("Test 1: starting the new boot code from memory.");
    println!(
        "{}",
        match block_on(start_record(&mut link, &IMAGES)).context(STUCK)? {
            Started::Yes =>
                "Test 1 passed: it ran, found no Orpheus, and brought the player back to recovery mode.",
            Started::NoTrace =>
                "Test 1 unclear: the player came back to recovery mode, but left no sign that the code ran.",
        }
    );
    println!("Test 2: does the connection survive a program that returns to the chip?");
    match block_on(return_to_rom(&mut link, &IMAGES)).context(STUCK)? {
        Returned::Yes { ipsr } => {
            println!("Test 2: yes, three times (mode {ipsr}).");
            println!("Done. Restarting the player.");
            block_on(link.reset());
            println!("If its screen stays dark, unplug it and switch it on.");
        }
        Returned::No => {
            println!("Test 2: no. That is a useful answer too, and nothing is broken.");
            println!("Done. {STUCK}");
        }
    }
    println!("Please send everything this program printed.");
    Ok(())
}
