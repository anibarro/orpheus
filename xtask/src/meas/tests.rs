//! `meas run` from arming to the report, with a simulated player, a
//! simulated owner and a made-up recording: no USB device, no sound input.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Result, bail};
use orpheus_meas::engine::Phase;
use orpheus_meas::sim::{self, Sim};

use super::capture::Capture;
use super::dsp::undb;
use super::run::{self, Device, Owner};
use super::wav::{self, Rng, Wav};
use super::{analyse_files, plan, report};

struct World {
    sim: Sim,
    /// Devices of the factory's vendor id on the bus.
    others: Vec<String>,
    /// It appears when the cable is out.
    comes: Option<String>,
    stock: bool,
    answers: &'static str,
    /// The amplifier stays on whatever the engine says.
    amp_stuck: bool,
    reply: String,
    sent: Vec<String>,
    said: String,
    left_ms: u64,
    /// The owner's hands: what happens at this time.
    plan: Vec<(u32, Hand)>,
    /// Power cut off and back at this time of the run.
    dies_at: Option<u32>,
    last_reset: &'static str,
}

#[derive(Clone, Copy, PartialEq)]
enum Hand {
    UsbOut,
    JackIn,
    JackOut,
    UsbIn,
}

#[derive(Clone)]
struct Hands(Rc<RefCell<World>>);

impl World {
    fn restart(&mut self) {
        // An ordinary start: the engine knows nothing of the run.
        self.sim.engine = orpheus_meas::Engine::new();
        (self.sim.hw.restarted, self.sim.hw.switched_off) = (false, false);
        self.sim.hw.amp = false;
    }

    fn second(&mut self) {
        let now = self.sim.hw.ms;
        while let Some(&(_, h)) = self.plan.first().filter(|p| p.0 <= now) {
            self.plan.remove(0);
            match h {
                Hand::UsbOut => self.sim.hw.usb = false,
                Hand::JackIn => self.sim.hw.jack = true,
                Hand::JackOut => self.sim.hw.jack = false,
                Hand::UsbIn => {
                    assert!(!self.sim.hw.jack, "the owner was told the wrong order");
                    self.sim.hw.usb = true;
                }
            }
        }
        if self.dies_at.is_some_and(|t| t <= now) {
            self.dies_at = None;
            self.last_reset = "last reset: watchdog, thread mode at 0x00212345";
            self.restart();
        }
        self.sim.second();
        if self.sim.hw.restarted {
            self.restart();
        }
    }

    /// As `fw/firmware/src/meas.rs` answers.
    fn status(&self, word: &str) -> String {
        let h = self.sim.engine.header();
        format!(
            "meas {word} run={} steps={} plan={} mv={:.0} amp={} jack={} bt=1",
            h.run,
            h.steps,
            self.sim.engine.crc(),
            self.sim.hw.mv,
            u8::from(self.sim.hw.amp || self.amp_stuck),
            u8::from(self.sim.hw.jack)
        )
    }
}

