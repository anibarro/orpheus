//! `xtask dev update-check`: the image that runs writes a whole update into
//! the other slot, and lives through it.
//!
//! Every install of the release candidates was written by the old image in
//! the other slot (my script started that one first), so nobody saw that
//! the new ones could not take an update (2026-12-31, 3 of 3: the watchdog
//! after about 5 s, at chunk 496 to 598 of 1,888). An update that arrives
//! says nothing about the image in it, only about the one that wrote it:
//! this check is run with the image under test running.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use orpheus_host::devchan::{DevChannel, check_file};

use super::log;
use crate::args::Args;

/// The player's counters that show a restart or a screen that stands still.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Lives {
    uptime_ms: u32,
    /// Rounds of the screen's loop (one a second at rest).
    ui_loops: u32,
}

impl Lives {
    fn read(d: &DevChannel) -> Result<Self> {
        let w = d.stats(0)?;
        let g = |i: usize| w.get(i).copied().ok_or_else(|| anyhow!("short STATS reply"));
        Ok(Lives { uptime_ms: g(8)?, ui_loops: g(9)? })
    }
}

/// What the counters say of an update that took `took` (the host's clock):
/// the player did not restart, and the screen's loop had at least half of
/// its turns.
fn verdict(before: Lives, after: Lives, took: Duration) -> Result<String> {
    let ms = u32::try_from(took.as_millis()).unwrap_or(u32::MAX);
    let ran = after.uptime_ms.wrapping_sub(before.uptime_ms);
    // (A tenth and half a second for the two clocks and the reading.)
    if after.uptime_ms < before.uptime_ms || ran.saturating_add(ms / 10 + 500) < ms {
        bail!(
            "the player restarted during the update: up {} ms after it, {} ms before",
            after.uptime_ms,
            before.uptime_ms
        );
    }
    let (loops, want) = (after.ui_loops.wrapping_sub(before.ui_loops), ms / 2000);
    if loops < want {
        bail!(
            "the screen stood still during the update: {loops} rounds of its loop in {:.1} s, at least {want} wanted",
            took.as_secs_f32()
        );
    }
    Ok(format!("{loops} rounds of the screen's loop in {:.1} s, no restart", took.as_secs_f32()))
}

/// Why the player started last, from its log (oldest line first).
fn last_reset(log: &[String]) -> String {
    let start = log.iter().rposition(|l| l.contains("--- boot ---")).unwrap_or(0);
    let l: Vec<&str> =
        log[start..].iter().filter(|l| l.starts_with("last reset:")).map(String::as_str).collect();
    if l.is_empty() { "no reason in its log".into() } else { l.join("; ") }
}

pub fn cmd(args: &mut Args) -> Result<String> {
    let path = args.positional("FILE.ofw")?;
    let file = std::fs::read(&path).with_context(|| format!("read {path}"))?;
    let (h, _) = check_file(&file)?;
    let mut d = DevChannel::open(Duration::from_secs(3))?;
    // The host's pauses give thread mode its turns whatever the firmware
    // does: without them, always, or the check would prove the host.
    d.link.pauses = false;
    let info = d.info()?;
    log(&format!(
        "{} writes {} ({} bytes) into the other slot",
        super::player::build_text(&info.build_id),
        h.version_str().unwrap_or("?"),
        h.image_len
    ));
    let before = Lives::read(&d)?;
    let (t0, mut at) = (Instant::now(), 0u64);
    let r = d.update(&file, &mut |_, done, _| at = done);
    let took = t0.elapsed();
    let slot = match r {
        Ok(s) => s,
        Err(e) => {
            drop(d);
            std::thread::sleep(Duration::from_secs(2));
            let why = DevChannel::open(Duration::from_secs(30))
                .and_then(|d| super::prof::log_lines(&d))
                .map_or_else(|e| format!("it did not come back: {e:#}"), |l| last_reset(&l));
            bail!("the update broke off after {:.1} s at {at} bytes ({e:#}); {why}", took.as_secs_f32());
        }
    };
    let live = verdict(before, Lives::read(&d)?, took)?;
    let name = ["A", "B"].get(usize::from(slot)).copied().unwrap_or("?");
    Ok(format!(
        "slot {name} holds {}, it starts at the next reboot; {live}. {}",
        h.version_str().unwrap_or("?"),
        super::stage::HELD
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-31: `dev update` from the release candidate ended in a
    /// watchdog restart, 3 of 3, and no check had looked. The counters of
    /// such a run fail, and so does a screen that stands still without a
    /// restart; a good run passes.
    #[test]
    fn regress_update_written_by_the_new_image_was_never_checked() {
        let b = Lives { uptime_ms: 129_849, ui_loops: 133 };
        let s = Duration::from_millis;
        let after = |up, loops| Lives { uptime_ms: up, ui_loops: loops };
        // The third case: 21 s up when it was read again.
        assert!(verdict(b, after(21_211, 21), s(5_200)).unwrap_err().to_string().contains("restarted"));
        // A restart soon after a start: the new uptime is the longer one.
        let early = Lives { uptime_ms: 3_000, ui_loops: 2 };
        assert!(verdict(early, after(9_000, 8), s(17_600)).unwrap_err().to_string().contains("restarted"));
        // No restart, but the screen had two turns in 17.6 s.
        assert!(verdict(b, after(147_500, 135), s(17_600)).unwrap_err().to_string().contains("stood still"));
        assert!(verdict(b, after(147_500, 150), s(17_600)).unwrap().contains("17 rounds"));
    }

    #[test]
    fn the_reason_is_the_last_start_s() {
        let l = |v: &[&str]| v.iter().map(ToString::to_string).collect::<Vec<_>>();
        let log = l(&[
            "--- boot ---",
            "last reset: asked for",
            "update: usb begin",
            "--- boot ---",
            "fw: start (paged)",
            "last reset: watchdog, pc=0x00260234 exc=0, waiting for thread mode",
            "last reset: mark=0 job=6 turns=0",
        ]);
        let r = last_reset(&log);
        assert!(r.contains("watchdog") && r.contains("turns=0") && !r.contains("asked for"), "{r}");
        assert_eq!(last_reset(&l(&["fw: start"])), "no reason in its log");
    }
}
