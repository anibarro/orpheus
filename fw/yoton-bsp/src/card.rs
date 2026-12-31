//! The microSD card as a `orpheus_fs::BlockDevice` (SD0, DMA channel 4).

use atj2157_hal::dma;
use atj2157_hal::sd::{self, Error, Sd};
pub use orpheus_fs::BlockDevice;
use orpheus_sdcard::{Claim, Held};

/// Card read and write operations (wrapping; only differences mean
/// anything: the word is not cleared at boot): the battery logger's
/// `card_io` column (PWR-5). The last word of SRAM3, outside SRAM0, whose
/// every byte comes off the stack (02 §1 memory map).
pub const IO_ADDR: usize = orpheus_proto::mem::SRAM3_CARD_IO as usize;

fn io() -> &'static core::sync::atomic::AtomicU32 {
    // SAFETY: the last word of SRAM3 (enabled in crt0, inside the MPU's
    // RAM sub-region), aligned, used for nothing else; any bit pattern is
    // a valid `AtomicU32`.
    unsafe { &*(IO_ADDR as *const core::sync::atomic::AtomicU32) }
}

fn count_io() {
    io().fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// The operation count (see [`IO_ADDR`]).
#[must_use]
pub fn io_count() -> u32 {
    io().load(core::sync::atomic::Ordering::Relaxed)
}

/// Card read and write operations that failed (VER-12 soak oracle:
/// developer-channel STATS group 0 word 22).
static ERRORS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Failed card operations since boot.
#[must_use]
pub fn error_count() -> u32 {
    ERRORS.load(core::sync::atomic::Ordering::Relaxed)
}

/// (Evaluated before the command it stands in front of, as an argument.)
fn now() -> u32 {
    atj2157_hal::time::now_us_raw()
}

/// The end of one command, begun at `from`: counted.
#[inline(always)]
fn counted<T>(from: u32, r: Result<T, Error>) -> Result<T, Error> {
    ended(from, r.is_err());
    r
}

/// One copy: the write path is on the games' pieces beside music, whose
/// code is counted (`games-io` in hot.toml).
#[inline(never)]
fn ended(from: u32, failed: bool) {
    atj2157_hal::executor::card_took(from);
    if failed {
        ERRORS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Developer (`card-trace`): the last operations of 65 ms and more, `[lba |
/// write << 31, blocks, µs, end in µs]`, and how many there were. Only stored
/// here, as it is (the card's path calls nothing more for it, and the write
/// path's cluster had 200 B to spare); the recorder writes them to the log at
/// its end.
#[cfg(feature = "card-trace")]
pub struct Slow {
    pub n: core::sync::atomic::AtomicU32,
    pub at: [[core::sync::atomic::AtomicU32; 4]; 64],
}
/// See [`Slow`].
#[cfg(feature = "card-trace")]
pub static SLOW: Slow = Slow {
    n: core::sync::atomic::AtomicU32::new(0),
    at: [const { [const { core::sync::atomic::AtomicU32::new(0) }; 4] }; 64],
};

#[cfg(feature = "card-trace")]
#[inline(always)]
fn slow(op: u8, lba: u32, n: usize, t0: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    // Inline: `now_us` is paged, a line more than this path may take.
    let now = atj2157_hal::time::now_us_raw();
    let took = now.wrapping_sub(t0);
    if took >> 16 != 0 {
        let k = SLOW.n.load(Relaxed);
        SLOW.n.store(k + 1, Relaxed);
        if let Some([a, b, c, d]) = SLOW.at.get(k as usize % 64) {
            a.store(lba | (u32::from(op == b'w') << 31), Relaxed);
            b.store(n as u32, Relaxed);
            c.store(took, Relaxed);
            d.store(now, Relaxed);
        }
    }
}

use crate::pins;

#[repr(C, align(4))]
struct Bounce([u8; 512]);

/// The one card's bounce block (SRAM0, where the SD DMA reaches). A static
/// of its own and not part of [`Card`] (RAM-1, 2026-12-25): the card moves
/// by value between the card task's volume, `CARD_OUT`, the USB task and
/// `CARD_BACK`, and each of those places (and the futures in between) kept
/// 512 B of static RAM for a block only one of them ever holds.
static mut BOUNCE: Bounce = Bounce([0; 512]);
static BOUNCE_CLAIM: Claim = Claim::new();

/// [`BOUNCE`], for whoever holds this; free again when it is dropped.
struct Block {
    mem: &'static mut Bounce,
    _held: Held,
}

impl Block {
    fn take() -> Option<Self> {
        let held = BOUNCE_CLAIM.take()?;
        let block = &raw mut BOUNCE;
        // SAFETY: the claim is held, so this is the only reference to the
        // static; it lives no longer than the claim (both are in `Self`,
        // private to this file, and only `Card` keeps one).
        Some(Self { mem: unsafe { &mut *block }, _held: held })
    }
}

impl Drop for Block {
    /// A card operation dropped halfway leaves its DMA running, perhaps into
    /// the block: stopped before the claim (a field, dropped after this) is
    /// free for the next `Card`.
    fn drop(&mut self) {
        // SAFETY: channel 4 is the SD channel (01-hardware §6); the `Card`
        // that used it is being dropped.
        unsafe { dma::Channel::steal(4) }.abort();
    }
}

/// The microSD card. There is one at a time: [`Card::open`] takes the
/// bounce block, which is free again once the `Card` is dropped (a mount
/// that failed; `care::rescue` then opens the card afresh to format it).
pub struct Card {
    sd: Sd,
    blocks: u32,
    bounce: Block,
    pub bounced: u32,
}

fn dma_ok(p: *const u8, len: usize) -> bool {
    let a = p as usize;
    a.is_multiple_of(4) && a >= 0x0010_0000 && a + len <= 0x0013_8000
}

impl Card {
    /// Power the host up and initialise the card. While another `Card`
    /// exists: [`Error::Unsupported`].
    pub async fn open() -> Result<Self, Error> {
        let bounce = Block::take().ok_or(Error::Unsupported)?;
        // SAFETY: channel 4 is the SD channel (01-hardware §6).
        let mut sd = Sd::new(&sd::Pins { pads: &pins::SD_PADS, func: pins::SD_FUNC }, unsafe {
            dma::Channel::steal(4)
        });
        sd.init_card().await?;
        let blocks = sd.blocks().min(u64::from(u32::MAX)) as u32;
        Ok(Self { sd, blocks, bounce, bounced: 0 })
    }

    /// Reset the host controller and initialise the card again (after the
    /// USB card reader: a host may stop in the middle of a transfer and
    /// leave the card or the controller in a state the next command does
    /// not expect).
    pub async fn reinit(&mut self) -> Result<(), Error> {
        // (Its failure stays known: a `sync` returns it.)
        #[cfg(feature = "late-write")]
        self.sd.settle().await;
        // SAFETY: channel 4 is the SD channel (01-hardware §6); the `Sd`
        // that held it is replaced below.
        let ch = unsafe { dma::Channel::steal(4) };
        ch.abort();
        self.sd = Sd::new(&sd::Pins { pads: &pins::SD_PADS, func: pins::SD_FUNC }, ch);
        // The clock is back on CK24M (`Sd::new`): DEVPLL can stop.
        atj2157_hal::clock::set_devpll(0);
        self.sd.init_card().await?;
        self.blocks = self.sd.blocks().min(u64::from(u32::MAX)) as u32;
        Ok(())
    }

    /// The driver itself, for trials (`card bench paced`).
    #[cfg(feature = "card-trace")]
    pub fn driver(&mut self) -> &mut Sd {
        &mut self.sd
    }

    #[must_use]
    pub fn stats(&self) -> sd::Stats {
        self.sd.stats
    }

    /// The card's high-speed clock (PERF-SD, U-SD-1): DEVPLL at
    /// [`DEVPLL_N`] × 6 MHz, CMD6 to high speed, the delay chains
    /// [`HS_TIMING`], then the fastest divider at most `max_khz` (≤ 50 MHz).
    /// Blocks read before the switch are read again after it and compared;
    /// a difference or a failed read re-initialises the card at the
    /// default clock. The clock it runs at (kHz): 24,000 when the card
    /// stays at default speed (it cannot switch, failed the check, or
    /// `max_khz` ≤ 25 MHz needs no switch). [`Self::reinit`] goes back (the
    /// card leaves high speed only by CMD0) and stops DEVPLL.
    pub async fn high_speed(&mut self, max_khz: u32) -> Result<u32, Error> {
        const DEFAULT: u32 = 24_000;
        let Some((word, khz)) = orpheus_sdcard::clock_word(2, DEVPLL_N * 6_000, max_khz.min(50_000)) else {
            return Ok(DEFAULT);
        };
        if khz <= 25_000 || self.blocks < 4 {
            return Ok(DEFAULT);
        }
        let lbas = [0, self.blocks / 3, self.blocks / 3 * 2];
        let mut want = [0u32; 3];
        for (w, &lba) in want.iter_mut().zip(&lbas) {
            self.sd.read(lba, &mut self.bounce.mem.0).await?;
            *w = hash(&self.bounce.mem.0);
        }
        atj2157_hal::clock::set_devpll(DEVPLL_N);
        let Some(status) = self.bounce.mem.0.first_chunk_mut::<64>() else { return Ok(DEFAULT) };
        Sd::set_timing(HS_TIMING);
        match self.sd.high_speed(status, word).await {
            Ok(true) => {}
            r => {
                Sd::set_timing(sd::VENDOR_TIMING);
                atj2157_hal::clock::set_devpll(0);
                return r.map(|_| DEFAULT);
            }
        }
        for (&w, &lba) in want.iter().zip(&lbas) {
            if self.sd.read(lba, &mut self.bounce.mem.0).await.is_err() || hash(&self.bounce.mem.0) != w {
                HS_FALLBACKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                self.reinit().await?;
                return Ok(DEFAULT);
            }
        }
        Ok(khz)
    }

    /// The command delay chains (`SD_CTL` bits 23:16, `0x8F` the port's),
    /// for trials of the high-speed timing (U-SD-1).
    pub fn set_timing(delays: u8) {
        Sd::set_timing(delays);
    }

    /// `SD_EN.CLKS` for the high-speed trials (U-SD-1).
    pub fn set_clks(on: bool) {
        Sd::set_clks(on);
    }
}

/// DEVPLL for the card's high-speed clock: 24 × 6 = 144 MHz, ÷3 = 48 MHz.
pub const DEVPLL_N: u32 = 24;

/// The delay chains at 48 MHz high speed: [`orpheus_sdcard::HS_DELAYS`]
/// (the window `card timing` found, U-SD-1; the port's `0x8F` failed every
/// command after the switch).
pub const HS_TIMING: u8 = orpheus_sdcard::HS_DELAYS;

/// High-speed switches whose read-back differed from the default clock's
/// (the card went back to 24 MHz).
pub static HS_FALLBACKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// A word hash (FNV-1a) of a block, for [`Card::high_speed`]'s check.
fn hash(b: &[u8; 512]) -> u32 {
    b.chunks_exact(4).fold(0x811C_9DC5u32, |h, w| {
        (h ^ u32::from_le_bytes([w[0], w[1], w[2], w[3]])).wrapping_mul(0x0100_0193)
    })
}

/// Card work with a deadline running now ([`Urgent`]): no rests.
static URGENT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Marks card work with a deadline (the playback ring's refill) for its
/// lifetime: [`pace`] does not rest meanwhile. Found 2026-11-25: with rests
/// in the refill, a refill took 25–29 ms and, with the decoding, no longer
/// fitted a 32 ms DAC half — 27 underruns while browsing Pictures.
pub struct Urgent(());

impl Urgent {
    /// Start; the mark ends when the value is dropped.
    #[must_use]
    pub fn enter() -> Self {
        URGENT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Self(())
    }
}

impl Drop for Urgent {
    fn drop(&mut self) {
        URGENT.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
    }
}

pub use orpheus_sdcard::late::BUSY_MS;

/// Late writes wanted now ([`LateWrites`]).
static LATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// For its lifetime a card write returns when the card has the data, and
/// leaves it busy (BOOK-GAP): the rules are `orpheus_sdcard::late`'s. `Ok`
/// from `BlockDevice::write` then means no more than that; `sync`, which
/// every flush ends with, returns a failure. Never for the USB card reader
/// and synchronous sessions ([`no_sleep`]): their path is as it was.
///
/// Built in with the feature `late-write` only; else it does nothing.
/// Nothing in the firmware takes one yet but the developer test `card bench
/// late`.
pub struct LateWrites(());

impl LateWrites {
    /// Start; the mode ends when the value is dropped (a write left busy
    /// then is settled by the next command).
    #[must_use]
    pub fn enter() -> Self {
        LATE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Self(())
    }
}

impl Drop for LateWrites {
    fn drop(&mut self) {
        LATE.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Is the card busy with a late write (a hint: `atj2157_hal::sd::card_busy`)?
#[must_use]
pub fn busy() -> bool {
    sd::card_busy()
}

/// The card's waits spin instead of sleeping (PERF-SD round 2): set by
/// the USB card reader for its session. Its transport starts the USB DMA
/// of one piece and then reads or writes the card: a card wait that slept
/// sent the USB task back through the executor every 20–50 µs, and with
/// it the select of the device, the transport and the mode signal, whose
/// code lines evicted each other (≈ 1,300 line loads per MiB moved,
/// 2026-11-27). Spinning, the card transfer runs to its end and the USB
/// DMA beside it, one return to the executor per piece.
static SPIN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// See [`SPIN`].
pub fn set_spin(on: bool) {
    SPIN.store(on, core::sync::atomic::Ordering::Relaxed);
}

fn no_sleep() -> bool {
    orpheus_fs::SyncPoll::active() || SPIN.load(core::sync::atomic::Ordering::Relaxed)
}

/// On the real-time executor, a rest (`pace::card_turn`, in a loop of sound
/// `card_rest`) when thread mode
/// is owed [`orpheus_power::pace::RUN_US`]: the SD driver spins for its
/// transfers, so card loops never yield otherwise and starve thread mode
/// into the watchdog. Thread-mode users (the USB card reader) keep full
/// speed.
async fn pace() {
    let us = if may_rest() { atj2157_hal::executor::card_rest_us() } else { 0 };
    if us > 0 {
        // (A plain timer: this is on the path of the games' card pieces
        // beside music, whose code is counted, `games-io` in hot.toml.)
        // WAITS: rest
        embassy_time::Timer::after_micros(u64::from(us)).await;
    }
}

/// The one rest of the card task's long work outside playback (REST-1):
/// called after every step of a loop, whatever the step did (card, decoder,
/// NOR). Nothing until thread mode is owed 8 ms, by all that ran since it
/// last got through its work; then its turn (`pace::turn_us`), which ends
/// when it sleeps. Not for the chores of playback, which have a budget.
pub async fn rest() {
    turn(owed().and_then(orpheus_power::pace::turn_us)).await;
}

/// [`rest`] in a loop beside a capture, `due`: sound waits for the card
/// (`pace::turn_beside`).
pub async fn rest_beside(due: bool) {
    turn(owed().and_then(|o| orpheus_power::pace::turn_beside(o, due))).await;
}

/// What is owed to thread mode, if this task may rest at all: thread mode
/// itself needs no pacing; inside a synchronous poller a timer would never
/// fire (`orpheus_fs::SyncPoll`).
#[inline(always)]
fn owed() -> Option<u32> {
    may_rest().then(atj2157_hal::executor::owed_us)
}

#[inline(always)]
fn may_rest() -> bool {
    orpheus_power::pace::may_rest(
        atj2157_hal::rt::in_handler_mode(),
        orpheus_fs::SyncPoll::active(),
        URGENT.load(core::sync::atomic::Ordering::Relaxed) != 0,
    )
}

/// Gives thread mode `us`, or less: it ends when thread mode sleeps.
async fn turn(us: Option<u32>) {
    if let Some(us) = us {
        let until = atj2157_hal::time::now_us() + u64::from(us);
        // WAITS: rest
        core::future::poll_fn(|cx| {
            if atj2157_hal::wake::rest_until(until, cx.waker()) {
                core::task::Poll::Ready(())
            } else {
                core::task::Poll::Pending
            }
        })
        .await;
    }
}

impl BlockDevice for Card {
    type Error = Error;

    async fn read(&mut self, lba: u32, buf: &mut [[u8; 512]]) -> Result<(), Error> {
        pace().await;
        self.sd.set_no_sleep(no_sleep());
        count_io();
        let flat = buf.as_flattened_mut();
        if dma_ok(flat.as_ptr(), flat.len()) {
            #[cfg(feature = "card-trace")]
            let t0 = atj2157_hal::time::now_us_raw();
            let r = counted(now(), self.sd.read(lba, flat).await);
            #[cfg(feature = "card-trace")]
            slow(b'r', lba, buf.len(), t0);
            return r;
        }
        for (i, s) in buf.iter_mut().enumerate() {
            self.bounced += 1;
            counted(now(), self.sd.read(lba + i as u32, &mut self.bounce.mem.0).await)?;
            s.copy_from_slice(&self.bounce.mem.0);
        }
        Ok(())
    }

    async fn write(&mut self, lba: u32, buf: &[[u8; 512]]) -> Result<(), Error> {
        pace().await;
        let spin = no_sleep();
        self.sd.set_no_sleep(spin);
        self.sd.set_late(sd::LATE_WRITES && !spin && LATE.load(core::sync::atomic::Ordering::Relaxed) != 0);
        count_io();
        let flat = buf.as_flattened();
        // One note for both ways: the write path's cluster has no room for two.
        #[cfg(feature = "card-trace")]
        let t0 = atj2157_hal::time::now_us_raw();
        let mut r = Ok(());
        if dma_ok(flat.as_ptr(), flat.len()) {
            r = counted(now(), self.sd.write(lba, flat).await);
        } else {
            for (i, s) in buf.iter().enumerate() {
                #[cfg(not(feature = "card-trace"))]
                {
                    self.bounced += 1;
                }
                self.bounce.mem.0.copy_from_slice(s);
                r = counted(now(), self.sd.write(lba + i as u32, &self.bounce.mem.0).await);
                if r.is_err() {
                    break;
                }
            }
        }
        #[cfg(feature = "card-trace")]
        slow(b'w', lba, buf.len(), t0);
        r
    }

    #[cfg(feature = "late-write")]
    async fn sync(&mut self) -> Result<(), Error> {
        self.sd.set_no_sleep(no_sleep());
        counted(now(), self.sd.sync().await)
    }

    /// Thread mode is owed 60 ms: the card stopped for a while, in a read or
    /// a write (0.2 s now and then on the player's card, 2026-12-31).
    fn waited_for(&self) -> bool {
        atj2157_hal::executor::owed_us() >= 60_000
    }

    fn sector_count(&self) -> u32 {
        self.blocks
    }
}