impl Device for Hands {
    fn others(&mut self) -> Vec<String> {
        self.0.borrow().others.clone()
    }
    fn present(&mut self) -> bool {
        let w = self.0.borrow();
        w.sim.hw.usb && !w.stock
    }
    fn info(&mut self) -> Result<(String, u16)> {
        let w = self.0.borrow();
        if w.answers != "orpheus" {
            bail!("no answer to the information request");
        }
        Ok(("sim".into(), w.sim.hw.mv as u16))
    }
    fn send(&mut self, cmd: &str) -> Result<()> {
        let mut w = self.0.borrow_mut();
        assert!(w.sim.hw.usb && w.others.is_empty(), "sent `{cmd}` to the wrong thing");
        w.sent.push(cmd.into());
        w.reply = if let Some(x) = cmd.strip_prefix("meas read ") {
            let (run, at) = x.split_once(' ').unwrap();
            let at: usize = at.parse().unwrap();
            match sim::get(&mut w.sim.vol, orpheus_meas::card::Path::log(run.parse()?).as_str()) {
                Some(b) => {
                    let end = b.len().min(at + 900);
                    format!("log {} {at}\n{}", b.len(), String::from_utf8_lossy(&b[at..end]))
                }
                None => "log none".into(),
            }
        } else if cmd == "meas arm" {
            match w.sim.arm() {
                Ok(()) => w.status("armed 0"),
                Err(e) => format!("meas refused: {e}"),
            }
        } else if cmd == "meas stop" {
            w.sim.engine.stop();
            w.status("off 0")
        } else if cmd == "meas status" {
            let word = match w.sim.engine.phase() {
                Phase::Off => "off 0".to_string(),
                Phase::Armed => "armed 0".into(),
                Phase::Delay(s) => format!("delay {s}"),
                Phase::Step(i) => format!("step {i}"),
                Phase::Ended(e) => format!("{} 0", String::from_utf8_lossy(e.word())),
                Phase::Pull => "pull 0".into(),
            };
            w.status(&word)
        } else if let Some(x) = cmd.strip_prefix("settings test-set ") {
            let (id, v) = x.split_once(' ').unwrap();
            format!("test-set {}={v} ok", crate::args::num(id)?)
        } else if cmd == "settings test-session on" {
            "test-session on held=0 store=ok keys=0".into()
        } else {
            panic!("the tool sent `{cmd}`")
        };
        Ok(())
    }
    fn reply(&mut self) -> Result<String> {
        Ok(self.0.borrow().reply.clone())
    }
    fn upload(&mut self, path: &str, data: &[u8]) -> Result<()> {
        assert!(path.starts_with("/.orpheus/meas/"), "{path}");
        sim::put(&mut self.0.borrow_mut().sim.vol, path, data);
        Ok(())
    }
    fn boot_log(&mut self) -> Result<Vec<String>> {
        Ok(vec!["build sim".into(), self.0.borrow().last_reset.into()])
    }
    fn close(&mut self) {}
    fn sleep(&mut self, ms: u64) {
        let mut w = self.0.borrow_mut();
        w.left_ms += ms;
        while w.left_ms >= 1000 {
            w.left_ms -= 1000;
            w.second();
        }
    }
}

struct Obeys {
    world: Hands,
    yes: &'static str,
}

impl Owner for Obeys {
    fn say(&mut self, text: &str) {
        let mut w = self.world.0.borrow_mut();
        w.said += text;
        w.said.push('\n');
        let now = w.sim.hw.ms;
        if text.contains("THE PLAYER IS ARMED") {
            // What they are told, a few seconds each.
            w.plan = vec![(now + 5000, Hand::UsbOut)];
            if text.contains("plug the audio cable") {
                w.plan.push((now + 15_000, Hand::JackIn));
            }
        } else if text.contains("The run should be over") {
            w.plan = vec![(now + 5000, Hand::JackOut), (now + 12_000, Hand::UsbIn)];
        }
    }
    fn ask(&mut self, _: &str) -> Result<String> {
        Ok(self.yes.into())
    }
}

/// The cable's other end: everything that sounded, with known faults.
struct Fake {
    world: Hands,
    from: u32,
    to: PathBuf,
}

const GAIN: f64 = 0.6;
const RATE: u32 = 44_100;

/// The simulated player's volume, 1.5 dB a step.
fn volume(v: u8) -> f64 {
    undb((f64::from(v) - 20.0) * 1.5)
}

