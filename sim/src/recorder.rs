//! The simulator's recorder (WP UI-5b): the same session the firmware's
//! card task runs (`orpheus_rec::session`) fed by a fake ADC (tones,
//! noise, speech-like bursts), writing real WAV/FLAC files through
//! `orpheus-fs` onto the simulated card's `/Recordings`, in simulated
//! time. `set:recstall=MS` makes the card answer nothing for a while (the
//! write-behind ring fills, blocks drop and are counted).

use orpheus_apps::services::{DirId, RecEnd, RecInfo, RecPhase, RecSettings, RecSource, rec_event};
use orpheus_fs::host::block_on;
use orpheus_fs::{File, OpenMode};
use orpheus_rec::chain::Chain;
use orpheus_rec::encoder::{BUF_SAMPLES, MAX_BLOCK_BYTES, MAX_HEADER};
use orpheus_rec::fake::{FakeAdc, Signal};
use orpheus_rec::keep::{Job, Keep};
use orpheus_rec::monitor::{self, Monitor};
use orpheus_rec::name::{self, Stamp};
use orpheus_rec::preroll::{PreRoll, bytes_for, keep_samples};
use orpheus_rec::session::{Config, FILE_MAX, Session, State, StopReason};

use crate::media::Media;

/// For the steps in which room is found ahead.
const CLUSTER: u32 = 16 << 10;

/// The write-behind ring (the firmware's is about this size).
pub const RING: usize = 40 * 1024;
/// With pre-record: what its two seconds leave of the firmware's memory.
pub const RING_PRE: usize = 10 * 1024;
/// The recordings folder.
pub const FOLDER: &str = name::FOLDER;

pub struct SimRecorder {
    pub phase: RecPhase,
    /// The fake input (`set:recsignal=tone|noise|speech|silence`).
    pub signal: Signal,
    /// `set:recstall=MS`: no card writes for that long from now.
    pub stall_until: u64,
    /// `set:rectuner=0`: no tuner (FM recordings end at once).
    pub tuner: bool,
    settings: Option<RecSettings>,
    adc: Option<FakeAdc>,
    chain: Option<Chain>,
    /// Armed with pre-record on: the last two seconds.
    pre: Option<PreRoll<Vec<u8>>>,
    /// The microphone in the headphones, and the loudest sample it played.
    monitor: Option<Monitor>,
    pub monitor_peak: u16,
    keep: Keep,
    session: Option<Box<Session<Vec<i16>, Vec<u8>>>>,
    ring: Vec<u8>,
    file: Option<File>,
    /// The file a split will go on in, made a little before.
    next: Option<(File, String)>,
    /// The longest a file gets (tests: less).
    pub file_max: u64,
    path: String,
    pub name: String,
    pub ended: Option<RecEnd>,
    /// Requests and results, in order (behaviour tests).
    pub log: Vec<String>,
    /// Events for the screens (`rec_event`).
    pub events: Vec<u32>,
    now: u64,
    /// Sub-block time not yet captured (ms × rate).
    debt: u64,
    card_free: u64,
    fm_khz: u32,
    /// Size and length of the last file closed.
    pub last_file: Option<(String, u64)>,
    /// Gaps in the last recording.
    gaps: u32,
    /// The clock at the start (an automatic split names the next file
    /// from it, with a suffix).
    when: Option<Stamp>,
}

impl Default for SimRecorder {
    fn default() -> Self {
        SimRecorder {
            phase: RecPhase::Off,
            signal: Signal::Bursts { hz: 220, amp: 14_000, on_ms: 700, off_ms: 500 },
            stall_until: 0,
            tuner: true,
            settings: None,
            adc: None,
            chain: None,
            pre: None,
            monitor: None,
            monitor_peak: 0,
            keep: Keep::new(0, 0, CLUSTER, 0),
            session: None,
            ring: vec![0; RING],
            file: None,
            next: None,
            file_max: FILE_MAX,
            path: String::new(),
            name: String::new(),
            ended: None,
            log: Vec::new(),
            events: Vec::new(),
            now: 0,
            debt: 0,
            card_free: 0,
            fm_khz: 0,
            last_file: None,
            gaps: 0,
            when: None,
        }
    }
}

