//! Exporting the song: a WAV file rendered offline through the engine, and
//! a Standard MIDI File (type 1) from a dry run (05 §7.16, SEQ-2).
//!
//! What is exported is one pass of what Play plays: in song mode the
//! song's chain once (an empty song: the current pattern), in pattern mode
//! the current pattern once; with the step length of the options, without
//! the metronome or a count-in, the fill key up. Both are pure functions
//! of the project (the probability draws are seeded), so an export is the
//! same every time and on every machine.
//!
//! **WAV** ([`WavExport`]): 16-bit stereo at the engine's rate, the song
//! and then [`TAIL_SECONDS`] for the tails (the synth notes still sounding
//! at the end are released there). The caller renders it in pieces of
//! any size ([`WavExport::render`]) and writes each piece after the
//! 44-byte header ([`wav_header`]). [`WavRun`] is the same on a player and
//! an engine the caller has: the firmware's, which has no room for a
//! second pair.
//!
//! **MIDI** ([`midi`]): format 1 at [`TICKS_PER_STEP`] ticks a step (so a
//! division of 2,400 ticks a quarter for 1/16 steps) — every hit, delay,
//! ratchet and gate lands on a whole tick, nothing is rounded. Track 0:
//! the name, tempo and 4/4; track 1 "Drums" on channel 10 (each hit a
//! fifth of a step long, shortened when the same note comes again);
//! tracks 2 and 3 "Bass" and "Lead" on channels 1 and 2 with a General
//! MIDI program near the sound and the level as volume (CC 7). The tick of
//! a note is its exact position: the dry run goes at a rate where a frame
//! is a fifth of a unit (`tempo · 96 · d / m` Hz). [`MidiExport`] writes the
//! same file in pieces of 2 KB.

use orpheus_midi::smf::Division;
use orpheus_midi::write::Writer;
use orpheus_synth::Engine;

use crate::model::{PlayMode, Project, SYNTH_TRACKS, TRACKS};
use crate::player::{CLICK, Hit, Options, Sequencer, StepLen, scaled_frames, step_units};

/// Seconds rendered after the song for the tails.
pub const TAIL_SECONDS: u32 = 2;
/// MIDI ticks of a step.
pub const TICKS_PER_STEP: u64 = 600;
/// Units of a MIDI tick (every position is a multiple: see the module).
pub const UNITS_PER_TICK: u64 = crate::player::UNITS_PER_STEP / TICKS_PER_STEP;
/// MIDI channel of the drums (10, counted from 1).
pub const DRUM_CHANNEL: u8 = 9;
/// Length of an exported drum hit, ticks (a fifth of a step).
pub const DRUM_TICKS: u64 = TICKS_PER_STEP / 5;

/// Why an export failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportError {
    /// The output buffer is too small (a very long song).
    Full,
}

/// The patterns one pass plays, with how often (the song's entries, or
/// the current pattern once).
fn pass(p: &Project, mut f: impl FnMut(usize, usize)) {
    if p.mode() == PlayMode::Song && !p.song.is_empty() {
        for e in p.song.entries() {
            f(usize::from(e.pattern), usize::from(e.repeats));
        }
    } else {
        f(p.current(), 1);
    }
}

/// Units of one pass (see the module).
#[must_use]
pub fn song_units(p: &Project) -> u64 {
    let mut u = 0;
    pass(p, |pat, times| {
        let one: u64 = (0..p.pattern(pat).len()).map(|k| step_units(p.swing(), k)).sum();
        u += one * times as u64;
    });
    u
}

/// Steps of one pass.
#[must_use]
pub fn song_steps(p: &Project) -> u64 {
    let mut n = 0;
    pass(p, |pat, times| n += (p.pattern(pat).len() * times) as u64);
    n
}

/// Frames of one pass at `rate`.
#[must_use]
pub fn song_frames(p: &Project, rate: u32, step_len: StepLen) -> u64 {
    scaled_frames(song_units(p), rate, p.tempo(), step_len.ratio())
}

