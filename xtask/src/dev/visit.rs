//! Subcommands that only read, but read through USB recovery: they take the
//! player out of its firmware and used to leave it there (2026-12-26: a
//! `dev slots` in a script, its message thrown away, looked like a crash and
//! held up the work). They say so before they start and, when the firmware
//! was running, start it again at the end; `--stay` leaves the player in
//! recovery (several reads in a row).

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use orpheus_host::device::{self, State};

use crate::util::log;

/// The subcommands; `restore` only with `--verify`.
pub const READS: &[&str] = &["slots", "results", "peek", "dump", "nordump", "save-rockbox", "restore"];

/// Whether `dev SUB ARGS…` only reads, through recovery.
pub fn reads_in_recovery(sub: &str, args: &[String]) -> bool {
    READS.contains(&sub) && (sub != "restore" || args.iter().any(|a| a == "--verify"))
}

/// Whether the firmware is to be started again afterwards: it ran `before`,
/// and the player did leave it (`after`; a command refused before it touched
/// the player changes nothing).
pub fn starts_again(stay: bool, before: State, after: State) -> bool {
    !stay && before == State::Yotonrs && after != State::Yotonrs
}

/// Run `f`, a command [`reads_in_recovery`] is true for.
pub fn run(sub: &str, stay: bool, f: impl FnOnce() -> Result<String>) -> Result<String> {
    let before = device::state();
    if before == State::Yotonrs {
        log(&format!(
            "dev {sub} LEAVES THE FIRMWARE: the player restarts into USB recovery (10d6:10d6){}",
            if stay {
                " and stays there (--stay; `dev reset` starts it)"
            } else {
                "; it is started again after"
            }
        ));
    }
    let r = f();
    if !starts_again(stay, before, device::state()) {
        return r;
    }
    if let Err(e) = back() {
        let first = r.unwrap_or_else(|e| format!("{e:#}"));
        bail!("{first}\nand the firmware was NOT started again: {e:#}");
    }
    r
}

/// Reset out of recovery and wait for the firmware's USB.
fn back() -> Result<()> {
    super::to_ymon()?.reset();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(120) {
        std::thread::sleep(Duration::from_secs(1));
        if device::state() == State::Yotonrs {
            log("the firmware runs again");
            return Ok(());
        }
    }
    bail!("no 1209:0001 two minutes after the reset; do not retry (CLAUDE.md rule 7)")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_string()).collect()
    }

    /// 2026-12-26: `dev slots` left a running player in USB recovery.
    #[test]
    fn regress_dev_slots_left_the_player_in_recovery() {
        assert!(starts_again(false, State::Yotonrs, State::Ymon));
        assert!(starts_again(false, State::Yotonrs, State::AdfuRom));
        // Gone or stuck: `back` finds out and says so.
        assert!(starts_again(false, State::Yotonrs, State::Absent));
        // Asked to stay, never left, or in recovery before.
        assert!(!starts_again(true, State::Yotonrs, State::Ymon));
        assert!(!starts_again(false, State::Yotonrs, State::Yotonrs));
        for b in [State::Ymon, State::AdfuRom, State::Absent, State::Rockbox, State::Stock] {
            assert!(!starts_again(false, b, State::Ymon), "{b:?}");
        }
    }

    #[test]
    fn only_reading_commands_go_back() {
        for s in ["slots", "results", "peek", "dump", "nordump", "save-rockbox"] {
            assert!(reads_in_recovery(s, &[]), "{s}");
        }
        assert!(reads_in_recovery("restore", &v(&["vendor", "--verify"])));
        assert!(!reads_in_recovery("restore", &v(&["vendor", "--i-have-a-backup"])));
        // To recovery on purpose, writing, or not leaving the firmware.
        for s in ["adfu", "reset", "poke", "switch-slot", "stage", "mem", "log", "info", "shot"] {
            assert!(!reads_in_recovery(s, &[]), "{s}");
        }
        for s in READS {
            let u = super::super::usage::USAGES.iter().find(|u| u.name == *s).unwrap();
            assert!(u.flags.contains(&"stay"), "{s} takes --stay");
        }
    }
}
