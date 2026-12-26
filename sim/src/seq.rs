//! The simulator's Sequencer back end (M17, 05 §7.16, SEQ-1, SEQ-2): the
//! `orpheus_seq::Studio` the screens read and edit, the synth engine it
//! plays on, its project files on the simulated card under
//! `/.orpheus/seq/` (`SEQnn.OSQ`) and the song's exports next to them
//! (`SEQnn.WAV`, `SEQnn.MID`), written through `orpheus-fs` as the
//! firmware's card task would (the WAV in 4096-frame pieces as it is
//! rendered).
//!
//! Audio: while the project plays or notes from the keys sound (and a
//! second after, for the tails) the simulated time is rendered through
//! `Studio::render_i16`, in 1024-frame blocks, whatever screen is shown
//! and whether the screen is on — the screen-off path of the firmware's
//! synth task.
//!
//! The project is there when the player has it (05 §7.16 "On the player"):
//! from New or Open until Close, or until something else needs the memory
//! it lies in there ([`SimSeq::give_way`]); it is saved first.
//!
//! Requests are answered at once, except with `set:seqlate=on`: then as on
//! the player, one after the other, [`LATE_MS`] each, an export in
//! [`EXPORT_MS`] steps with its progress.
//!
//! Script hooks (`set:`): `seq=on|off` puts the Sequencer on Home (off by
//! default: not on the player yet); `seqdemo=1` writes the demo project
//! ("Night Bus", `orpheus_seq::demo::beat`) to the card as the next free
//! file, `seqsong=1` the SEQ-2 demo song ("Tram Lights",
//! `demo::song`); `seqcapture=on|off` keeps the rendered audio
//! (`SimSeq::capture`); `seqfail=on|off` makes card writes fail;
//! `seqdry=on|off` plays without the engine (the notes only: the settings
//! matrix's fast journeys).

use orpheus_apps::seq::desk::{Answer, Desk, Op};
use orpheus_apps::seq::{SeqRequest, SeqResult, card};
use orpheus_fs::OpenMode;
use orpheus_fs::host::block_on;
use orpheus_seq::export::{self, WavExport, WavRun};
use orpheus_seq::file::{self, MAX_FILE};
use orpheus_seq::{DIR, Project, StepLen, Studio, demo, file_name, midi_name, wav_name};
use orpheus_synth::Engine;

use crate::media::Media;

/// The simulator's synth rate.
pub const RATE: u32 = 48_000;
/// Frames rendered after a stop (the drums' tails).
const TAIL: u64 = RATE as u64;
/// Render block, frames.
const BLOCK: usize = 1024;
/// `set:seqlate=on`: how long a request takes, ms.
pub const LATE_MS: u64 = 150;
/// … and a step of an export, which renders a second of the song.
pub const EXPORT_MS: u64 = 100;

/// An export under way (`set:seqlate=on`), on the open project's player.
struct Exporting {
    run: WavRun,
    engine: Box<Engine>,
    pcm: Vec<i16>,
    no: u8,
}

pub struct SimSeq {
    /// The project's memory; the screens see it while [`SimSeq::here`].
    pub studio: Box<Studio>,
    /// A project is open.
    pub here: bool,
    /// The screens' requests and the saved projects (the firmware's).
    pub desk: Desk,
    /// `set:seqlate=on`: requests take their time.
    pub late: bool,
    due: u64,
    export: Option<Exporting>,
    /// What the player would leave out (`set:seqthin=2`: the reverb, `3`: notes too).
    pub thin: orpheus_apps::seq::ThinNews,
    engine: Box<Engine>,
    /// Frames rendered (tests).
    pub frames: u64,
    /// `set:seqcapture=on`: the rendered audio (interleaved stereo).
    pub capture: Option<Vec<i16>>,
    /// Card writes of project files (tests).
    pub writes: u32,
    /// `set:seqfail=on`: writes fail.
    pub fail: bool,
    /// `set:seqdry=on`: no engine, the notes only.
    pub dry: bool,
    /// `set:seqdry=on`: the notes played (tests).
    pub notes: Vec<orpheus_seq::Hit>,
    /// `set:seqnote=1`: the open project's kit, first pattern length and
    /// swing at that moment (the settings matrix's probe).
    pub noted: Option<String>,
    ms: u64,
    tail: u64,
    block: Vec<i16>,
}

