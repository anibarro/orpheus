//! A profile at work: its controls, their values, the sequence running.
//!
//! Sequence time is counted in samples of the output, so an intervalometer
//! runs with the screen off and does not drift: every step starts at the
//! sample nearest its exact time, however long the sequence has run.

use crate::Frame;
use crate::control::{Contact, Control, Doing, Signal};
use crate::limits::{Limits, Refused};
use crate::profile::{Kind, MAX_CONTROLS, Profile, Step};

/// The sequence running.
#[derive(Clone, Copy, Debug)]
struct Run {
    control: u8,
    first: u8,
    len: u8,
    repeat: u16,
    /// Next step, passes done.
    step: u8,
    pass: u16,
    /// When the next step is due: ms since the start.
    due_ms: u64,
    /// Samples since the start.
    at: u64,
}

/// Where a sequence is, for the screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Progress {
    pub control: u8,
    /// Passes done, and of how many (0: until stopped).
    pub pass: u16,
    pub repeat: u16,
    /// Seconds until the next step.
    pub next_s: u32,
}

/// A profile and both contacts.
#[derive(Clone, Debug)]
pub struct Rig {
    pub profile: Profile,
    limits: Limits,
    rate: u32,
    control: Control,
    value: [i16; MAX_CONTROLS],
    /// The control each contact's steady signal comes from.
    owner: [Option<u8>; 2],
    run: Option<Run>,
}

impl Rig {
    #[must_use]
    pub fn new(rate: u32, limits: Limits) -> Rig {
        Rig {
            profile: Profile::EMPTY,
            limits,
            rate,
            control: Control::new(rate),
            value: [0; MAX_CONTROLS],
            owner: [None; 2],
            run: None,
        }
    }

    /// Everything off and the sliders at their start values (after the
    /// profile changed).
    pub fn reset(&mut self) {
        self.off();
        for (i, v) in self.value.iter_mut().enumerate() {
            *v = match self.profile.control(i).map(|c| c.kind) {
                Some(Kind::Slider { start, .. }) => start,
                _ => 0,
            };
        }
    }

    /// All off: both contacts silent, the sequence ended.
    pub fn off(&mut self) {
        self.run = None;
        self.owner = [None; 2];
        self.control.off();
    }

    /// Whether anything is going out or will be.
    #[must_use]
    pub fn active(&self) -> bool {
        self.run.is_some() || !self.control.quiet()
    }

    /// A slider's value.
    #[must_use]
    pub fn value(&self, i: usize) -> i16 {
        self.value.get(i).copied().unwrap_or(0)
    }

    /// Whether toggle or slider `i` gives its signal, or sequence `i`
    /// runs.
    #[must_use]
    pub fn is_on(&self, i: usize) -> bool {
        self.run.is_some_and(|r| usize::from(r.control) == i)
            || self.owner.iter().flatten().any(|o| usize::from(*o) == i)
    }

    /// What contact `c` is doing.
    #[must_use]
    pub fn doing(&self, c: usize) -> Doing {
        self.control.doing(c)
    }

    /// Where the sequence is.
    #[must_use]
    pub fn progress(&self) -> Option<Progress> {
        let r = self.run?;
        let now = r.at * 1000 / u64::from(self.rate);
        Some(Progress {
            control: r.control,
            pass: r.pass,
            repeat: r.repeat,
            next_s: u32::try_from(r.due_ms.saturating_sub(now).div_ceil(1000)).unwrap_or(u32::MAX),
        })
    }

