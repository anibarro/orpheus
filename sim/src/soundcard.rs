//! The USB sound card's service (UAC-4) and a fake computer using it.
//!
//! The computer talks to the card as a real one does, through the class
//! requests of `orpheus_usb::uac::request` on the same controls the
//! player's keys change, and opens and closes its streams. What it plays
//! and what the microphone hears are levels only.
//!
//! Script: `set:uachost=off|ready|play|record|both|asleep` (what the
//! computer does once the card is offered), `set:uacformat=44100/24`,
//! `set:uacvolume=-12` and `set:uacmute=1` (from the computer),
//! `set:uaclevel=-9` (dBFS, what it plays), `set:uacmic=-24`,
//! `set:uacgaps=3`, `set:uackeys=0` (a computer that ignores the volume
//! and mute keys), `set:uacbroken=1` (the player cannot offer the card).

use anyhow::{Context as _, Result, bail};
use orpheus_apps::soundcard::{self, Format, Info, MediaKey, Meter, Options, Phase, Request, Source};
use orpheus_usb::uac::request::{self, ClassRequest, To};
use orpheus_usb::uac::{Card, Controls, Version, entity};

/// What the fake computer does with the card.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Pc {
    #[default]
    Off,
    Ready,
    Play,
    Record,
    Both,
    Asleep,
}

#[derive(Debug)]
pub struct SimSoundCard {
    /// The firmware has the sound card (`set:uacbuilt=0`: without its
    /// feature `usb-audio`).
    pub built: bool,
    /// The card is offered.
    on: bool,
    /// The player cannot offer it (`set:uacbroken=1`), and that the last
    /// start failed for it.
    broken: bool,
    failed: bool,
    pub pc: Pc,
    pub format: Format,
    pub controls: Controls,
    pub options: Options,
    level: i8,
    mic: i8,
    gaps: u32,
    /// Media keys the computer got.
    pub keys: Vec<MediaKey>,
    /// The computer acts on the volume and mute keys.
    obeys: bool,
    /// Times the computer set the card up.
    pub enumerations: u32,
    /// The panel shows that the microphone is recorded: without that the
    /// computer gets silence.
    pub mic_shown: bool,
}

impl Default for SimSoundCard {
    fn default() -> Self {
        Self {
            built: true,
            on: false,
            broken: false,
            failed: false,
            pc: Pc::Off,
            format: Format { rate: 48_000, bits: 16 },
            controls: Controls::DEFAULT,
            options: Options::default(),
            level: -9,
            mic: -30,
            gaps: 0,
            keys: Vec::new(),
            obeys: true,
            enumerations: 0,
            mic_shown: false,
        }
    }
}

/// The meters' reading of a steady level: the hold a little above.
fn meter(on: bool, l: i8, r: i8) -> Meter {
    if !on {
        return Meter::default();
    }
    let hold = |v: i8| v.saturating_add(3).min(0);
    Meter { bar: [l, r], hold: [hold(l), hold(r)], clip: l >= 0 }
}

impl SimSoundCard {
    #[must_use]
    pub fn card(&self) -> Card {
        self.options.card()
    }

    #[must_use]
    pub const fn is_on(&self) -> bool {
        self.on
    }

    /// The computer would hear the microphone (`host`: it is connected).
    #[must_use]
    pub fn mic_wanted(&self, host: bool) -> bool {
        self.options.mic(self.info(host).capture.is_some(), self.controls.capture.mute)
    }

    /// The card as the screen shows it (the input's meter is what the
    /// computer gets); `host`: a computer is connected.
    #[must_use]
    pub fn info(&self, host: bool) -> Info {
        let pc = if host { self.pc } else { Pc::Off };
        let phase = match pc {
            _ if self.failed => Phase::Failed,
            _ if !self.on => Phase::Off,
            Pc::Off => Phase::Waiting,
            Pc::Ready => Phase::Ready,
            Pc::Asleep => Phase::Asleep,
            _ => Phase::Active,
        };
        let on = phase == Phase::Active;
        let play = (on && matches!(pc, Pc::Play | Pc::Both)).then_some(self.format);
        let capture = (on && matches!(pc, Pc::Record | Pc::Both) && self.options.source != Source::Off)
            .then_some(self.format);
        let source = match self.options.source {
            Source::Microphone if !self.mic_shown => -60,
            Source::Microphone | Source::Radio => self.mic,
            Source::Off => -60,
            Source::Loopback if play.is_some() => self.level,
            Source::Loopback => -60,
        };
        Info {
            phase,
            play,
            capture,
            controls: self.controls,
            out: meter(play.is_some(), self.level, self.level.saturating_sub(4)),
            input: meter(capture.is_some(), source, source),
            gaps: self.gaps,
        }
    }