impl Default for SimSeq {
    fn default() -> Self {
        SimSeq {
            studio: Box::new(Studio::new(RATE)),
            here: false,
            desk: Desk::NEW,
            late: false,
            due: 0,
            export: None,
            thin: orpheus_apps::seq::ThinNews::NEW,
            engine: Box::new(Engine::new(RATE, 1)),
            frames: 0,
            capture: None,
            writes: 0,
            fail: false,
            dry: false,
            notes: Vec::new(),
            noted: None,
            ms: 0,
            tail: 0,
            block: vec![0; 2 * BLOCK],
        }
    }
}

fn path(no: u8) -> String {
    named(&file_name(no))
}

fn named(name: &[u8; 9]) -> String {
    format!("{DIR}/{}", std::str::from_utf8(name).unwrap_or("SEQ00.OSQ"))
}

impl SimSeq {
    /// A request of the screens; true: it is answered.
    pub fn request(&mut self, media: &mut Media, r: SeqRequest, step_len: StepLen) -> bool {
        if let SeqRequest::Delete(no) = r
            && self.here
            && self.studio.open == Some(no)
        {
            // Nothing of it is saved again.
            self.studio.saved_rev = self.studio.project.rev();
            self.desk.request(SeqRequest::Close, step_len);
        }
        self.desk.request(r, step_len);
        if self.late {
            self.due = self.due.max(LATE_MS);
            return false;
        }
        while let Some(op) = self.desk.next_op() {
            let mut op = Some(op);
            while let Some(o) = op {
                let a = self.serve(media, o);
                op = self.desk.done(a);
            }
        }
        true
    }

    /// One operation, as the firmware's card task does it.
    fn serve(&mut self, media: &mut Media, op: Op) -> Answer {
        let ok = |ok| if ok { Answer::Done } else { Answer::Failed };
        match op {
            Op::Find(after) => match block_on(card::find(media.volume(), after, &mut [0; 64])) {
                Some((no, name)) => Answer::Found(no, name),
                None => Answer::Done,
            },
            Op::New => {
                self.give_way(media);
                self.studio.init(RATE);
                self.here = true;
                Answer::Done
            }
            Op::Open(no) => {
                self.give_way(media);
                self.here = self.open(media, no);
                ok(self.here)
            }
            Op::Save if !self.here => Answer::Failed,
            Op::Save => self.save(media),
            Op::Delete(no) => ok(block_on(card::remove(media.volume(), no))),
            Op::Export { wav, step_len } => ok(self.here && self.export(media, wav, step_len)),
            Op::Close => ok(self.give_way(media)),
        }
    }

    /// The memory is needed for something else (or the app is left): the
    /// project saved if it changed, and gone. False: it could not be saved.
    pub fn give_way(&mut self, media: &mut Media) -> bool {
        self.studio.seq.stop();
        self.export = None;
        let mut ok = true;
        if self.here && self.studio.dirty() {
            let a = self.save(media);
            self.desk.saved(a);
            ok = a != Answer::Failed;
        }
        self.here = false;
        ok
    }

    /// The export's progress, per cent.
    #[must_use]
    pub fn progress(&self) -> Option<u8> {
        let x = self.export.as_ref()?;
        Some((x.run.done_frames() * 100 / x.run.total_frames().max(1)) as u8)
    }

