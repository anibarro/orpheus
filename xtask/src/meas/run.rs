//! One run from the workstation's side: make sure it is the right player,
//! give it the plan, tell the owner what to do with the cables, record,
//! wait, fetch the log.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use super::capture::Capture;
use super::plan::Compiled;

/// The player as this tool uses it.
pub trait Device {
    /// Devices on the bus with the factory firmware's vendor id (`10d6`):
    /// the reference player, a player in recovery mode.
    fn others(&mut self) -> Vec<String>;
    /// An Orpheus developer channel is on the bus.
    fn present(&mut self) -> bool;
    /// Its build and battery voltage; fails if it does not answer as
    /// Orpheus does.
    fn info(&mut self) -> Result<(String, u16)>;
    fn send(&mut self, cmd: &str) -> Result<()>;
    fn reply(&mut self) -> Result<String>;
    fn upload(&mut self, path: &str, data: &[u8]) -> Result<()>;
    fn boot_log(&mut self) -> Result<Vec<String>>;
    /// Forget the open channel (the cable goes).
    fn close(&mut self);
    fn sleep(&mut self, ms: u64);
}

/// The person at the cables.
pub trait Owner {
    fn say(&mut self, text: &str);
    fn ask(&mut self, question: &str) -> Result<String>;
}

/// Send and wait for a reply that begins with one of `want`.
fn ask(d: &mut dyn Device, cmd: &str, want: &[&str], secs: u64) -> Result<String> {
    // Another command's reply first, so that an old one is not taken for
    // this one's.
    d.send("meas status")?;
    let before = d.reply()?;
    ensure!(
        before.starts_with("meas "),
        "this firmware has no measurement runs (build it with `--features meas`)"
    );
    d.send(cmd)?;
    let mut last = String::new();
    for _ in 0..secs * 10 {
        last = d.reply()?;
        let fresh = last != before || cmd == "meas status";
        if fresh && want.iter().any(|w| last.starts_with(w)) {
            return Ok(last);
        }
        d.sleep(100);
    }
    bail!("`{cmd}`: no answer (last: `{last}`)")
}

fn field(s: &str, k: &str) -> Option<u32> {
    s.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('='))?.parse().ok()
}

/// Nothing is sent to anything before this is right (CLAUDE.md rule 9).
pub fn only_orpheus(d: &mut dyn Device) -> Result<(String, u16)> {
    let o = d.others();
    ensure!(
        o.is_empty(),
        "a device with the factory firmware's USB id is connected ({}): the reference player is never touched, \
         and a player in recovery mode is not measured. Unplug it, then start again",
        o.join(", ")
    );
    ensure!(d.present(), "no Orpheus player on USB (1209:0001)");
    d.info().context("the device does not answer as Orpheus does; nothing was sent to it")
}

fn hm(s: u32) -> String {
    if s < 5400 {
        format!("{} min", s.div_ceil(60))
    } else {
        format!("{} h {:02} min", s / 3600, s % 3600 / 60)
    }
}

/// What the owner reads before the cable is pulled.
#[must_use]
pub fn instructions(c: &Compiled) -> String {
    let mut s = String::from("\nTHE PLAYER IS ARMED. Its amplifier is off.\n\n");
    if c.capture {
        s += "The jack now goes to the workstation's line input and nowhere else.\n\
              Nobody wears headphones on this player from now on";
        s += &if c.header.loud {
            format!(":\nTHIS PLAN IS LOUD, test tones up to volume {} of 30.\n\n", c.loudest)
        } else {
            format!(": it plays test tones\nup to volume {} of 30.\n\n", c.loudest)
        };
        s += &format!(
            "  1. Unplug USB from the player.\n  2. Only then plug the audio cable into the player ({} s time).\n",
            c.header.delay_s
        );
        s += "  3. Leave it alone.\n  4. When its screen says so, or it is dark and the time is over:\n     \
              UNPLUG THE AUDIO CABLE FIRST, then plug USB in.\n\n";
    } else {
        s += "  1. Unplug USB from the player. Nothing goes into the jack.\n  2. Leave it alone.\n  \
              3. When the time is over, plug USB in.\n\n";
    }
    s += &format!(
        "It takes about {}. Holding Back on the player ends it early.\n",
        hm(c.secs + u32::from(c.header.delay_s))
    );
    if c.header.discharge {
        s += "This plan may run until the player switches itself off (battery empty). USB starts it again.\n";
    }
    s
}

