//! The engine the firmware's card task and the simulator run: one source
//! at a time, ramps, the guard, silence at every end.

use crate::generator::{Config, Gen};
use crate::guard::Guard;
use crate::keyed::{Code, Keyed};
use crate::limits::{Limits, Refused};
use crate::rig::Rig;
use crate::{Frame, SILENCE};

/// Length of the ramps at a start and a stop, µs.
pub const RAMP_US: u32 = 10_000;

/// What the engine is used for.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Off,
    /// The signal generator.
    Generator,
    /// A device profile.
    Rig,
    /// A keyed carrier.
    Keyed,
}

/// Why the engine is silent.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum End {
    /// Nothing started, or stopped by the user.
    #[default]
    Stopped,
    /// The timer, a single sweep or the code came to its end.
    Finished,
    /// The guard: a constant level.
    Guard,
    /// A step the output may not do.
    Refused(Refused),
}

/// The engine, for codes of at most `N` segments.
#[derive(Clone, Debug)]
pub struct Engine<const N: usize> {
    rate: u32,
    limits: Limits,
    guard: Guard,
    mode: Mode,
    generator: Option<Gen>,
    /// The configuration to start when the ramp down is done.
    then: Option<Config>,
    pub rig: Rig,
    keyed: Option<Keyed<N>>,
    /// Ramp: where (samples), length, direction.
    ramp: u32,
    ramp_len: u32,
    down: bool,
    end: End,
    /// Samples since the start.
    frames: u64,
}

impl<const N: usize> Engine<N> {
    #[must_use]
    pub fn new(rate: u32, limits: Limits) -> Self {
        Engine {
            rate,
            limits,
            guard: Guard::new(rate, !limits.dc),
            mode: Mode::Off,
            generator: None,
            then: None,
            rig: Rig::new(rate, limits),
            keyed: None,
            ramp: 0,
            ramp_len: 0,
            down: false,
            end: End::Stopped,
            frames: 0,
        }
    }

    #[must_use]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    #[must_use]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Why it went silent last.
    #[must_use]
    pub fn end(&self) -> End {
        self.end
    }

    /// Whether a signal is going out (a profile that is open and quiet
    /// gives none).
    #[must_use]
    pub fn sounding(&self) -> bool {
        match self.mode {
            Mode::Off => false,
            Mode::Rig => self.rig.active(),
            _ => true,
        }
    }

    /// How long it has run, ms.
    #[must_use]
    pub fn elapsed_ms(&self) -> u32 {
        u32::try_from(self.frames * 1000 / u64::from(self.rate.max(1))).unwrap_or(u32::MAX)
    }

    /// The generator running.
    #[must_use]
    pub fn generator(&self) -> Option<&Gen> {
        self.generator.as_ref()
    }

    fn begin(&mut self, mode: Mode, ramp_us: u32) {
        self.mode = mode;
        self.guard = Guard::new(self.rate, !self.limits.dc);
        self.ramp = 0;
        self.ramp_len = crate::samples(ramp_us, self.rate);
        self.down = false;
        self.end = End::Stopped;
        self.frames = 0;
    }

    fn drop_sources(&mut self) {
        self.mode = Mode::Off;
        self.generator = None;
        self.keyed = None;
        self.rig.off();
    }

    /// Start the generator, or change it while it runs: frequency, level,
    /// duty and polarity without a break, anything else after a ramp.
    ///
    /// # Errors
    /// When the output may not ([`Config::check`]); what runs goes on.
    pub fn generate(&mut self, cfg: &Config) -> Result<(), Refused> {
        cfg.check(&self.limits)?;
        if cfg.rate != self.rate {
            return Err(Refused::Rate);
        }
        if self.mode != Mode::Off {
            if !self.down
                && let Some(g) = &mut self.generator
                && g.update(cfg)
            {
                return Ok(());
            }
            self.then = Some(*cfg);
            self.go_down();
            return Ok(());
        }
        self.generator = Some(Gen::new(*cfg));
        self.begin(Mode::Generator, if cfg.hard { 0 } else { RAMP_US });
        Ok(())
    }

    /// Open the profile in [`Engine::rig`] (just parsed): silent until a
    /// control is used.
    pub fn open_rig(&mut self) {
        self.drop_sources();
        self.then = None;
        self.rig.reset();
        self.begin(Mode::Rig, 0);
    }

