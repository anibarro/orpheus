//! Pacing of long card work on the real-time executor (owner's soak,
//! 2026-11-25).
//!
//! The card task runs on the interrupt-level executor and the SD driver
//! spins for its microsecond transfers, so a loop of card reads never gives
//! the CPU back on its own: thread mode (the UI, USB, the watchdog's task)
//! starves, and a long loop ends in a watchdog reset (Shuffle all over the
//! library, the album-cover search in a large folder, the card walk). The
//! real-time executor keeps the account of what it owes thread mode
//! ([`owed_after`], REST-1): its run time, less the time that thread mode
//! really got. The card's read and write ask [`card_rest`] before each
//! transfer; every other loop of the card task calls the one helper
//! (`yoton_bsp::card::rest`, [`turn_us`]) after each step.

/// Longest stretch of card work before a rest (µs).
pub const RUN_US: u32 = 8_000;
/// Length of a rest (µs): thread mode gets at least REST / (RUN + REST),
/// a third (1.5 ms left a screenshot over USB timing out behind a long
/// cover search).
pub const REST_US: u32 = 4_000;

/// What the card task is doing: the high byte of the word it keeps in the
/// executor's account (`executor::doing`; the low byte is its last `mark`).
/// The count of the longest stretch without thread mode names it, and so
/// does the log after a watchdog reset (REST-1). From [`job::PLAY`] on, a
/// loop of sound runs, with rules of its own ([`Share`]).
pub mod job {
    pub const IDLE: u32 = 0;
    pub const LISTS: u32 = 1;
    pub const BOOKS: u32 = 2;
    pub const LOGS: u32 = 3;
    pub const INDEX: u32 = 4;
    pub const THUMBS: u32 = 5;
    pub const SPACE: u32 = 6;
    pub const LIBRARY: u32 = 7;
    pub const REQUEST: u32 = 8;
    pub const COMMAND: u32 = 9;
    pub const PICTURE: u32 = 10;
    pub const LEAVING: u32 = 11;
    pub const CARE: u32 = 12;
    pub const PAUSED: u32 = 13;
    pub const PLAY: u32 = 0x80;
    pub const REC: u32 = 0x81;
    pub const TAPE: u32 = 0x82;
    pub const SEQ: u32 = 0x83;
    pub const USB: u32 = 0x84;
    pub const JACK: u32 = 0x85;

    /// The name of a word's job (for the PC).
    #[must_use]
    pub const fn name(word: u32) -> &'static str {
        match word >> 8 & 0xFF {
            IDLE => "nothing noted",
            LISTS => "a listing, playlist, lyrics or games piece",
            BOOKS => "books",
            LOGS => "the battery's or the steps' log",
            INDEX => "a folder's index",
            THUMBS => "thumbnails",
            SPACE => "the free space",
            LIBRARY => "the library's update",
            REQUEST => "a request of the screen",
            COMMAND => "a developer command",
            PICTURE => "a picture",
            LEAVING => "the card's hand-over",
            CARE => "card check, caches or format",
            PAUSED => "work in a pause",
            PLAY => "playing",
            REC => "recording",
            TAPE => "taping",
            SEQ => "the sequencer",
            USB => "the USB sound card",
            JACK => "the jack",
            _ => "?",
        }
    }
}

/// The turn the USB loop gives the rest of thread mode before each request
/// (UPD-TURN): a computer that has the next one ready every time the loop
/// looks would otherwise never let it wait, and nothing else of thread mode
/// runs, the watchdog's task included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    given: bool,
}

impl Turn {
    /// The loop looks for a request, `ready`: one is there. Whether to take
    /// it now; if not, the loop waits (and has itself woken at once when it
    /// is `ready`). A request the loop had to wait for costs no more.
    pub const fn take(&mut self, ready: bool) -> bool {
        let now = ready && self.given;
        self.given = true;
        now
    }
}

/// One turn for the other tasks of thread mode (BOOKLOOP): the interface's
/// loop awaits it once a round. Without it a round that waits for nothing
/// goes straight on when its next wake-up is there already, inside one poll
/// of the task, for as long as the wake-ups come faster than the rounds.
pub fn others() -> Others {
    Others(Turn::default())
}

/// The future of [`others`]: pending once, its task woken at once. Its poll
/// is a function of its own: the interface's round, the largest function of
/// the firmware, grows by a call only.
#[must_use]
pub struct Others(Turn);

