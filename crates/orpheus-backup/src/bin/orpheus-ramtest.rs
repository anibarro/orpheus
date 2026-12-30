//! `orpheus-ramtest`: two tests on a player with its original firmware,
//! from the player's memory only (`orpheus_host::ramtest`). The program
//! holds no code that could write the flash.

use anyhow::{Context, Result, bail};
use orpheus_host::ramtest::{Images, Returned, Started, return_to_rom, start_record};
use orpheus_host::transport::block_on;

#[path = "../player.rs"]
mod player;
use player::{STUCK, open, to_recovery};

const IMAGES: Images<'_> = Images {
    norread: include_bytes!(concat!(env!("OUT_DIR"), "/norread.bin")),
    ramtest: include_bytes!(concat!(env!("OUT_DIR"), "/ramtest.bin")),
    stage1: include_bytes!(concat!(env!("OUT_DIR"), "/stage1.bin")),
};

const HELP: &str = "\
orpheus-ramtest: two tests from the player's memory (never writes its flash)

  sudo ./orpheus-ramtest

Connect the player over USB with its original firmware running (it shows up as
a disk), and unmount that disk first. It takes less than a minute.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        println!("{HELP}");
        std::process::exit(i32::from(!matches!(args[0].as_str(), "-h" | "--help")));
    }
    if let Err(e) = run() {
        eprintln!("\nerror: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    if IMAGES.ramtest.is_empty() || IMAGES.stage1.is_empty() || IMAGES.norread.is_empty() {
        bail!("this build has no test code in it: build it with `cargo xtask backup-tool`");
    }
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
