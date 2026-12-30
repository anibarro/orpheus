//! `orpheus-recovery`: the one step a web page cannot do. It asks the
//! original firmware to restart the player into the chip's recovery mode,
//! and lets the browser open it there until it is unplugged. It sends
//! nothing else.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use anyhow::{Context, Result};
use orpheus_host::native::wait_for;
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};

#[path = "../player.rs"]
#[allow(dead_code)]
mod player;

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    player::to_recovery()?;
    let wait = Duration::from_secs(20);
    wait_for(ADFU_VID, ADFU_PID, wait).context("the player did not appear in recovery mode")?;
    // udev sets the node's own permissions first.
    std::thread::sleep(Duration::from_secs(1));
    let d = wait_for(ADFU_VID, ADFU_PID, wait).context("the player left recovery mode")?;
    let node = format!("/dev/bus/usb/{:03}/{:03}", d.busnum(), d.device_address());
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o666))
        .with_context(|| format!("open {node} to the browser (run this with sudo)"))?;
    println!("The player is in recovery mode and the browser may open it. Now use the web page.");
    Ok(())
}