/// The whole of it, up to the log in `dir/log.csv` (and `dir/capture.wav`).
pub fn run(
    c: &Compiled,
    d: &mut dyn Device,
    owner: &mut dyn Owner,
    mut cap: Option<&mut dyn Capture>,
    dir: &Path,
) -> Result<()> {
    let (build, mv) = only_orpheus(d)?;
    ensure!(c.capture == cap.is_some(), "this plan is {}recorded", if c.capture { "" } else { "not " });
    let need = c.header.start_mv();
    ensure!(mv >= need, "the battery is at {mv} mV, this plan needs {need} mV to start: charge it first");
    let s = ask(d, "meas status", &["meas "], 3)?;
    ensure!(s.starts_with("meas off"), "a run is armed or under way already (`{s}`)");
    owner.say(&format!("player: build {build}, battery {mv} mV; run {}: {}", c.header.run, c.title));

    // Permission for the recording before anything is changed.
    let longest = c.header.max_s + u32::from(c.header.delay_s) + 600;
    if let Some(cap) = &cap {
        owner.say(&format!(
            "\nThis run RECORDS {}\nfrom the moment USB is unplugged until it is plugged in again: about {}, at most {}.\n\
             Anything that input hears is in the file {}.",
            cap.what(),
            hm(c.secs + u32::from(c.header.delay_s)),
            hm(longest),
            dir.join("capture.wav").display()
        ));
        let a = owner.ask("Type yes to allow this recording: ")?;
        ensure!(a.trim() == "yes", "no recording allowed: nothing was armed");
    }

    // This run's settings: in the player's RAM only, gone with its restart.
    let session = |d: &mut dyn Device, cmd: &str, want: &str| -> Result<()> {
        d.send(cmd)?;
        for _ in 0..30 {
            if d.reply()?.starts_with(want) {
                return Ok(());
            }
            d.sleep(100);
        }
        bail!("`{cmd}`: `{}`", d.reply()?)
    };
    session(d, "settings test-session on", "test-session on")?;
    owner.say("sound settings neutral until the player restarts (nothing is stored)");
    for (id, v) in &c.settings {
        session(d, &format!("settings test-set {id:#06x} {v}"), &format!("test-set {id}={v} ok"))?;
    }
    for (path, data) in &c.files {
        d.upload(path, data).with_context(|| path.clone())?;
    }
    d.upload(orpheus_meas::card::Path::plan(), &c.plan)?;

    // The bus once more: the uploads took a while.
    only_orpheus(d)?;
    let a = ask(d, "meas arm", &["meas armed", "meas refused"], 20)?;
    ensure!(a.starts_with("meas armed"), "{a}");
    let right = field(&a, "plan") == Some(c.crc) && field(&a, "run") == Some(u32::from(c.header.run));
    if !right || field(&a, "amp") != Some(0) {
        d.send("meas stop")?;
        bail!(
            "the player armed something else, or its amplifier is still on (`{a}`): stopped. Do not plug the jack"
        );
    }
    owner.say(&instructions(c));

    std::fs::write(dir.join("run.txt"), format!("{} {build}\n", super::today()))?;

    // The cable goes.
    let mut waited = 0;
    while d.present() {
        d.sleep(200);
        waited += 1;
        if waited > 5 * 60 * 32 {
            bail!("USB was not unplugged; the player gives the run up and restarts by itself");
        }
    }
    d.close();
    if let Some(cap) = &mut cap {
        cap.start(&dir.join("capture.wav"))?;
        owner.say("recording…");
    }
    let r = wait(c, d, owner, longest);
    if let Some(cap) = &mut cap {
        cap.stop()?;
        owner.say("the recording has ended.");
    }
    r?;
    pull(d, c.header.run, dir, owner)
}

/// Until USB is back.
fn wait(c: &Compiled, d: &mut dyn Device, owner: &mut dyn Owner, longest: u32) -> Result<()> {
    let due = u64::from(c.secs + u32::from(c.header.delay_s) + 30) * 1000;
    let (mut ms, mut told) = (0, false);
    loop {
        let o = d.others();
        ensure!(
            o.is_empty(),
            "{} appeared on USB: that is not the player as it was. Nothing is sent to it. If it is this player, it is \
             in recovery mode: see docs/dev/how-to/measure.md",
            o.join(", ")
        );
        if d.present() {
            return Ok(());
        }
        if ms >= due && !told {
            told = true;
            let first =
                if c.capture { "Unplug the audio cable FIRST, then plug USB in." } else { "Plug USB in." };
            owner.say(&format!("\nThe run should be over. {first}"));
        }
        ensure!(
            ms < u64::from(longest) * 1000,
            "the run's longest time is over. Unplug the audio cable, plug USB in, then `cargo xtask meas pull {}`",
            c.header.run
        );
        d.sleep(500);
        ms += 500;
    }
}

/// Fetch run `run`'s log into `dir`, once the player has restarted.
pub fn pull(d: &mut dyn Device, run: u16, dir: &Path, owner: &mut dyn Owner) -> Result<()> {
    // A run that USB ended waits up to a minute for the jack to be pulled.
    let mut ok = false;
    for _ in 0..90 {
        if d.present()
            && d.others().is_empty()
            && let Ok(s) = ask(d, "meas status", &["meas "], 3)
        {
            ok = s.starts_with("meas off");
            if ok {
                break;
            }
        }
        d.close();
        d.sleep(1000);
    }
    ensure!(ok, "the player has not come back from the run: wait two minutes, then ask (CLAUDE.md rule 7)");
    only_orpheus(d)?;
    let mut log = Vec::new();
    loop {
        let at = log.len();
        let r = ask(d, &format!("meas read {run} {at}"), &["log "], 20)?;
        if r.starts_with("log none") {
            bail!(
                "the card has no log of run {run}: it did not get to its first step, or it is another card"
            );
        }
        let (head, data) = r.split_once('\n').context("a reply cut short")?;
        let mut w = head.split(' ').skip(1).map(str::parse::<usize>);
        let (Some(Ok(size)), Some(Ok(from))) = (w.next(), w.next()) else { bail!("`{head}`") };
        ensure!(from == at, "the reply of another read ({from}, not {at})");
        log.extend(data.as_bytes());
        if data.is_empty() || log.len() >= size {
            break;
        }
    }
    std::fs::write(dir.join("log.csv"), &log)?;
    let start = d.boot_log()?.into_iter().rfind(|l| l.contains("last reset:"));
    let l = super::battery::Log::parse(&String::from_utf8_lossy(&log))?;
    match &l.end {
        Some(e) => owner.say(&format!("run {run}: ended ({e}), {} rows", l.rows.len())),
        None => owner.say(&format!(
            "run {run}: INCOMPLETE: it was cut off after {} rows and is not taken up again. The player's last start: {}",
            l.rows.len(),
            start.as_deref().unwrap_or("not recorded")
        )),
    }
    std::fs::write(dir.join("last-start.txt"), start.unwrap_or_default())?;
    Ok(())
}
