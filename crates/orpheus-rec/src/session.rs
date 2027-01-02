//! One recording, from the first header byte to the closed file (04 §5.2,
//! 05 §7.5), without I/O: the caller feeds captured blocks in and copies
//! encoded bytes to its ring buffer (a `sink(ring offset, bytes)`), and a
//! second loop issues the card writes the session hands out. The firmware
//! runs those two loops concurrently (capture keeps going while the card
//! is slow); the simulator runs them one after the other.
//!
//! Rules:
//!
//! * The header goes first, as the file's first bytes, and is rewritten in
//!   place every [`HEADER_EVERY_MS`] with the counts of what is on the card
//!   ([`crate::Encoder::header_on_card`]).
//! * A block that does not fit in the ring is dropped whole, unencoded,
//!   counted, and marked in the file (a `dropout` cue point, WAV); so is
//!   audio the capture lost. Never silently.
//! * With pre-record (feature `preroll`, [`Session::with_pre`]; the
//!   microphone) a queue of ADPCM stands in front of the encoder. Its
//!   oldest part is *owed* to the file (the seconds before the start, and
//!   what came while the card was late) and is encoded a little faster than
//!   new audio comes; the rest is *held* while voice activation waits, and
//!   forgotten after two seconds. While the queue is empty the audio goes
//!   straight to the encoder. Only when the queue is full too is audio
//!   dropped.
//! * Split (after `split_ms`, and always before [`FILE_MAX`]): the file ends
//!   and the next one starts with the next sample, in the same ring; the
//!   capture does not stop. The writer changes files at the seam
//!   ([`Session::ended`], [`Session::next_file`]), ideally into one it made
//!   before ([`Session::split_soon`]).
//! * Stop: by the user, at the time limit (developer `rec start … secs`),
//!   when the card would have less than [`CARD_RESERVE`] free, or when a
//!   write keeps failing.

use crate::chain::{Chain, ChainConfig};
use crate::encoder::{Encoder, MAX_HEADER, Params};
use crate::meter::Levels;
#[cfg(feature = "preroll")]
use crate::preroll::{PreRoll, keep_samples};
use crate::ring::{SECTOR, Write, WriteBehind};
use crate::wav::{Cue, CueKind};

/// The player's preferred card write ([`Config::chunk`]).
pub const CHUNK: usize = 8 * 1024;
/// The write-behind ring is at least this long on the player
/// ([`Config::ring_bytes`]; `tests/slow_card.rs` says what it bridges).
pub const RING_BYTES: usize = 66 * 1024;
/// The recording stops with this much left on the card.
pub const CARD_RESERVE: u64 = 1 << 20;
/// Allowance for the last clusters and the closing chunks in the card-full
/// check.
pub const CLOSE_MARGIN: u64 = 64 * 1024;
/// No file grows longer: FAT's limit is 4 GiB, and programs that take a WAV
/// file's sizes as signed stop at 2 GiB.
pub const FILE_MAX: u64 = 2 << 30;
/// The next file is wanted this long before a split.
pub const SPLIT_AHEAD_MS: u64 = 3_000;
/// Cue points kept (marks and dropouts).
pub const MAX_CUES: usize = 32;
/// A failing write is retried this often before the recording stops.
pub const MAX_WRITE_ERRORS: u32 = 3;

/// Where the recording is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Recording,
    /// Paused by the user (the meter keeps running).
    Paused,
    /// The rest is being written; then the header, then close.
    Closing,
    /// Closed.
    Done,
}

/// Why it stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StopReason {
    User,
    /// The developer command's duration.
    TimeLimit,
    /// Automatic split: the next file goes on ([`Ended`]).
    Split,
    /// Less than [`CARD_RESERVE`] left.
    CardFull,
    /// Writes failed (card removed?).
    CardError,
}

