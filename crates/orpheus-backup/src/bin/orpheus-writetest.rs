//! `orpheus-writetest`: the first write on a player with its original
//! firmware: one empty block, written, checked and erased again, and a
//! rehearsal of the restore on 34 empty blocks, and Orpheus' start without its boot record
//! (`orpheus_host::writetest`). It holds the writer that cannot touch the
//! boot record or the original firmware's own data area.

use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use orpheus_host::adfu::Link;
use orpheus_host::native::{Nusb, wait_gone};
use orpheus_host::nor::Payloads;
use orpheus_host::ramtest::Images;
use orpheus_host::transport::block_on;
use orpheus_host::writetest::{AT, chain_put, chain_remove, chain_start, one_block, rehearse_restore};
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};

#[path = "../player.rs"]
#[allow(dead_code)]
mod player;

const MONITOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/monitor.bin"));
const NORREAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norread.bin"));
const NORWRITE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norwrite.bin"));

const RAMTEST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ramtest.bin"));
const STAGE1: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stage1.bin"));
const STAGE2: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stage2.bin"));

const HELP: &str = "\
orpheus-writetest: write empty blocks of the player's flash, check them, and
empty them again. Everything else must stay as it is.

  sudo ./orpheus-writetest --write-one-block backup.bin
  sudo ./orpheus-writetest --rehearse-restore backup.bin   (34 blocks, emptied
                                    by the installer's restore from the backup)

Orpheus' start without its boot record, in two parts:

  sudo ./orpheus-writetest --start-1 backup.bin      put its second stage in its
                                    empty place; the player restarts normally
  sudo ./orpheus-writetest --start-2 backup.bin      start it from memory, then
                                    empty the place again
  sudo ./orpheus-writetest --start-undo backup.bin   only empty the place

Keep the player connected until it says that it is done. If it is interrupted,
run it again: the blocks lie in a part that the original firmware leaves empty.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, file] = &args[..] else {
        println!("{HELP}");
        std::process::exit(i32::from(!args.iter().any(|a| a == "-h" || a == "--help")));
    };
    let done = match flag.as_str() {
        "--write-one-block" => run(file, false),
        "--rehearse-restore" => run(file, true),
        "--start-1" => start_put(file),
        "--start-2" => start_try(file, true),
        "--start-undo" => start_try(file, false),
        _ => {
            println!("{HELP}");
            std::process::exit(1);
        }
    };
    if let Err(e) = done {
        eprintln!("\nerror: {e:#}");
        eprintln!("Leave the player connected and send everything this program printed.");
        std::process::exit(1);
    }
}

/// The backup, the player in recovery mode, and its code.
fn begin(file: &str) -> Result<(Vec<u8>, Link<Nusb>, Payloads<'static>)> {
    if [MONITOR, NORREAD, NORWRITE, RAMTEST, STAGE1, STAGE2].iter().any(|i| i.is_empty()) {
        bail!("this build has no player code in it: build it with `cargo xtask backup-tool`");
    }
    let backup = std::fs::read(file).with_context(|| format!("read {file}"))?;
    player::to_recovery()?;
    let link = player::open()?;
    println!("The player is in recovery mode.");
    let p = Payloads::Rom { monitor: Some(MONITOR), norread: NORREAD, norwrite: NORWRITE, norwrite0: None };
    Ok((backup, link, p))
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

fn restart(mut link: Link<Nusb>) {
    println!("Restarting the player.");
    block_on(link.reset());
    drop(link);
    if !wait_gone(ADFU_VID, ADFU_PID, Duration::from_secs(20)) {
        println!("It is still in recovery mode: unplug it, press the reset pinhole, and switch it on.");
    }
}

fn run(file: &str, rehearse: bool) -> Result<()> {
    let (backup, mut link, p) = begin(file)?;
    println!("Testing from the block at {AT:#x}.");
    if rehearse {
        let n = block_on(rehearse_restore(&mut link, &p, &backup, &mut shown()))?;
        println!("\nPassed: {n} blocks were filled, and the restore brought the backup back.");
    } else {
        block_on(one_block(&mut link, &p, &backup, &mut shown()))?;
        println!("\nPassed: the block was written, read back and erased.");
    }
    println!("Below 0x7e0000 the flash is as in the backup; the original firmware's own area");
    println!("above it is as it was before the test (it may differ from the backup).");
    restart(link);
    Ok(())
}

/// Part 1: stage 2 in its place, then the original firmware again.
fn start_put(file: &str) -> Result<()> {
    let (backup, mut link, p) = begin(file)?;
    block_on(chain_put(&mut link, &p, &backup, STAGE2, &mut shown()))?;
    println!("\nPart 1 passed: the start code is in its place and was read back.");
    println!("The original firmware must start as always now. Then run part 2.");
    restart(link);
    Ok(())
}

/// Part 2: start it, and take it out again (`start` false: only that).
fn start_try(file: &str, start: bool) -> Result<()> {
    let (backup, mut link, p) = begin(file)?;
    let images = Images { norread: NORREAD, ramtest: RAMTEST, stage1: STAGE1 };
    let started = if start { block_on(chain_start(&mut link, &images, STAGE2)) } else { Ok(()) };
    match &started {
        Ok(()) if start => {
            println!("Both start stages ran, found no Orpheus, and came back to recovery mode.");
        }
        Ok(()) => {}
        Err(e) => println!("The start did not pass: {e:#}\nEmptying its place again."),
    }
    block_on(chain_remove(&mut link, &p, &backup, &mut shown())).context(
        "the start code may still be in its place, where the original firmware does not look; \
         if the player does not answer, press the reset pinhole and switch it on",
    )?;
    println!("\nThe place is empty again, and below 0x7e0000 the flash is as in the backup.");
    restart(link);
    started?;
    println!("Passed.");
    Ok(())
}
