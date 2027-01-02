//! A simulated player for the engine (host only, feature `sim`): time, a
//! battery, the cable, the jack, a card with a file system that can be cut
//! off or full, and what the card task does with the engine's requests, as
//! `fw/firmware/src/meas.rs` does it. It notes what it was asked and what
//! would have sounded.

use std::collections::BTreeMap;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

use orpheus_fs::host::{FaultyDisk, RamDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, SECTOR_SIZE, Volume};
use orpheus_input::Key;
use orpheus_power::clock::Level;

#[path = "../../../tests/keep.rs"]
mod kept;
use kept::keep;

use crate::card::{self, Path, Unusable};
use crate::engine::{Engine, NotArmed, Now, Player, Sound, Work};
use crate::log::{Batch, Counters, Sample};
use crate::plan::{Bt, Look, MAX_FILE, Source};

pub type Disk = FaultyDisk<RamDisk>;

/// What the engine did to the player.
#[derive(Clone, Debug, PartialEq)]
pub enum Did {
    Amp(bool),
    Look(Option<Look>),
    Load(u8),
    Play(u8, bool),
    Stop,
    Radio(Option<u32>),
    Record(Option<Source>),
    Key(Key),
    Bt(Bt),
    Restart,
}

/// Something that sounded at the DAC (whether or not the amplifier was on).
#[derive(Clone, Debug, PartialEq)]
pub struct Sounded {
    pub at_ms: u32,
    pub until_ms: u32,
    pub path: String,
    pub volume: u8,
}

/// The player without its engine.
#[derive(Debug)]
pub struct Hw {
    pub ms: u32,
    pub usb: bool,
    pub jack: bool,
    pub amp: bool,
    /// The amplifier comes on at this time (it takes the card task 0.4 s).
    amp_at: Option<u32>,
    pub mv: f64,
    /// Without the cable, mV a second.
    pub drop: f64,
    pub look: Option<Look>,
    pub did: Vec<(u32, Did)>,
    pub sounded: Vec<Sounded>,
    pub radio: Option<u32>,
    pub recording: Option<Source>,
    pub bt: Bt,
    /// Seconds a device takes to connect; `None`: it never does.
    pub link_s: Option<u32>,
    bt_since: u32,
    asked: Option<(u8, bool)>,
    load: Option<u8>,
    task: Option<u32>,
    failed: bool,
    pub restarted: bool,
    /// The firmware's own rule: under 3.30 V for ten seconds.
    low_s: u8,
    pub switched_off: bool,
    pub paired: bool,
    /// The card task hangs.
    pub hung: bool,
    /// The amplifier does not come on.
    pub amp_dead: bool,
}

impl Player for Hw {
    fn amp(&mut self, on: bool) {
        self.did.push((self.ms, Did::Amp(on)));
        if on {
            self.amp_at = Some(self.ms + 400);
        } else {
            self.amp = false;
            self.amp_at = None;
        }
    }
    fn look(&mut self, l: Option<Look>) {
        self.look = l;
        self.did.push((self.ms, Did::Look(l)));
    }
    fn load(&mut self, i: u8) {
        self.load = Some(i);
        self.did.push((self.ms, Did::Load(i)));
    }
    fn play(&mut self, i: u8, marker: bool) {
        self.asked = Some((i, marker));
        self.failed = false;
        self.did.push((self.ms, Did::Play(i, marker)));
    }
    fn stop(&mut self) {
        self.asked = None;
        if self.task.take().is_some()
            && let Some(s) = self.sounded.last_mut()
        {
            s.until_ms = s.until_ms.min(self.ms);
        }
        self.did.push((self.ms, Did::Stop));
    }
    fn radio(&mut self, khz: Option<u32>) {
        self.radio = khz;
        self.did.push((self.ms, Did::Radio(khz)));
    }
    fn record(&mut self, s: Option<Source>) {
        self.recording = s;
        self.did.push((self.ms, Did::Record(s)));
    }
    fn key(&mut self, k: Key) {
        self.did.push((self.ms, Did::Key(k)));
    }
    fn bt(&mut self, b: Bt) {
        if self.bt != b {
            self.bt_since = self.ms;
        }
        self.bt = b;
        self.did.push((self.ms, Did::Bt(b)));
    }
    fn restart(&mut self) {
        self.restarted = true;
        self.did.push((self.ms, Did::Restart));
    }
}

/// Engine, player and card.
pub struct Sim {
    pub hw: Hw,
    pub engine: Engine,
    pub vol: Volume<'static, Disk>,
    /// Seconds a path plays, for files that are not real ones.
    pub lengths: BTreeMap<String, f64>,
    /// While USB is out the amplifier may be on; both at once: a fault of
    /// the engine, noted here.
    pub shorted: bool,
}