/// A recording's settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    pub params: Params,
    pub chain: ChainConfig,
    /// Stop after this long (developer command).
    pub limit_ms: Option<u64>,
    /// Split after this long.
    pub split_ms: Option<u64>,
    /// Split before the file is this long ([`FILE_MAX`]).
    pub file_max: u64,
    /// Write-behind ring: capacity, preferred write, latency bound.
    pub ring_bytes: usize,
    pub chunk: usize,
    pub max_wait_ms: u32,
}

/// What `rec status` and the screen show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status {
    pub state: State,
    pub stop: Option<StopReason>,
    /// Frames in the file (and the encoder's block buffer).
    pub frames: u64,
    /// Bytes produced (header included) and on the card.
    pub produced: u64,
    pub written: u64,
    /// Blocks dropped (ring full) and their frames; frames the capture
    /// lost; drop runs (= dropout cue points).
    pub dropped_blocks: u32,
    pub dropped_frames: u64,
    pub lost_frames: u64,
    pub dropouts: u32,
    /// Drop runs of the whole recording, the files before a split included.
    pub gaps: u32,
    pub marks: u32,
    /// Ring: bytes waiting, capacity, highest fill.
    pub ring_fill: u32,
    pub ring_cap: u32,
    pub ring_peak: u32,
    pub levels: Levels,
    pub agc_db10: i16,
    /// Voice activation is waiting for sound.
    pub waiting: bool,
    pub write_errors: u32,
}

/// A file that a split ended.
#[derive(Clone, Copy, Debug)]
pub struct Ended {
    header: [u8; MAX_HEADER],
    header_len: usize,
    /// How it ended (`produced`: its length).
    pub status: Status,
}

impl Ended {
    /// Its final header, for file offset 0.
    #[must_use]
    pub fn header(&self) -> &[u8] {
        self.header.get(..self.header_len).unwrap_or(&[])
    }
}

/// The session (≈ 800 B) over its two buffers: the encoder's block buffer
/// `B` ([`crate::encoder::BUF_SAMPLES`] samples) and one encoded block of
/// scratch `S` ([`crate::encoder::MAX_BLOCK_BYTES`] bytes).
pub struct Session<B, S> {
    cfg: Config,
    enc: Encoder<B>,
    chain: Chain,
    ring: WriteBehind,
    scratch: S,
    state: State,
    stop: Option<StopReason>,
    cues: [Cue; MAX_CUES],
    ncues: usize,
    marks: u32,
    dropouts: u32,
    /// Those of the files before.
    gaps_before: u32,
    dropping: bool,
    dropped_blocks: u32,
    dropped_frames: u64,
    lost_frames: u64,
    write_errors: u32,
    /// Free bytes on the card when the file was opened.
    card_free: u64,
    /// The file before this one, until the writer has changed files.
    ended: Option<Ended>,
    /// Frames in the files before this one.
    before: u64,
    /// Frames the session considers written into the stream (encoded +
    /// buffered) — the time position for cue points.
    position: u64,
    #[cfg(feature = "preroll")]
    queue: Option<Queue<S>>,
}

/// The queue in front of the encoder.
#[cfg(feature = "preroll")]
struct Queue<S> {
    pre: PreRoll<S>,
    /// The oldest samples in it that belong to the file.
    owed: usize,
    /// Closing: the last block and the closing chunks are still to come.
    tail_due: bool,
}

impl<B, S> core::fmt::Debug for Session<B, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Session").field("state", &self.state).field("position", &self.position).finish()
    }
}

/// Where encoded bytes go: `(ring offset, bytes)`.
pub type Sink<'a> = &'a mut dyn FnMut(usize, &[u8]);