impl core::future::Future for Others {
    type Output = ();
    #[inline(never)]
    fn poll(mut self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<()> {
        if self.0.take(true) {
            return core::task::Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        core::task::Poll::Pending
    }
}

/// What the PCM ring must hold, beyond the rest and the piece after it,
/// for a playback rest to start (µs): the outer loop's part or a card read
/// that may come first, the rest's late end and the code-cache lines the
/// render loads again after it (2026-11-26, the player: `late=` up to
/// 1.8 ms, ≈ 2 ms of reloads; was 2 ms, `ub=synth:rest:5ms`).
pub const MARGIN_US: u32 = 4_000;
/// How much render a playback rest may be put off for while the ring is
/// short (µs): one render piece (`orpheus_synth::load::PIECE_US`).
pub const DEFER_US: u32 = 4_000;

/// The pace rule for a render that feeds the PCM ring (the synth's
/// pieces, SYN-3): before a piece predicted to take `piece_us` for
/// `len_us` of audio, `busy_us` after the last rest, with `head_us` of
/// audio queued ahead of the DAC (`u32::MAX`: the DAC is not running),
/// whether to rest [`REST_US`] first. A rest is due as by [`due`] when the
/// piece would end [`RUN_US`] or more after the last rest; it starts only
/// if the ring covers it, the piece after it and [`MARGIN_US`] —
/// otherwise the piece renders first and the rest follows. Put off only
/// while the render keeps up with its rests (the piece takes at most two
/// thirds of its audio's time: work and rests then outpace the DAC, so
/// the ring recovers and the next rests are on time) and for at most
/// [`DEFER_US`] of render (`deferred_us`, kept by the caller: what was put
/// off since the last rest); else it rests whatever the ring holds, so
/// thread mode keeps its share when the render cannot keep up (2026-11-26,
/// the player: underruns labelled `synth:rest:4ms`, rests started with
/// less than 4 ms of audio queued).
#[must_use]
pub fn rest_first(busy_us: u32, piece_us: u32, len_us: u32, head_us: u32, deferred_us: &mut u32) -> bool {
    if busy_us.saturating_add(piece_us) < RUN_US {
        return false;
    }
    let short = head_us < REST_US.saturating_add(piece_us).saturating_add(MARGIN_US);
    let keeps_up = piece_us.saturating_mul(3) <= len_us.saturating_mul(2);
    if short && keeps_up && deferred_us.saturating_add(piece_us) <= DEFER_US {
        *deferred_us += piece_us;
        return false;
    }
    *deferred_us = 0;
    true
}

/// How long after thread mode went to sleep during a playback rest the
/// resting task looks again (µs): still asleep then, thread mode has run
/// everything it had, and the rest ends ([`rest_over`]). Long enough for a
/// wake-up that was already pending (a task woken in the main executor's
/// last poll) to have cleared the mark.
pub const IDLE_PROBE_US: u32 = 50;

/// Whether a playback rest until `until_us` is over at `now_us`: its time
/// is up, or — after its first look (`resting`) — thread mode is asleep
/// (`thread_asleep`: it went to sleep after the rest began and nothing woke
/// it since). A rest is for thread mode; once thread mode sleeps, the rest
/// of it idled the CPU while the PCM ring ran short (2026-11-26, the
/// player: 20 underruns in 107 s at a render load of 25–40 %; a third of
/// the time in rests, the PC profile 20 % asleep in thread mode).
#[must_use]
#[inline(always)]
pub fn rest_over(now_us: u64, until_us: u64, resting: bool, thread_asleep: bool) -> bool {
    now_us >= until_us || (resting && thread_asleep)
}

/// Whether thread mode, going to sleep at `now_us` (low 32 bits) during a
/// rest that ends at `end_us` (low 32 bits), has the resting task look
/// again [`IDLE_PROBE_US`] later: only if the rest lasts longer than that
/// (else it ends by itself; a stale entry is never probed).
#[must_use]
#[inline(always)]
pub fn probe_due(now_us: u32, end_us: u32) -> bool {
    (end_us.wrapping_sub(now_us) as i32) > IDLE_PROBE_US as i32
}

/// How long a playback rest lasts when thread mode has `backlog_us` of
/// work waiting as it starts and its sleep ends the rest ([`rest_over`]):
/// the work and the probe, at most [`REST_US`] (the host model's view;
/// work that arrives during the rest is the caller's).
#[must_use]
pub fn rest_len(backlog_us: u32) -> u32 {
    backlog_us.saturating_add(IDLE_PROBE_US).min(REST_US)
}

/// What the real-time executor owes thread mode when it starts to run
/// again: `owed` from before, `gap_us` since it left. Thread mode that got
/// all through what it had (`done`: its executor finished a round) is owed
/// nothing. One that is still busy got its code back from the page store
/// first ([`RELOAD_US`]: no better than run time); each µs after that pays
/// for [`PAYS`]. So short waits (the card's, 50 µs each) and rests of 1 ms
/// count as none, however many there are.
#[must_use]
#[inline(always)]
pub const fn owed_after(owed: u32, gap_us: u32, done: bool) -> u32 {
    if done {
        0
    } else if gap_us <= RELOAD_US {
        owed.saturating_add(gap_us)
    } else {
        owed.saturating_add(RELOAD_US).saturating_sub((gap_us - RELOAD_US).saturating_mul(PAYS))
    }
}

/// Whether the card task may rest at all: only on the real-time executor
/// (`handler`), never inside a synchronous poller (`sync`: a timer would
/// not fire there) or during work with a deadline (`urgent`: the playback
/// ring's refill).
#[must_use]
pub const fn may_rest(handler: bool, sync: bool, urgent: bool) -> bool {
    handler && !sync && !urgent
}

/// The rest before a card transfer (µs), which pays for 9 ms owed. It also
/// runs in the chores of playback, but for those that open and prepare the
/// next song.
pub const CARD_REST_US: u32 = 5_000;

/// [`CARD_REST_US`] when `owed` µs are owed, if that is due.
#[must_use]
pub fn card_rest(owed: u32) -> Option<u32> {
    (owed >= RUN_US).then_some(CARD_REST_US)
}

/// [`card_rest`] outside loops of sound: as long as pays for all that is
/// owed. After a command for which the card stopped 0.2 s, 5 ms gave a busy
/// thread mode next to nothing, and several such commands added up.
#[must_use]
pub fn card_turn(owed: u32) -> Option<u32> {
    (owed >= RUN_US).then(|| card_us(owed))
}

/// The length of a rest that pays for `owed` µs, from [`CARD_REST_US`] (which
/// a loop of sound gets: 0) to 0.1 s.
#[must_use]
#[inline(always)]
pub fn card_us(owed: u32) -> u32 {
    (RELOAD_US + owed.saturating_add(RELOAD_US) / PAYS + 1).clamp(CARD_REST_US, 100_000)
}

/// The rest between two steps of long work outside playback when `owed` µs
/// are owed: as long (half the CPU for a busy thread mode), at most 0.1 s.
/// It ends as soon as thread mode sleeps ([`rest_over`]), so an idle player
/// loses next to nothing.
#[must_use]
pub fn turn_us(owed: u32) -> Option<u32> {
    (owed >= RUN_US).then(|| owed.min(100_000))
}

/// The most that is owed (µs) before a loop whose next step has a deadline
/// rests all the same ([`turn_beside`]).
pub const DUE_OWED_US: u32 = 150_000;

/// [`turn_us`] for a loop beside a capture (a tape's, the recorder's writer).
/// `due`: the captured sound waits for the card now. Then nothing until
/// [`DUE_OWED_US`] are owed, and no more than pays for them: a card slower
/// than the capture has something due after every step, for as long as it is
/// slow, and what it cannot take is lost anyway. The stage and the ring hold
/// more than the 0.1 s of the longest turn.
#[must_use]
pub fn turn_beside(owed: u32, due: bool) -> Option<u32> {
    if !due {
        return turn_us(owed);
    }
    (owed >= DUE_OWED_US).then(|| (RELOAD_US + owed / PAYS + 1_000).min(100_000))
}

/// The longest thread mode may be owed outside playback (µs): the suite and
/// the mixed run fail above it (REST-1). The watchdog waits 5.6 s.
pub const HELD_LIMIT_US: u32 = 500_000;
/// The same while a file plays: its loop gives a turn at [`HOLD_US`] owed.
pub const HELD_PLAYING_US: u32 = HOLD_US + HOLD_US / 10;

/// Longest the file playback loop runs on while thread mode has work and
/// gets nowhere with it (µs): several fit into the watchdog's 5.6 s and
/// into a USB request's timeout.
pub const HOLD_US: u32 = 1_000_000;
/// The turn thread mode gets then (µs), at most: it ends as a rest does
/// when thread mode sleeps ([`rest_over`]).
pub const TURN_US: u32 = 20_000;
/// The recorder's turn, whose capture ring has halves of `half_us`: half of
/// one, so that the next half is still whole after it, from 10 ms to
/// [`TURN_US`].
#[must_use]
pub const fn capture_turn_us(half_us: u32) -> u32 {
    match half_us / 2 {
        0..10_000 => 10_000,
        h @ 10_000..TURN_US => h,
        _ => TURN_US,
    }
}
/// What thread mode needs at the start of a wait to load its code pages
/// again after the decoder's (µs; 32 lines at up to 0.1 ms): a wait this
/// short gives it nothing.
pub const RELOAD_US: u32 = 3_000;
/// Shortest wait after which "thread mode is asleep" is news (µs): in a
/// shorter one it may not have woken yet, and the mark is from before the
/// loop's run ([`slept`]).
pub const SLEPT_US: u32 = 500;

/// Whether thread mode had nothing left to do in a wait of `wait_us` that
/// ended with it `asleep`.
#[must_use]
pub const fn slept(wait_us: u32, asleep: bool) -> bool {
    asleep && wait_us >= SLEPT_US
}

/// Run time that one µs of useful waiting pays for.
pub const PAYS: u32 = 6;

/// Thread mode's share of the file playback loop (decoding, seeking),
/// which runs on the real-time executor and waits only for room in the PCM
/// ring. A stream that takes nearly all the time there is at its clock
/// level waits never, or a millisecond now and then: the interface, USB
/// and the watchdog's task stand still, and the player resets (2026-12-25,
/// hybrid Opus). Run time adds up; a wait that thread mode slept in clears
/// the account (it had nothing left to do), any other pays [`PAYS`] times
/// its length past [`RELOAD_US`]. At [`HOLD_US`] owed the loop gives a turn
/// of [`TURN_US`], in every power mode, whatever the PCM ring holds, and
/// again after 0.1 s until thread mode has caught up: an underrun is
/// better than a reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Share {
    owed: u32,
    at: u32,
}

impl Share {
    #[must_use]
    pub const fn new(now: u32) -> Self {
        Self { owed: 0, at: now }
    }