impl SimRecorder {
    #[must_use]
    pub fn info(&self, settings: &RecSettings) -> RecInfo {
        let s = self.settings.as_ref().unwrap_or(settings);
        let mut i = RecInfo {
            phase: self.phase,
            source: s.source,
            format: s.params.format,
            rate: s.params.rate,
            channels: s.params.channels,
            auto_gain: s.chain.agc,
            gain_db: s.gain_db,
            fm_khz: if s.source == RecSource::Fm { self.fm_khz } else { 0 },
            ended: self.ended,
            monitor: self.monitor.as_ref().map_or(monitor::State::Off, Monitor::state),
            pre: s.pre && s.params.channels == 1 && self.phase != RecPhase::Off,
            bar: [-60; 2],
            hold: [-60; 2],
            ..RecInfo::default()
        };
        let levels = match (&self.session, &self.chain) {
            (Some(ss), _) => Some(ss.status().levels),
            (None, Some(c)) => Some(c.levels()),
            _ => None,
        };
        if let Some(l) = levels {
            for c in 0..2 {
                i.bar[c] = i8::try_from(l.bar[c]).unwrap_or(-60);
                i.hold[c] = i8::try_from(l.hold[c]).unwrap_or(-60);
            }
            i.clip = l.clip;
        }
        let bps = u64::from(s.params.bytes_per_second().max(1));
        match &self.session {
            Some(ss) => {
                let st = ss.status();
                i.elapsed_ms = u32::try_from(ss.elapsed_ms()).unwrap_or(u32::MAX);
                i.drops = st.gaps;
                i.marks = u16::try_from(st.marks).unwrap_or(u16::MAX);
                if s.chain.agc {
                    i.gain_db = i8::try_from(st.agc_db10 / 10).unwrap_or(0);
                }
                i.left_s = Some(u32::try_from(self.card_free.saturating_sub(st.produced) / bps).unwrap_or(0));
            }
            None => {
                i.drops = self.gaps;
                i.left_s = (self.card_free > 0).then(|| u32::try_from(self.card_free / bps).unwrap_or(0));
            }
        }
        i
    }

    /// The fake input from now on, also while it captures.
    pub fn set_signal(&mut self, signal: Signal) {
        self.signal = signal;
        if let Some(a) = self.adc.as_mut() {
            a.signal = signal;
        }
    }

    fn signal_for(&self, s: &RecSettings) -> Signal {
        match s.source {
            // The radio: music-like, a chord with noise.
            RecSource::Fm => Signal::Bursts { hz: 330, amp: 18_000, on_ms: 2_000, off_ms: 100 },
            _ => self.signal,
        }
    }

    /// The monitor follows its setting; one that cut itself off stays off
    /// until it is switched off and on.
    fn set_monitor(&mut self, s: &RecSettings) {
        if !s.monitor {
            self.monitor = None;
        } else if self.monitor.is_none() {
            self.monitor = Some(Monitor::new(s.params.rate));
        }
    }

    /// Capture for the meters.
    pub fn arm(&mut self, s: RecSettings, media: &mut Media) {
        self.set_monitor(&s);
        if self.phase.is_recording() {
            // Live changes while recording: the chain only.
            if let Some(ss) = self.session.as_mut() {
                ss.set_chain(s.chain);
            }
            return;
        }
        self.card_free = block_on(media.volume().free_bytes()).unwrap_or(0);
        self.adc = Some(FakeAdc::new(s.params.rate, s.params.channels, self.signal_for(&s), 11));
        self.chain = Some(Chain::new(s.chain, s.params.rate, s.params.channels));
        self.pre = (s.pre && s.params.channels == 1).then(|| PreRoll::new(vec![0; bytes_for(s.params.rate)]));
        self.settings = Some(s);
        self.phase = RecPhase::Armed;
        self.log.push(format!("arm {}", s.source.name()));
        self.events.push(rec_event::STATE);
    }