impl<B: AsRef<[i16]> + AsMut<[i16]>, S: AsRef<[u8]> + AsMut<[u8]>> Session<B, S> {
    /// A new recording; `card_free` is the free space when the file is
    /// created. Call [`Session::begin`] next.
    #[must_use]
    pub fn new(cfg: Config, card_free: u64, enc_buf: B, scratch: S) -> Self {
        Session {
            cfg,
            enc: Encoder::new(cfg.params, enc_buf),
            chain: Chain::new(cfg.chain, cfg.params.rate, cfg.params.channels),
            // Chunks of at most half the ring: the other half takes blocks
            // while one is written.
            ring: WriteBehind::new(cfg.ring_bytes, cfg.chunk.min(cfg.ring_bytes / 2), cfg.max_wait_ms),
            scratch,
            state: State::Recording,
            stop: None,
            cues: [Cue { frame: 0, kind: CueKind::Mark }; MAX_CUES],
            ncues: 0,
            marks: 0,
            dropouts: 0,
            gaps_before: 0,
            dropping: false,
            dropped_blocks: 0,
            dropped_frames: 0,
            lost_frames: 0,
            write_errors: 0,
            card_free,
            ended: None,
            before: 0,
            position: 0,
            #[cfg(feature = "preroll")]
            queue: None,
        }
    }

    /// Record from what `pre` holds on (mono; `chain`: the processing it was
    /// heard through, which goes on). Keep feeding `pre` until this call.
    #[cfg(feature = "preroll")]
    #[must_use]
    pub fn with_pre(mut self, pre: PreRoll<S>, chain: Chain) -> Self {
        if self.cfg.params.channels == 1 {
            let owed = if chain.waiting() { 0 } else { pre.len() };
            self.chain = chain;
            self.queue = Some(Queue { pre, owed, tail_due: false });
        }
        self
    }

    /// The queue (what it still holds is not in this file) and the
    /// processing, for the next recording or the meters.
    #[cfg(feature = "preroll")]
    #[must_use]
    pub fn take_pre(&mut self) -> Option<(PreRoll<S>, Chain)> {
        self.queue.take().map(|q| (q.pre, self.chain))
    }

    /// Samples owed to the file that wait in the queue.
    fn owed(&self) -> u64 {
        #[cfg(feature = "preroll")]
        return self.queue.as_ref().map_or(0, |q| q.owed as u64);
        #[cfg(not(feature = "preroll"))]
        0
    }

    /// [`Session::feed`] with the queue.
    #[cfg(feature = "preroll")]
    fn feed_queued(&mut self, block: &[i16], keep: bool, now_ms: u64, sink: Sink<'_>) {
        // Speex encodes at a good half of real time (04 §5.2); the others
        // are quick.
        let mut budget = if self.enc.is_slow() { block.len() * 3 / 2 } else { block.len() * 4 };
        let mut rest = block;
        if self.state == State::Recording && keep {
            while !rest.is_empty() && self.queue.as_ref().is_some_and(|q| q.pre.is_empty()) {
                if self.enc.ready() && !self.flush_if_room(now_ms, sink) {
                    break;
                }
                let n = self.enc.push(rest);
                self.position += n as u64;
                rest = rest.get(n..).unwrap_or(&[]);
                budget = budget.saturating_sub(n);
            }
        }
        // Room first: at the start the queue is full of what was held.
        if !rest.is_empty() {
            budget = self.work(budget, now_ms, sink);
        }
        let recording = self.state == State::Recording;
        let hold = keep_samples(self.cfg.params.rate);
        let Some(q) = &mut self.queue else { return };
        if recording && keep {
            let n = q.pre.push(rest);
            q.owed = q.pre.len();
            if n < rest.len() {
                // Everything is full.
                self.position += (rest.len() - n) as u64;
                self.dropped((rest.len() - n) as u64, false);
            }
        } else if self.state != State::Paused {
            // Waiting for a voice, or the next file's first audio.
            if q.owed == 0 {
                q.pre.hold(rest, hold);
            } else {
                q.pre.push(rest);
            }
        }
        self.work(budget, now_ms, sink);
    }

    #[cfg(feature = "preroll")]
    fn flush_if_room(&mut self, now_ms: u64, sink: Sink<'_>) -> bool {
        let room = self.ring.free() >= self.enc.max_block_bytes();
        if room {
            self.flush_block(now_ms, sink);
        }
        room
    }