    pub fn request(&mut self, r: Request, options: Options) {
        match r {
            Request::Start => {
                self.on = !self.broken;
                self.failed = self.broken;
                self.options = options;
                self.enumerations += u32::from(self.on);
            }
            Request::Stop => (self.on, self.failed) = (false, false),
            Request::Key(k) => self.key(k),
            Request::Volume(d) => {
                soundcard::volume_step(&mut self.controls, d);
            }
            Request::Gain(db) => soundcard::set_gain(&mut self.controls, db),
            Request::MuteOutput(m) => self.controls.play.mute = m,
            Request::MuteInput(m) => self.controls.capture.mute = m,
            Request::Apply => {
                if self.on && options.reconnects(&self.options) {
                    self.enumerations += 1;
                }
                self.options = options;
            }
        }
    }

    /// A media key: the computer takes the volume and mute keys as real
    /// ones do, changing its volume and setting the card's to it.
    fn key(&mut self, k: MediaKey) {
        self.keys.push(k);
        if !self.obeys || matches!(self.pc, Pc::Off | Pc::Asleep) {
            return;
        }
        let v = self.controls.play;
        let r = match k {
            MediaKey::VolumeUp => {
                self.host_sets(request::FU_VOLUME, &v.volume.saturating_add(3 * 256).to_le_bytes())
            }
            MediaKey::VolumeDown => {
                self.host_sets(request::FU_VOLUME, &v.volume.saturating_sub(3 * 256).to_le_bytes())
            }
            MediaKey::Mute => self.host_sets(request::FU_MUTE, &[u8::from(!v.mute)]),
            _ => Ok(()),
        };
        r.expect("the card takes its own controls' values");
    }

    /// The volume keys while the card is offered.
    pub fn volume_step(&mut self, delta: i8) -> (u8, u8) {
        self.key(if delta > 0 { MediaKey::VolumeUp } else { MediaKey::VolumeDown });
        soundcard::volume_level(&self.controls)
    }

    /// The computer sets a control of the playback feature unit.
    fn host_sets(&mut self, selector: u8, data: &[u8]) -> Result<()> {
        let r = ClassRequest {
            to: To::Interface,
            request: request::CUR,
            value: u16::from(selector) << 8,
            index: u16::from(entity::PLAY_FEATURE) << 8,
        };
        let card = self.card();
        request::set(&card, &mut self.controls, &r, data).map(|_| ()).ok().context("the card refused")
    }

    /// A `set:uac…` of a script; `None`: not one of them.
    pub fn set(&mut self, key: &str, v: &str) -> Option<Result<()>> {
        Some(match key {
            "uacbuilt" => {
                self.built = v == "1";
                Ok(())
            }
            "uacbroken" => {
                self.broken = v == "1";
                Ok(())
            }
            "uachost" => match v {
                "off" => Ok(Pc::Off),
                "ready" => Ok(Pc::Ready),
                "play" => Ok(Pc::Play),
                "record" => Ok(Pc::Record),
                "both" => Ok(Pc::Both),
                "asleep" => Ok(Pc::Asleep),
                _ => Err(anyhow::anyhow!("uachost: off, ready, play, record, both, asleep")),
            }
            .map(|p| self.pc = p),
            "uacformat" => self.set_format(v),
            "uacvolume" => v
                .parse::<i16>()
                .context("uacvolume: dB")
                .and_then(|db| self.host_sets(request::FU_VOLUME, &db.saturating_mul(256).to_le_bytes())),
            "uacmute" => self.host_sets(request::FU_MUTE, &[u8::from(v == "1")]),
            "uaclevel" => v.parse().context("uaclevel: dBFS").map(|l| self.level = l),
            "uacmic" => v.parse().context("uacmic: dBFS").map(|l| self.mic = l),
            "uacgaps" => v.parse().context("uacgaps: a number").map(|g| self.gaps = g),
            "uackeys" => {
                self.obeys = v != "0";
                Ok(())
            }
            _ => return None,
        })
    }

    fn set_format(&mut self, v: &str) -> Result<()> {
        let (rate, bits) = v.split_once('/').context("uacformat: rate/bits")?;
        let f = Format { rate: rate.parse()?, bits: bits.parse()? };
        if !orpheus_usb::uac::PLAY_RATES.contains(&f.rate) || !matches!(f.bits, 16 | 24) {
            bail!("the card does not offer {v}");
        }
        self.format = f;
        Ok(())
    }

    /// USB Audio version the computer sees.
    #[must_use]
    pub fn version(&self) -> Version {
        self.options.version
    }
}