    /// `set:seqlate=on`: the requests, `ms` later. True: one was answered.
    pub fn late(&mut self, media: &mut Media, ms: u64) -> bool {
        let mut left = ms;
        let mut answered = false;
        if self.export_ended() {
            self.desk.done(Answer::Failed);
            answered = true;
        }
        loop {
            if self.desk.next_op().is_none() && self.desk.busy().is_none() {
                self.due = 0;
                break;
            }
            if left < self.due {
                self.due -= left;
                break;
            }
            left -= self.due;
            self.due = LATE_MS;
            let Some(op) = self.desk.busy() else { break };
            let a = if self.export.is_some() {
                self.due = EXPORT_MS;
                self.export_step(media)
            } else if let Op::Export { wav: true, step_len } = op
                && let Some(no) = self.here.then_some(self.studio.open).flatten()
            {
                self.studio.seq.stop();
                self.export = Some(Exporting {
                    run: WavRun::start(&mut self.studio.seq, &self.studio.project, RATE, step_len),
                    engine: Box::new(Engine::new(RATE, 1)),
                    pcm: Vec::new(),
                    no,
                });
                self.due = EXPORT_MS;
                None
            } else {
                Some(self.serve(media, op))
            };
            if let Some(a) = a {
                self.desk.done(a);
                answered = true;
            }
        }
        answered
    }

    /// A second of the export's song; its outcome when it is over. An edit
    /// or a stop ends it, and there is no file then.
    fn export_step(&mut self, media: &mut Media) -> Option<Answer> {
        let mut x = self.export.take()?;
        let st = &mut *self.studio;
        let at = x.pcm.len();
        x.pcm.resize(at + 2 * RATE as usize, 0);
        let n = x.run.render(&mut st.seq, &st.project, &mut x.engine, &mut x.pcm[at..]);
        x.pcm.truncate(at + 2 * n);
        if !x.run.finished() {
            self.export = Some(x);
            return None;
        }
        let mut d = x.run.header().to_vec();
        d.extend(x.pcm.iter().flat_map(|s| s.to_le_bytes()));
        let ok = !self.fail && write(media, &named(&wav_name(x.no)), &d);
        st.seq.init(RATE);
        Some(if ok { Answer::Done } else { Answer::Failed })
    }

    /// Whether the UI ended the export (Play, Stop or an edit).
    fn export_ended(&mut self) -> bool {
        let st = &self.studio;
        let gone = self.export.as_ref().is_some_and(|x| x.run.disturbed(&st.seq, &st.project));
        if gone {
            self.export = None;
            self.studio.seq.init(RATE);
        }
        gone
    }

    /// Let `ms` of simulated time pass: render it while playing.
    pub fn advance(&mut self, ms: u64) {
        let start = self.ms * u64::from(RATE) / 1000;
        self.ms += ms;
        let end = self.ms * u64::from(RATE) / 1000;
        if !self.here || self.export.is_some() {
            // (The export has the player.)
            self.tail = 0;
            return;
        }
        let mut n = end - start;
        if self.studio.seq.busy() {
            self.tail = TAIL;
        } else if self.tail == 0 {
            return;
        } else {
            n = n.min(self.tail);
            self.tail -= n;
        }
        while n > 0 {
            let k = (n as usize).min(BLOCK);
            if self.dry {
                let notes = &mut self.notes;
                let st = &mut *self.studio;
                st.seq.run_dry(&st.project, k, |h| notes.push(h));
            } else {
                let out = &mut self.block[..2 * k];
                self.studio.render_i16(&mut self.engine, out);
                if let Some(c) = self.capture.as_mut() {
                    c.extend_from_slice(out);
                }
            }
            self.frames += k as u64;
            n -= k as u64;
        }
    }