/// The 44-byte header of a 16-bit stereo WAV file of `frames` frames.
#[must_use]
pub fn wav_header(rate: u32, frames: u64) -> [u8; 44] {
    let data = u32::try_from(frames * 4).unwrap_or(u32::MAX - 36);
    let mut h = [0u8; 44];
    let mut put = |at: usize, b: &[u8]| h[at..at + b.len()].copy_from_slice(b);
    put(0, b"RIFF");
    put(4, &(36 + data).to_le_bytes());
    put(8, b"WAVEfmt ");
    put(16, &16u32.to_le_bytes());
    put(20, &1u16.to_le_bytes());
    put(22, &2u16.to_le_bytes());
    put(24, &rate.to_le_bytes());
    put(28, &(rate * 4).to_le_bytes());
    put(32, &4u16.to_le_bytes());
    put(34, &16u16.to_le_bytes());
    put(36, b"data");
    put(40, &data.to_le_bytes());
    h
}

/// A WAV export in progress, but for the player it runs on (the player's
/// own [`Sequencer`] on the YM03, which has no room for a second one;
/// [`WavExport`] brings its own).
#[derive(Clone, Copy, Debug)]
pub struct WavRun {
    rate: u32,
    rev: u32,
    song: u64,
    total: u64,
    done: u64,
}

impl WavRun {
    /// Start an export of `p` at `rate` Hz (the engine's rate) with the
    /// step length `step_len` on `seq`, which is made anew for it.
    pub fn start(seq: &mut Sequencer, p: &Project, rate: u32, step_len: StepLen) -> WavRun {
        seq.init(rate);
        seq.set_options(Options { metronome: false, count_in: 0, step_len });
        seq.play();
        let song = song_frames(p, rate, step_len);
        WavRun { rate, rev: p.rev(), song, total: song + u64::from(TAIL_SECONDS) * u64::from(rate), done: 0 }
    }

    /// Frames of the whole file (song and tail).
    #[must_use]
    pub const fn total_frames(&self) -> u64 {
        self.total
    }

    /// Frames rendered so far.
    #[must_use]
    pub const fn done_frames(&self) -> u64 {
        self.done
    }

    /// Whether everything is rendered.
    #[must_use]
    pub const fn finished(&self) -> bool {
        self.done >= self.total
    }

    /// Whether the screens, which have the same project and player, edited
    /// the one or used Play or Stop on the other: the file would not be the
    /// song it began with, the export is to end without one.
    #[must_use]
    pub const fn disturbed(&self, seq: &Sequencer, p: &Project) -> bool {
        p.rev() != self.rev || seq.playing() != (self.done < self.song)
    }

    /// The file's header.
    #[must_use]
    pub fn header(&self) -> [u8; 44] {
        wav_header(self.rate, self.total)
    }

    /// Render the next frames into `out` (interleaved stereo, as much as
    /// fits and is left) on `seq` (the one [`WavRun::start`] got) with `eng`
    /// (a fresh engine at the export's rate, used for nothing else
    /// meanwhile); returns the frames written.
    pub fn render(&mut self, seq: &mut Sequencer, p: &Project, eng: &mut Engine, out: &mut [i16]) -> usize {
        let want = ((out.len() / 2) as u64).min(self.total - self.done) as usize;
        let mut at = 0;
        while at < want {
            let mut n = want - at;
            if self.done < self.song {
                n = n.min((self.song - self.done) as usize);
            }
            seq.render_i16(p, eng, &mut out[2 * at..2 * (at + n)]);
            at += n;
            self.done += n as u64;
            if self.done == self.song && seq.playing() {
                // The end of the song: no more steps, the notes released.
                seq.stop();
            }
        }
        want
    }
}

/// A WAV export with its own player (about 4.3 KiB).
#[derive(Clone, Debug)]
pub struct WavExport {
    seq: Sequencer,
    run: WavRun,
}

impl WavExport {
    /// Start an export of `p` at `rate` Hz (the engine's rate) with the
    /// step length `step_len`.
    #[must_use]
    pub fn new(p: &Project, rate: u32, step_len: StepLen) -> WavExport {
        let mut seq = Sequencer::new(rate);
        let run = WavRun::start(&mut seq, p, rate, step_len);
        WavExport { seq, run }
    }

    /// Frames of the whole file (song and tail).
    #[must_use]
    pub const fn total_frames(&self) -> u64 {
        self.run.total_frames()
    }

    /// Frames rendered so far.
    #[must_use]
    pub const fn done_frames(&self) -> u64 {
        self.run.done_frames()
    }

    /// Whether everything is rendered.
    #[must_use]
    pub const fn finished(&self) -> bool {
        self.run.finished()
    }

    /// The file's header.
    #[must_use]
    pub fn header(&self) -> [u8; 44] {
        self.run.header()
    }

