//! The run engine: armed over USB, started by the cable's going, worked off
//! step by step, ended silent and dark, restarted by the cable's return.
//!
//! ```text
//! Off ─arm─► Armed ─cable out─► Delay ─► Load ► Settle ► Mark ► Run ► Quiet ─┐
//!               ▲ amplifier off     │ amplifier on   ▲────── next step ───────┤
//!               │                   │                                         ▼
//!            restart ◄─cable in── Ended ◄──────────── amplifier off ◄──── Closing
//! ```
//!
//! The rules (each has a test in `tests/interlock.rs`):
//!
//! * **While armed or running, USB and the amplifier exclude each other.**
//!   The jack's return is the amplifier's virtual ground; with USB in, the
//!   recording input's ground would short it. [`Engine::watch`], called at
//!   every key tick, says when to cut; the run is over then.
//! * It acts only through [`Player`]: no power-off, no charger, no
//!   regulator. The firmware's own low-battery switch-off stays as it is.
//! * Every end is silent, amplifier off, screen dark, waiting for USB; USB
//!   means a restart. Nothing of a run survives a restart.

use orpheus_input::Key;

use crate::log::{End, Event, Log, Sample};
use crate::plan::{Bt, Header, Kind, Look, Source, Step, key_of};

/// What the engine may do to the player. There is nothing else.
pub trait Player {
    /// The amplifier with its virtual ground: off at once; on when the card
    /// task gets to it (reported by [`Now::amp`]).
    fn amp(&mut self, on: bool);
    /// Hold volume, clock, power mode and screen like this (`None`: the
    /// user's own again).
    fn look(&mut self, l: Option<Look>);
    /// Read step `i` of the plan; the answer is [`Engine::loaded`].
    fn load(&mut self, i: u8);
    /// Play the step's marker, or its file or folder.
    fn play(&mut self, i: u8, marker: bool);
    /// Stop what plays.
    fn stop(&mut self);
    fn radio(&mut self, khz: Option<u32>);
    /// Into the run's folder.
    fn record(&mut self, s: Option<Source>);
    fn key(&mut self, k: Key);
    fn bt(&mut self, b: Bt);
    fn restart(&mut self);
}

/// What the card task does of the engine's requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Work {
    #[default]
    Idle,
    /// Asked, playing, or a recording is still being saved.
    Busy,
    /// The last request failed.
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sound {
    pub work: Work,
    /// The player's queue plays.
    pub playing: bool,
}

/// A second's view of the player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Now {
    pub ms: u32,
    pub usb: bool,
    pub mv: u16,
    /// Something is in the jack.
    pub jack: bool,
    /// The amplifier is on.
    pub amp: bool,
    /// Bluetooth is as last asked for ([`Player::bt`]).
    pub bt: bool,
    pub sound: Sound,
}

/// Why a plan is not armed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotArmed {
    Busy,
    /// The battery is under this voltage.
    Weak(u16),
    /// A step uses Bluetooth and no device is paired.
    NoDevice,
}

/// Seconds without USB before the cable counts as out.
pub const GONE_S: u8 = 3;
/// The amplifier comes on so many seconds before the first step.
pub const AMP_LEAD_S: u16 = 5;
/// A step may take so long to be read, to fall silent, or the amplifier to
/// come on.
pub const PATIENCE_S: u8 = 15;
/// A voltage counts once it has been there for so many seconds.
pub const STEADY_S: u8 = 5;
/// Armed and nobody pulls the cable: over after half an hour.
pub const ARMED_S: u16 = 30 * 60;
/// How the run ended stays on the screen so long.
pub const NOTICE_S: u8 = 30;
/// From USB's return to the restart after a run: time to see it is meant.
pub const BACK_S: u8 = 5;
/// After USB came during a run: at most so long for the jack to be pulled
/// (the restarted firmware's amplifier is on again).
pub const PULL_S: u8 = 60;
/// Writes to the card that may fail in a row.
pub const CARD_TRIES: u8 = 3;
/// A Bluetooth device may take so long to connect.
pub const LINK_S: u8 = 40;
/// The markers' volume, whatever the step's: −25.5 dB, well above a line
/// input's noise and not loud in a forgotten earphone.
pub const MARK_VOLUME: u8 = 15;
/// Back held so long ends the run.
pub const HOLD_MS: u32 = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Off,
    Armed {
        gone: u8,
        left: u16,
    },
    Delay {
        left: u16,
        late: u8,
    },
    /// Asked for the step's record.
    Load {
        waited: u8,
    },
    /// Bluetooth connects, or a second for the settings.
    Settle {
        waited: u8,
    },
    Mark {
        waited: u8,
    },
    Run,
    /// Over; waiting for silence.
    Quiet {
        waited: u8,
    },
    /// The run is over; waiting for silence, then the amplifier goes.
    Closing {
        waited: u8,
    },
    Ended {
        notice: u8,
        back: u8,
    },
    /// USB is there and so is the jack (or USB came during the run).
    Pull {
        left: u8,
        out: u8,
    },
    /// The restart is asked for.
    Gone,
}