    /// Encode up to `budget` owed samples as far as the ring has room, then
    /// (closing) the end of the file. With pre-record the caller repeats it
    /// between the card writes until [`Session::drained`]. Returns what is
    /// left of the budget.
    #[cfg(feature = "preroll")]
    pub fn work(&mut self, mut budget: usize, now_ms: u64, sink: Sink<'_>) -> usize {
        loop {
            if self.enc.ready() && !self.flush_if_room(now_ms, sink) {
                return budget;
            }
            let room = self.enc.room();
            let Some(q) = &mut self.queue else { return budget };
            let mut pcm = [0i16; 64];
            let n = pcm.len().min(q.owed).min(budget).min(room);
            if n == 0 {
                break;
            }
            let n = q.pre.pop(&mut pcm[..n]);
            q.owed -= n;
            budget -= n;
            self.enc.push(&pcm[..n]);
            self.position += n as u64;
        }
        if self.queue.as_ref().is_some_and(|q| q.tail_due && q.owed == 0)
            && self.ring.free() >= self.tail_room().min(self.ring.capacity())
        {
            self.tail(now_ms, sink);
            if let Some(q) = &mut self.queue {
                q.tail_due = false;
            }
        }
        budget
    }

    /// Room the last block and the closing chunks need.
    #[cfg(feature = "preroll")]
    fn tail_room(&self) -> usize {
        self.enc.max_block_bytes() + self.enc.trailer_len(self.cues.get(..self.ncues).unwrap_or(&[]))
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.cfg
    }

    #[must_use]
    pub fn params(&self) -> Params {
        self.cfg.params
    }

    #[must_use]
    pub fn state(&self) -> State {
        self.state
    }

    /// Change the processing while recording (AGC, low-cut, VOX).
    pub fn set_chain(&mut self, c: ChainConfig) {
        self.cfg.chain = c;
        self.chain.set_config(c);
    }

    fn emit(&mut self, n: usize, now_ms: u64, sink: Sink<'_>) -> bool {
        let Some(parts) = self.ring.put_at(n) else { return false };
        let mut o = 0;
        for (at, len) in parts {
            if len > 0 {
                sink(at, self.scratch.as_ref().get(o..o + len).unwrap_or(&[]));
                o += len;
            }
        }
        self.ring.put(n, now_ms);
        true
    }

    /// Put the header (placeholder counts) into the ring: the file's first
    /// bytes.
    pub fn begin(&mut self, now_ms: u64, sink: Sink<'_>) {
        let mut h = [0u8; MAX_HEADER];
        let n = self.enc.header(&mut h, 0);
        if let Some(d) = self.scratch.as_mut().get_mut(..n) {
            d.copy_from_slice(&h[..n]);
        }
        self.emit(n, now_ms, sink);
    }

    fn cue(&mut self, kind: CueKind) {
        let frame = u32::try_from(self.position + self.owed()).unwrap_or(u32::MAX);
        if let Some(c) = self.cues.get_mut(self.ncues) {
            *c = Cue { frame, kind };
            self.ncues += 1;
        }
    }

    fn dropped(&mut self, frames: u64, block: bool) {
        // The frames are not in the file: positions after them move back.
        self.position = self.position.saturating_sub(frames);
        if !self.dropping {
            self.dropping = true;
            self.dropouts += 1;
            self.cue(CueKind::Dropout);
        }
        if block {
            self.dropped_blocks += 1;
        }
        self.dropped_frames += frames;
    }

    /// Encode the waiting block into the ring, or drop it if it might not
    /// fit.
    fn flush_block(&mut self, now_ms: u64, sink: Sink<'_>) {
        if self.enc.buffered() == 0 {
            // Nothing to drop either.
            return;
        }
        if self.ring.free() < self.enc.max_block_bytes().min(self.ring.capacity()) {
            let f = self.enc.discard();
            self.dropped(f as u64, true);
            return;
        }
        let n = self.enc.encode(self.scratch.as_mut());
        if n > 0 && self.emit(n, now_ms, sink) {
            self.dropping = false;
        }
    }