    pub fn disarm(&mut self) {
        if !self.phase.is_recording() {
            self.phase = RecPhase::Off;
            self.adc = None;
            self.chain = None;
            self.pre = None;
            self.monitor = None;
            self.log.push("disarm".into());
            self.events.push(rec_event::STATE);
        }
    }

    fn end(&mut self, why: RecEnd) {
        self.ended = Some(why);
        self.log.push(format!("ended {why:?}"));
        self.events.push(rec_event::ENDED);
        self.events.push(rec_event::STATE);
    }

    /// A new file in the folder: dated, or the first free counter; `-2`… if
    /// the name is taken.
    fn create(&self, s: &RecSettings, media: &mut Media) -> Option<(File, String)> {
        let vol = media.volume();
        let _ = block_on(vol.create_dir(FOLDER));
        let fm = (s.source == RecSource::Fm).then_some(self.fm_khz);
        for k in 0..100 {
            let (counter, suffix) = if self.when.is_some() { (0, k) } else { (k + 1, 0) };
            let p = name::path(FOLDER, self.when, counter, fm, suffix, s.params.format.ext());
            if !block_on(vol.exists(p.as_str())).unwrap_or(true) {
                let f = block_on(vol.open(p.as_str(), OpenMode::CreateNew)).ok()?;
                return Some((f, p.as_str().to_string()));
            }
        }
        None
    }

    /// The final header, the room left over given back, the file closed.
    fn close(&mut self, mut f: File, header: &[u8], media: &mut Media) {
        let vol = media.volume();
        if !header.is_empty() {
            f.set_position(0);
            let _ = block_on(vol.write(&mut f, header));
        }
        let size = f.size();
        let _ = block_on(vol.set_len(&mut f, size));
        let _ = block_on(vol.close(f));
        let _ = block_on(vol.flush());
        self.last_file = Some((self.path.clone(), size));
        self.log.push(format!("saved {} {size}", self.path));
    }

    /// A split: the file before is all on the card, the recording goes on in
    /// the next one.
    fn change_files(&mut self, media: &mut Media) {
        let (Some(ss), Some(s), Some(f)) = (&self.session, self.settings, self.file.take()) else { return };
        let Some(e) = ss.ended().copied() else { return };
        self.close(f, e.header(), media);
        let next = self.next.take().or_else(|| self.create(&s, media));
        let free = next.is_some().then(|| block_on(media.volume().free_bytes()).unwrap_or(0));
        if let Some((f, path)) = next {
            self.name = path.rsplit('/').next().unwrap_or("").to_string();
            self.log.push(format!("start {path}"));
            (self.file, self.path) = (Some(f), path);
        }
        self.card_free = free.unwrap_or(0);
        self.keep = Keep::new(s.params.bytes_per_second(), self.card_free, CLUSTER, self.now)
            .fixed_header(s.params.format.fixed_header());
        if let Some(ss) = self.session.as_mut() {
            ss.next_file(free);
        }
        self.events.push(rec_event::STATE);
    }