/// For the screen and `meas status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Off,
    /// Pull the USB cable.
    Armed,
    /// Plug the jack: seconds left.
    Delay(u16),
    Step(u8),
    Ended(End),
    /// USB is back: pull the jack.
    Pull,
}

#[derive(Clone, Debug)]
pub struct Engine {
    state: State,
    header: Header,
    crc: u32,
    at: u8,
    step: Option<Step>,
    script: [u8; crate::plan::MAX_TEXT],
    script_len: u8,
    /// Next letter of the script; passes done.
    key: u8,
    loops: u16,
    /// When the first step and this one began, ms.
    run_ms: u32,
    step_ms: u32,
    begun: bool,
    /// Seconds: nothing sounded, the floor, the step's voltage.
    still: u8,
    low: u8,
    reached: u8,
    /// USB was seen between two seconds.
    cut: bool,
    stop: bool,
    /// When Back went down.
    back: Option<u32>,
    failed_writes: u8,
    end: Option<End>,
    pub log: Log,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    #[must_use]
    pub const fn new() -> Engine {
        Engine {
            state: State::Off,
            header: Header {
                run: 0,
                steps: 0,
                discharge: false,
                loud: false,
                floor_mv: 0,
                delay_s: 0,
                max_s: 0,
            },
            crc: 0,
            at: 0,
            step: None,
            script: [0; crate::plan::MAX_TEXT],
            script_len: 0,
            key: 0,
            loops: 0,
            run_ms: 0,
            step_ms: 0,
            begun: false,
            still: 0,
            low: 0,
            reached: 0,
            cut: false,
            stop: false,
            back: None,
            failed_writes: 0,
            end: None,
            log: Log::new(),
        }
    }

    /// The player belongs to a plan: from arming to the restart. Auto-off,
    /// a power-off from the menus and the owner's keys wait.
    #[must_use]
    pub fn holds(&self) -> bool {
        self.state != State::Off
    }

    #[must_use]
    pub fn phase(&self) -> Phase {
        match self.state {
            State::Off => Phase::Off,
            State::Armed { .. } => Phase::Armed,
            State::Delay { left, .. } => Phase::Delay(left),
            State::Pull { .. } => Phase::Pull,
            _ => match self.end {
                Some(e) => Phase::Ended(e),
                None => Phase::Step(self.at),
            },
        }
    }

    #[must_use]
    pub fn header(&self) -> &Header {
        &self.header
    }

    #[must_use]
    pub fn crc(&self) -> u32 {
        self.crc
    }

    /// Arm a checked plan. The amplifier goes off here and now: the cable
    /// is in, and the owner is about to plug the jack.
    ///
    /// # Errors
    /// The run could not go through; nothing has happened.
    pub fn arm(
        &mut self,
        plan: &crate::Plan<'_>,
        mv: u16,
        paired: bool,
        p: &mut impl Player,
    ) -> Result<(), NotArmed> {
        if self.holds() {
            return Err(NotArmed::Busy);
        }
        if mv < plan.header.start_mv() {
            return Err(NotArmed::Weak(plan.header.start_mv()));
        }
        if plan.needs_bt() && !paired {
            return Err(NotArmed::NoDevice);
        }
        *self = Engine::new();
        self.header = plan.header;
        self.crc = plan.crc;
        self.state = State::Armed { gone: 0, left: ARMED_S };
        p.amp(false);
        p.stop();
        Ok(())
    }