    /// One captured block (interleaved, the session's channels), processed
    /// in place. While paused only the meter runs.
    pub fn feed(&mut self, block: &mut [i16], now_ms: u64, sink: Sink<'_>) {
        self.take(block, now_ms, sink);
        if self.split_in(0) {
            self.split(now_ms, sink);
        }
    }

    fn take(&mut self, block: &mut [i16], now_ms: u64, sink: Sink<'_>) {
        let keep = self.chain.process(block);
        #[cfg(feature = "preroll")]
        if self.queue.is_some() {
            return self.feed_queued(block, keep, now_ms, sink);
        }
        if self.state != State::Recording || !keep {
            return;
        }
        let ch = usize::from(self.cfg.params.channels);
        let mut rest: &[i16] = block;
        while !rest.is_empty() {
            let n = self.enc.push(rest);
            self.position += (n / ch) as u64;
            rest = rest.get(n..).unwrap_or(&[]);
            if self.enc.ready() {
                self.flush_block(now_ms, sink);
            }
        }
    }

    /// The capture lost `frames` (its DMA lapped the reader).
    pub fn lost(&mut self, frames: u64) {
        if frames > 0 {
            self.lost_frames += frames;
            // Blocks were being dropped before it, and what follows goes on
            // from there: the same gap.
            let same = self.dropping;
            self.dropped(0, false);
            self.dropping = same;
        }
    }

    pub fn pause(&mut self) {
        if self.state == State::Recording {
            self.state = State::Paused;
            #[cfg(feature = "preroll")]
            if let Some(q) = &mut self.queue {
                // What is held must not turn up after the pause: forget it;
                // if older audio is still owed, it goes along.
                if q.owed == 0 {
                    q.pre.clear();
                }
                q.owed = q.pre.len();
            }
        }
    }

    pub fn resume(&mut self) {
        if self.state == State::Paused {
            self.state = State::Recording;
        }
    }

    /// A mark at the current position (05 §7.5 Next).
    pub fn mark(&mut self) {
        if matches!(self.state, State::Recording | State::Paused) {
            self.marks += 1;
            self.cue(CueKind::Mark);
        }
    }

    /// Length of the recording so far.
    #[must_use]
    pub fn elapsed_ms(&self) -> u64 {
        (self.position + self.owed()) * 1000 / u64::from(self.cfg.params.rate.max(1))
    }

    /// A reason to stop now, if any (the caller then calls
    /// [`Session::finish`]). Card full counts what is still in the ring.
    #[must_use]
    pub fn due_stop(&self) -> Option<StopReason> {
        if self.stop.is_some() {
            return self.stop;
        }
        let e = (self.before + self.position + self.owed()) * 1000 / u64::from(self.cfg.params.rate.max(1));
        if self.cfg.limit_ms.is_some_and(|l| e >= l) {
            return Some(StopReason::TimeLimit);
        }
        // What the file will take: produced, the next block, and room for
        // cluster rounding and the closing chunks.
        let used = self.ring.produced() + self.enc.max_block_bytes() as u64 + CLOSE_MARGIN;
        if self.card_free.saturating_sub(used) < CARD_RESERVE {
            return Some(StopReason::CardFull);
        }
        None
    }

    /// The file is to end within `ms` (0: now).
    fn split_in(&self, ms: u64) -> bool {
        let ahead = u64::from(self.cfg.params.bytes_per_second()) * ms / 1000;
        self.state == State::Recording
            && self.stop.is_none()
            && (self.cfg.split_ms.is_some_and(|l| self.elapsed_ms() + ms >= l)
                || self.ring.produced() + self.enc.max_block_bytes() as u64 + CLOSE_MARGIN + ahead
                    >= self.cfg.file_max)
    }