/// An empty card of `mib` MiB; `writes`: sectors until its power is cut.
#[must_use]
pub fn card(mib: usize) -> RamDisk {
    let mut d = RamDisk::from_bytes(vec![0; mib << 20]);
    let mut buf = vec![[0; SECTOR_SIZE]; 64];
    block_on(orpheus_fs::format::format(&mut d, None, 0x1234_5678, &mut buf)).expect("format");
    d
}

/// Mount as the firmware does: writes only under `/.orpheus`.
#[must_use]
pub fn mount(d: Disk) -> Volume<'static, Disk> {
    let cache = keep(vec![CacheSlot::EMPTY; 8].into_boxed_slice());
    let o = MountOptions { write_prefix: Some("/.orpheus"), ..MountOptions::default() };
    block_on(Volume::mount(d, cache, o)).expect("mount")
}

/// Put a file on the card (with the folders to it).
pub fn put(vol: &mut Volume<'static, Disk>, path: &str, data: &[u8]) {
    block_on(async {
        vol.set_write_prefix(None);
        for (i, _) in path.match_indices('/').skip(1) {
            let _ = vol.create_dir(&path[..i]).await;
        }
        let mut f = vol.open(path, OpenMode::Truncate).await.expect("open");
        vol.write(&mut f, data).await.expect("write");
        vol.close(f).await.expect("close");
        vol.flush().await.expect("flush");
        vol.set_write_prefix(Some("/.orpheus"));
    });
}

/// A whole file.
pub fn get(vol: &mut Volume<'static, Disk>, path: &str) -> Option<Vec<u8>> {
    block_on(async {
        let mut f = vol.open(path, OpenMode::Read).await.ok()?;
        let mut b = vec![0; f.size() as usize];
        let n = vol.read_exact_or_eof(&mut f, &mut b).await.ok()?;
        b.truncate(n);
        Some(b)
    })
}

/// Seconds of a plain PCM WAV file, from its head.
fn wav_secs(b: &[u8]) -> Option<f64> {
    let rate = u32::from_le_bytes(b.get(28..32)?.try_into().ok()?);
    (b.starts_with(b"RIFF") && rate > 0).then(|| (b.len() - 44) as f64 / f64::from(rate))
}

impl Sim {
    /// Cable in, 4.0 V, the card as given.
    #[must_use]
    pub fn new(d: Disk) -> Sim {
        Sim {
            hw: Hw {
                ms: 5000,
                usb: true,
                jack: false,
                amp: true,
                amp_at: None,
                mv: 4000.0,
                drop: 0.01,
                look: None,
                did: Vec::new(),
                sounded: Vec::new(),
                radio: None,
                recording: None,
                bt: Bt::Off,
                link_s: Some(4),
                bt_since: 0,
                asked: None,
                load: None,
                task: None,
                failed: false,
                restarted: false,
                low_s: 0,
                switched_off: false,
                paired: true,
                hung: false,
                amp_dead: false,
            },
            engine: Engine::new(),
            vol: mount(d),
            lengths: BTreeMap::new(),
            shorted: false,
        }
    }

    /// `meas arm`, as the firmware's card task does it.
    ///
    /// # Errors
    /// What it answers.
    pub fn arm(&mut self) -> Result<(), String> {
        let mut buf = [0; MAX_FILE + 1];
        let Sim { hw, engine, vol, .. } = self;
        let p = block_on(card::plan(vol, &mut buf)).map_err(|e| match e {
            Unusable::Plan(r) => String::from_utf8_lossy(r.text()).into_owned(),
            e => std::format!("{e:?}"),
        })?;
        block_on(card::prepare(vol, p.header.run)).map_err(|e| std::format!("{e:?}"))?;
        engine.arm(&p, hw.mv as u16, hw.paired, hw).map_err(|e| match e {
            NotArmed::Weak(need) => std::format!("battery {} mV, the plan needs {need} mV", hw.mv as u16),
            e => std::format!("{e:?}"),
        })
    }

    fn now(&self) -> Now {
        let h = &self.hw;
        let linked = match h.bt {
            Bt::Off => true,
            Bt::On => h.ms - h.bt_since > 1500,
            Bt::Stream => h.link_s.is_some_and(|s| h.ms - h.bt_since > s * 1000),
        };
        let work = if h.asked.is_some() || h.task.is_some() || h.recording.is_some() {
            Work::Busy
        } else if h.failed {
            Work::Failed
        } else {
            Work::Idle
        };
        Now {
            ms: h.ms,
            usb: h.usb,
            mv: h.mv as u16,
            jack: h.jack,
            amp: h.amp,
            bt: linked,
            sound: Sound { work, playing: false },
        }
    }