    /// Export the open project's song (saved first if it is new) as
    /// `SEQnn.WAV` (`wav`) or `SEQnn.MID` next to it, with `step_len`.
    fn export(&mut self, media: &mut Media, wav: bool, step_len: StepLen) -> bool {
        if self.studio.open.is_none() {
            let a = self.save(media);
            self.desk.saved(a);
        }
        let Some(no) = self.studio.open else { return false };
        if self.fail {
            return false;
        }
        let p = &self.studio.project;
        if !wav {
            let mut buf = vec![0u8; 4 << 20];
            let Ok(n) = export::midi(p, step_len, &mut buf) else { return false };
            return write(media, &named(&midi_name(no)), &buf[..n]);
        }
        // Offline: its own player and engine, in pieces, as the card task
        // would write them.
        let mut x = WavExport::new(p, RATE, step_len);
        let mut e = Box::new(Engine::new(RATE, 1));
        let vol = media.volume();
        let _ = block_on(vol.create_dir("/.orpheus"));
        let _ = block_on(vol.create_dir(DIR));
        let Ok(mut f) = block_on(vol.open(&named(&wav_name(no)), OpenMode::Truncate)) else {
            return false;
        };
        let mut ok = block_on(vol.write(&mut f, &x.header())).is_ok();
        let mut pcm = vec![0i16; 2 * 4096];
        let mut bytes = Vec::with_capacity(4 * 4096);
        while ok && !x.finished() {
            let k = x.render(p, &mut e, &mut pcm);
            bytes.clear();
            for s in &pcm[..2 * k] {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            ok = block_on(vol.write(&mut f, &bytes)).is_ok_and(|n| n == bytes.len());
        }
        let _ = block_on(vol.close(f));
        let _ = block_on(vol.flush());
        ok
    }

    /// Write the SEQ-2 demo song as the next free file (`set:seqsong=1`).
    pub fn add_song(&mut self, media: &mut Media) -> Option<u8> {
        self.read_list(media);
        let no = self.desk.list.free_no()?;
        let mut p = Box::new(Project::NEW);
        demo::song(&mut p);
        let mut buf = vec![0u8; MAX_FILE];
        let n = file::save(&p, &mut buf).ok()?;
        write(media, &path(no), &buf[..n]).then_some(no)
    }

    /// Read the project list from the card.
    pub fn read_list(&mut self, media: &mut Media) {
        let late = std::mem::take(&mut self.late);
        self.request(media, SeqRequest::List, StepLen::Sixteenth);
        self.late = late;
    }

    /// Open project file `no`.
    fn open(&mut self, media: &mut Media, no: u8) -> bool {
        self.studio.seq.stop();
        let mut d = vec![0; MAX_FILE + 1];
        let n = block_on(card::read(media.volume(), no, &mut d));
        let mut p = Box::new(Project::NEW);
        if file::load_into(&mut p, &d[..n]).is_err() {
            return false;
        }
        self.studio.project = *p;
        self.studio.open = Some(no);
        self.studio.saved_rev = self.studio.project.rev();
        true
    }

    /// Save the open project (a new one takes the lowest free number).
    fn save(&mut self, media: &mut Media) -> Answer {
        if self.fail {
            return Answer::Failed;
        }
        let mut buf = [0u8; file::MAX_PIECE];
        match block_on(card::save(media.volume(), &mut &mut *self.studio, &mut buf)) {
            Some((no, name)) => {
                self.writes += 1;
                Answer::Saved(no, name)
            }
            None => Answer::Failed,
        }
    }

    /// The last request's outcome.
    #[must_use]
    pub fn result(&self) -> SeqResult {
        self.desk.result()
    }

    /// Write the demo project as the next free file (`set:seqdemo=1`).
    pub fn add_demo(&mut self, media: &mut Media) -> Option<u8> {
        self.read_list(media);
        let no = self.desk.list.free_no()?;
        let mut p = Box::new(Project::NEW);
        demo::beat(&mut p);
        let mut buf = vec![0u8; MAX_FILE];
        let n = file::save(&p, &mut buf).ok()?;
        write(media, &path(no), &buf[..n]).then_some(no)
    }
}

/// Write a file of the simulated card (only under `/.orpheus/seq`; tests
/// put older project files there with it).
pub fn write(media: &mut Media, path: &str, data: &[u8]) -> bool {
    assert!(path.starts_with(DIR), "the Sequencer writes only under {DIR}");
    let vol = media.volume();
    let _ = block_on(vol.create_dir("/.orpheus"));
    let _ = block_on(vol.create_dir(DIR));
    let Ok(mut f) = block_on(vol.open(path, OpenMode::Truncate)) else { return false };
    let ok = block_on(vol.write(&mut f, data)).is_ok_and(|n| n == data.len());
    let _ = block_on(vol.close(f));
    let _ = block_on(vol.flush());
    ok
}