    /// Start a recording (`fm_khz`: the station, when recording FM).
    pub fn start(&mut self, s: RecSettings, media: &mut Media, when: Option<Stamp>, fm_khz: Option<u32>) {
        if self.phase.is_recording() {
            return;
        }
        self.ended = None;
        if s.source == RecSource::Fm && (!self.tuner || fm_khz.is_none()) {
            self.end(RecEnd::NoSource);
            return;
        }
        self.fm_khz = fm_khz.unwrap_or(0);
        self.when = when;
        let Some((f, path)) = self.create(&s, media) else {
            self.end(RecEnd::NoCard);
            return;
        };
        self.card_free = block_on(media.volume().free_bytes()).unwrap_or(0);
        let cfg = Config {
            params: s.params,
            chain: s.chain,
            limit_ms: None,
            split_ms: (s.split_min > 0).then(|| u64::from(s.split_min) * 60_000),
            file_max: self.file_max,
            ring_bytes: if self.pre.is_some() { RING_PRE } else { RING },
            chunk: if self.pre.is_some() { 4 * 1024 } else { 16 * 1024 },
            max_wait_ms: 1_000,
        };
        let mut ss =
            Box::new(Session::new(cfg, self.card_free, vec![0; BUF_SAMPLES], vec![0; MAX_BLOCK_BYTES]));
        self.keep = Keep::new(s.params.bytes_per_second(), self.card_free, CLUSTER, self.now)
            .fixed_header(s.params.format.fixed_header());
        let kept = match (self.pre.take(), self.chain.take()) {
            (Some(p), Some(c)) => {
                ss = Box::new(ss.with_pre(p, c));
                true
            }
            _ => false,
        };
        let ring = &mut self.ring;
        ss.begin(self.now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        self.session = Some(ss);
        self.file = Some(f);
        self.name = path.rsplit('/').next().unwrap_or("").to_string();
        self.path = path;
        // The capture restarts with the recording's settings (and the
        // script's current fake input).
        // With pre-record it simply goes on.
        let signal = self.signal_for(&s);
        if !kept || self.adc.as_ref().is_none_or(|a| a.signal != signal) {
            self.adc = Some(FakeAdc::new(s.params.rate, s.params.channels, signal, 11));
        }
        self.set_monitor(&s);
        self.settings = Some(s);
        self.phase = RecPhase::Recording;
        self.log.push(format!("start {}", self.path));
        self.events.push(rec_event::STATE);
    }

    pub fn pause(&mut self, on: bool) {
        if let Some(ss) = self.session.as_mut() {
            if on {
                ss.pause();
            } else {
                ss.resume();
            }
            self.log.push(if on { "pause".into() } else { "resume".into() });
            self.events.push(rec_event::STATE);
        }
    }

    pub fn mark(&mut self) {
        if let Some(ss) = self.session.as_mut() {
            ss.mark();
            self.log.push("mark".into());
        }
    }

    /// Issue the card writes that are due (none while the card stalls).
    fn pump(&mut self, media: &mut Media) {
        if self.now < self.stall_until {
            return;
        }
        self.writes(media);
        if self.session.as_ref().is_some_and(|ss| ss.ended().is_some()) {
            self.change_files(media);
            self.writes(media);
        }
        if self.next.is_none()
            && self.session.as_ref().is_some_and(|ss| ss.split_soon())
            && let Some(s) = self.settings
        {
            self.next = self.create(&s, media);
        }
    }

    fn writes(&mut self, media: &mut Media) {
        let (Some(ss), Some(f)) = (self.session.as_mut(), self.file.as_mut()) else { return };
        let vol = media.volume();
        while let Some(w) = ss.next_write(self.now) {
            f.set_position(w.file_at);
            let ok = block_on(vol.write(f, &self.ring[w.at..w.at + w.len])).is_ok();
            ss.written(ok, self.now);
            if !ok {
                break;
            }
        }
        while let Some(job) = self.keep.next(self.now, ss.status().written, ss.header_ready()) {
            let more = match job {
                Job::Header => {
                    let mut h = [0u8; MAX_HEADER];
                    let n = ss.header(&mut h);
                    let end = f.position();
                    f.set_position(0);
                    let ok = block_on(vol.write(f, &h[..n])).is_ok();
                    f.set_position(end);
                    ok
                }
                Job::Entry => block_on(vol.write_entry(f)).is_ok(),
                Job::Back => block_on(vol.write_back_one()).unwrap_or(false),
                Job::Room(len) => block_on(vol.reserve(f, len)).is_ok(),
            };
            self.keep.done(job, more);
        }
    }

    /// Stop: the rest written, the final header, the file closed.
    pub fn stop(&mut self, why: StopReason, media: &mut Media) {
        let Some(mut ss) = self.session.take() else { return };
        self.phase = RecPhase::Saving;
        let ring = &mut self.ring;
        ss.finish(why, self.now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        self.session = Some(ss);
        self.stall_until = 0;
        // With pre-record the rest of the queue comes in portions.
        loop {
            self.pump(media);
            let Some(ss) = self.session.as_mut() else { break };
            if ss.drained() || ss.state() == State::Done {
                break;
            }
            let ring = &mut self.ring;
            ss.work(4_096, self.now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
        }
        let Some(mut ss) = self.session.take() else { return };
        let mut h = [0u8; MAX_HEADER];
        let failed = ss.state() == State::Done;
        self.gaps = ss.status().gaps;
        let n = if failed { 0 } else { ss.final_header(&mut h) };
        // (None: a split found no next file.)
        if let Some(f) = self.file.take() {
            self.close(f, &h[..n], media);
        }
        if let Some((f, path)) = self.next.take() {
            // Made for a split that did not come.
            let _ = block_on(media.volume().close(f));
            let _ = block_on(media.volume().remove(&path));
        }
        media.refresh();
        media.learn(FOLDER);
        self.phase = if self.adc.is_some() { RecPhase::Armed } else { RecPhase::Off };
        // Back to meters only.
        if let Some((p, c)) = ss.take_pre() {
            (self.pre, self.chain) = (Some(p), Some(c));
        } else if let Some(s) = self.settings {
            self.chain = Some(Chain::new(s.chain, s.params.rate, s.params.channels));
        }
        self.end(match why {
            StopReason::CardFull => RecEnd::CardFull,
            StopReason::CardError => RecEnd::CardError,
            _ => RecEnd::Saved,
        });
    }

    /// Simulated time passes: capture, process, write.
    pub fn advance(&mut self, ms: u64, media: &mut Media) {
        let Some(s) = self.settings else {
            self.now += ms;
            return;
        };
        if self.adc.is_none() {
            self.now += ms;
            return;
        }
        let ch = usize::from(s.params.channels);
        let block = (s.params.rate / 50) as usize;
        let mut buf = vec![0i16; block * ch];
        self.debt += ms * u64::from(s.params.rate);
        let per_block = block as u64 * 1000;
        while self.debt >= per_block {
            self.debt -= per_block;
            self.now += 20;
            if let Some(a) = self.adc.as_mut() {
                a.fill(&mut buf);
            }
            if let Some(m) = self.monitor.as_mut() {
                let was = m.state();
                let loud = buf.iter().step_by(ch).map(|&x| m.sample(x).unsigned_abs()).max();
                self.monitor_peak = loud.unwrap_or(0);
                if m.state() != was {
                    self.log.push("monitor cut".into());
                    self.events.push(rec_event::MONITOR_CUT);
                }
            }
            match (self.session.as_mut(), self.chain.as_mut()) {
                (Some(ss), _) => {
                    let ring = &mut self.ring;
                    ss.feed(&mut buf, self.now, &mut |at, b| ring[at..at + b.len()].copy_from_slice(b));
                }
                (None, Some(c)) => {
                    c.process(&mut buf);
                    if let Some(p) = self.pre.as_mut() {
                        p.hold(&buf, keep_samples(s.params.rate));
                    }
                }
                _ => {}
            }
            self.pump(media);
            if let Some(ss) = self.session.as_ref() {
                let phase = if ss.state() == State::Paused {
                    RecPhase::Paused
                } else if ss.status().waiting {
                    RecPhase::Waiting
                } else {
                    RecPhase::Recording
                };
                if phase != self.phase {
                    self.phase = phase;
                    self.events.push(rec_event::STATE);
                }
                if let Some(why) = ss.due_stop() {
                    self.stop(why, media);
                }
            }
        }
    }

    /// The recordings folder (made by the first recording).
    pub fn dir(media: &mut Media) -> Option<DirId> {
        media.learn(FOLDER);
        media.dir_id(FOLDER)
    }
}
