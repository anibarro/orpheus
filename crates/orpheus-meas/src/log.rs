//! The run's log: a row every ten seconds and a line for every event, kept
//! in RAM until the card task writes them (about once a minute, and at
//! once when a step begins or the run ends).
//!
//! ```text
//! # orpheus meas log v1 run=12 plan=0x1234abcd steps=9 floor=3550
//! t_s,step,mv,…
//! # t=81250 step=0 mark
//! 90,0,3921,…
//! # t=700100 end floor mv=3549
//! ```
//!
//! Nothing leaves the RAM before the card has it. A write that failed is
//! made again, after a line end: what the card has of the first try is a
//! line cut short or one there twice, and the reader takes neither.

use orpheus_power::clock::Level;
use orpheus_power::drain::{Writer, bt_word};

/// Seconds a row covers.
pub const ROW_S: u8 = 10;
/// Rows and events held.
pub const HELD: usize = 14;
/// A write is due with this many held.
const DUE: usize = 6;
/// A write that failed is made again after so many seconds: a card that
/// is only slow or being mounted anew gets its time.
pub const RETRY_S: u8 = 10;
/// Longest line.
pub const LINE_MAX: usize = 160;
pub const COLUMNS: &str = "t_s,step,mv,mv_raw,percent,s_low,s_base,s_mid,s_high,s_turbo,s_max,idle,play_s,\
dec_us,dec_n,loads,card_io,underruns,corrupt,head,light,screen,bt";

/// What the firmware knows each second. The counters only ever grow, or
/// start again at 0 with a track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub dec_us: u32,
    pub dec_n: u32,
    pub loads: u32,
    pub card_io: u32,
    pub underruns: u32,
    pub corrupt: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub t_s: u32,
    pub mv: u16,
    pub mv_raw: u16,
    pub percent: u8,
    pub level: Level,
    /// Thread mode's idle share, %.
    pub idle: u8,
    pub playing: bool,
    /// Least frames queued at the DAC since the last sample.
    pub head: u16,
    pub light: u8,
    pub screen: bool,
    pub bt: u8,
    pub n: Counters,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub step: u8,
    /// The last second's values; the counters as grown over the row.
    pub s: Sample,
    pub secs: [u8; 6],
    pub idle: u8,
    pub play_s: u8,
}

/// How a run ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// All steps done.
    Done,
    /// The voltage floor.
    Floor,
    /// Too little charge to start with once the cable was out.
    Weak,
    /// The plan's longest time.
    Time,
    /// USB came back during the run.
    Cable,
    /// Back held, or `meas stop`.
    Stopped,
    /// Something did not answer (the card task, the amplifier).
    Fault,
    /// The log cannot be written (card full, or gone).
    Card,
    /// The firmware's own low-battery switch-off.
    Battery,
}

impl End {
    #[must_use]
    pub fn word(self) -> &'static [u8] {
        match self {
            End::Done => b"done",
            End::Floor => b"floor",
            End::Weak => b"weak",
            End::Time => b"time",
            End::Cable => b"cable",
            End::Stopped => b"stopped",
            End::Fault => b"fault",
            End::Card => b"card",
            End::Battery => b"battery",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The step's marker begins to sound.
    Mark,
    /// The step itself begins (what it plays begins to sound).
    Begin,
    /// Its file is played again, or its script begins again.
    Again,
    /// The step is over.
    Over,
    /// It could not be carried out (no such file).
    Failed,
    End(End),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Row(Row),
    Event { ms: u32, step: u8, mv: u16, e: Event },
}

/// Counter growth: a counter that is smaller than before started again.
fn grown(now: u32, before: u32) -> u32 {
    if now >= before { now - before } else { now }
}

/// The row in the making, and what waits for the card.
#[derive(Clone, Debug)]
pub struct Log {
    row: Option<Row>,
    /// Samples in it, and their idle shares' sum.
    n: u8,
    idle: u16,
    last: Option<Counters>,
    held: [Option<Entry>; HELD],
    /// Entries ever taken and ever written (`held` is a ring over them).
    taken: u32,
    written: u32,
    /// Entries lost: the ring was full.
    lost: u32,
    urgent: bool,
    header: bool,
    torn: bool,
    /// Seconds before the next try after a write that failed.
    wait: u8,
}

impl Default for Log {
    fn default() -> Self {
        Self::new()
    }
}

/// A write in the making: [`Log::more`] into it until it says no.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub len: usize,
    begun: bool,
    upto: u32,
    lost: u32,
}

impl Log {
    #[must_use]
    pub const fn new() -> Log {
        Log {
            row: None,
            n: 0,
            idle: 0,
            last: None,
            held: [None; HELD],
            taken: 0,
            written: 0,
            lost: 0,
            urgent: false,
            header: false,
            torn: false,
            wait: 0,
        }
    }

    fn push(&mut self, e: Entry) {
        if self.taken - self.written >= HELD as u32 {
            self.written += 1;
            self.lost += 1;
        }
        self.held[self.taken as usize % HELD] = Some(e);
        self.taken += 1;
    }

    pub fn event(&mut self, ms: u32, step: u8, mv: u16, e: Event) {
        self.cut();
        self.push(Entry::Event { ms, step, mv, e });
        self.urgent |= matches!(e, Event::Begin | Event::Failed | Event::End(_));
    }