    /// The loop waited from `from` until `now` (free-running µs; wrapping
    /// is fine); `slept`: thread mode had nothing left to do ([`slept`]).
    pub fn waited(&mut self, from: u32, now: u32, slept: bool) {
        if slept {
            *self = Self::new(now);
            return;
        }
        // What thread mode spends on its reloads is no better than run time.
        let wait = now.wrapping_sub(from);
        let run = from.wrapping_sub(self.at).saturating_add(wait.min(RELOAD_US));
        let paid = wait.saturating_sub(RELOAD_US).saturating_mul(PAYS);
        // Capped after the payment: capped before it, a stream with a tiny
        // wait a frame stayed just below the limit for ever.
        self.owed = self.owed.saturating_add(run).saturating_sub(paid).min(HOLD_US);
        self.at = now;
    }

    /// Whether the loop owes thread mode a turn now.
    #[must_use]
    pub fn due(&self, now: u32) -> bool {
        self.owed.saturating_add(now.wrapping_sub(self.at)) >= HOLD_US
    }
}

/// The recorder's capture loop, on the real-time executor as playback is:
/// it waits only for the next half of the capture ring, and in that wait
/// the card's writer and thread mode run. An encoder slower than its source
/// finds the next half ready every time, and nothing else ever ran: not the
/// writer, not the governor that would have raised the clock, not the
/// watchdog's task (2026-12-26, FLAC from the radio in stereo). So the loop
/// raises the clock itself ([`Capture::behind`]) and gives turns
/// ([`Capture::due`]); the halves that the ring loses meanwhile are counted
/// as lost sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capture {
    share: Share,
    /// When the loop last had to wait for a half.
    waited: u32,
}

