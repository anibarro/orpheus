//! `cargo xtask meas …`: measurement runs with the cable out (M13, 07
//! §5.11; for the owner: docs/dev/how-to/measure.md).

mod analyse;
mod battery;
mod capture;
mod dsp;
mod plan;
mod record;
mod report;
mod rig;
mod run;
mod signal;
#[cfg(test)]
mod tests;
mod wav;

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use capture::Capture;
use orpheus_proto::devchan::{DEV_PID, DEV_VID, REQ_TEST};
use rig::Correction;
use run::{Device, Owner};
use wav::Wav;

use crate::args::Args;
use crate::util::root;

pub fn cmd(args: &mut Args) -> Result<String> {
    let what = args.positional("run|pull|analyse|report|plan|signals|signal|rig-check")?;
    sub(&what, args)?;
    Ok(format!("{what}: done"))
}

fn sub(what: &str, args: &mut Args) -> Result<()> {
    let rig = args.value("rig").map(PathBuf::from);
    let input = args.value("input");
    let rate = args.value("rate").map_or(Ok(96_000), |r| crate::args::num(&r))?;
    let number = args.value("run").map(|n| n.parse::<u16>()).transpose().context("--run N")?;
    match what {
        "run" => run_cmd(&args.positional("PLAN.toml")?, input, rate, number, rig),
        "pull" => {
            let run: u16 = args.positional("run number")?.parse()?;
            let dir = dir_of(run);
            std::fs::create_dir_all(&dir)?;
            run::pull(&mut Usb::default(), run, &dir, &mut Terminal)?;
            analyse_dir(&dir, rig.as_deref())
        }
        "analyse" | "analyze" => analyse_dir(Path::new(&args.positional("run's directory")?), rig.as_deref()),
        "report" => {
            let accept = args.flag("accept");
            let record = args.flag("record") || accept;
            let dir = PathBuf::from(args.positional("run's directory")?);
            let o: record::Outcome =
                serde_json::from_str(&std::fs::read_to_string(dir.join("result.json"))?)?;
            ensure!(!accept || o.end.as_deref() == Some("done"), "only a completed run can be accepted");
            page(&dir, &o)?;
            if record {
                report::record(&o, &history_dir(), accept)?;
                println!("recorded in {}", history_dir().join("history.csv").display());
            }
            Ok(())
        }
        "plan" => {
            let p = args.positional("PLAN.toml")?;
            let c = plan::compile(&std::fs::read_to_string(&p).with_context(|| p.clone())?, 1)?;
            print!("{}", describe(&c));
            Ok(())
        }
        "signals" => {
            let dir = PathBuf::from(args.positional("directory")?);
            std::fs::create_dir_all(&dir)?;
            for (name, what) in signal::SIGNALS {
                let s = signal::make(&signal::parts(name, 44_100, 10.0)?, 44_100);
                for (bits, end) in [(16, ""), (24, "-24")] {
                    std::fs::write(dir.join(format!("{name}{end}.wav")), wav::write(44_100, bits, &s))?;
                }
                println!("{name}.wav (and {name}-24.wav, 24 bit): {what}");
            }
            Ok(())
        }
        "signal" => {
            let name = args.positional("signal's name")?;
            let mut w = Wav::open(Path::new(&args.positional("REC.wav")?))?;
            let c = rig.as_deref().map(Correction::load).transpose()?;
            let a = record::single(&mut w, &name, 44_100, 10.0, c.as_ref())?;
            for f in &a.figures {
                println!("{:32} {:2} {:10.3} {}{}", f.name, f.channel, f.value, f.unit, limited(f));
            }
            for n in &a.notes {
                println!("{n}");
            }
            Ok(())
        }
        "rig-check" => rig_check(args, input, rate),
        x => bail!("meas {x}: run, pull, analyse, report, plan, signals, signal or rig-check"),
    }
}

fn limited(f: &analyse::Figure) -> &'static str {
    if f.limited { " (the recording chain's limit)" } else { "" }
}

fn runs_dir() -> PathBuf {
    root().join("local/meas")
}
fn dir_of(run: u16) -> PathBuf {
    runs_dir().join(format!("run-{run}"))
}
fn history_dir() -> PathBuf {
    root().join("metrics/meas")
}
fn default_rig() -> PathBuf {
    runs_dir().join("rig.json")
}

fn today() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d, ..) = crate::dev::civil(now);
    format!("{y:04}-{m:02}-{d:02}")
}

fn describe(c: &plan::Compiled) -> String {
    let h = &c.header;
    let mut s = format!(
        "{}: {} steps, about {} min{}, floor {}\n",
        c.title,
        c.steps.len(),
        (c.secs + u32::from(h.delay_s)).div_ceil(60),
        if c.capture { ", recorded" } else { ", not recorded" },
        if h.discharge && h.floor_mv < orpheus_meas::plan::CUTOFF_MV {
            "none: until the player switches itself off".to_string()
        } else {
            format!("{} mV", h.floor_mv)
        }
    );
    for (i, st) in c.steps.iter().enumerate() {
        s += &format!("  {i:2} {} (volume {})\n", st.name, st.volume);
    }
    s += &format!("needs {} mV to start; loudest volume {}\n", h.start_mv(), c.loudest);
    s
}