    /// The next frames ([`WavRun::render`]).
    pub fn render(&mut self, p: &Project, eng: &mut Engine, out: &mut [i16]) -> usize {
        self.run.render(&mut self.seq, p, eng, out)
    }
}

/// A General MIDI program near a factory sound (by its name), else the
/// track's kind (bass: Synth Bass 1, lead: Lead 1).
#[must_use]
pub fn gm_program(name: &str, st: usize) -> u8 {
    match name {
        "square-bass" | "acid-bass" | "sub-bass" => 38,
        "fm-bass" => 39,
        "saw-lead" => 81,
        "pwm-pad" => 90,
        "tri-flute" => 73,
        "organ" => 16,
        "vocal" => 54,
        "pluck" => 45,
        // (… and the demo song's.)
        "fm-epiano" | "small-piano" => 4,
        "fm-bell" => 14,
        "sweep-fx" => 95,
        "noise-hit" => 127,
        "strings" => 50,
        "brass" => 61,
        _ if st == 0 => 38,
        _ => 80,
    }
}

/// The notes of one pass for the tracks `keep` accepts, in order, with
/// their ticks (synth note-offs as velocity 0; the last ones at the end).
pub fn notes(p: &Project, step_len: StepLen, keep: impl Fn(u8) -> bool, mut f: impl FnMut(u64, &Hit)) {
    let (m, d) = step_len.ratio();
    let rate = u32::try_from(u64::from(p.tempo()) * 96 * d / m).unwrap_or(u32::MAX);
    let mut s = Sequencer::new(rate);
    s.set_options(Options { metronome: false, count_in: 0, step_len });
    s.play();
    let frames = song_frames(p, rate, step_len);
    // A frame is a fifth of a unit: tick = frame / (5 · UNITS_PER_TICK).
    let per_tick = 5 * UNITS_PER_TICK;
    let mut cb = |h: Hit| {
        if h.track != CLICK && keep(h.track) {
            f(h.frame / per_tick, &h);
        }
    };
    let mut left = frames;
    while left > 0 {
        let n = left.min(1 << 20);
        s.run_dry(p, n as usize, &mut cb);
        left -= n;
    }
    s.stop();
    s.run_dry(p, 1, &mut cb);
}

/// Drum note-offs waiting.
const DRUM_OFFS: usize = 64;
/// The smallest buffer [`MidiExport::next`] takes.
pub const MIDI_PIECE: usize = 2048;
/// Bytes the events of a quarter step may need: 32 hits of the eight drum
/// tracks (four ratchets each) with their offs, the [`DRUM_OFFS`] offs
/// waiting, a track's end; seven to eight bytes each.
const MIDI_SLICE: usize = (2 * 32 + DRUM_OFFS + 2) * 8;
const _: () = assert!(MIDI_SLICE < MIDI_PIECE - 256);
/// Quarter steps a call walks at most (an empty track of a long song must
/// not keep the player's card task).
const MIDI_SLICES: usize = 64;

/// What [`MidiExport::next`] made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiPiece {
    /// The first `n` bytes of the buffer go to the end of the file (0:
    /// nothing yet, call again).
    Append(usize),
    /// Four bytes of the file, written already, are to be these.
    Patch(u32, [u8; 4]),
    /// The file is complete.
    Done,
}

/// The Standard MIDI File of one pass, written in pieces on a player the
/// caller lends (no engine). [`midi`] is this into one buffer.
#[derive(Clone, Debug)]
pub struct MidiExport {
    step_len: StepLen,
    rev: u32,
    /// The rate of the dry run (a frame is a fifth of a unit).
    rate: u32,
    end: u64,
    /// The track being written (0 the conductor), and whether its head is.
    track: u8,
    begun: bool,
    left: u64,
    last: u64,
    /// The file's length so far, and where the open track's data starts.
    len: u32,
    data: u32,
    offs: [(u64, u8); DRUM_OFFS],
    n_off: usize,
}

/// Tracks of the file: the conductor, the drums, the synth tracks.
const MIDI_TRACKS: u8 = 2 + SYNTH_TRACKS as u8;