impl Capture {
    #[must_use]
    pub const fn new(now: u32) -> Self {
        Self { share: Share::new(now), waited: now }
    }

    /// The loop asked for the next half at `from` and has it at `now`
    /// (free-running µs); `asleep`: thread mode is.
    pub fn took(&mut self, from: u32, now: u32, asleep: bool) {
        let wait = now.wrapping_sub(from);
        if wait >= SLEPT_US {
            self.waited = now;
        }
        self.share.waited(from, now, slept(wait, asleep));
    }

    /// The clock level does not carry the recording: raise it now.
    #[must_use]
    pub fn behind(&self, now: u32) -> bool {
        crate::governor::stuck(now.wrapping_sub(self.waited), true)
    }

    /// The loop owes thread mode a turn of [`capture_turn_us`] now.
    #[must_use]
    pub fn due(&self, now: u32) -> bool {
        self.share.due(now)
    }

    /// The turn given from `from` until `now`.
    pub fn turned(&mut self, from: u32, now: u32, asleep: bool) {
        self.share.waited(from, now, slept(now.wrapping_sub(from), asleep));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UPD-TURN, 2026-12-31: an update written by an image of 0.1.0 ended
    /// in a watchdog restart after 5 to 6 s, 3 of 3: every chunk's request
    /// was there before the USB loop looked for it, so the loop never
    /// waited and the watchdog's task never ran.
    #[test]
    fn regress_update_chunks_kept_thread_mode_from_running() {
        const CHUNKS: u32 = 1_888;
        let (mut turns, mut held, mut most) = (0, 0, 0);
        for _ in 0..CHUNKS {
            // The USB driver's `Bus::poll`, the request always there already.
            let mut turn = Turn::default();
            let mut looks = 1;
            while !turn.take(true) {
                turns += 1;
                held = 0;
                looks += 1;
                assert!(looks <= 2, "a request waits for one turn only");
            }
            held += 10_000;
            most = most.max(held);
        }
        assert_eq!((turns, most), (CHUNKS, 10_000));
        // A request that the loop waited for is taken at once.
        let mut turn = Turn::default();
        assert!(!turn.take(false));
        assert!(turn.take(true));
    }

    /// BOOKLOOP, 2027-01-01: a long book left by held Back while it was being
    /// laid out ended in a watchdog restart, in 0.1.0 too. Every card step woke
    /// the interface; on Home its round drew nothing and so waited for nothing,
    /// and the next wake-up was there before the round was over. The
    /// interface's task went on and on, and the watchdog's never ran.
    #[test]
    fn regress_wake_ups_faster_than_the_rounds_kept_the_other_tasks_from_running() {
        use core::cell::Cell;
        use core::pin::pin;
        use core::task::{Context, Poll, Waker};

        // 1,398 steps of the layout: one is over in every round.
        const STEPS: u32 = 1_398;
        // Rounds in one poll of the interface's task, at most; and how often
        // the other tasks ran. As the executor does it: each task that was
        // woken is polled once, then the next batch.
        let run = |turns: bool| {
            let (rounds, most, other) = (Cell::new(0u32), Cell::new(0u32), Cell::new(0u32));
            let ui = async {
                for _ in 0..STEPS {
                    // (`READY` is full each time: the select does not wait.)
                    rounds.set(rounds.get() + 1);
                    most.set(most.get().max(rounds.get()));
                    if turns {
                        others().await;
                    }
                }
            };
            let mut ui = pin!(ui);
            let mut cx = Context::from_waker(Waker::noop());
            loop {
                rounds.set(0);
                let over = ui.as_mut().poll(&mut cx) == Poll::Ready(());
                other.set(other.get() + 1);
                if over {
                    return (most.get(), other.get());
                }
            }
        };
        assert_eq!(run(false), (STEPS, 1), "what 0.1.0 did");
        assert_eq!(run(true), (1, STEPS + 1));
    }

    /// Regression (2026-11-25): card loops on the RT executor never
    /// yielded and reset the player through the watchdog. A rest is due
    /// after RUN_US of work.
    #[test]
    fn regress_card_work_rests_every_8_ms() {
        assert_eq!(card_rest(RUN_US - 1), None);
        assert_eq!(card_rest(RUN_US), Some(CARD_REST_US));
        assert_eq!(owed_after(RUN_US, CARD_REST_US, false), 0, "it pays for what made it due");
        assert_eq!(turn_us(RUN_US - 1), None);
        assert_eq!(turn_us(RUN_US), Some(RUN_US));
        assert_eq!(turn_us(u32::MAX), Some(100_000));
    }

    /// Work on the real-time executor for `total` µs beside a thread mode
    /// that is busy all the time: steps of `step` µs, after each the wait
    /// that `rest` gives for what is owed. The most ever owed, and thread
    /// mode's time.
    fn beside_a_busy_thread(total: u32, step: u32, mut rest: impl FnMut(u32) -> u32) -> (u32, u32) {
        let (mut t, mut owed, mut most, mut got) = (0, 0, 0, 0);
        while t < total {
            owed += step;
            most = most.max(owed);
            let gap = rest(owed);
            owed = owed_after(owed, gap, false);
            got += gap;
            t += step + gap;
        }
        (most, got)
    }

    /// Bug (2026-12-30, on the player): the folder with a picture of 9 MB
    /// ended in a watchdog reset. The decode counted its 8 ms anew after
    /// every card read, and never got there: 3 ms of decoding, 5 ms of
    /// reading, for eight seconds. Here the reads' waits of 50 µs count for
    /// nothing, as in the account.
    #[test]
    fn regress_a_decode_that_reads_all_the_time_never_rested() {
        for (decode, read) in [(3_000, 5_000), (100, 700), (7_900, 0), (1_000, 40_000)] {
            let (mut now, mut owed, mut rested, mut longest) = (0u32, 0, 0, 0);
            while now < 8_000_000 {
                now += decode + read;
                owed = owed_after(owed + decode + read, 50, false);
                longest = longest.max(owed);
                if let Some(us) = turn_us(owed) {
                    now += us;
                    rested += us;
                    owed = owed_after(owed, us, false);
                }
            }
            assert!(longest <= 2 * RUN_US + decode + read, "{longest} us owed");
            assert!(rested > 8_000_000 / 7, "{rested} us of 8 s for the rest");
        }
    }

    /// Bug (2026-12-30, on the player): three watchdog resets in a week
    /// had one cause, a loop of the card task beside which thread mode got
    /// nowhere: no rest at all (stereo FLAC from the radio, a long delete),
    /// or one counted from the wrong moment (the thumbnail of a picture of
    /// 9 MB). What counts is what thread mode got.
    #[test]
    fn regress_long_card_work_owes_thread_mode_nothing_for_long() {
        const LONG: u32 = 10_000_000;
        // As it was: 1.5 ms after 8 ms, 1 ms after a step of an update,
        // the card's own waits of 50 µs. Nothing useful was given.
        for (step, gap) in [(8_000, 1_500), (60_000, 1_000), (100, 50)] {
            let (most, _) = beside_a_busy_thread(LONG, step, |_| gap);
            assert!(most > 5_600_000, "{step} µs, then {gap}: {most}");
        }
        // The card's own rest, and the helper's.
        for step in [100, 3_000, 8_000] {
            let (most, got) = beside_a_busy_thread(LONG, step, |o| card_rest(o).unwrap_or(0));
            assert!(most <= RUN_US + 2 * step, "{step}: {most}");
            assert!(got >= LONG / 4, "{step}: {got}");
        }
        for step in [100, 8_000, 60_000, 400_000] {
            let (most, got) = beside_a_busy_thread(LONG, step, |o| turn_us(o).unwrap_or(0));
            assert!(most <= HELD_LIMIT_US.min(RUN_US + 2 * step), "{step}: {most}");
            assert!(got >= LONG / 6, "{step}: {got}");
        }
    }

    /// Found in review (2026-12-30): the recorder's writer on a card slower
    /// than the recording has a write due after every one, for as long as the
    /// card is slow, and only the card driver's 5 ms before each. Here for 30 s,
    /// with writes of 30 ms to 0.4 s.
    #[test]
    fn regress_a_recording_on_a_slow_card_gave_thread_mode_no_turn() {
        for step in [30_000, 60_000, 200_000, 400_000] {
            let (most, _) = beside_a_busy_thread(30_000_000, step, |o| card_rest(o).unwrap_or(0));
            assert!(most > 5_600_000, "{step}: {most}");
            let (most, got) =
                beside_a_busy_thread(30_000_000, step, |o| turn_beside(o, true).unwrap_or(CARD_REST_US));
            assert!(most <= DUE_OWED_US + step, "{step}: {most}");
            // What it costs the recording.
            assert!(got <= 30_000_000 / 3, "{step}: {got}");
        }
        assert_eq!(turn_beside(RUN_US, false), turn_us(RUN_US), "nothing due: as any loop");
        assert_eq!(turn_beside(DUE_OWED_US - 1, true), None);
    }

    /// Bug (2026-12-31, found on the host): awaited card commands rested 5 ms
    /// each, which pays for 9 ms: on a card that takes 0.2 s for some, work
    /// that only awaits (a save, an index's files made and closed) added up
    /// all the same beside a busy screen.
    #[test]
    fn regress_the_rest_before_a_card_command_paid_for_9_ms_only() {
        for step in [700, 8_000, 60_000, 207_000, 400_000] {
            let (most, _) = beside_a_busy_thread(30_000_000, step, |o| card_turn(o).unwrap_or(0));
            assert!(most <= RUN_US + step, "{step}: {most}");
        }
        assert_eq!(card_turn(RUN_US - 1), None);
        assert_eq!(card_turn(RUN_US), card_rest(RUN_US), "no slower where the card is fast");
        assert!(card_turn(207_000).unwrap() < 40_000);
    }

    /// A thread mode with nothing to do is owed nothing, however short the
    /// wait was; a busy one is paid only by what is left after its reloads.
    #[test]
    fn what_a_wait_pays() {
        assert_eq!(owed_after(400_000, 20, true), 0);
        assert_eq!(owed_after(400_000, 20, false), 400_020);
        assert_eq!(owed_after(400_000, RELOAD_US, false), 403_000);
        assert_eq!(owed_after(10_000, RELOAD_US + 1_000, false), 7_000);
        assert_eq!(owed_after(10_000, u32::MAX, false), 0);
        assert_eq!(owed_after(u32::MAX, 5, false), u32::MAX);
    }

    /// A due rest waits for the ring (rest + piece + margin), but for at
    /// most [`DEFER_US`] of render and only while the render keeps up;
    /// not due: no rest.
    #[test]
    fn rest_first_waits_for_the_ring_within_a_bound() {
        let (full, len, ok) = (u32::MAX, 5_805, REST_US + 2_000 + MARGIN_US);
        let mut d = 0;
        assert!(!rest_first(1_000, 2_000, len, 0, &mut d), "not due");
        assert!(rest_first(6_000, 2_000, len, full, &mut d), "due, DAC not running");
        assert!(rest_first(6_000, 2_000, len, ok, &mut d));
        assert!(rest_first(6_000, 2_000, 2_999, 0, &mut d), "a render that cannot keep up: rest");
        assert_eq!(d, 0);
        assert!(!rest_first(6_000, 2_000, 3_000, ok - 1, &mut d), "short ring: render first");
        assert!(!rest_first(8_000, 2_000, len, 0, &mut d), "within the bound");
        assert_eq!(d, DEFER_US);
        assert!(rest_first(10_000, 1, len, 0, &mut d), "past the bound: rest");
        assert_eq!(d, 0, "a rest clears it");
        assert!(!rest_first(60_000, 2_000, len, 0, &mut d), "after a long stall too");
        assert!(rest_first(u32::MAX, u32::MAX, len, 0, &mut d));
    }

    /// A rest ends at its time, or once thread mode sleeps — never on its
    /// first look; thread mode probes only a rest that lasts longer than
    /// the probe (also across the counter's wrap).
    #[test]
    fn a_rest_ends_when_thread_mode_sleeps() {
        assert!(rest_over(4_000, 4_000, false, false), "time up");
        assert!(!rest_over(1_000, 4_000, false, true), "first look: thread mode has not run yet");
        assert!(!rest_over(1_000, 4_000, true, false), "thread mode busy");
        assert!(rest_over(1_000, 4_000, true, true), "thread mode asleep");
        assert!(probe_due(0, IDLE_PROBE_US + 1));
        assert!(!probe_due(0, IDLE_PROBE_US));
        assert!(!probe_due(5_000, 4_000), "stale");
        assert!(probe_due(u32::MAX - 10, 1_000), "across the wrap");
        assert_eq!(rest_len(0), IDLE_PROBE_US);
        assert_eq!(rest_len(1_000), 1_000 + IDLE_PROBE_US);
        assert_eq!(rest_len(10_000), REST_US);
    }

    /// Regression (2026-11-25): rests inside the playback refill made a
    /// refill take 25–29 ms; with the decoding it no longer fitted a 32 ms
    /// DAC half (27 underruns while browsing Pictures). Urgent work and
    /// synchronous pollers never rest; thread mode never rests.
    #[test]
    fn regress_playback_refill_is_never_paced() {
        assert!(may_rest(true, false, false));
        assert!(!may_rest(true, false, true), "urgent refill");
        assert!(!may_rest(true, true, false), "synchronous poller");
        assert!(!may_rest(false, false, false), "thread mode");
    }

    /// What a minute of a stream did to thread mode.
    #[derive(Debug)]
    struct Got {
        /// Longest stretch without a useful wait (µs).
        held: u32,
        /// Least useful time in any 5 s (µs).
        least: u32,
        turns: u32,
    }

    /// A stream whose half PCM ring (32 ms) costs `work` µs, for a minute;
    /// thread mode with work all the time (`busy`) or none. `share`:
    /// whether a turn is due, and the wait's accounting.
    fn stream(
        work: u32,
        busy: bool,
        mut due: impl FnMut(u32) -> bool,
        mut waited: impl FnMut(u32, u32, bool),
    ) -> Got {
        const HALF: u32 = 32_000;
        let (mut t, mut head, mut last, mut held, mut turns) = (0u32, HALF, 0u32, 0u32, 0);
        let mut got = [0u32; 70];
        let mut wait = |t: &mut u32, w: u32, last: &mut u32, held: &mut u32| {
            let useful = w.saturating_sub(RELOAD_US);
            waited(*t, *t + w, !busy);
            got[(*t / 1_000_000) as usize] += useful;
            if useful > 0 || !busy {
                *held = (*held).max(*t - *last);
                *last = *t + w;
            }
            *t += w;
        };
        while t < 60_000_000 {
            if due(t) {
                let w = if busy { TURN_US } else { rest_len(0) };
                wait(&mut t, w, &mut last, &mut held);
                head = head.saturating_sub(w);
                turns += 1;
            }
            t += work;
            head = head.saturating_sub(work) + HALF;
            if head > HALF {
                wait(&mut t, head - HALF, &mut last, &mut held);
                head = HALF;
            }
        }
        held = held.max(t - last);
        let least = got[..60].windows(5).map(|w| w.iter().sum()).min().unwrap_or(0);
        Got { held, least, turns }
    }

    fn shared(work: u32, busy: bool) -> Got {
        let s = core::cell::Cell::new(Share::new(0));
        stream(
            work,
            busy,
            |now| s.get().due(now),
            |from, now, slept| {
                let mut x = s.get();
                x.waited(from, now, slept);
                s.set(x);
            },
        )
    }

    /// Regression (2026-12-25): an Opus file of hybrid frames reset the
    /// player. Raising the clock (`governor::stuck`) helps only in
    /// Automatic and only if Max carries the stream; and a first rule that
    /// took every wait for thread mode's time still let the player reset
    /// at 192 MHz with the equaliser on (its note: watchdog, waiting for
    /// thread mode, no turn given), the waits being too short to load
    /// thread mode's code again.
    #[test]
    fn regress_no_stream_holds_thread_mode_at_any_level() {
        // Hybrid Opus with the equaliser: 6.2 M cycles and 9 ms of line
        // loads a half, at each level a power mode may stay at (MHz); then
        // streams right at the limit and far beyond it.
        let at = |mhz: u32| 6_200_000 / mhz + 9_000;
        let limit = [28_000, 29_500, 31_000, 31_900, 31_999, 32_001, 33_000, 800_000];
        for work in [24, 48, 96, 144, 192, 288].map(at).into_iter().chain(limit) {
            let g = shared(work, true);
            assert!(g.held <= HOLD_US + work, "{work} us a half: {g:?}");
            // The first turn comes after HOLD_US; each pays for (TURN_US -
            // RELOAD_US) * PAYS of work, and the next waits for the half it
            // falls in.
            let useful = TURN_US - RELOAD_US;
            let bound = (5_000_000 - HOLD_US) / (useful * PAYS + TURN_US + work) * useful;
            assert!(g.least >= bound, "{work} us a half: {g:?}, bound {bound}");
        }
        // Without a rule: past the watchdog's 5.6 s, or next to nothing.
        let none = |work| stream(work, true, |_| false, |_, _, _| ());
        assert!(none(at(144)).held > 5_600_000);
        assert_eq!(none(31_000).least, 0);
        // The first rule (every wait counts, 20 times over): the reset.
        let (owed, at) = (core::cell::Cell::new(0u32), core::cell::Cell::new(0u32));
        let first = stream(
            30_000,
            true,
            |now| owed.get() + (now - at.get()) >= HOLD_US,
            |from, now, _| {
                owed.set((owed.get() + (from - at.get())).saturating_sub((now - from) * 20).min(HOLD_US));
                at.set(now);
            },
        );
        assert_eq!((first.turns, first.least), (0, 0));
    }

    /// A stream is interrupted only while thread mode has work it cannot
    /// do: never when that sleeps in the stream's waits, nor when the waits
    /// are long enough.
    #[test]
    fn a_stream_that_leaves_thread_mode_its_time_is_not_interrupted() {
        assert_eq!(shared(31_900, false).turns, 0);
        assert_eq!(shared(24_000, true).turns, 0);
    }

    /// The loop finds room without waiting while thread mode sleeps since
    /// before: its timers are due, it has not run.
    #[test]
    fn an_old_sleep_does_not_clear_the_account() {
        assert!(
            !slept(0, true) && !slept(SLEPT_US - 1, true) && slept(SLEPT_US, true) && !slept(SLEPT_US, false)
        );
        let g = stream_asleep_before();
        assert!(g.due(2_000_000));
    }

    fn stream_asleep_before() -> Share {
        let mut s = Share::new(0);
        for k in 1..=50 {
            s.waited(k * 40_000, k * 40_000 + 5, slept(5, true));
        }
        s
    }

    #[test]
    fn share_counts_across_the_counters_wrap() {
        let mut s = Share::new(u32::MAX - 500_000);
        assert!(!s.due(400_000) && s.due(500_000));
        s.waited(500_000, 500_000 + TURN_US, false);
        assert!(!s.due(500_000 + TURN_US) && s.due(1_000_000 + TURN_US));
        s.waited(1_000_000, 1_000_050, true);
        assert!(!s.due(1_900_000) && s.due(2_000_050));
    }

    /// A recording of 20 s: a half of the capture ring every `half` µs, and
    /// `work` µs to encode one at Mid (a third of that at Max). `rule`: with
    /// [`Capture`]. The longest stretch without thread mode (µs), the
    /// halves lost, the halves encoded, whether the clock went up.
    fn record(half: u32, work: u32, can_raise: bool, rule: bool) -> (u32, u32, u32, bool) {
        let (mut t, mut taken, mut lost, mut done) = (0u32, 0u32, 0u32, 0u32);
        let (mut ran, mut held, mut raised) = (0u32, 0u32, false);
        let mut c = Capture::new(0);
        while t < 20_000_000 {
            let ready = (taken + 1) * half;
            let from = t;
            if t < ready {
                // Thread mode runs in the wait and has done what it had.
                t = ready;
                held = held.max(from - ran);
                ran = t;
            }
            c.took(from, t, t != from);
            // The ring is two halves: the reader is lapped (`Capture::next`).
            let ended = t / half;
            lost += ended - taken - 1;
            taken = ended;
            t += if raised { work / 3 } else { work };
            done += 1;
            if !rule {
                continue;
            }
            if c.behind(t) && can_raise {
                raised = true;
            }
            if c.due(t) {
                held = held.max(t - ran);
                c.turned(t, t + capture_turn_us(half), false);
                t += capture_turn_us(half);
                ran = t;
            }
        }
        (held.max(t - ran), lost, done, raised)
    }

    /// Regression (2026-12-26): `rec start fm flac` reset the player at
    /// once. FLAC in stereo took about 60 ms for a half of 46 ms at the
    /// recorder's clock, so the capture loop never waited and thread mode
    /// (the governor, the watchdog's task) never ran.
    #[test]
    fn regress_no_recording_holds_thread_mode() {
        let watchdog = 5_600_000;
        assert_eq!([16_000, 34_830, 46_440].map(capture_turn_us), [10_000, 17_415, TURN_US]);
        // Halves of 8 and 6 KiB of 16-bit stereo at 44.1 kHz.
        for half in [46_000, 34_000] {
            let (held, ..) = record(half, half + 14_000, true, false);
            assert!(held > watchdog, "{held}");
            // The clock goes up, and from then on nothing is lost.
            let (held, lost, _, raised) = record(half, half + 14_000, true, true);
            assert!(raised && held < 700_000 && lost < 12, "{held} {lost}");
            // A clock that stays (Battery saver), and work that no clock
            // carries: sound is lost and counted, thread mode has its turns.
            for work in [half + 1_000, 60_000, 200_000, 1_000_000] {
                for can_raise in [false, true] {
                    let (held, lost, done, _) = record(half, work, can_raise, true);
                    assert!(held <= HOLD_US + work, "{work}: {held}");
                    // (But those of the last block's time.)
                    let all = (20_000_000 - work) / half;
                    assert!(done + lost >= all - 1, "{work}: {done} and {lost} of {all}");
                }
            }
            // One that keeps up gives no turn and leaves the clock alone.
            let work = half * 2 / 3;
            let (held, lost, _, raised) = record(half, work, true, true);
            assert!(!raised && held <= work && lost == 0, "{held} {lost}");
        }
    }
}