impl Capture for Fake {
    fn what(&self) -> String {
        "a made-up input".into()
    }
    fn start(&mut self, to: &Path) -> Result<()> {
        (self.from, self.to) = (self.world.0.borrow().sim.hw.ms, to.into());
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        let mut w = self.world.0.borrow_mut();
        let fs = f64::from(RATE);
        // (The recorder starts late, by an amount nobody knows.)
        let place = |ms: u32| (f64::from(ms - self.from) / 1000.0 * fs) as usize + 13_457;
        let n = place(w.sim.hw.ms);
        let mut r = Rng::new(5);
        let mut x: Vec<Vec<f64>> = (0..2).map(|_| (0..n).map(|_| 1e-5 * r.normal()).collect()).collect();
        for s in w.sim.hw.sounded.clone() {
            let b = sim::get(&mut w.sim.vol, &s.path).unwrap();
            let y = Wav::bytes(b)?.all()?;
            let g = GAIN * volume(s.volume);
            for (c, x) in x.iter_mut().enumerate() {
                for (i, v) in y[c].iter().enumerate() {
                    let at = place(s.at_ms) + i;
                    if at < place(s.until_ms).min(n) {
                        // 0.2 % of second harmonic at full scale, and the
                        // right channel 0.5 dB down.
                        x[at] += (v + 0.004 * v * v) * g * undb(-0.5 * c as f64);
                    }
                }
            }
        }
        // A tick every 2 s, whatever plays: -54 dBFS of the player.
        for x in &mut x {
            x.iter_mut().skip(7000).step_by(2 * RATE as usize).for_each(|v| *v += 0.002 * GAIN);
        }
        std::fs::write(&self.to, wav::write(RATE, 24, &x))?;
        Ok(())
    }
}

const PLAN: &str = r#"
title = "End to end"
delay_s = 20
[[step]]
name = "response"
signal = "response"
volume = 20
[[step]]
name = "noise"
signal = "noise"
volume = 20
[[step]]
name = "tone, quieter"
signal = "tone"
volume = 16
loops = 3
[[step]]
name = "idle"
idle = true
seconds = 40
"#;

