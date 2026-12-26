//! A run's plan as the owner writes it (TOML, `tests/meas/*.toml`), made
//! into what the player gets: the plan file (`orpheus_meas::plan`), the
//! steps' markers and the signals.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use orpheus_meas::plan::{self, Bt, Header, Kind, Look, MAX_FILE, Refused, Source, Step};
use orpheus_power::clock::Level;
use orpheus_power::governor::PowerMode;
use serde::Deserialize;

use super::signal::{self, Part};
use super::wav;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    title: String,
    /// The jack is recorded (default yes).
    #[serde(default = "yes")]
    capture: bool,
    /// May go down to the firmware's own switch-off (D-13).
    #[serde(default)]
    discharge: bool,
    /// May be louder than volume 20.
    #[serde(default)]
    loud: bool,
    #[serde(default = "floor")]
    floor_mv: u16,
    #[serde(default = "delay")]
    delay_s: u16,
    /// The run ends after this, whatever happens (default: twice the time
    /// the steps take, and ten minutes).
    max_minutes: Option<f64>,
    /// Settings for this run only, by number; the sound settings are
    /// neutral unless named here.
    #[serde(default)]
    settings: BTreeMap<String, i16>,
    step: Vec<StepFile>,
}

fn yes() -> bool {
    true
}
fn floor() -> u16 {
    plan::FLOOR_MV
}
fn delay() -> u16 {
    60
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StepFile {
    name: String,
    // What it does: one of these.
    signal: Option<String>,
    play: Option<String>,
    radio_mhz: Option<f64>,
    record: Option<String>,
    keys: Option<String>,
    #[serde(default)]
    idle: bool,
    // A signal's.
    #[serde(default = "rate")]
    rate: u32,
    #[serde(default = "bits")]
    bits: u16,
    /// The length of `noise`, `clock` and `tone`.
    #[serde(default = "signal_s")]
    signal_s: f64,
    // Its end.
    seconds: Option<u32>,
    minutes: Option<f64>,
    loops: Option<u16>,
    until_mv: Option<u16>,
    // What it sets.
    #[serde(default)]
    volume: u8,
    clock: Option<u32>,
    power: Option<String>,
    /// Backlight level; not given: the screen is off.
    backlight: Option<u8>,
    bluetooth: Option<String>,
}

fn rate() -> u32 {
    44_100
}
fn bits() -> u16 {
    16
}
fn signal_s() -> f64 {
    10.0
}

/// A step as the analysis needs it.
#[derive(Clone, Debug)]
pub struct Named {
    pub name: String,
    pub volume: u8,
    /// Signal, and what it consists of.
    pub signal: Option<(String, Vec<Part>)>,
}

#[derive(Clone, Debug)]
pub struct Compiled {
    pub title: String,
    pub capture: bool,
    pub header: Header,
    pub crc: u32,
    pub steps: Vec<Named>,
    pub plan: Vec<u8>,
    /// Path on the card, contents.
    pub files: BTreeMap<String, Vec<u8>>,
    pub settings: BTreeMap<u16, i16>,
    /// Seconds the steps take together, as far as it can be said.
    pub secs: u32,
    pub loudest: u8,
}

/// Loading, settling, marker and silence around a step, s.
const AROUND: f64 = 10.0;

pub fn compile(text: &str, run: u16) -> Result<Compiled> {
    let f: File = toml::from_str(text)?;
    ensure!(!f.step.is_empty(), "no [[step]]");
    let mut files = BTreeMap::new();
    let (mut steps, mut named, mut secs, mut open) = (Vec::new(), Vec::new(), 0.0, false);
    for (i, s) in f.step.iter().enumerate() {
        let (step, text, sig, takes) =
            one(s, &mut files).with_context(|| format!("step {i} `{}`", s.name))?;
        // The marker at the signal's own rate: no other sample rate between.
        let m = signal::marker(run, i as u8, s.rate);
        files.insert(format!("/.orpheus/meas/m{i}.wav"), wav::write(s.rate, 16, &[m.clone(), m]));
        secs += AROUND + takes.unwrap_or(0.0);
        open |= takes.is_none();
        named.push(Named { name: s.name.clone(), volume: s.volume, signal: sig });
        steps.push((step, text));
    }
    let max_s = match f.max_minutes {
        Some(m) => (m * 60.0) as u32,
        None if open => bail!("max_minutes is needed: a step's length is not known"),
        None => (secs * 2.0) as u32 + 600,
    };
    let header = Header {
        run,
        steps: steps.len() as u8,
        discharge: f.discharge,
        loud: f.loud,
        floor_mv: f.floor_mv,
        delay_s: f.delay_s,
        max_s,
    };
    let refs: Vec<(Step, &str)> = steps.iter().map(|(s, t)| (*s, t.as_str())).collect();
    let mut b = vec![0; MAX_FILE];
    let n = plan::write(&header, &refs, &mut b).map_err(|e| {
        let name = e.step().and_then(|i| f.step.get(usize::from(i))).map_or("", |s| s.name.as_str());
        let more = match e {
            Refused::Loud(_) => format!(" (over volume {}: `loud = true`)", plan::QUIET_VOLUME),
            Refused::Floor => format!(" (under {} mV: `discharge = true`)", plan::FLOOR_MV),
            _ => String::new(),
        };
        anyhow::anyhow!(
            "{}{}{name}{more}",
            String::from_utf8_lossy(e.text()),
            e.step().map_or(String::new(), |i| format!("{i} "))
        )
    })?;
    b.truncate(n);
    // The run's own settings: nothing between the file and the DAC, no
    // key clicks and no screen reader, unless the plan says otherwise.
    let mut settings: BTreeMap<u16, i16> =
        [0x0101, 0x0102, 0x0103, 0x0104, 0x0105, 0x0106, 0x0108, 0x1004].map(|id| (id, 0)).into();
    for (k, v) in &f.settings {
        let id = u16::try_from(crate::args::num(k)?)?;
        ensure!(crate::dev::soak::session_settable(id), "settings: {k} cannot be set for a run");
        settings.insert(id, *v);
    }
    Ok(Compiled {
        title: f.title,
        capture: f.capture,
        header,
        crc: orpheus_meas::Plan::parse(&b).map_err(|e| anyhow::anyhow!("{e:?}"))?.crc,
        steps: named,
        plan: b,
        files,
        settings,
        secs: (secs as u32).min(max_s),
        loudest: f.step.iter().map(|s| s.volume).max().unwrap_or(0),
    })
}

type One = (Step, String, Option<(String, Vec<Part>)>, Option<f64>);

fn one(s: &StepFile, files: &mut BTreeMap<String, Vec<u8>>) -> Result<One> {
    let what = [
        s.signal.is_some(),
        s.play.is_some(),
        s.radio_mhz.is_some(),
        s.record.is_some(),
        s.keys.is_some(),
        s.idle,
    ];
    ensure!(
        what.iter().filter(|w| **w).count() == 1,
        "one of signal, play, radio_mhz, record, keys and idle is needed"
    );
    ensure!(
        matches!(s.rate, 44_100 | 48_000) && matches!(s.bits, 16 | 24),
        "rate 44100 or 48000, bits 16 or 24"
    );
    let khz = |mhz: f64| (mhz * 1000.0).round() as u32;
    let mut loops = s.loops;
    let (mut text, mut sig, mut length) = (String::new(), None, None);
    let kind = if let Some(name) = &s.signal {
        ensure!((1.0..=600.0).contains(&s.signal_s), "signal_s: 1 to 600");
        let parts = signal::parts(name, s.rate, s.signal_s)?;
        let samples = signal::make(&parts, s.rate);
        length = Some(samples[0].len() as f64 / f64::from(s.rate));
        text = format!("/.orpheus/meas/signals/{name}-{}-{}-{}.wav", s.rate / 100, s.bits, s.signal_s);
        files.entry(text.clone()).or_insert_with(|| wav::write(s.rate, s.bits, &samples));
        sig = Some((name.clone(), parts));
        if s.seconds.is_none() && s.minutes.is_none() && s.until_mv.is_none() {
            loops = loops.or(Some(1));
        }
        Kind::Play
    } else if let Some(p) = &s.play {
        text.clone_from(p);
        Kind::Play
    } else if let Some(m) = s.radio_mhz {
        Kind::Radio(khz(m))
    } else if let Some(r) = &s.record {
        Kind::Record(match r.split_once(' ') {
            None if r == "mic" => Source::Mic,
            None if r == "line" => Source::Line,
            Some(("fm", mhz)) => Source::Fm(khz(mhz.parse().context("record = \"fm 98.5\"")?)),
            _ => bail!("record: mic, line or `fm MHZ`"),
        })
    } else if let Some(k) = &s.keys {
        text.clone_from(k);
        length = Some(k.len() as f64);
        Kind::Keys
    } else {
        Kind::Idle
    };
    let secs = s.seconds.unwrap_or(0) + s.minutes.map_or(0, |m| (m * 60.0) as u32);
    let look = Look {
        volume: s.volume,
        clock: match s.clock {
            None => None,
            Some(24) => Some(Level::Low),
            Some(48) => Some(Level::Base),
            Some(96) => Some(Level::Mid),
            Some(144) => Some(Level::High),
            Some(192) => Some(Level::Turbo),
            Some(288) => Some(Level::Max),
            Some(x) => bail!("clock {x}: 24, 48, 96, 144, 192 or 288 MHz"),
        },
        power: match s.power.as_deref() {
            None | Some("automatic") => PowerMode::Auto,
            Some("saver") => PowerMode::Saver,
            Some("high") => PowerMode::High,
            Some(x) => bail!("power {x}: automatic, saver or high"),
        },
        light: s.backlight,
    };
    let bt = match s.bluetooth.as_deref() {
        None | Some("off") => Bt::Off,
        Some("on") => Bt::On,
        Some("stream") => Bt::Stream,
        Some(x) => bail!("bluetooth {x}: off, on or stream"),
    };
    let step = Step { kind, look, bt, secs, loops: loops.unwrap_or(0), until_mv: s.until_mv.unwrap_or(0) };
    let by_loops = loops.filter(|n| *n > 0).and_then(|n| length.map(|l| l * f64::from(n)));
    let takes = match (secs, by_loops) {
        (0, l) => l,
        (s, Some(l)) => Some(l.min(f64::from(s))),
        (s, None) => Some(f64::from(s)),
    };
    Ok((step, text, sig, takes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan() {
        let c = compile(
            r#"
            title = "x"
            [settings]
            "0x0103" = 3
            [[step]]
            name = "response"
            signal = "response"
            volume = 20
            [[step]]
            name = "standby"
            idle = true
            minutes = 5
            [[step]]
            name = "song"
            play = "/Music/a.mp3"
            seconds = 30
            clock = 144
            power = "saver"
            backlight = 6
            bluetooth = "stream"
            "#,
            7,
        )
        .unwrap();
        let p = orpheus_meas::Plan::parse(&c.plan).unwrap();
        assert_eq!((p.header.run, p.header.floor_mv, p.header.steps, p.crc), (7, 3550, 3, c.crc));
        let (s, t) = p.step(0).unwrap();
        assert_eq!((s.loops, t), (1, "/.orpheus/meas/signals/response-441-16-10.wav"));
        assert!(p.needs_bt() && c.files.contains_key(t));
        assert_eq!(c.files.len(), 4);
        assert!((350..400).contains(&c.secs), "{}", c.secs);
        assert_eq!((c.settings[&0x0103], c.settings[&0x0101]), (3, 0));
    }

    #[test]
    fn what_is_wrong_is_said() {
        let e = |head: &str, step: &str| {
            let t = format!("title = \"x\"\n{head}\n[[step]]\nname = \"s\"\n{step}\n");
            format!("{:#}", compile(&t, 1).unwrap_err())
        };
        assert!(e("", "idle = true\nseconds = 5\nvolume = 21").contains("`loud = true`"));
        assert!(e("floor_mv = 3400", "idle = true\nseconds = 5").contains("`discharge = true`"));
        assert!(e("", "idle = true\nplay = \"/a\"\nseconds = 5").contains("one of signal, play"));
        assert!(e("", "play = \"/a\"\nloops = 2").contains("max_minutes"));
        assert!(e("", "signal = \"hum\"").contains("no signal `hum`"));
        assert!(e("", "play = \"/a\"\nseconds = 5\nclock = 24").contains("step 0 s"));
        assert!(e("", "idle = true\nseconds = 5\nvolum = 3").contains("volum"));
        assert!(e("power_off = true", "idle = true\nseconds = 5").contains("power_off"));
    }

    /// The plans that come with the tool.
    #[test]
    fn the_shipped_plans() {
        let dir = crate::util::root().join("tests/meas");
        let mut n = 0;
        for f in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            let c = compile(&std::fs::read_to_string(f.path()).unwrap(), 1)
                .unwrap_or_else(|e| panic!("{:?}: {e:#}", f.path()));
            assert!(c.loudest <= plan::QUIET_VOLUME, "{:?} is loud", f.path());
            n += 1;
        }
        assert!(n >= 4);
    }
}