fn run_cmd(
    file: &str,
    input: Option<String>,
    rate: u32,
    number: Option<u16>,
    rig: Option<PathBuf>,
) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| file.to_string())?;
    let last = std::fs::read_dir(runs_dir()).into_iter().flatten().filter_map(Result::ok);
    let last = last.filter_map(|e| e.file_name().to_str()?.strip_prefix("run-")?.parse::<u16>().ok()).max();
    let run = number.or(last.unwrap_or(0).checked_add(1)).context("--run N")?;
    let dir = dir_of(run);
    ensure!(!dir.exists(), "{} is there already", dir.display());
    let c = plan::compile(&text, run)?;
    print!("{}", describe(&c));
    let mut cap = match (c.capture, &input) {
        (true, Some(i)) => Some(capture::PipeWire::new(i, rate)?),
        (true, None) => bail!("this plan is recorded: --input NAME (`pactl list short sources` lists them)"),
        (false, _) => None,
    };
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("plan.toml"), &text)?;
    let r =
        run::run(&c, &mut Usb::default(), &mut Terminal, cap.as_mut().map(|c| c as &mut dyn Capture), &dir);
    if r.is_err() && !dir.join("log.csv").exists() && !dir.join("capture.wav").exists() {
        // Nothing came of it: the number is free again.
        let _ = std::fs::remove_file(dir.join("plan.toml"));
        let _ = std::fs::remove_dir(&dir);
    }
    r?;
    analyse_dir(&dir, rig.as_deref())
}

/// `result.json` and `report.html` from a run's files.
fn analyse_dir(dir: &Path, rig: Option<&Path>) -> Result<()> {
    let o = analyse_files(dir, rig)?;
    std::fs::write(dir.join("result.json"), serde_json::to_string(&o)?)?;
    page(dir, &o)
}

fn analyse_files(dir: &Path, rig: Option<&Path>) -> Result<record::Outcome> {
    let log = battery::Log::parse(&String::from_utf8_lossy(&std::fs::read(dir.join("log.csv"))?))?;
    let text = std::fs::read_to_string(dir.join("plan.toml"))
        .with_context(|| format!("{}: put the run's plan there as plan.toml", dir.display()))?;
    let c = plan::compile(&text, log.run)?;
    let rec = dir.join("capture.wav");
    let mut w = rec.exists().then(|| Wav::open(&rec)).transpose()?;
    let chain = match rig {
        Some(p) => Some(Correction::load(p)?),
        None if default_rig().exists() && c.capture => Some(Correction::load(&default_rig())?),
        None => None,
    };
    let mut o = record::outcome(&c, &log, w.as_mut(), chain.as_ref())?;
    let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap_or_default().trim().to_string();
    o.last_start = read("last-start.txt");
    let head = read("run.txt");
    let (date, build) = head.split_once(' ').unwrap_or(("unknown", "unknown"));
    (o.date, o.build) = (date.into(), build.into());
    Ok(o)
}

fn page(dir: &Path, o: &record::Outcome) -> Result<()> {
    let limits = report::limits(&std::fs::read_to_string(root().join("budgets.toml"))?)?;
    let found = report::findings(o, &limits);
    let history = std::fs::read_to_string(history_dir().join("history.csv")).unwrap_or_default();
    let to = dir.join("report.html");
    std::fs::write(&to, report::html(o, &found, &report::accepted(&history, &o.title)))?;
    for f in &found {
        println!("outside the limits: {f}");
    }
    println!("report: {}", to.display());
    Ok(())
}

/// Plays on, and records from, this workstation; only for the owner.
fn rig_check(args: &mut Args, input: Option<String>, rate: u32) -> Result<()> {
    if let Some(p) = args.value("signal") {
        std::fs::write(&p, rig_signal()?)?;
        println!("{p}: play it on the workstation's output, record it at the input (stereo, the runs' rate)");
        return Ok(());
    }
    let output = args.value("output");
    let to = args.value("out").map_or_else(default_rig, PathBuf::from);
    let input = input.context("--input NAME")?;
    let rec = if let Some(output) = output {
        ensure!(!output.starts_with('-'), "--output NAME");
        let mut cap = capture::PipeWire::new(&input, rate)?;
        let mut t = Terminal;
        t.say(&format!(
            "A cable goes from this workstation's sound output `{output}` to its input. Nothing else is on that output:\n\
             no headphones, no loudspeakers. The player is not part of this.\n\
             This PLAYS a test signal of 30 s at full level on `{output}` and RECORDS {} for about 32 s.",
            cap.what()
        ));
        ensure!(
            t.ask("Type yes to allow both: ")?.trim() == "yes",
            "not allowed: nothing was played or recorded"
        );
        std::fs::create_dir_all(runs_dir())?;
        let (play, rec) = (runs_dir().join("rig-signal.wav"), runs_dir().join("rig.wav"));
        std::fs::write(&play, rig_signal()?)?;
        cap.start(&rec)?;
        std::thread::sleep(Duration::from_secs(1));
        let st = std::process::Command::new("pw-play").args(["--target", &output]).arg(&play).status();
        std::thread::sleep(Duration::from_secs(1));
        cap.stop()?;
        ensure!(st.context("pw-play")?.success(), "pw-play failed");
        rec
    } else {
        PathBuf::from(args.positional("REC.wav (or --signal OUT.wav, or --output NAME)")?)
    };
    let c = Correction::measure(&mut Wav::open(&rec)?, &input, &today())?;
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&to, serde_json::to_string(&c)?)?;
    print!("{}", c.text());
    println!("correction file: {}", to.display());
    Ok(())
}