impl MidiExport {
    /// Start an export of `p` with the step length `step_len`.
    #[must_use]
    pub fn new(p: &Project, step_len: StepLen) -> MidiExport {
        let (m, d) = step_len.ratio();
        let rate = u32::try_from(u64::from(p.tempo()) * 96 * d / m).unwrap_or(u32::MAX);
        MidiExport {
            step_len,
            rev: p.rev(),
            rate,
            end: song_units(p) / UNITS_PER_TICK,
            track: 0,
            begun: false,
            left: 0,
            last: 0,
            len: 0,
            data: 0,
            offs: [(0, 0); DRUM_OFFS],
            n_off: 0,
        }
    }

    /// As [`WavRun::disturbed`].
    #[must_use]
    pub const fn disturbed(&self, seq: &Sequencer, p: &Project) -> bool {
        p.rev() != self.rev || (self.track > 0 && self.begun && seq.playing() != (self.last != u64::MAX))
    }

    /// Tracks written of all.
    #[must_use]
    pub const fn progress(&self) -> (u8, u8) {
        (self.track, MIDI_TRACKS)
    }

    /// The next piece: what to do with `buf` (at least [`MIDI_PIECE`]
    /// bytes). `seq` is used for nothing else until the export is over.
    ///
    /// # Errors
    ///
    /// [`ExportError::Full`] when `buf` is too small.
    pub fn next(
        &mut self,
        p: &Project,
        seq: &mut Sequencer,
        buf: &mut [u8],
    ) -> Result<MidiPiece, ExportError> {
        if self.track == MIDI_TRACKS {
            return Ok(MidiPiece::Done);
        }
        if self.begun && self.left == 0 && self.last == u64::MAX {
            // The track's data is in the file: its length.
            self.begun = false;
            self.last = 0;
            self.track += 1;
            return Ok(MidiPiece::Patch(self.data - 4, (self.len - self.data).to_be_bytes()));
        }
        let mut at = 0;
        if !self.begun {
            at = self.head(p, seq, buf)?;
        }
        let mut w = Writer::piece(buf.get_mut(at..).ok_or(ExportError::Full)?, self.last);
        if self.track > 0 {
            for _ in 0..MIDI_SLICES {
                let (used, _) = w.progress().ok_or(ExportError::Full)?;
                if self.left == 0 || at + used + MIDI_SLICE > MIDI_PIECE {
                    break;
                }
                self.slice(p, seq, &mut w);
            }
        }
        let mut over = false;
        if self.left == 0 {
            let (used, _) = w.progress().ok_or(ExportError::Full)?;
            if at + used + MIDI_SLICE <= MIDI_PIECE {
                self.tail(p, seq, &mut w);
                over = true;
            }
        }
        let (used, last) = w.progress().ok_or(ExportError::Full)?;
        self.last = if over { u64::MAX } else { last };
        let n = at + used;
        self.len += n as u32;
        Ok(MidiPiece::Append(n))
    }

    /// The file's head (before the first track) and the track's, with the
    /// events at its start; the bytes used.
    fn head(&mut self, p: &Project, seq: &mut Sequencer, buf: &mut [u8]) -> Result<usize, ExportError> {
        let mut at = 0;
        if self.track == 0 {
            let ppq = TICKS_PER_STEP * u64::from(self.step_len.beat_steps());
            at = Writer::new(buf, 1, Division::Metrical(ppq as u16)).finish().ok_or(ExportError::Full)?;
            buf[10..12].copy_from_slice(&u16::from(MIDI_TRACKS).to_be_bytes());
        }
        let b = buf.get_mut(at..at + 8).ok_or(ExportError::Full)?;
        b.copy_from_slice(b"MTrk\0\0\0\0");
        at += 8;
        self.data = self.len + at as u32;
        self.begun = true;
        let mut w = Writer::piece(&mut buf[at..], 0);
        match self.track {
            // The conductor: name, tempo (µs a quarter), 4/4.
            0 => {
                w.meta(0, 0x03, p.name().as_bytes());
                let us = (6_000_000_000u64 + u64::from(p.tempo()) / 2) / u64::from(p.tempo());
                w.tempo(0, us as u32);
                w.meta(0, 0x58, &[4, 2, 24, 8]);
            }
            1 => {
                w.meta(0, 0x03, b"Drums");
                w.channel(0, 0xB0 | DRUM_CHANNEL, 7, 100);
            }
            t => {
                let st = usize::from(t - 2);
                let (s, ch) = (p.synth(st), t - 2);
                w.meta(0, 0x03, if st == 0 { b"Bass" } else { b"Lead" });
                w.channel(0, 0xC0 | ch, gm_program(s.name.as_str(), st), 0);
                w.channel(0, 0xB0 | ch, 7, ((u32::from(s.level) * 127 + 50) / 100) as u8);
            }
        }
        if self.track > 0 {
            seq.init(self.rate);
            seq.set_options(Options { metronome: false, count_in: 0, step_len: self.step_len });
            seq.play();
            self.left = song_frames(p, self.rate, self.step_len);
        }
        let (used, last) = w.progress().ok_or(ExportError::Full)?;
        self.last = last;
        Ok(at + used)
    }