    /// The next file will be wanted in a moment ([`SPLIT_AHEAD_MS`]): a good
    /// time to make it.
    #[must_use]
    pub fn split_soon(&self) -> bool {
        self.ended.is_none() && self.split_in(SPLIT_AHEAD_MS)
    }

    /// End the file and start the next one behind it in the ring, if there is
    /// room for that (else at the next block). What waits in the queue goes
    /// to the next one.
    fn split(&mut self, now_ms: u64, sink: Sink<'_>) {
        let next = MAX_HEADER + SECTOR;
        let trailer = |s: &Self| s.enc.trailer_len(s.cues.get(..s.ncues).unwrap_or(&[]));
        let least = self.enc.max_block_bytes() + next;
        let need = (least + trailer(self)).min(self.ring.capacity()).max(least);
        if self.ended.is_some() || self.ring.seam() || self.ring.free() < need {
            return;
        }
        self.flush_block(now_ms, sink);
        // Marks on audio that is still in the queue go along with it.
        let (cues, n, at) = (self.cues, self.ncues, self.position);
        self.ncues = cues.iter().take(n).take_while(|c| u64::from(c.frame) < at.max(1)).count();
        let later = cues.get(self.ncues..n).unwrap_or(&[]);
        if self.ring.free() < trailer(self) + next {
            // (A ring of hardly more than a block: the audio matters more.)
            self.ncues = 0;
        }
        self.tail(now_ms, sink);
        let mut header = [0u8; MAX_HEADER];
        let t = u32::try_from(trailer(self)).unwrap_or(0);
        let header_len = self.enc.header(&mut header, t);
        let status =
            Status { state: State::Done, stop: Some(StopReason::Split), frames: at, ..self.status() };
        if !self.ring.cut() {
            return;
        }
        self.ended = Some(Ended { header, header_len, status });
        // The caller says what the card has when it has made the file.
        self.card_free = self.card_free.saturating_sub(status.produced + CLOSE_MARGIN);
        self.enc.restart();
        self.before += self.position;
        self.gaps_before = self.gaps_before.saturating_add(self.dropouts);
        (self.position, self.ncues, self.marks, self.dropouts) = (0, 0, 0, 0);
        for (to, c) in self.cues.iter_mut().zip(later) {
            *to = Cue { frame: c.frame.saturating_sub(u32::try_from(at).unwrap_or(u32::MAX)), kind: c.kind };
            self.ncues += 1;
        }
        (self.dropping, self.dropped_blocks, self.dropped_frames, self.lost_frames) = (false, 0, 0, 0);
        self.begin(now_ms, sink);
    }

    /// The file a split ended, once all of it is on the card: write its
    /// header, close it, open the next one, say so ([`Session::next_file`]).
    /// No write is handed out before that.
    #[must_use]
    pub fn ended(&self) -> Option<&Ended> {
        self.ended.as_ref().filter(|_| self.ring.at_seam())
    }

    /// The next file is open, with so much free on the card; `None`: it could
    /// not be made, and the recording ends with the file before.
    pub fn next_file(&mut self, card_free: Option<u64>) {
        self.ended = None;
        if let Some(free) = card_free {
            self.card_free = free;
            self.ring.go_on();
        } else {
            self.stop = Some(StopReason::CardError);
            self.state = State::Done;
        }
    }

    /// Free bytes on the card when the file was opened.
    #[must_use]
    pub fn card_free(&self) -> u64 {
        self.card_free
    }

    /// Stop: encode what waits, add the closing chunks. Then drain the
    /// writes ([`Session::next_write`] with everything due) and write the
    /// final header ([`Session::final_header`]).
    pub fn finish(&mut self, why: StopReason, now_ms: u64, sink: Sink<'_>) {
        if matches!(self.state, State::Closing | State::Done) {
            return;
        }
        self.stop.get_or_insert(why);
        self.state = State::Closing;
        if why == StopReason::CardError {
            return;
        }
        #[cfg(feature = "preroll")]
        if let Some(q) = &mut self.queue {
            q.tail_due = true;
            self.work(0, now_ms, sink);
            return;
        }
        self.tail(now_ms, sink);
    }

