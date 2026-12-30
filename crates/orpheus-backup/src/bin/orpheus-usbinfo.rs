//! `orpheus-usbinfo`: watch the USB link of a player that runs Orpheus. It
//! only reads, once a second: the player's own counters (`INFO`, `STATS`)
//! and the USB lines of its log. Tells a host that lost the player from a
//! player that left by itself.

use std::time::{Duration, Instant};

use orpheus_host::native::DevChannel;
use orpheus_proto::devchan::usb::{Counters, error_name};
use orpheus_proto::logring;

/// Words of `STATS` group 0 (`firmware::usbdev`).
const W_LEVEL: usize = 19;
const W_SWITCHES: usize = 20;
const MHZ: [u32; 6] = [24, 48, 96, 144, 192, 288];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs = match args.first().map(|a| a.parse::<u64>()) {
        None => 120,
        Some(Ok(n)) if n <= 3600 => n,
        _ => {
            println!(
                "sudo ./orpheus-usbinfo [SECONDS]\nWatches the USB link of a player that runs Orpheus. It only reads."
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
                let key = (c.resets, c.inits, c.reinits, c.dma_errors, c.aborts, c.vbus, c.last_error_s);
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