    /// Every key tick (10 ms) while [`Engine::holds`]: USB is there or not.
    /// True: cut the amplifier now.
    #[must_use]
    pub fn watch(&mut self, usb: bool) -> bool {
        self.cut |= usb;
        usb && self.holds()
    }

    /// A key of the owner's; true: the run keeps it from the player. Back
    /// held for [`HOLD_MS`] ends the run (after one: restarts), any other
    /// shows again how the run ended.
    #[must_use]
    pub fn owner_key(&mut self, k: Key, down: bool, ms: u32) -> bool {
        if !self.holds() {
            return false;
        }
        if k == Key::Back {
            match (down, self.back) {
                (true, None) => self.back = Some(ms),
                (false, _) => {
                    self.held(ms);
                    self.back = None;
                }
                _ => {}
            }
        }
        if let State::Ended { notice, .. } = &mut self.state
            && down
        {
            *notice = NOTICE_S;
        }
        true
    }

    fn held(&mut self, ms: u32) {
        if self.back.is_some_and(|t| ms.wrapping_sub(t) >= HOLD_MS) {
            // Once: held on, it is not a second command.
            self.back = None;
            self.stop = true;
        }
    }

    /// `meas stop`.
    pub fn stop(&mut self) {
        self.stop = self.holds();
    }

    /// The step asked for, or `None`: the plan is not the one armed any
    /// more, or cannot be read. (The card task's: the player is only acted
    /// on in [`Engine::second`].)
    pub fn loaded(&mut self, i: u8, s: Option<(Step, &str)>) {
        if !matches!(self.state, State::Load { .. }) || i != self.at {
            return;
        }
        let Some((s, text)) = s else {
            self.state = State::Load { waited: PATIENCE_S };
            return;
        };
        let t = text.as_bytes();
        let n = t.len().min(self.script.len());
        self.script[..n].copy_from_slice(&t[..n]);
        self.script_len = n as u8;
        self.step = Some(s);
        self.state = State::Settle { waited: 0 };
    }

    /// What was asked for with [`Player::play`] begins to sound now.
    pub fn sounds(&mut self, ms: u32, mv: u16) {
        match self.state {
            State::Mark { .. } => self.log.event(ms, self.at, mv, Event::Mark),
            State::Run => {
                let e = if self.begun { Event::Again } else { Event::Begin };
                self.begun = true;
                self.log.event(ms, self.at, mv, e);
            }
            _ => {}
        }
    }

    /// The log should be written now ([`Log::begin`]). Once the run is over
    /// because the card cannot be written, it is left alone.
    #[must_use]
    pub fn log_due(&self) -> bool {
        self.holds() && self.log.due() && !(self.end.is_some() && self.failed_writes > CARD_TRIES)
    }

    /// A write of the log is over.
    pub fn wrote(&mut self, b: crate::log::Batch, ok: bool) {
        self.log.end(b, ok);
        self.failed_writes = if ok { 0 } else { self.failed_writes.saturating_add(1) };
    }

    /// The firmware switches off because the battery is empty.
    pub fn switching_off(&mut self, now: &Now) {
        if self.holds() && self.end.is_none() {
            self.end = Some(End::Battery);
            self.log.event(now.ms, self.at, now.mv, Event::End(End::Battery));
        }
    }

    /// The run is under way (not armed only, not over).
    fn running(&self) -> bool {
        self.end.is_none() && !matches!(self.state, State::Off | State::Armed { .. } | State::Gone)
    }

    /// Everything a step or a run may have started stops.
    fn silence(p: &mut impl Player) {
        p.stop();
        p.radio(None);
        p.record(None);
    }

    fn finish(&mut self, e: End, now: &Now, p: &mut impl Player) {
        self.end = Some(e);
        self.stop = false;
        self.still = 0;
        if e == End::Cable {
            // Before anything else.
            p.amp(false);
        }
        self.log.event(now.ms, self.at, now.mv, Event::End(e));
        Self::silence(p);
        p.bt(Bt::Off);
        p.look(Some(Look { light: Some(1), ..Look::DARK }));
        self.state =
            if e == End::Cable { State::Pull { left: PULL_S, out: 0 } } else { State::Closing { waited: 0 } };
    }