fn rig_signal() -> Result<Vec<u8>> {
    Ok(wav::write(48_000, 24, &signal::make(&signal::parts("rig", 48_000, 0.0)?, 48_000)))
}

/// The person at the terminal.
struct Terminal;

impl Owner for Terminal {
    fn say(&mut self, text: &str) {
        println!("{text}");
    }
    fn ask(&mut self, question: &str) -> Result<String> {
        // Not from a pipe or a script: a person answers.
        ensure!(std::io::stdin().is_terminal(), "this needs an answer typed at a terminal");
        print!("{question}");
        std::io::stdout().flush()?;
        let mut s = String::new();
        std::io::stdin().lock().read_line(&mut s)?;
        Ok(s)
    }
}

/// `vendor:product` of everything on the bus, from sysfs: nothing is
/// opened or asked for that.
fn on_bus(sysfs: &Path) -> Vec<(String, String)> {
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default().trim().to_lowercase();
    let d = std::fs::read_dir(sysfs).into_iter().flatten().filter_map(Result::ok).map(|e| e.path());
    d.map(|p| (read(p.join("idVendor")), read(p.join("idProduct")))).filter(|d| !d.0.is_empty()).collect()
}

/// The player on USB.
#[derive(Default)]
struct Usb {
    d: Option<orpheus_host::devchan::DevChannel>,
}

const SYSFS: &str = "/sys/bus/usb/devices";

impl Usb {
    fn d(&mut self) -> Result<&orpheus_host::devchan::DevChannel> {
        if self.d.is_none() {
            // (Two of them: which one would be armed?)
            let n = orpheus_players(&on_bus(Path::new(SYSFS)));
            ensure!(n == 1, "{n} Orpheus players on USB: exactly one is needed");
            self.d = Some(orpheus_host::devchan::DevChannel::open(Duration::from_secs(3))?);
        }
        self.d.as_ref().ok_or_else(|| anyhow!("no player"))
    }
}

fn orpheus_players(bus: &[(String, String)]) -> usize {
    bus.iter().filter(|d| **d == (format!("{DEV_VID:04x}"), format!("{DEV_PID:04x}"))).count()
}

/// Devices with the factory firmware's vendor id.
fn factory(bus: &[(String, String)]) -> Vec<String> {
    bus.iter().filter(|d| d.0 == "10d6").map(|d| format!("{}:{}", d.0, d.1)).collect()
}

impl Device for Usb {
    fn others(&mut self) -> Vec<String> {
        factory(&on_bus(Path::new(SYSFS)))
    }
    fn present(&mut self) -> bool {
        orpheus_players(&on_bus(Path::new(SYSFS))) > 0
    }
    fn info(&mut self) -> Result<(String, u16)> {
        let i = self.d()?.info()?;
        ensure!(i.battery_mv > 2500 && i.battery_mv < 5000, "it says its battery is at {} mV", i.battery_mv);
        Ok((crate::dev::player::build_text(&i.build_id), i.battery_mv))
    }
    fn send(&mut self, cmd: &str) -> Result<()> {
        self.d()?.control_out(REQ_TEST, 0, 0, cmd.as_bytes())
    }
    fn reply(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.d()?.control_in(REQ_TEST, 0, 0, 1024)?).into_owned())
    }
    fn upload(&mut self, path: &str, data: &[u8]) -> Result<()> {
        ensure!(path.starts_with("/.orpheus/meas/"), "{path}: runs write under /.orpheus/meas/ only");
        crate::dev::upload(self.d()?, path, data)
    }
    fn boot_log(&mut self) -> Result<Vec<String>> {
        let area = self.d()?.log_area()?;
        let mut out = vec![0; area.len()];
        let n = orpheus_proto::logring::unroll(&area, &mut out).map_or(0, |(n, _)| n);
        Ok(out[..n].split(|b| *b == 0).map(|l| String::from_utf8_lossy(l).into_owned()).collect())
    }
    fn close(&mut self) {
        self.d = None;
    }
    fn sleep(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}