    /// Send a code; `held`: until [`Engine::release_key`].
    pub fn key(&mut self, code: Code<N>, held: bool) {
        self.drop_sources();
        self.then = None;
        self.keyed = Some(Keyed::new(code, held));
        self.begin(Mode::Keyed, 0);
    }

    /// The key of a code came up.
    pub fn release_key(&mut self) {
        if let Some(k) = &mut self.keyed {
            k.release();
        }
    }

    fn go_down(&mut self) {
        if self.down {
            return;
        }
        let hard = self.generator.as_ref().is_some_and(|g| g.config().hard);
        let len = if hard { 0 } else { crate::samples(RAMP_US, self.rate) };
        // From where a ramp up had got to.
        self.ramp = if self.ramp < self.ramp_len && self.ramp_len > 0 {
            (u64::from(len) * u64::from(self.ramp_len - self.ramp) / u64::from(self.ramp_len)) as u32
        } else {
            0
        };
        self.ramp_len = len;
        self.down = true;
    }

    /// Stop with the ramp ("all off", a key, the end of the app).
    pub fn stop(&mut self) {
        self.then = None;
        if self.mode != Mode::Off {
            self.go_down();
        }
    }

    /// Silence now, without a ramp (the output is about to go away).
    pub fn kill(&mut self) {
        self.then = None;
        self.drop_sources();
    }

    /// All controls of the profile off, the profile stays open. Tones stop
    /// where they are: their adapters see the edge at once.
    pub fn all_off(&mut self) {
        self.rig.off();
    }

    /// The ramp's factor for the next frame (`None`: a ramp down is over).
    fn factor(&mut self) -> Option<f32> {
        if self.ramp >= self.ramp_len {
            return if self.down { None } else { Some(1.0) };
        }
        self.ramp += 1;
        let x = self.ramp as f32 / self.ramp_len as f32;
        let x = if self.down { 1.0 - x } else { x };
        // Smooth at both ends.
        Some(x * x * (3.0 - 2.0 * x))
    }

    fn finish(&mut self, end: End) {
        self.drop_sources();
        self.end = end;
        self.down = false;
        if let Some(cfg) = self.then.take()
            && end == End::Stopped
        {
            // It passed the checks when it was asked for.
            let _ = self.generate(&cfg);
        }
    }

    /// The next frames; silence where nothing plays. False: nothing plays
    /// any more.
    pub fn render(&mut self, out: &mut [Frame]) -> bool {
        for piece in out.chunks_mut(16) {
            piece.fill(SILENCE);
            if self.mode == Mode::Off {
                continue;
            }
            let mut end = None;
            match self.mode {
                Mode::Off => {}
                Mode::Generator => {
                    if let Some(g) = &mut self.generator {
                        g.render(piece);
                        // Down over its last samples.
                        let left = g.left();
                        if left.is_some_and(|l| l <= u64::from(crate::samples(RAMP_US, self.rate)))
                            && !g.config().hard
                            && !self.down
                        {
                            self.end = End::Finished;
                            self.go_down();
                        } else if left == Some(0) {
                            end = Some(End::Finished);
                        }
                    }
                }
                Mode::Rig => {
                    for f in piece.iter_mut() {
                        match self.rig.frame() {
                            Ok(v) => *f = v,
                            Err(e) => end = end.or(Some(End::Refused(e))),
                        }
                    }
                }
                Mode::Keyed => {
                    if let Some(k) = &mut self.keyed {
                        k.render(piece);
                        if k.finished() {
                            end = Some(End::Finished);
                        }
                    }
                }
            }
            if self.down || self.ramp < self.ramp_len {
                for f in piece.iter_mut() {
                    match self.factor() {
                        Some(1.0) => {}
                        Some(x) => *f = f.map(|v| (f32::from(v) * x) as i16),
                        None => {
                            *f = SILENCE;
                            let why = if self.end == End::Finished { End::Finished } else { End::Stopped };
                            end = end.or(Some(why));
                        }
                    }
                }
            }
            if !self.guard.pass(piece) {
                piece.fill(SILENCE);
                self.then = None;
                end = Some(End::Guard);
            }
            self.frames += piece.len() as u64;
            if let Some(e) = end {
                self.finish(e);
            }
        }
        self.mode != Mode::Off
    }
}
