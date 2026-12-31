//! Finding the player and bringing it into the boot ROM's USB recovery.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use orpheus_host::adfu::Link;
use orpheus_host::native::{Nusb, find, wait_for};
use orpheus_host::sg;
use orpheus_proto::devchan::{ADFU_PID, ADFU_VID};

/// If the player no longer answers: a reset loses nothing.
pub const STUCK: &str = "Nothing was written to the player. To get it back: unplug it, press the \
reset pinhole next to the earphone jack, and switch it on.";

pub fn open() -> Result<Link<Nusb>> {
    let info = wait_for(ADFU_VID, ADFU_PID, Duration::from_secs(20))
        .context("the player did not appear in recovery mode")?;
    // The ROM needs a moment after enumeration before it answers.
    std::thread::sleep(Duration::from_millis(300));
    Ok(Link::new(Nusb::bulk(&info).context("open the player (run this with sudo)")?))
}

/// Bring the original firmware into the chip's recovery mode.
pub fn to_recovery() -> Result<()> {
    if find(ADFU_VID, ADFU_PID).is_some() {
        return Ok(());
    }
    let nodes = sg::find_sg_usb(ADFU_VID);
    let Some((node, _)) = nodes.first() else {
        bail!(
            "no player found: connect it over USB with its original firmware running, so that it shows up as a disk"
        );
    };
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    for disk in nodes.iter().flat_map(|(_, b)| b) {
        if let Some(m) = mounted(&mounts, disk) {
            bail!("the player's disk is in use at {m}: unmount it first (sudo umount '{m}')");
        }
    }
    println!("Asking the player to restart into recovery mode.");
    sg::reboot_to_adfu(node).context("the player did not accept the request (run this with sudo)")
}

/// Where `disk` (`sda`) or one of its partitions is mounted.
fn mounted(mounts: &str, disk: &str) -> Option<String> {
    let dev = format!("/dev/{disk}");
    mounts.lines().find_map(|l| {
        let mut f = l.split(' ');
        let rest = f.next()?.strip_prefix(&dev)?;
        rest.chars().all(|c| c.is_ascii_digit()).then(|| f.next().unwrap_or("?").replace("\\040", " "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mounted_partition_is_noticed() {
        let m = "/dev/mmcblk0p2 / ext4 rw 0 0\n/dev/sda1 /media/user/MY\\040MP3 vfat rw 0 0\n";
        assert_eq!(mounted(m, "sda").as_deref(), Some("/media/user/MY MP3"));
        assert_eq!(mounted(m, "sdb"), None);
        assert_eq!(mounted("/dev/sdaa1 /x ext4 rw 0 0\n", "sda"), None);
    }
}