    fn next(&mut self, p: &mut impl Player) {
        self.state = State::Load { waited: 0 };
        p.load(self.at);
    }

    /// A second. `s`: for the log, taken while the run is under way.
    pub fn second(&mut self, now: &Now, s: &Sample, p: &mut impl Player) {
        self.held(now.ms);
        self.log.second();
        let usb = core::mem::take(&mut self.cut) || now.usb;
        if usb && self.holds() {
            // `watch` has cut it already; here for a player without one.
            p.amp(false);
        }
        if self.running() {
            let started = !matches!(self.state, State::Delay { .. });
            if started {
                self.log.sample(self.at, s);
            }
            let floor = self.header.floor_mv;
            self.low = if floor != 0 && now.mv <= floor { self.low.saturating_add(1) } else { 0 };
            let end = if usb {
                Some(End::Cable)
            } else if self.stop {
                Some(End::Stopped)
            } else if self.low >= STEADY_S {
                Some(End::Floor)
            } else if self.failed_writes >= CARD_TRIES {
                Some(End::Card)
            } else if started && now.ms.wrapping_sub(self.run_ms) / 1000 >= self.header.max_s {
                Some(End::Time)
            } else {
                None
            };
            if let Some(e) = end {
                self.finish(e, now, p);
                return;
            }
        }
        match self.state {
            State::Off | State::Gone => {}
            State::Armed { gone, left } => {
                let gone = if usb { 0 } else { gone + 1 };
                if self.stop || left == 0 {
                    self.leave(now, p);
                } else if gone >= GONE_S {
                    self.state = State::Delay { left: self.header.delay_s, late: 0 };
                } else {
                    self.state = State::Armed { gone, left: if usb { left - 1 } else { left } };
                }
            }
            State::Delay { left, late } => self.delay(left, late, now, p),
            State::Load { waited } => {
                if waited >= PATIENCE_S {
                    self.finish(End::Fault, now, p);
                } else {
                    self.state = State::Load { waited: waited + 1 };
                }
            }
            State::Settle { waited: 0 } => {
                p.look(Some(Look { volume: MARK_VOLUME, ..Look::DARK }));
                p.bt(self.step.map_or(Bt::Off, |s| s.bt));
                self.state = State::Settle { waited: 1 };
            }
            State::Settle { waited } => {
                if now.bt {
                    self.state = State::Mark { waited: 0 };
                    self.still = 0;
                    p.play(self.at, true);
                } else if waited >= LINK_S {
                    self.log.event(now.ms, self.at, now.mv, Event::Failed);
                    self.over(p);
                } else {
                    self.state = State::Settle { waited: waited + 1 };
                }
            }
            State::Mark { waited } => {
                if self.is_still(now) {
                    self.begin(now, p);
                } else if waited >= PATIENCE_S {
                    self.finish(End::Fault, now, p);
                } else {
                    self.state = State::Mark { waited: waited + 1 };
                }
            }
            State::Run => self.run(now, p),
            State::Quiet { waited } => {
                if self.is_still(now) {
                    self.at += 1;
                    if self.at >= self.header.steps {
                        self.finish(End::Done, now, p);
                    } else {
                        self.next(p);
                    }
                } else if waited >= PATIENCE_S {
                    self.finish(End::Fault, now, p);
                } else {
                    self.state = State::Quiet { waited: waited + 1 };
                }
            }
            State::Closing { waited } => {
                // Silent, or not: it goes off.
                if self.is_still(now) || waited >= PATIENCE_S {
                    p.amp(false);
                    self.state = State::Ended { notice: NOTICE_S, back: 0 };
                } else {
                    self.state = State::Closing { waited: waited + 1 };
                }
            }
            State::Ended { notice, back } => {
                let back = if usb { back + 1 } else { 0 };
                if back >= BACK_S || self.stop {
                    self.leave(now, p);
                    return;
                }
                match notice {
                    0 => {}
                    1 => p.look(Some(Look::DARK)),
                    NOTICE_S => p.look(Some(Look { light: Some(1), ..Look::DARK })),
                    _ => {}
                }
                self.state = State::Ended { notice: notice.saturating_sub(1), back };
            }
            State::Pull { left, out } => {
                let out = if now.jack { 0 } else { out + 1 };
                if left == 0 || out >= GONE_S {
                    self.restart(p);
                } else {
                    self.state = State::Pull { left: left - 1, out };
                }
            }
        }
    }