    /// What the card task does between two seconds.
    fn card_task(&mut self) {
        if self.hw.hung {
            return;
        }
        if self.hw.amp_at.is_some_and(|t| t <= self.hw.ms) {
            self.hw.amp_at = None;
            self.hw.amp = !self.hw.usb && !self.hw.amp_dead;
        }
        if self.hw.task.is_some_and(|t| t <= self.hw.ms) {
            self.hw.task = None;
        }
        if let Some(i) = self.hw.load.take() {
            let mut buf = [0; MAX_FILE + 1];
            let p = block_on(card::plan(&mut self.vol, &mut buf)).ok();
            let step = p.filter(|p| p.crc == self.engine.crc()).and_then(|p| p.step(i));
            self.engine.loaded(i, step);
        }
        if let Some((i, marker)) = self.hw.asked.take() {
            let mut buf = [0; MAX_FILE + 1];
            let path = if marker {
                Path::marker(i).as_str().to_string()
            } else {
                let p = block_on(card::plan(&mut self.vol, &mut buf)).ok();
                p.and_then(|p| p.step(i)).map(|s| s.1.to_string()).unwrap_or_default()
            };
            let secs = match self.lengths.get(&path) {
                Some(s) => Some(*s),
                None => get(&mut self.vol, &path).as_deref().and_then(wav_secs),
            };
            if let Some(secs) = secs {
                let until = self.hw.ms + (secs * 1000.0) as u32;
                self.engine.sounds(self.hw.ms, self.hw.mv as u16);
                self.hw.task = Some(until);
                self.hw.sounded.push(Sounded {
                    at_ms: self.hw.ms,
                    until_ms: until,
                    path,
                    volume: self.hw.look.map_or(0, |l| l.volume),
                });
            } else {
                self.hw.failed = true;
            }
        }
        if self.engine.log_due() {
            self.flush();
        }
    }

    /// Write the log out (`audio::drain_flush_rows`).
    pub fn flush(&mut self) {
        let mut buf = vec![0; 2048];
        let (h, crc) = (*self.engine.header(), self.engine.crc());
        let mut b = Batch::default();
        while self.engine.log.more(&mut b, &h, crc, &mut buf) {}
        let ok = block_on(card::append(&mut self.vol, h.run, &buf[..b.len]));
        self.engine.wrote(b, ok);
    }

    /// One second.
    pub fn second(&mut self) {
        if self.hw.restarted || self.hw.switched_off {
            return;
        }
        for _ in 0..10 {
            self.hw.ms += 100;
            if self.engine.holds() && self.engine.watch(self.hw.usb) {
                self.hw.amp = false;
                self.hw.amp_at = None;
            }
            self.card_task();
            self.shorted |= self.engine.holds() && self.hw.usb && self.hw.amp;
        }
        if self.hw.usb {
            self.hw.mv = (self.hw.mv + 0.05).min(4200.0);
        } else {
            self.hw.mv -= self.hw.drop;
        }
        let now = self.now();
        let playing = self.hw.task.is_some();
        let sample = Sample {
            t_s: now.ms / 1000,
            mv: now.mv,
            mv_raw: now.mv,
            percent: 50,
            level: if playing { Level::Mid } else { Level::Low },
            idle: if playing { 60 } else { 95 },
            playing,
            head: 2500,
            light: self.hw.look.and_then(|l| l.light).unwrap_or(0),
            screen: self.hw.look.is_some_and(|l| l.light.is_some()),
            bt: 0,
            n: Counters { dec_us: now.ms * 3, card_io: now.ms / 50, ..Counters::default() },
        };
        self.engine.second(&now, &sample, &mut self.hw);
        // The firmware's own low-battery rule (`ui`): always there.
        self.hw.low_s = if !self.hw.usb && self.hw.mv < 3300.0 { self.hw.low_s + 1 } else { 0 };
        if self.hw.restarted {
            self.flush();
        } else if self.hw.low_s >= 10 {
            self.engine.switching_off(&now);
            self.flush();
            self.hw.switched_off = true;
        }
    }

    pub fn seconds(&mut self, n: u32) {
        for _ in 0..n {
            self.second();
        }
    }

    /// Until `f` or `n` seconds; whether it came true.
    pub fn until(&mut self, n: u32, f: impl Fn(&Sim) -> bool) -> bool {
        (0..n).any(|_| {
            self.second();
            f(self)
        })
    }

    /// The run's log as text.
    pub fn log_text(&mut self, run: u16) -> String {
        get(&mut self.vol, Path::log(run).as_str())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }
}
