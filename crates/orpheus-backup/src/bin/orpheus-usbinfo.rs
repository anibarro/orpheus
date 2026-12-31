//! `orpheus-usbinfo`: watch the USB link of a player that runs Orpheus. It
//! only reads, once a second: the player's own counters (`INFO`, `STATS`)
//! and the USB lines of its log. Tells a host that lost the player from a
//! player that left by itself. `--levels` finds out whether the processor's
//! speed has to do with it: it holds and changes the speed with two test
//! commands that last until the player restarts (nothing is stored).

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use orpheus_host::native::DevChannel;
use orpheus_proto::devchan::REQ_TEST;
use orpheus_proto::devchan::usb::{Counters, error_name};
use orpheus_proto::logring;

/// Words of `STATS` group 0 (`firmware::usbdev`).
const W_LEVEL: usize = 19;
const W_SWITCHES: usize = 20;
const MHZ: [u32; 6] = [24, 48, 96, 144, 192, 288];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--levels") {
        if let Err(e) = levels() {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    let secs = match args.first().map(|a| a.parse::<u64>()) {
        None => 120,
        Some(Ok(n)) if n <= 3600 => n,
        _ => {
            println!(
                "sudo ./orpheus-usbinfo [SECONDS]\nWatches the USB link of a player that runs Orpheus. It only reads.\n\nsudo ./orpheus-usbinfo --levels\nHolds and changes the processor's speed (6 minutes) and counts the drops.\nNothing is stored in the player; at the end the speed is automatic again."
            );
            return;
        }
    };
    let t0 = Instant::now();
    let mut last = None;
    let mut dev: Option<DevChannel> = None;
    let (mut lost, mut reads) = (0, 0);
    while t0.elapsed().as_secs() < secs {
        if dev.is_none() {
            dev = DevChannel::open(Duration::from_secs(1)).ok();
        }
        let Some(d) = &dev else { continue };
        let now = d.info().and_then(|i| Ok((i, d.stats(0)?)));
        let at = t0.elapsed().as_secs_f32();
        match now {
            Ok((i, w)) => {
                reads += 1;
                let Some(c) = Counters::from_words(&w) else {
                    println!("this firmware has no USB counters");
                    return;
                };
                let key = (
                    c.resets,
                    c.inits,
                    c.reinits,
                    c.dma_errors,
                    c.aborts,
                    c.vbus,
                    c.last_error_s,
                    w[W_SWITCHES],
                );
                if last != Some(key) {
                    last = Some(key);
                    println!(
                        "{at:6.1} s: up {} s, resets {}, setups {}, starts {}, recoveries {}, dma errors {}, stalls {}, \
                         aborts {}, vbus {}, last error {} at {} s, core {} MHz, {} clock changes, battery {} mV",
                        i.uptime_ms / 1000,
                        c.resets,
                        c.setups,
                        c.inits,
                        c.reinits,
                        c.dma_errors,
                        c.stalls,
                        c.aborts,
                        c.vbus,
                        error_name(c.last_error),
                        c.last_error_s,
                        MHZ.get(w[W_LEVEL] as usize).copied().unwrap_or(0),
                        w[W_SWITCHES],
                        i.battery_mv,
                    );
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(e) => {
                lost += 1;
                println!("{at:6.1} s: no answer ({e:#})");
                dev = None;
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
    println!("{reads} readings, {lost} times no answer.");
    if let Some(area) = dev.as_ref().and_then(|d| d.log_area().ok()) {
        let mut out = vec![0u8; area.len()];
        if let Some((n, _)) = logring::unroll(&area, &mut out) {
            println!("The player's own log, its lines about USB, power and starts:");
            for l in out[..n].split(|b| *b == 0) {
                let l = String::from_utf8_lossy(l);
                if ["usb", "gov", "fw:", "boot"].iter().any(|k| l.contains(k)) {
                    println!("  {l}");
                }
            }
        }
    }
}

/// The player, however often it leaves and comes back.
struct Watched {
    dev: Option<DevChannel>,
    /// Bus resets at the last answer.
    resets: Option<u32>,
    drops: u32,
}

impl Watched {
    fn dev(&mut self) -> Result<&DevChannel> {
        if self.dev.is_none() {
            let d = DevChannel::open(Duration::from_secs(20)).context("the player did not come back")?;
            self.dev = Some(d);
        }
        self.dev.as_ref().context("no player")
    }

    /// Read the counters; a reset since the last time is a drop.
    fn look(&mut self) -> Result<Option<(u32, u32)>> {
        let Ok(w) = self.dev()?.stats(0) else {
            self.dev = None;
            std::thread::sleep(Duration::from_millis(500));
            return Ok(None);
        };
        let c = Counters::from_words(&w).context("this firmware has no USB counters")?;
        if self.resets.is_some_and(|r| r != c.resets) {
            self.drops += 1;
        }
        self.resets = Some(c.resets);
        Ok(Some((w[W_LEVEL], w[W_SWITCHES])))
    }

    /// A command, again after a drop; it may be carried out twice.
    fn command(&mut self, text: &str) -> Result<()> {
        for _ in 0..20 {
            let sent = self.dev()?.control_out(REQ_TEST, 0, 0, text.as_bytes());
            if sent.is_ok() {
                return Ok(());
            }
            self.dev = None;
            std::thread::sleep(Duration::from_millis(500));
        }
        bail!("the player does not take `{text}`")
    }

    /// `secs` seconds at the speeds in turn, one after the other each
    /// second (one speed: held).
    fn phase(&mut self, mhz: &[u32], secs: u64) -> Result<u32> {
        self.command(&format!("clock {}", mhz[0]))?;
        std::thread::sleep(Duration::from_millis(300));
        self.look()?;
        let (t0, before, mut i) = (Instant::now(), self.drops, 0);
        while t0.elapsed().as_secs() < secs {
            std::thread::sleep(Duration::from_secs(1));
            self.look()?;
            if mhz.len() > 1 {
                i += 1;
                self.command(&format!("clock {}", mhz[i % mhz.len()]))?;
            }
        }
        // The answer must come from the speed that was asked for.
        let at = self.look()?.and_then(|(l, _)| MHZ.get(l as usize).copied());
        if at.is_some_and(|a| a != mhz[i % mhz.len()]) {
            println!("  (the player was at {} MHz at the end of this)", at.unwrap_or(0));
        }
        Ok(self.drops - before)
    }
}

fn levels() -> Result<()> {
    let mut p = Watched { dev: None, resets: None, drops: 0 };
    p.look()?;
    p.command("gov off")?;
    let t0 = Instant::now();
    let mut run = || -> Result<()> {
        for (what, mhz, secs) in [
            ("held at 48 MHz, 1.0 V", &[48][..], 45),
            ("held at 144 MHz, 1.0 V", &[144], 45),
            ("held at 192 MHz, 1.1 V", &[192], 45),
            ("held at 288 MHz, 1.3 V", &[288], 60),
            ("48 and 144 MHz in turn, same voltage", &[48, 144], 45),
            ("48 and 192 MHz in turn, 1.0 and 1.1 V", &[48, 192], 45),
            ("48 and 288 MHz in turn, 1.0 and 1.3 V", &[48, 288], 60),
            ("held at 48 MHz, 1.0 V, again", &[48], 30),
        ] {
            let n = p.phase(mhz, secs)?;
            println!("{:5.0} s: {what}, {secs} s: {n} drops", t0.elapsed().as_secs_f32());
        }
        Ok(())
    };
    let done = run();
    let back = p.command("clock 48").and_then(|()| p.command("gov on"));
    match &back {
        Ok(()) => println!("The speed is automatic again."),
        Err(_) => println!("The speed may still be held: switch the player off and on."),
    }
    done.and(back)
}