    /// The last block and the closing chunks.
    fn tail(&mut self, now_ms: u64, sink: Sink<'_>) {
        self.flush_block(now_ms, sink);
        let cues = self.cues;
        let cues = cues.get(..self.ncues).unwrap_or(&[]);
        let n = self.enc.trailer_len(cues);
        if n > 0 && n <= self.scratch.as_ref().len() {
            let n = self.enc.trailer(self.scratch.as_mut(), cues);
            if !self.emit(n, now_ms, sink) {
                // No room for the cue chunks: the audio matters more.
                self.ncues = 0;
            }
        } else {
            self.ncues = 0;
        }
    }

    /// The next card write, if due (all of it while closing).
    pub fn next_write(&mut self, now_ms: u64) -> Option<Write> {
        #[cfg(feature = "preroll")]
        if self.queue.as_ref().is_some_and(|q| q.tail_due) {
            // More comes: whole sectors, but no waiting.
            return self.ring.next_write(now_ms + u64::from(self.cfg.max_wait_ms), false);
        }
        self.ring.next_write(now_ms, self.state == State::Closing)
    }

    /// The write handed out finished or failed.
    pub fn written(&mut self, ok: bool, now_ms: u64) {
        self.ring.done(ok, now_ms);
        if ok {
            self.write_errors = 0;
        } else {
            self.write_errors += 1;
            if self.write_errors >= MAX_WRITE_ERRORS {
                self.stop = Some(StopReason::CardError);
                self.state = State::Done;
            }
        }
    }

    /// The header may be rewritten ([`crate::keep`] says when): while
    /// recording only, and once the placeholder's sector is on the card: a
    /// later ring write would put the placeholder back over it.
    #[must_use]
    pub fn header_ready(&self) -> bool {
        matches!(self.state, State::Recording | State::Paused)
            // (At a seam the file on the card is the one before.)
            && !self.ring.seam()
            && self.ring.written() >= self.enc.header_len() as u64
    }

    /// The header for a rewrite now (counts of what is on the card); write
    /// it at file offset 0.
    pub fn header(&self, out: &mut [u8; MAX_HEADER]) -> usize {
        self.enc.header_on_card(out, self.ring.written())
    }

    /// Everything is on the card (closing and the ring empty).
    #[must_use]
    pub fn drained(&self) -> bool {
        #[cfg(feature = "preroll")]
        if self.queue.as_ref().is_some_and(|q| q.tail_due) {
            return false;
        }
        self.ring.fill() == 0
    }

    /// The final header: every count, and the closing chunks' length. Then
    /// the file is closed and the session is done.
    pub fn final_header(&mut self, out: &mut [u8; MAX_HEADER]) -> usize {
        let cues = self.cues;
        let t = self.enc.trailer_len(cues.get(..self.ncues).unwrap_or(&[]));
        self.state = State::Done;
        self.enc.header(out, u32::try_from(t).unwrap_or(0))
    }

    #[must_use]
    pub fn status(&self) -> Status {
        Status {
            state: self.state,
            stop: self.stop,
            frames: self.position + self.owed(),
            produced: self.ring.produced(),
            written: self.ring.written(),
            dropped_blocks: self.dropped_blocks,
            dropped_frames: self.dropped_frames,
            lost_frames: self.lost_frames,
            dropouts: self.dropouts,
            gaps: self.gaps_before.saturating_add(self.dropouts),
            marks: self.marks,
            ring_fill: u32::try_from(self.ring.fill()).unwrap_or(u32::MAX),
            ring_cap: u32::try_from(self.ring.capacity()).unwrap_or(u32::MAX),
            ring_peak: u32::try_from(self.ring.peak()).unwrap_or(u32::MAX),
            levels: self.chain.levels(),
            agc_db10: self.chain.agc_db10(),
            waiting: self.chain.waiting(),
            write_errors: self.write_errors,
        }
    }
}
