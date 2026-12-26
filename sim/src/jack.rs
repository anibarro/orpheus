//! The simulator's back end of the Jack tools (M18; 05 §7.17, §7.19;
//! JACK-0, JACK-1, JACK-3): the `orpheus-jack` engine, the profiles read
//! from the simulated card's `/Peripherals`, the user's presets in
//! `/.orpheus/jack/presets.bin`.
//!
//! While the engine has a mode the simulated time is rendered whatever the
//! screen shows and whether it is on, as the firmware's card task does.
//! [`crate::apps::HostServices`] does the rest of the mode: it pauses the
//! music, stops the radio, turns Bluetooth audio off and puts it back, and
//! ends the mode in silence when something else needs the output
//! ([`SimJack::interrupt`]).
//!
//! Script hooks (`set:`): `profiles=demo` writes the example profiles of
//! `docs/hardware/profiles/` to the card, `profile=TEXT` (with `_` for a
//! space, `|` for a new line, `~` for `"`) a file `TEST.TXT`;
//! `jackcapture=on|off` keeps the rendered samples; `jackfail=on|off`
//! makes card writes fail.

use orpheus_apps::jack::{CODE_SEGMENTS, JackState, Opened, PRESET_DIR, PRESET_FILE, PROFILE_DIR, RATE};
use orpheus_apps::services::DirId;
use orpheus_fs::OpenMode;
use orpheus_fs::host::block_on;
use orpheus_jack::generator::Config;
use orpheus_jack::limits::Limits;
use orpheus_jack::preset::{self, Slots};
use orpheus_jack::profile::MAX_FILE;
use orpheus_jack::{Engine, Frame, Mode, SILENCE};

use crate::media::Media;

/// The example profiles, as shipped in `docs/hardware/profiles/`.
pub const DEMO: [(&str, &str); 5] = [
    ("Camera shutter.txt", include_str!("../../docs/hardware/profiles/Camera shutter.txt")),
    ("Microcontroller.txt", include_str!("../../docs/hardware/profiles/Microcontroller.txt")),
    ("Modular gate and CV.txt", include_str!("../../docs/hardware/profiles/Modular gate and CV.txt")),
    ("Relay board.txt", include_str!("../../docs/hardware/profiles/Relay board.txt")),
    ("Servo.txt", include_str!("../../docs/hardware/profiles/Servo.txt")),
];

pub struct SimJack {
    pub engine: Box<Engine<CODE_SEGMENTS>>,
    pub opened: Opened,
    presets: Option<Slots>,
    /// The last preset written is on the card.
    pub saved: bool,
    /// `set:jackcapture=on`: what went out.
    pub capture: Option<Vec<Frame>>,
    /// `set:jackfail=on`: card writes fail.
    pub fail: bool,
    /// Frames rendered (tests).
    pub frames: u64,
    /// The output is kept for keyed codes.
    pub keep: bool,
    /// What goes out while a code does, for the receiver of `ir.rs`
    /// (`None`: nobody listens).
    pub heard: Option<Vec<Frame>>,
    /// Bluetooth audio as it was before the mode, to put back.
    pub bt_audio: Option<bool>,
    /// To start at another rate when the ramp down is over.
    then: Option<(Config, Limits)>,
    ms: u64,
    last: JackState,
}

impl Default for SimJack {
    fn default() -> Self {
        SimJack {
            engine: Box::new(Engine::new(RATE, Limits::UNMEASURED)),
            opened: Opened::No,
            presets: None,
            saved: false,
            capture: None,
            fail: false,
            frames: 0,
            keep: false,
            heard: None,
            bt_audio: None,
            then: None,
            ms: 0,
            last: JackState::OFF,
        }
    }
}

fn write(media: &mut Media, dir: &str, path: &str, data: &[u8]) -> bool {
    let vol = media.volume();
    let _ = block_on(vol.create_dir(dir));
    let Ok(mut f) = block_on(vol.open(path, OpenMode::Truncate)) else { return false };
    let ok = block_on(vol.write(&mut f, data)).is_ok_and(|n| n == data.len());
    let _ = block_on(vol.close(f));
    let _ = block_on(vol.flush());
    ok
}

impl SimJack {
    #[must_use]
    pub fn state(&self) -> JackState {
        JackState { kept: self.keep, ..JackState::of(&self.engine, self.opened) }
    }

    #[must_use]
    pub fn on(&self) -> bool {
        self.engine.mode() != Mode::Off || self.then.is_some() || self.keep
    }

    /// The output for keyed codes.
    pub fn keep(&mut self, limits: Limits) {
        if !self.keep {
            self.then = None;
            *self.engine = Engine::new(RATE, limits);
            self.opened = Opened::No;
            self.keep = true;
        }
    }