    /// The next quarter step's events of the open track.
    fn slice(&mut self, p: &Project, seq: &mut Sequencer, w: &mut Writer<'_>) {
        let n = self.left.min(5 * crate::player::UNITS_PER_QUARTER);
        self.run(p, seq, n as usize, w);
        self.left -= n;
    }

    /// The end of the open track: the notes still sounding end, no more
    /// steps.
    fn tail(&mut self, p: &Project, seq: &mut Sequencer, w: &mut Writer<'_>) {
        if self.track > 0 {
            seq.stop();
            self.run(p, seq, 1, w);
            flush(w, &mut self.offs, &mut self.n_off, u64::MAX, None);
        }
        w.end_track(self.end);
    }

    /// `frames` of the dry run into `w`.
    fn run(&mut self, p: &Project, seq: &mut Sequencer, frames: usize, w: &mut Writer<'_>) {
        // A frame is a fifth of a unit: tick = frame / (5 · UNITS_PER_TICK).
        let per_tick = 5 * UNITS_PER_TICK;
        let (track, offs, n_off) = (self.track, &mut self.offs, &mut self.n_off);
        seq.run_dry(p, frames, |h| {
            let tick = h.frame / per_tick;
            if track == 1 {
                if usize::from(h.track) >= TRACKS {
                    return;
                }
                // A hit lasts a fifth of a step (less when the note comes
                // again).
                flush(w, offs, n_off, tick, Some(h.note));
                w.channel(tick, 0x90 | DRUM_CHANNEL, h.note, h.velocity);
                if *n_off == offs.len() {
                    let first = offs[0];
                    w.channel(tick, 0x80 | DRUM_CHANNEL, first.1, 0);
                    offs.copy_within(1.., 0);
                    *n_off -= 1;
                }
                offs[*n_off] = (tick + DRUM_TICKS, h.note);
                *n_off += 1;
            } else if usize::from(h.track) == TRACKS + usize::from(track - 2) {
                let ch = track - 2;
                if h.velocity == 0 {
                    w.channel(tick, 0x80 | ch, h.note, 0);
                } else {
                    w.channel(tick, 0x90 | ch, h.note, h.velocity);
                }
            }
        });
    }
}

/// Write the drum note-offs due by `upto` (in tick order), and `note`'s
/// pending one at `upto`.
fn flush(w: &mut Writer<'_>, offs: &mut [(u64, u8); DRUM_OFFS], n: &mut usize, upto: u64, note: Option<u8>) {
    loop {
        let pick = (0..*n)
            .filter(|&i| offs[i].0 <= upto || Some(offs[i].1) == note)
            .min_by_key(|&i| (offs[i].0.min(upto), i));
        let Some(i) = pick else { break };
        let (t, nt) = offs[i];
        w.channel(t.min(upto), 0x80 | DRUM_CHANNEL, nt, 0);
        offs.copy_within(i + 1..*n, i);
        *n -= 1;
    }
}

/// Write one pass of `p` as a Standard MIDI File (format 1) into `buf`;
/// returns its length.
///
/// # Errors
///
/// [`ExportError::Full`] when `buf` is too small.
pub fn midi(p: &Project, step_len: StepLen, buf: &mut [u8]) -> Result<usize, ExportError> {
    let mut x = MidiExport::new(p, step_len);
    let mut seq = Sequencer::new(0);
    let mut piece = [0u8; MIDI_PIECE];
    let mut n = 0;
    loop {
        match x.next(p, &mut seq, &mut piece)? {
            MidiPiece::Append(k) => {
                buf.get_mut(n..n + k).ok_or(ExportError::Full)?.copy_from_slice(&piece[..k]);
                n += k;
            }
            MidiPiece::Patch(at, b) => {
                let at = at as usize;
                buf.get_mut(at..at + 4).ok_or(ExportError::Full)?.copy_from_slice(&b);
            }
            MidiPiece::Done => return Ok(n),
        }
    }
}
