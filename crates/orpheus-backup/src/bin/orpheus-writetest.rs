//! `orpheus-writetest`: the first write on a player with its original
//! firmware: one empty block, written, checked and erased again, and a
//! rehearsal of the restore on 34 empty blocks (`orpheus_host::writetest`). It holds the writer that cannot touch the
//! boot record or the original firmware's own data area.

use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use orpheus_host::native::wait_gone;
use orpheus_host::nor::Payloads;
use orpheus_host::transport::block_on;
use orpheus_host::writetest::{AT, one_block, rehearse_restore};
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};

#[path = "../player.rs"]
#[allow(dead_code)]
mod player;

const MONITOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/monitor.bin"));
const NORREAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norread.bin"));
const NORWRITE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/norwrite.bin"));

const HELP: &str = "\
orpheus-writetest: write empty blocks of the player's flash, check them, and
empty them again. Everything else must stay as it is.

  sudo ./orpheus-writetest --write-one-block backup.bin
  sudo ./orpheus-writetest --rehearse-restore backup.bin   (34 blocks, emptied
                                    by the installer's restore from the backup)

Keep the player connected until it says that it is done. If it is interrupted,
run it again: the blocks lie in a part that the original firmware leaves empty.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, file] = &args[..] else {
        println!("{HELP}");
        std::process::exit(i32::from(!args.iter().any(|a| a == "-h" || a == "--help")));
    };
    let rehearse = flag == "--rehearse-restore";
    if !rehearse && flag != "--write-one-block" {
        println!("{HELP}");
        std::process::exit(1);
    }
    if let Err(e) = run(file, rehearse) {
        eprintln!("\nerror: {e:#}");
        eprintln!("Leave the player connected and send everything this program printed.");
        std::process::exit(1);
    }
}

fn run(file: &str, rehearse: bool) -> Result<()> {
    if [MONITOR, NORREAD, NORWRITE].iter().any(|i| i.is_empty()) {
        bail!("this build has no player code in it: build it with `cargo xtask backup-tool`");
    }
    let backup = std::fs::read(file).with_context(|| format!("read {file}"))?;
    player::to_recovery()?;
    let mut link = player::open()?;
    println!("The player is in recovery mode. Testing from the block at {AT:#x}.");
    let p = Payloads::Rom { monitor: Some(MONITOR), norread: NORREAD, norwrite: NORWRITE, norwrite0: None };
    let mut last = (String::new(), 0);
    let mut show = |what: &str, n: u64, all: u64| {
        let now = (what.to_string(), 100 * n / all.max(1));
        if now != last {
            print!("\r  {what}: {} %   ", now.1);
            let _ = std::io::stdout().flush();
            last = now;
        }
    };
    if rehearse {
        let n = block_on(rehearse_restore(&mut link, &p, &backup, &mut show))?;
        println!("\nPassed: {n} blocks were filled, and the restore brought the backup back.");
    } else {
        block_on(one_block(&mut link, &p, &backup, &mut show))?;
        println!("\nPassed: the block was written, read back and erased.");
    }
    println!("Below 0x7e0000 the flash is as in the backup; the original firmware's own area");
    println!("above it is as it was before the test (it may differ from the backup).");
    println!("Restarting the player.");
    block_on(link.reset());
    drop(link);
    if !wait_gone(ADFU_VID, ADFU_PID, Duration::from_secs(20)) {
        println!("It is still in recovery mode: unplug it, press the reset pinhole, and switch it on.");
    }
    Ok(())
}