fn world() -> Hands {
    Hands(Rc::new(RefCell::new(World {
        sim: Sim::new(orpheus_fs::host::FaultyDisk::new(sim::card(40), None)),
        others: Vec::new(),
        comes: None,
        stock: false,
        answers: "orpheus",
        amp_stuck: false,
        reply: String::new(),
        sent: Vec::new(),
        said: String::new(),
        left_ms: 0,
        plan: Vec::new(),
        dies_at: None,
        last_reset: "last reset: by command",
    })))
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("orpheus-meas-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn go(w: &Hands, text: &str, dir: &Dir, yes: &'static str) -> Result<()> {
    std::fs::write(dir.0.join("plan.toml"), text)?;
    let c = plan::compile(text, 9)?;
    let mut cap = Fake { world: w.clone(), from: 0, to: PathBuf::new() };
    let mut owner = Obeys { world: w.clone(), yes };
    let cap: Option<&mut dyn Capture> = if c.capture { Some(&mut cap) } else { None };
    run::run(&c, &mut w.clone(), &mut owner, cap, &dir.0)
}

#[test]
fn from_arming_to_the_report() {
    let (w, dir) = (world(), Dir::new("whole"));
    go(&w, PLAN, &dir, "yes\n").unwrap();
    assert!(!w.0.borrow().sim.shorted);
    let said = w.0.borrow().said.clone();
    let order = [
        "RECORDS a made-up input",
        "Nobody wears headphones",
        "Unplug USB",
        "Only then plug the audio",
        "FIRST",
    ];
    let at: Vec<usize> =
        order.iter().map(|s| said.find(s).unwrap_or_else(|| panic!("{s}: {said}"))).collect();
    assert!(at.is_sorted(), "{at:?}");

    let o = analyse_files(&dir.0, None).unwrap();
    assert_eq!((o.run, o.end.as_deref(), o.steps.len()), (9, Some("done"), 4), "{:?}", o.notes);
    let get = |step: usize, name: &str, ch: &str| {
        let s = &o.steps[step];
        let f = s.figures.iter().find(|f| f.name == name && f.channel == ch);
        f.unwrap_or_else(|| panic!("{name} {ch}: {:?} {:?}", s.figures, s.notes)).value
    };
    let near = |v: f64, want: f64, by: f64| assert!((v - want).abs() < by, "{v}, expected {want}");
    near(get(0, "full scale", "L"), 20.0 * GAIN.log10(), 0.02);
    near(get(0, "balance", ""), 0.5, 0.01);
    near(get(0, "response 40 Hz to 16 kHz, most", "L"), 0.0, 0.05);
    near(get(1, "clicks", "L"), 30.0, 6.5);
    near(get(1, "loudest click", "R"), 20.0 * 0.002f64.log10() + 0.5, 1.5);
    // -12 dBFS: half of 0.004 times its amplitude.
    near(get(2, "THD", "L"), 20.0 * (0.002 * undb(-12.0)).log10(), 0.2);
    near(get(2, "level against volume 20", "L"), -6.0, 0.02);
    assert!(o.steps[1].notes.iter().any(|n| n.contains("every 2.000 s")), "{:?}", o.steps[1].notes);
    let u = o.steps[3].used.as_ref().unwrap();
    assert!(u.seconds >= 30 && u.playing == 0.0, "{u:?}");

    // As every run's page: whole, and nothing in it from elsewhere.
    let page = report::html(&o, &["a finding".into()], &std::collections::BTreeMap::new());
    assert!(page.contains("End to end") && page.contains("<svg") && page.contains("a finding"));
    assert!(!page.contains("src=") && !page.contains("href="));
    if let Ok(p) = std::env::var("ORPHEUS_MEAS_PAGE") {
        std::fs::write(p, page).unwrap();
    }
}

#[test]
fn only_the_orpheus_player() {
    let refused = |change: fn(&mut World)| {
        let (w, dir) = (world(), Dir::new("refused"));
        change(&mut w.0.borrow_mut());
        let e = format!("{:#}", go(&w, PLAN, &dir, "yes").unwrap_err());
        (e, w.0.borrow().sent.clone(), w.0.borrow().sim.hw.did.len())
    };
    // The reference player beside it, or in recovery mode, or alone.
    for id in ["10d6:1101", "10d6:10d6"] {
        let change: fn(&mut World) = if id == "10d6:1101" {
            |w| w.others = vec!["10d6:1101".into()]
        } else {
            |w| w.others = vec!["10d6:10d6".into()]
        };
        let (e, sent, did) = refused(change);
        assert!(e.contains(id) && e.contains("never touched"), "{e}");
        assert!(sent.is_empty() && did == 0);
    }
    let (e, sent, _) = refused(|w| w.stock = true);
    assert!(e.contains("no Orpheus player") && sent.is_empty());
    // Orpheus's id, but it answers otherwise.
    let (e, sent, _) = refused(|w| w.answers = "something else");
    assert!(e.contains("nothing was sent") && sent.is_empty(), "{e}");
    // Too weak for the first step: before anything is sent.
    let (e, sent, _) = refused(|w| w.sim.hw.mv = 3600.0);
    assert!(e.contains("3600 mV") && e.contains("3650 mV") && sent.is_empty(), "{e}");
    // The amplifier did not go off: stopped, and the cable not asked for.
    let (e, sent, _) = refused(|w| w.amp_stuck = true);
    assert!(e.contains("Do not plug the jack") && sent.last().unwrap() == "meas stop", "{e}");
}

#[test]
fn no_yes_no_recording() {
    for answer in ["", "no", "y", "YES?"] {
        let (w, dir) = (world(), Dir::new("no"));
        let e = go(&w, PLAN, &dir, answer).unwrap_err().to_string();
        assert!(e.contains("nothing was armed"));
        assert!(!dir.0.join("capture.wav").exists());
        assert!(w.0.borrow().sent.iter().all(|s| s == "meas status"));
    }
}

/// Another device instead of the player after the run: not touched (the
/// simulated bus panics if anything is sent).
#[test]
fn the_wrong_player_comes_back() {
    let (w, dir) = (world(), Dir::new("wrong"));
    w.0.borrow_mut().comes = Some("10d6:1101".into());
    struct Swaps(Hands, u32);
    impl Device for Swaps {
        fn others(&mut self) -> Vec<String> {
            self.1 += 1;
            let mut w = self.0.0.borrow_mut();
            if self.1 > 100
                && let Some(c) = w.comes.take()
            {
                w.others.push(c);
            }
            w.others.clone()
        }
        fn present(&mut self) -> bool {
            self.0.present()
        }
        fn info(&mut self) -> Result<(String, u16)> {
            self.0.info()
        }
        fn send(&mut self, c: &str) -> Result<()> {
            self.0.send(c)
        }
        fn reply(&mut self) -> Result<String> {
            self.0.reply()
        }
        fn upload(&mut self, p: &str, d: &[u8]) -> Result<()> {
            self.0.upload(p, d)
        }
        fn boot_log(&mut self) -> Result<Vec<String>> {
            self.0.boot_log()
        }
        fn close(&mut self) {}
        fn sleep(&mut self, ms: u64) {
            self.0.sleep(ms);
        }
    }
    let c = plan::compile(PLAN, 9).unwrap();
    let mut cap = Fake { world: w.clone(), from: 0, to: PathBuf::new() };
    let mut owner = Obeys { world: w.clone(), yes: "yes" };
    let e =
        run::run(&c, &mut Swaps(w.clone(), 0), &mut owner, Some(&mut cap), &dir.0).unwrap_err().to_string();
    assert!(e.contains("10d6:1101 appeared"), "{e}");
    // What was recorded up to then is closed and kept.
    assert!(dir.0.join("capture.wav").exists());
}

/// A reset in the middle: not taken up again, and said so.
#[test]
fn a_run_cut_off() {
    let (w, dir) = (world(), Dir::new("cut"));
    w.0.borrow_mut().dies_at = Some(110_000);
    go(&w, PLAN, &dir, "yes").unwrap();
    let said = w.0.borrow().said.clone();
    assert!(said.contains("run 9: INCOMPLETE") && said.contains("last reset: watchdog"), "{said}");
    let o = analyse_files(&dir.0, None).unwrap();
    assert!(o.end.is_none() && o.last_start.contains("watchdog"));
    assert!(!o.steps[0].figures.is_empty(), "{:?}", o.steps[0].notes);
    assert!(o.steps[3].notes[0].contains("ended before"));
    let page = report::html(&o, &[], &std::collections::BTreeMap::new());
    assert!(page.contains("Incomplete") && page.contains("last reset: watchdog"));
    // `meas pull` afterwards gives the same.
    let mut owner = Obeys { world: w.clone(), yes: "" };
    run::pull(&mut w.clone(), 9, &dir.0, &mut owner).unwrap();
    assert!(
        run::pull(&mut w.clone(), 8, &dir.0, &mut owner).unwrap_err().to_string().contains("no log of run 8")
    );
}

#[test]
fn loud_plans_say_so() {
    let loud =
        PLAN.replace("delay_s = 20", "delay_s = 20\nloud = true").replacen("volume = 20", "volume = 28", 1);
    let s = run::instructions(&plan::compile(&loud, 1).unwrap());
    assert!(s.contains("Nobody wears headphones") && s.contains("LOUD") && s.contains("volume 28"), "{s}");
    let quiet = run::instructions(&plan::compile(PLAN, 1).unwrap());
    assert!(quiet.contains("Nobody wears headphones") && !quiet.contains("LOUD"));
    let none = std::fs::read_to_string(crate::util::root().join("tests/meas/power.toml")).unwrap();
    assert!(run::instructions(&plan::compile(&none, 1).unwrap()).contains("Nothing goes into the jack"));
}

/// The bus is read from sysfs; a factory-id device is seen in every mode.
#[test]
fn who_is_on_the_bus() {
    let dir = Dir::new("sysfs");
    for (n, v, p) in [("1-1", "10d6", "1101"), ("1-2", "1209", "0001"), ("1-3", "1a86", "7523")] {
        std::fs::create_dir_all(dir.0.join(n)).unwrap();
        std::fs::write(dir.0.join(n).join("idVendor"), format!("{v}\n")).unwrap();
        std::fs::write(dir.0.join(n).join("idProduct"), format!("{p}\n")).unwrap();
    }
    std::fs::create_dir_all(dir.0.join("1-1:1.0")).unwrap();
    let bus = super::on_bus(&dir.0);
    assert_eq!((super::factory(&bus), super::orpheus_players(&bus)), (vec!["10d6:1101".to_string()], 1));
}