    /// Restart; with something in the jack only once it is out, or after
    /// [`PULL_S`].
    fn leave(&mut self, now: &Now, p: &mut impl Player) {
        if now.jack {
            self.state = State::Pull { left: PULL_S, out: 0 };
        } else {
            self.restart(p);
        }
    }

    fn restart(&mut self, p: &mut impl Player) {
        p.amp(false);
        self.state = State::Gone;
        p.restart();
    }

    fn delay(&mut self, left: u16, late: u8, now: &Now, p: &mut impl Player) {
        if left == AMP_LEAD_S {
            // The battery without the charger's help.
            if now.mv < self.header.start_mv() {
                self.finish(End::Weak, now, p);
                return;
            }
            p.look(Some(Look::DARK));
            p.amp(true);
        }
        if left > 0 {
            self.state = State::Delay { left: left - 1, late };
        } else if now.amp {
            self.run_ms = now.ms;
            self.next(p);
        } else if late >= PATIENCE_S {
            self.finish(End::Fault, now, p);
        } else {
            self.state = State::Delay { left, late: late + 1 };
        }
    }

    /// Nothing asked for sounds, for two seconds: between two files of a
    /// folder nothing plays for a moment.
    fn is_still(&mut self, now: &Now) -> bool {
        let still = now.sound.work != Work::Busy && !now.sound.playing;
        self.still = if still { self.still.saturating_add(1) } else { 0 };
        self.still >= 2
    }

    fn begin(&mut self, now: &Now, p: &mut impl Player) {
        let Some(s) = self.step else { return };
        self.state = State::Run;
        self.step_ms = now.ms;
        p.look(Some(s.look));
        (self.begun, self.key, self.loops, self.still, self.reached) = (false, 0, 0, 0, 0);
        match s.kind {
            Kind::Play => {
                p.play(self.at, false);
                return;
            }
            Kind::Radio(khz) => p.radio(Some(khz)),
            Kind::Record(src) => p.record(Some(src)),
            Kind::Keys | Kind::Idle => {}
        }
        // What plays reports itself (`sounds`).
        self.sounds(now.ms, now.mv);
    }

    fn run(&mut self, now: &Now, p: &mut impl Player) {
        let Some(s) = self.step else { return };
        let secs = now.ms.wrapping_sub(self.step_ms) / 1000;
        self.reached =
            if s.until_mv != 0 && now.mv <= s.until_mv { self.reached.saturating_add(1) } else { 0 };
        let mut over = s.secs != 0 && secs >= s.secs || self.reached >= STEADY_S;
        match s.kind {
            Kind::Play if !over => {
                if now.sound.work == Work::Failed {
                    self.log.event(now.ms, self.at, now.mv, Event::Failed);
                    over = true;
                } else if self.is_still(now) {
                    self.loops = self.loops.saturating_add(1);
                    self.still = 0;
                    over = s.loops != 0 && self.loops >= s.loops;
                    if !over {
                        p.play(self.at, false);
                    }
                }
            }
            Kind::Keys if !over => {
                if self.key >= self.script_len {
                    self.key = 0;
                    self.loops = self.loops.saturating_add(1);
                    over = s.loops != 0 && self.loops >= s.loops;
                }
                if !over {
                    let c = self.script.get(usize::from(self.key)).copied().unwrap_or(b'.');
                    self.key += 1;
                    if let Some(Some(k)) = key_of(c) {
                        p.key(k);
                    }
                }
            }
            _ => {}
        }
        if over {
            self.log.event(now.ms, self.at, now.mv, Event::Over);
            self.over(p);
        }
    }

    fn over(&mut self, p: &mut impl Player) {
        Self::silence(p);
        self.still = 0;
        self.state = State::Quiet { waited: 0 };
    }
}