    /// The generator, at the configuration's rate and `limits`. Running
    /// at others, it ramps down first and starts again ([`Self::advance`]).
    pub fn generate(&mut self, cfg: &Config, limits: Limits) {
        self.then = None;
        let fits = *self.engine.limits() == limits && self.engine.rate() == cfg.rate;
        if !fits && self.engine.mode() == Mode::Generator {
            self.engine.stop();
            self.then = Some((*cfg, limits));
            return;
        }
        if !fits || self.engine.mode() != Mode::Generator {
            *self.engine = Engine::new(cfg.rate, limits);
            self.opened = Opened::No;
        }
        // The screens check before they ask.
        let _ = self.engine.generate(cfg);
    }

    /// Read `path` and open it as a profile.
    pub fn open(&mut self, media: &mut Media, path: Option<&str>, limits: Limits) {
        *self.engine = Engine::new(RATE, limits);
        let data = path.map(|p| media.read_file(p)).unwrap_or_default();
        self.opened = if data.is_empty() {
            Opened::Unreadable
        } else {
            // One byte more than a profile may have, as the firmware reads.
            let data = &data[..data.len().min(MAX_FILE + 1)];
            match self.engine.rig.profile.parse(data, RATE, &limits) {
                Ok(()) => {
                    self.engine.open_rig();
                    Opened::Yes
                }
                Err(e) => Opened::Wrong(e),
            }
        };
    }

    /// Something else needs the output: silence at once.
    pub fn interrupt(&mut self) {
        self.then = None;
        if self.on() {
            self.engine.kill();
            self.keep = false;
            if self.opened == Opened::Yes {
                self.opened = Opened::Interrupted;
            }
        }
    }

    pub fn close(&mut self) {
        self.then = None;
        self.engine.kill();
        self.keep = false;
        self.opened = Opened::No;
    }

    pub fn preset(&self, i: usize) -> Option<Config> {
        self.presets.and_then(|p| p.get(i).copied().flatten())
    }

    /// Read the user's presets, once.
    pub fn load(&mut self, media: &mut Media) {
        if self.presets.is_none() {
            self.presets = Some(preset::read(&media.read_file(PRESET_FILE)));
        }
    }

    /// Stop with the ramp.
    pub fn stop(&mut self) {
        self.then = None;
        self.engine.stop();
    }

    pub fn save(&mut self, media: &mut Media, i: usize, c: Option<Config>) {
        self.load(media);
        let mut p = self.presets.unwrap_or_default();
        if let Some(s) = p.get_mut(i) {
            *s = c;
        }
        self.saved = !self.fail && write(media, PRESET_DIR, PRESET_FILE, &preset::write(&p));
        if self.saved {
            self.presets = Some(p);
        }
    }

    pub fn dir(media: &mut Media) -> Option<DirId> {
        media.find_root_dir(PROFILE_DIR)
    }

    /// `set:profiles=demo`.
    pub fn demo(media: &mut Media) -> bool {
        DEMO.iter().all(|(n, t)| write(media, PROFILE_DIR, &format!("{PROFILE_DIR}/{n}"), t.as_bytes()))
    }

    /// `set:profile=TEXT`.
    pub fn test_profile(media: &mut Media, text: &str) -> bool {
        let t: String = text
            .chars()
            .map(|c| match c {
                '_' => ' ',
                '|' => '\n',
                '~' => '"',
                c => c,
            })
            .collect();
        write(media, PROFILE_DIR, &format!("{PROFILE_DIR}/TEST.TXT"), t.as_bytes())
    }

    /// Let `ms` of simulated time pass.
    pub fn advance(&mut self, ms: u64) {
        let rate = u64::from(self.engine.rate());
        let start = self.ms * rate / 1000;
        self.ms += ms;
        let mut n = self.ms * rate / 1000 - start;
        let mut buf = [SILENCE; 256];
        while n > 0 && (self.on() || self.capture.is_some()) {
            let k = n.min(256) as usize;
            let keyed = self.engine.mode() == Mode::Keyed;
            if !self.engine.render(&mut buf[..k])
                && let Some((c, l)) = self.then.take()
            {
                self.generate(&c, l);
            }
            if let Some(h) = self.heard.as_mut().filter(|_| keyed) {
                h.extend_from_slice(&buf[..k]);
            }
            if let Some(c) = self.capture.as_mut() {
                c.extend_from_slice(&buf[..k]);
            }
            self.frames += k as u64;
            n -= k as u64;
        }
    }

    /// Whether the state changed since the last call (an event for the
    /// screens; the running time alone is none).
    pub fn changed(&mut self) -> bool {
        let now = JackState { elapsed_s: 0, ..self.state() };
        core::mem::replace(&mut self.last, now) != now
    }
}