    /// OK on control `i`: press the button, switch the toggle or slider,
    /// start or stop the sequence. `Ok(false)`: a message is still being
    /// sent.
    ///
    /// # Errors
    /// When the output may not (a profile that parsed never does).
    pub fn press(&mut self, i: usize) -> Result<bool, Refused> {
        let Some(c) = self.profile.control(i).copied() else { return Ok(false) };
        match c.kind {
            Kind::Pulse(p) => self.control.set(c.on, Signal::Pulses(p), &self.limits).map(|()| true),
            Kind::Send { s, text } => {
                let Rig { profile, control, limits, .. } = self;
                control.send(c.on, s, profile.bytes(text), limits)
            }
            Kind::Toggle(_) | Kind::Slider { .. } => {
                let on = !self.is_on(i);
                self.switch(i, on).map(|()| true)
            }
            Kind::Sequence { first, len, repeat } => {
                let stop = self.run.is_some_and(|r| usize::from(r.control) == i);
                // One at a time: another one's signals end with it.
                self.off();
                if !stop {
                    self.run = Some(Run {
                        control: i as u8,
                        first,
                        len,
                        repeat,
                        step: 0,
                        pass: 0,
                        due_ms: 0,
                        at: 0,
                    });
                }
                Ok(true)
            }
        }
    }

    /// Toggle or slider `i` on or off.
    fn switch(&mut self, i: usize, on: bool) -> Result<(), Refused> {
        let Some(c) = self.profile.control(i).copied() else { return Ok(()) };
        for k in (0..2).filter(|k| c.on.has(*k)) {
            let mine = self.owner[k].is_some_and(|o| usize::from(o) == i);
            if !on && !mine {
                continue;
            }
            let s = if on { c.signal(self.value(i)) } else { Signal::Off };
            let one = if k == 0 { Contact::Left } else { Contact::Right };
            self.control.set(one, s, &self.limits)?;
            self.owner[k] = on.then_some(i as u8);
        }
        Ok(())
    }

    /// Slider `i` to `v` (kept in its range); heard at once if it is on.
    ///
    /// # Errors
    /// When the output may not (a profile that parsed never does).
    pub fn set(&mut self, i: usize, v: i16) -> Result<(), Refused> {
        let Some(Kind::Slider { min, max, .. }) = self.profile.control(i).map(|c| c.kind) else {
            return Ok(());
        };
        if let Some(slot) = self.value.get_mut(i) {
            *slot = v.clamp(min, max);
        }
        if self.is_on(i) { self.switch(i, true) } else { Ok(()) }
    }

    /// The steps due at this sample. A step that has to wait for a message
    /// to end keeps the ones after it waiting.
    fn steps(&mut self) -> Result<(), Refused> {
        loop {
            let Some(r) = self.run else { return Ok(()) };
            if r.at < (r.due_ms * u64::from(self.rate) + 500) / 1000 {
                return Ok(());
            }
            let mut n = Run { step: r.step + 1, ..r };
            match self.profile.step(r.first, r.step).filter(|_| r.step < r.len) {
                Some(Step::Wait(ms)) => n.due_ms += u64::from(ms),
                Some(Step::Press(c)) => {
                    if !self.press(usize::from(c))? {
                        return Ok(());
                    }
                }
                Some(Step::On(c)) => self.switch(usize::from(c), true)?,
                Some(Step::Off(c)) => self.switch(usize::from(c), false)?,
                Some(Step::Set(c, v)) => {
                    self.set(usize::from(c), v)?;
                    self.switch(usize::from(c), true)?;
                }
                None => {
                    n.step = 0;
                    n.pass = r.pass.saturating_add(1);
                    if r.repeat != 0 && n.pass >= r.repeat {
                        // What the last steps left on goes off with it.
                        self.run = None;
                        for i in 0..self.profile.controls().len() {
                            self.switch(i, false)?;
                        }
                        return Ok(());
                    }
                }
            }
            self.run = Some(n);
        }
    }

    /// The next frame.
    ///
    /// # Errors
    /// When a step asks for what the output may not do.
    pub fn frame(&mut self) -> Result<Frame, Refused> {
        self.steps()?;
        if let Some(r) = &mut self.run {
            r.at += 1;
        }
        Ok(self.control.frame())
    }
}