    /// A second.
    pub fn sample(&mut self, step: u8, s: &Sample) {
        let last = self.last.replace(s.n).unwrap_or(s.n);
        let r = self.row.get_or_insert(Row {
            step,
            s: Sample { n: Counters::default(), head: u16::MAX, ..*s },
            secs: [0; 6],
            idle: 0,
            play_s: 0,
        });
        let n = r.s.n;
        r.s = Sample {
            head: r.s.head.min(s.head),
            n: Counters {
                dec_us: n.dec_us.saturating_add(grown(s.n.dec_us, last.dec_us)),
                dec_n: n.dec_n.saturating_add(grown(s.n.dec_n, last.dec_n)),
                loads: n.loads.saturating_add(grown(s.n.loads, last.loads)),
                card_io: n.card_io.saturating_add(grown(s.n.card_io, last.card_io)),
                underruns: n.underruns.saturating_add(grown(s.n.underruns, last.underruns)),
                corrupt: n.corrupt.saturating_add(grown(s.n.corrupt, last.corrupt)),
            },
            ..*s
        };
        if let Some(x) = r.secs.get_mut(s.level as usize) {
            *x += 1;
        }
        r.play_s += u8::from(s.playing);
        self.idle += u16::from(s.idle.min(100));
        self.n += 1;
        if self.n >= ROW_S {
            self.cut();
        }
    }

    /// The row so far, if there is one: a step's rows are its own.
    fn cut(&mut self) {
        if let Some(mut r) = self.row.take() {
            r.idle = (self.idle / u16::from(self.n.max(1))) as u8;
            self.push(Entry::Row(r));
        }
        self.n = 0;
        self.idle = 0;
    }

    /// The card should be written to.
    #[must_use]
    pub fn due(&self) -> bool {
        self.wait == 0 && (self.urgent || self.taken - self.written >= DUE as u32)
    }

    /// A second went by.
    pub fn second(&mut self) {
        self.wait = self.wait.saturating_sub(1);
    }

    /// The next line of what waits, as text into `out` behind what `b` has
    /// already; false: that is all, or `out` is full. A line at a time: the
    /// firmware holds interrupts off for each. Nothing is forgotten before
    /// [`Log::end`].
    #[must_use]
    pub fn more(&self, b: &mut Batch, head: &crate::plan::Header, crc: u32, out: &mut [u8]) -> bool {
        let Some(out) = out.get_mut(b.len..).filter(|o| o.len() >= 2 * LINE_MAX) else { return false };
        let mut w = Writer::new(out);
        if !b.begun {
            *b = Batch { len: 0, begun: true, upto: self.written, lost: self.lost };
            if self.torn {
                w.b(b'\n');
            }
            if !self.header {
                w.s(b"# orpheus meas log v1 run=").u(u32::from(head.run)).s(b" plan=").u(crc);
                w.s(b" steps=").u(u32::from(head.steps)).s(b" floor=").u(u32::from(head.floor_mv));
                w.b(b'\n').s(COLUMNS.as_bytes()).b(b'\n');
            }
            if self.lost > 0 {
                w.s(b"# lost ").u(self.lost).b(b'\n');
            }
        }
        // (The full ring may have pushed some out since the last line.)
        b.upto = b.upto.max(self.written);
        let any = b.upto < self.taken;
        if any {
            if let Some(e) = &self.held[b.upto as usize % HELD] {
                line(&mut w, e);
            }
            b.upto += 1;
        }
        b.len += w.len();
        any
    }

    /// The write of `b` is over.
    pub fn end(&mut self, b: Batch, ok: bool) {
        self.torn = !ok;
        self.wait = if ok { 0 } else { RETRY_S };
        if ok {
            self.header = true;
            self.lost -= b.lost;
            // (More may have been pushed out of the full ring meanwhile.)
            self.written = self.written.max(b.upto);
            self.urgent &= self.written < self.taken;
        }
    }

    /// Nothing waits.
    #[must_use]
    pub fn clean(&self) -> bool {
        self.written == self.taken && self.header
    }
}

fn line(w: &mut Writer<'_>, e: &Entry) {
    match e {
        Entry::Row(r) => {
            let s = &r.s;
            let head = [s.t_s, u32::from(r.step), u32::from(s.mv), u32::from(s.mv_raw), u32::from(s.percent)];
            for v in head {
                w.u(v).b(b',');
            }
            for v in r.secs {
                w.u(u32::from(v)).b(b',');
            }
            let n = &s.n;
            for v in [
                u32::from(r.idle),
                u32::from(r.play_s),
                n.dec_us,
                n.dec_n,
                n.loads,
                n.card_io,
                n.underruns,
                n.corrupt,
                u32::from(s.head),
                u32::from(s.light),
                u32::from(s.screen),
            ] {
                w.u(v).b(b',');
            }
            w.s(bt_word(s.bt)).b(b'\n');
        }
        Entry::Event { ms, step, mv, e } => {
            w.s(b"# t=").u(*ms).s(b" step=").u(u32::from(*step)).b(b' ');
            match e {
                Event::Mark => w.s(b"mark"),
                Event::Begin => w.s(b"begin"),
                Event::Again => w.s(b"again"),
                Event::Over => w.s(b"over"),
                Event::Failed => w.s(b"failed"),
                Event::End(x) => w.s(b"end ").s(x.word()),
            };
            w.s(b" mv=").u(u32::from(*mv));
            if matches!(e, Event::End(End::Floor | End::Weak | End::Battery)) {
                w.s(b" (no charging: USB is out)");
            }
            w.b(b'\n');
        }
    }
}
