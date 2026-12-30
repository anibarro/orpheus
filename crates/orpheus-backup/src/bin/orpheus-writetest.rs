//! `orpheus-writetest`: the first write on a player with its original
//! firmware: one empty block, written, checked and erased again
//! (`orpheus_host::writetest`). It holds the writer that cannot touch the
//! boot record or the original firmware's own data area.

use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use orpheus_host::native::wait_gone;
use orpheus_host::nor::Payloads;
use orpheus_host::transport::block_on;
use orpheus_host::writetest::{AT, one_block};
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};

#[path = "../player.rs"]
#[allow(dead_code)]
mod player;

const MONITOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/monitor.bin"));
const NORREAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norread.bin"));
const NORWRITE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norwrite.bin"));

const HELP: &str = "\
orpheus-writetest: write one empty block of the player's flash, check it, and
erase it again. Everything else must stay as in the backup.

  sudo ./orpheus-writetest --write-one-block backup.bin

Keep the player connected until it says that it is done. If it is interrupted,
run it again: the block lies in a part that the original firmware leaves empty.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, file] = &args[..] else {
        println!("{HELP}");
        std::process::exit(i32::from(!args.iter().any(|a| a == "-h" || a == "--help")));
    };
    if flag != "--write-one-block" {
        println!("{HELP}");
        std::process::exit(1);
    }
    if let Err(e) = run(file) {
        eprintln!("\nerror: {e:#}");
        eprintln!("Leave the player connected and send everything this program printed.");
        std::process::exit(1);
    }
}

fn run(file: &str) -> Result<()> {
    if [MONITOR, NORREAD, NORWRITE].iter().any(|i| i.is_empty()) {
        bail!("this build has no player code in it: build it with `cargo xtask backup-tool`");
    }
    let backup = std::fs::read(file).with_context(|| format!("read {file}"))?;
    player::to_recovery()?;
    let mut link = player::open()?;
    println!("The player is in recovery mode. Testing the block at {AT:#x}.");
    let p = Payloads::Rom { monitor: Some(MONITOR), norread: NORREAD, norwrite: NORWRITE, norwrite0: None };
    let mut last = (String::new(), 0);
    block_on(one_block(&mut link, &p, &backup, &mut |what, n, all| {
        let now = (what.to_string(), 100 * n / all.max(1));
        if now != last {
            print!("\r  {what}: {} %   ", now.1);
            let _ = std::io::stdout().flush();
            last = now;
        }
    }))?;
    println!("\nPassed: the block was written, read back and erased, and the rest is as in the backup.");
    println!("Restarting the player.");
    block_on(link.reset());
    drop(link);
    if !wait_gone(ADFU_VID, ADFU_PID, Duration::from_secs(20)) {
        println!("It is still in recovery mode: unplug it, press the reset pinhole, and switch it on.");
    }
    Ok(())
}
