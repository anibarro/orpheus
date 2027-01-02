//! Developer channel: vendor requests on endpoint 0
//! (docs/plan/06-connectivity.md §2.5).

/// Protocol version reported by `INFO`.
pub const VERSION: u16 = 1;

/// USB identity in development builds (decision D-3: pid.codes test id).
pub const DEV_VID: u16 = 0x1209;
pub const DEV_PID: u16 = 0x0001;

/// Boot ROM recovery mode.
pub const ADFU_VID: u16 = 0x10D6;
pub const ADFU_PID: u16 = 0x10D6;
/// Rockbox port in mass-storage mode; stock firmware.
pub const ROCKBOX_PID: u16 = 0x1157;
pub const STOCK_PID: u16 = 0x1101;

pub const REQ_INFO: u8 = 0x01;
pub const REQ_LOG: u8 = 0x02;
pub const REQ_FRAME: u8 = 0x03;
pub const REQ_KEYS: u8 = 0x04;
pub const REQ_STATS: u8 = 0x05;
pub const REQ_TEST: u8 = 0x06;
pub const REQ_REBOOT: u8 = 0x07;
pub const REQ_TIME: u8 = 0x08;
pub const REQ_SET: u8 = 0x09;
pub const REQ_PEEK: u8 = 0x0A;
pub const REQ_PROVISION: u8 = 0x0B;
/// OUT: append the data stage (≤ 4 KiB) to the file opened with the
/// `fcreate` test command (only under `/.orpheus/`; development builds).
pub const REQ_PUT: u8 = 0x0C;
/// OUT/IN: firmware update through the running firmware (UPD-1; the
/// sub-operations and the status are `orpheus_update::wire`).
pub const REQ_UPDATE: u8 = 0x0D;

/// Whether the firmware stops the playing track before it queues the test
/// command `cmd` for the card task: the card task reads its command queue
/// only between tracks, so `playdir` sent while a track played waited for
/// the whole queue to end (AU-5 fix, 2026-11-24). The new queue starts
/// when the command is served.
#[inline(always)]
#[must_use]
pub fn stops_track_first(cmd: &[u8]) -> bool {
    cmd.starts_with(b"playdir ") || cmd == b"meas arm" || cmd.starts_with(b"meas read ")
}

/// Where the demo card tree (`cargo xtask demo-card`) lives on the card:
/// its top-level folders and its files in the root. The owner allowed
/// uploading it outside `/.orpheus/` on the test card (2026-11-27);
/// everything else stays under `/.orpheus/` (CLAUDE.md rule 5).
pub const DEMO_ROOTS: [&str; 6] =
    ["/Music", "/MIDI", "/Pictures", "/Books", "/CREDITS.txt", "/About this card.txt"];

/// The write prefix under which the test command `fcreate-demo PATH` may
/// create `path`: the [`DEMO_ROOTS`] entry it belongs to, or `None` when
/// it is not a file of the demo tree. A file must be below one of the
/// folders (not the folder itself) or be one of the root files; every
/// component must be a plain name (no empty, `.`, `..` or hidden
/// component, no backslash or control character). Case is ignored as FAT
/// ignores it.
#[must_use]
pub fn demo_write_root(path: &str) -> Option<&'static str> {
    let rest = path.strip_prefix('/')?;
    let plain = |c: &str| {
        !c.is_empty()
            && !c.starts_with('.')
            && !c.chars().any(|ch| ch.is_control() || "\\:*?\"<>|".contains(ch))
    };
    let mut parts = rest.split('/');
    let first = parts.next()?;
    if !plain(first) || !rest.split('/').all(plain) {
        return None;
    }
    let more = rest.contains('/');
    DEMO_ROOTS.iter().copied().find(|r| {
        let name = &r[1..];
        let folder = !name.contains('.');
        first.eq_ignore_ascii_case(name) && folder == more
    })
}

/// The firmware's test reply buffer (`audio::REPLY`).
pub const REPLY_LEN: usize = 1024;
/// Room `ls` keeps in [`REPLY_LEN`] for its `(N entries)` footer.
pub const LS_FOOTER: usize = 24;

/// Whether `ls` lists an entry of `len` bytes (its name, `/` for a folder,
/// the newline) after `used` bytes: whole names only, and the footer always
/// fits, so a long folder's reply still ends in `entries)` (the soak waited
/// for that and timed out on every big music folder, 2026-11-27).
#[inline(always)]
#[must_use]
pub fn ls_fits(used: usize, len: usize) -> bool {
    used + len <= REPLY_LEN - LS_FOOTER
}

/// Whether the card task serves test command `cmd` while a track is
/// paused, without ending it: `ls` (read only, needs no scratch). Others
/// wait for the idle loop. Since a reboot reopens the last track paused,
/// `ls` after a reboot otherwise waited until the track was stopped
/// (the soak's prologue and its state check, 2026-11-27).
#[inline(always)]
#[must_use]
pub fn served_while_paused(cmd: &[u8]) -> bool {
    cmd.starts_with(b"ls ")
}

/// What the card task's upload loop (`fcreate`, then `REQ_PUT` chunks)
/// does with a test command that arrives while the file is open: `fclose`
/// closes it; any other command ends the upload too (the file closed with
/// what it has, the reply `upload aborted N`) and is then served as if no
/// upload had been open. An upload nobody finishes can no longer hold the
/// card task: before (2026-11-27) the loop took every later command
/// without an answer until an `fclose` came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadCmd {
    Close,
    Abort,
}

#[inline(always)]
#[must_use]
pub fn upload_cmd(cmd: &[u8]) -> UploadCmd {
    if cmd == b"fclose" { UploadCmd::Close } else { UploadCmd::Abort }
}

/// An open upload with neither a chunk nor a command for this long is
/// closed (reply `upload timed out N`). The host's uploader sends each
/// chunk as soon as the last one is answered (and gives up after 10 s).
pub const UPLOAD_IDLE_MS: u64 = 10_000;

/// Upload staging (PERF-SD): `REQ_PUT` chunks (≤ 1 KiB, `wValue` = the
/// chunk's sequence number from 0, wrapping) are gathered in one of two
/// [`STAGE_HALF`]-byte halves while the card task writes the other, so
/// the host sends without waiting for each chunk's card write (before:
/// one chunk, one write, one reply poll: ≈ 24 KB/s for the demo set,
/// 2026-11-27). A refused chunk (both halves taken, or out of order) is
/// sent again; a chunk sent again after it was taken (the host missed the
/// status stage) is taken once.
pub mod upload {
    /// Bytes of one staging half.
    pub const STAGE_HALF: usize = 16 * 1024;

    /// Bulk uploads (PERF-SD round 2): after `fcreate PATH` answered
    /// `put 0`, the test command `fput N` (this prefix, then the byte
    /// count) has the player take the next `N` bytes from the developer
    /// interface's bulk OUT endpoint ([`BULK_EP`]) straight into the
    /// staging halves by DMA ([`pieces`]); it answers `fput N`. The host
    /// then waits for `put N` (all of it on the card) and sends `fclose`
    /// as for chunks. Control-transfer chunks (`REQ_PUT`) moved ≈ 45 KB/s;
    /// a firmware without the endpoint is uploaded to with them.
    pub const BULK_CMD: &str = "fput ";
    /// The developer interface's bulk OUT endpoint address.
    pub const BULK_EP: u8 = 0x01;

    /// The bulk upload's pieces: (staging half, bytes), the halves taken
    /// in turn from half 0, each at most [`STAGE_HALF`]; the player reads
    /// each piece as one DMA of exactly its length, so the host may cut
    /// its transfers anywhere.
    pub fn pieces(total: u64) -> impl Iterator<Item = (u8, usize)> {
        let n = total.div_ceil(STAGE_HALF as u64);
        (0..n).map(move |i| {
            let left = total - i * STAGE_HALF as u64;
            ((i & 1) as u8, left.min(STAGE_HALF as u64) as usize)
        })
    }

    /// Who may touch the staging halves (RAM-1): they are the decoder
    /// arena, lent for one upload. The card task opens the gate, the USB
    /// side enters it for as long as it writes a half (a chunk's copy, a
    /// bulk transfer with its DMA), and the card task closes it and waits
    /// until nobody is inside ([`Gate::busy`]) before the arena is used
    /// for anything else.
    ///
    /// Two bits in one atomic, so that "is it open" and "I am inside" are
    /// one step: an entry either comes before the close, which then sees
    /// it, or finds the gate closed.
    ///
    /// Waiting for [`Gate::busy`] to end is a wait for [`Left`], which the
    /// gate calls each time somebody has left: the firmware's sets a latched
    /// signal, and the waiter looks again after each one. Never a timer: the
    /// card task preempts the USB task it waits for (02 §3.2).
    #[derive(Debug)]
    pub struct Gate<L: Left> {
        state: core::sync::atomic::AtomicU8,
        left: core::marker::PhantomData<fn() -> L>,
    }

    /// What a [`Gate`] does each time somebody has left it, when it no
    /// longer counts the one who left. (A type, not a function pointer: the
    /// stack check follows it.)
    pub trait Left {
        fn left();
    }

    const OPEN: u8 = 1;
    const INSIDE: u8 = 2;

    /// Inside the gate; leaves when dropped.
    #[derive(Debug)]
    pub struct Inside<'a, L: Left>(&'a Gate<L>);

    impl<L: Left> Default for Gate<L> {
        fn default() -> Self {
            Self::new()
        }
    }

    impl<L: Left> Gate<L> {
        #[must_use]
        pub const fn new() -> Self {
            Self { state: core::sync::atomic::AtomicU8::new(0), left: core::marker::PhantomData }
        }

        /// The card task: an upload starts. Not while somebody is inside.
        pub fn open(&self) {
            self.state.fetch_or(OPEN, core::sync::atomic::Ordering::AcqRel);
        }

        /// The card task: no more entries.
        pub fn close(&self) {
            self.state.fetch_and(!OPEN, core::sync::atomic::Ordering::AcqRel);
        }

        #[must_use]
        pub fn is_open(&self) -> bool {
            self.state.load(core::sync::atomic::Ordering::Acquire) & OPEN != 0
        }

        /// Somebody is inside: the halves are not the card task's yet.
        #[must_use]
        pub fn busy(&self) -> bool {
            self.state.load(core::sync::atomic::Ordering::Acquire) & INSIDE != 0
        }

        /// The USB side: enter, if the gate is open and nobody is inside.
        pub fn enter(&self) -> Option<Inside<'_, L>> {
            use core::sync::atomic::Ordering::{AcqRel, Acquire};
            self.state.compare_exchange(OPEN, OPEN | INSIDE, AcqRel, Acquire).ok().map(|_| Inside(self))
        }
    }

    impl<L: Left> Drop for Inside<'_, L> {
        fn drop(&mut self) {
            self.0.state.fetch_and(!INSIDE, core::sync::atomic::Ordering::AcqRel);
            L::left();
        }
    }

    /// What to do with one chunk.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Put {
        /// The last chunk taken, sent again: accept it and drop it.
        Again,
        /// Not now (refuse; the host sends it again) or never (out of
        /// order, too long).
        Refuse,
        /// Copy it to byte `at` of the staging area.
        Append { at: usize },
        /// Hand the filling half (`len` bytes) to the card, then copy the
        /// chunk to byte `at` (the start of the other half).
        HandOver { half: u8, len: usize, at: usize },
    }

    /// The staging state: the next sequence number, the half being filled
    /// and its bytes.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Stage {
        pub next: u16,
        pub half: u8,
        pub fill: usize,
    }

    impl Stage {
        /// Decide on chunk `seq` of `len` bytes; `busy`: a handed-over half
        /// is still being written. Updates the state for what it returns.
        pub fn put(&mut self, seq: u16, len: usize, busy: bool) -> Put {
            if seq == self.next.wrapping_sub(1) && (self.fill > 0 || self.next != 0) {
                return Put::Again;
            }
            if seq != self.next || len > STAGE_HALF {
                return Put::Refuse;
            }
            let r = if self.fill + len <= STAGE_HALF {
                Put::Append { at: usize::from(self.half) * STAGE_HALF + self.fill }
            } else if busy {
                return Put::Refuse;
            } else {
                let r = Put::HandOver {
                    half: self.half,
                    len: self.fill,
                    at: usize::from(self.half ^ 1) * STAGE_HALF,
                };
                self.half ^= 1;
                self.fill = 0;
                r
            };
            self.fill += len;
            self.next = self.next.wrapping_add(1);
            r
        }
    }
}

/// WebUSB `bVendorCode`: the browser asks for the landing page with
/// `GET_URL` (`bRequest` = this, `wIndex` = 2). Outside the request numbers
/// above.
pub const WEBUSB_VENDOR_CODE: u8 = 0x57;
/// Microsoft OS 2.0 descriptor set (`bRequest` = this, `wIndex` = 7): makes
/// Windows bind WinUSB to the developer interface without a driver.
pub const MSOS_VENDOR_CODE: u8 = 0x4D;
/// The WebUSB landing page (09 §5): the site's Install page.
pub const LANDING_URL: &str = "https://timschmidt.github.io/orpheus/install.html";
/// `DeviceInterfaceGUIDs` registry value the MS OS 2.0 descriptor sets.
pub const DEVICE_INTERFACE_GUID: &str = "{6E9F3E35-2C1B-4F5A-9F0B-4F5250484555}";

/// `REBOOT` targets (`wValue`).
pub const REBOOT_NORMAL: u16 = 0;
pub const REBOOT_ADFU: u16 = 1;
pub const REBOOT_STOCK: u16 = 2;
pub const REBOOT_OTHER_SLOT: u16 = 3;

/// Largest data stage the host asks for until U-USB-2 settles multi-packet
/// control transfers.
pub const SAFE_CHUNK: u16 = 64;

/// `INFO` response (little-endian, 32 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub version: u16,
    pub layout: u8,
    pub personality: u8,
    pub uptime_ms: u32,
    pub battery_mv: u16,
    pub flags: u16,
    pub build_id: [u8; 16],
    pub reserved: u32,
}

impl Info {
    pub const SIZE: usize = 32;

    #[must_use]
    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..2].copy_from_slice(&self.version.to_le_bytes());
        b[2] = self.layout;
        b[3] = self.personality;
        b[4..8].copy_from_slice(&self.uptime_ms.to_le_bytes());
        b[8..10].copy_from_slice(&self.battery_mv.to_le_bytes());
        b[10..12].copy_from_slice(&self.flags.to_le_bytes());
        b[12..28].copy_from_slice(&self.build_id);
        b[28..32].copy_from_slice(&self.reserved.to_le_bytes());
        b
    }

    #[must_use]
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let b: &[u8; Self::SIZE] = b.get(..Self::SIZE)?.try_into().ok()?;
        let mut build_id = [0u8; 16];
        build_id.copy_from_slice(&b[12..28]);
        Some(Self {
            version: u16::from_le_bytes([b[0], b[1]]),
            layout: b[2],
            personality: b[3],
            uptime_ms: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            battery_mv: u16::from_le_bytes([b[8], b[9]]),
            flags: u16::from_le_bytes([b[10], b[11]]),
            build_id,
            reserved: u32::from_le_bytes([b[28], b[29], b[30], b[31]]),
        })
    }
}

/// Code bank counters in `STATS` group 0 (PG-4, 02 §3.7), after the USB
/// words; a request must ask for more than 128 bytes to get them.
pub mod banks {
    /// Calls through a link address and returns through a gate (one
    /// exception each).
    pub const W_CALLS: usize = 31;
    /// Changes of the bank in the window: none in steady playback.
    pub const W_CHANGES: usize = 32;
    /// Words in group 0.
    pub const WORDS: usize = 33;

    /// `(calls, changes)`; `None` for firmware without them.
    #[must_use]
    pub fn from_words(w: &[u32]) -> Option<(u32, u32)> {
        (w.len() >= WORDS).then(|| (w[W_CALLS], w[W_CHANGES]))
    }
}

/// USB controller counters in `STATS` group 0 (USB-W1, 06-connectivity
/// §2.6). Words 0–2 have always been bus resets, SETUP packets read and
/// USB DMA errors; words 24–30 follow the soak words.
pub mod usb {
    /// Bus resets seen.
    pub const W_RESETS: usize = 0;
    /// SETUP packets read.
    pub const W_SETUPS: usize = 1;
    /// USB DMA errors and timeouts (EP0 and bulk).
    pub const W_DMA_ERRORS: usize = 2;
    /// EP0 stalls sent (rejected requests).
    pub const W_STALLS: usize = 24;
    /// Control transfers given up: a data or status stage overtaken by the
    /// next SETUP (the host cancelled), timed out, or cut by a bus reset.
    pub const W_ABORTS: usize = 25;
    /// Recoveries: controller re-initialisations after a liveness failure
    /// or a VBUS cycle.
    pub const W_REINITS: usize = 26;
    /// The last error: code (low byte, [`error_name`]) | uptime in seconds
    /// << 8.
    pub const W_LAST_ERROR: usize = 27;
    /// Controller initialisations (every personality switch, every
    /// recovery).
    pub const W_INITS: usize = 28;
    /// `CX_COMABT` (control transfer aborted by a new SETUP, FOTG210) found
    /// set when a SETUP was read.
    pub const W_COMABT: usize = 29;
    /// Liveness state: bit 0 VBUS, bit 1 a SETUP waits unread, bit 2 wedged
    /// (the watchdog is no longer fed), bits 8–15 consecutive recoveries
    /// without a SETUP answered in between.
    pub const W_STATE: usize = 30;
    /// Words in group 0 with these counters.
    pub const WORDS: usize = 31;

    pub const ERR_NONE: u8 = 0;
    /// Reading a SETUP packet failed (DMA error or timeout).
    pub const ERR_SETUP_DMA: u8 = 1;
    /// A SETUP read was cut short (the read future was dropped on a bus
    /// event, or a bus reset came first).
    pub const ERR_SETUP_LOST: u8 = 2;
    /// An EP0 data stage timed out (the host stopped asking).
    pub const ERR_DATA_TIMEOUT: u8 = 3;
    /// An EP0 data DMA reported an error.
    pub const ERR_DATA_DMA: u8 = 4;
    /// A data or status stage was overtaken by the next SETUP.
    pub const ERR_OVERTAKEN: u8 = 5;
    /// A bus reset (or suspend) cut an EP0 transfer.
    pub const ERR_RESET: u8 = 6;
    /// A bulk DMA failed or timed out.
    pub const ERR_BULK: u8 = 7;
    /// Recovery: a bus reset went unanswered.
    pub const ERR_RECOVER_RESET: u8 = 8;
    /// Recovery: a SETUP stayed unread.
    pub const ERR_RECOVER_SETUP: u8 = 9;
    /// Recovery: the controller was re-initialised after VBUS came back.
    pub const ERR_VBUS_REINIT: u8 = 10;
    /// Wedged: a recovery was asked for and the USB task never did it.
    pub const ERR_WEDGED_TASK: u8 = 11;
    /// Wedged: SETUPs stay unread after two recoveries.
    pub const ERR_WEDGED_SETUP: u8 = 12;

    /// Name of an error code.
    #[must_use]
    pub fn error_name(code: u8) -> &'static str {
        match code {
            ERR_NONE => "none",
            ERR_SETUP_DMA => "setup-dma",
            ERR_SETUP_LOST => "setup-lost",
            ERR_DATA_TIMEOUT => "data-timeout",
            ERR_DATA_DMA => "data-dma",
            ERR_OVERTAKEN => "overtaken",
            ERR_RESET => "reset",
            ERR_BULK => "bulk",
            ERR_RECOVER_RESET => "recover-reset",
            ERR_RECOVER_SETUP => "recover-setup",
            ERR_VBUS_REINIT => "vbus-reinit",
            ERR_WEDGED_TASK => "wedged-task",
            ERR_WEDGED_SETUP => "wedged-setup",
            _ => "?",
        }
    }

    /// The USB words of a group-0 reply.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Counters {
        pub resets: u32,
        pub setups: u32,
        pub dma_errors: u32,
        pub stalls: u32,
        pub aborts: u32,
        pub reinits: u32,
        /// Code of the last error.
        pub last_error: u8,
        /// Uptime (s) at the last error.
        pub last_error_s: u32,
        pub inits: u32,
        pub comabt: u32,
        pub vbus: bool,
        pub setup_waiting: bool,
        pub wedged: bool,
        pub failed_recoveries: u8,
    }

    impl Counters {
        /// `None` for firmware older than USB-W1 (no words 24–30).
        #[must_use]
        pub fn from_words(w: &[u32]) -> Option<Self> {
            if w.len() < WORDS {
                return None;
            }
            let st = w[W_STATE];
            Some(Self {
                resets: w[W_RESETS],
                setups: w[W_SETUPS],
                dma_errors: w[W_DMA_ERRORS],
                stalls: w[W_STALLS],
                aborts: w[W_ABORTS],
                reinits: w[W_REINITS],
                last_error: (w[W_LAST_ERROR] & 0xFF) as u8,
                last_error_s: w[W_LAST_ERROR] >> 8,
                inits: w[W_INITS],
                comabt: w[W_COMABT],
                vbus: st & 1 != 0,
                setup_waiting: st & 2 != 0,
                wedged: st & 4 != 0,
                failed_recoveries: (st >> 8) as u8,
            })
        }

        /// The state word as the firmware packs it.
        #[must_use]
        pub fn state_word(vbus: bool, setup_waiting: bool, wedged: bool, failed: u8) -> u32 {
            u32::from(vbus) | u32::from(setup_waiting) << 1 | u32::from(wedged) << 2 | u32::from(failed) << 8
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn upload_stage_double_buffers_and_takes_retries_once() {
        use super::upload::{Put, STAGE_HALF, Stage};
        let mut st = Stage::default();
        let k = 1024;
        // 16 chunks fill half 0; the 17th hands it over.
        for i in 0..16u16 {
            assert_eq!(st.put(i, k, false), Put::Append { at: usize::from(i) * k });
        }
        // A retry of chunk 15 (status stage lost): taken once.
        assert_eq!(st.put(15, k, false), Put::Again);
        assert_eq!(st.put(16, k, false), Put::HandOver { half: 0, len: STAGE_HALF, at: STAGE_HALF });
        for i in 17..32u16 {
            assert_eq!(st.put(i, k, true), Put::Append { at: STAGE_HALF + usize::from(i - 16) * k });
        }
        // Half 1 full and half 0 still being written: refused, then taken.
        assert_eq!(st.put(32, k, true), Put::Refuse);
        assert_eq!(st.put(32, k, false), Put::HandOver { half: 1, len: STAGE_HALF, at: 0 });
        // Out of order, too long: refused, state unchanged.
        assert_eq!(st.put(40, k, false), Put::Refuse);
        assert_eq!(st.put(33, STAGE_HALF + 1, false), Put::Refuse);
        assert_eq!(st, Stage { next: 33, half: 0, fill: k });
        // Short chunks pack; sequence numbers wrap.
        let mut st = Stage { next: u16::MAX, half: 0, fill: 0 };
        assert_eq!(st.put(u16::MAX, 100, false), Put::Append { at: 0 });
        assert_eq!(st.put(0, 13, false), Put::Append { at: 100 });
        assert_eq!(st.put(0, 13, false), Put::Again);
        // A fresh stage has nothing to take again.
        assert_eq!(Stage::default().put(u16::MAX, 1, false), Put::Refuse);
    }

    use super::*;

    /// The demo-tree upload guard (owner's permission of 2026-11-27, the
    /// test card only): `fcreate-demo` must still refuse every path outside
    /// the demo tree's top-level folders and root files — the firmware's own
    /// folder, other folders, the root, traversal and hidden or odd names —
    /// so no developer-channel upload can write anywhere else on a card.
    #[test]
    fn regress_demo_upload_outside_the_demo_tree_is_refused() {
        for ok in [
            ("/Music/Bach/Goldberg Variations/01 Aria.mp3", "/Music"),
            ("/music/x.flac", "/Music"),
            ("/MIDI/Bach - Prelude in C major, BWV 846.mid", "/MIDI"),
            ("/Pictures/Full size/Earthrise (1200).qoi", "/Pictures"),
            ("/Books/Bulfinch - The Age of Fable.epub", "/Books"),
            ("/Music/Satie/Gymnopédie No. 1.wav", "/Music"),
            ("/CREDITS.txt", "/CREDITS.txt"),
            ("/About this card.txt", "/About this card.txt"),
        ] {
            assert_eq!(demo_write_root(ok.0), Some(ok.1), "{}", ok.0);
        }
        for bad in [
            "",
            "/",
            "/Music",
            "/Music/",
            "Music/x.mp3",
            "/.orpheus/x.bin",
            "/.orpheus/library.ydb",
            "/Recordings/a.wav",
            "/Musicals/a.mp3",
            "/update.yfw",
            "/otpauth.txt",
            "/CREDITS.txt/x",
            "/Music/../update.yfw",
            "/Music/./x.mp3",
            "/Music//x.mp3",
            "/Music/.orpheus/x",
            "/Music/a\\..\\b",
            "/Music/a:b",
            "/Music/a\nb",
            "/Books/../.orpheus/books/x",
        ] {
            assert_eq!(demo_write_root(bad), None, "{bad:?} must be refused");
        }
    }

    /// Regression: `ls` of a big folder lost its `(N entries)` footer
    /// (2026-11-27, `dev soak music` on the player: the names filled the
    /// whole 1 KiB reply, so the soak's discovery waited for `entries)` and
    /// reported "no answer after 18 s" for every music folder).
    #[test]
    fn regress_ls_of_a_big_folder_lost_its_footer() {
        let mut used = 0;
        let mut listed = 0;
        for i in 0..200 {
            // "Track 007 - a long title [abcdefghijk].mp3\n", longer every 10th.
            let len = 44 + i % 10;
            if ls_fits(used, len) {
                used += len;
                listed += 1;
            }
        }
        assert!(listed > 0 && listed < 200);
        let footer = "(4294967295 entries)".len();
        assert!(used + footer <= REPLY_LEN, "{used} + {footer}");
        // An entry that exactly fills the listing's room still fits.
        assert!(ls_fits(0, REPLY_LEN - LS_FOOTER));
        assert!(!ls_fits(1, REPLY_LEN - LS_FOOTER));
    }

    /// Regression: `ls` sent while a track was paused got no answer
    /// (2026-11-27, found by `dev soak music` on the player: a reboot
    /// reopens the last track paused, the card task read commands only
    /// between tracks, so the prologue's `ls` of each music folder timed
    /// out after 18 s and the state check after the reboot saw no files).
    #[test]
    fn regress_ls_waited_while_a_track_was_paused() {
        assert!(served_while_paused(b"ls /.orpheus"));
        assert!(served_while_paused(b"ls /"));
        // Nothing that needs the decoder's scratch or changes the track.
        for other in [&b"playdir /x"[..], b"play /a.mp3", b"put /.orpheus/x", b"synth bench 2", b"lsx", b"ls"]
        {
            assert!(!served_while_paused(other), "{:?}", core::str::from_utf8(other));
        }
        // And `ls` never stops the paused track.
        assert!(!stops_track_first(b"ls /.orpheus"));
    }

    /// Regression (BOOK-1/2b, 2026-11-27): an upload never closed (its
    /// `fcreate` served late, after the host had given up) held the card
    /// task: every later test command (`stop`, another `fcreate`, `ls`)
    /// was taken by the upload loop without an answer until `fclose`. Now
    /// only `fclose` closes it as asked; any other command aborts it and is
    /// served after; an idle upload times out.
    #[test]
    fn regress_abandoned_upload_took_every_command() {
        assert_eq!(upload_cmd(b"fclose"), UploadCmd::Close);
        for other in [&b"stop"[..], b"fcreate /.orpheus/test/x", b"ls /.orpheus", b"fclose ", b"fclos", b""] {
            assert_eq!(upload_cmd(other), UploadCmd::Abort, "{:?}", core::str::from_utf8(other));
        }
        const { assert!(UPLOAD_IDLE_MS >= 2_000 && UPLOAD_IDLE_MS <= 30_000) };
    }

    /// RAM-1, 2026-12-25 (found reading the code, not seen on a player): an
    /// upload ended by another command only cleared its "uploading" flag;
    /// the bulk transfer in progress kept its DMA on the staging half (up
    /// to its 2 s limit) while the arena already belonged to the next user,
    /// a decoder. The upload now closes the gate and waits until the USB
    /// side is out.
    #[test]
    fn regress_upload_ended_under_a_transfer() {
        use super::upload::Gate;
        struct Nobody;
        impl super::upload::Left for Nobody {
            fn left() {}
        }
        let g = Gate::<Nobody>::new();
        assert!(!g.is_open() && g.enter().is_none(), "closed until an upload opens it");
        g.open();
        let dma = g.enter().expect("open");
        // One writer at a time.
        assert!(g.enter().is_none());
        // The upload ends in the middle of the transfer: nobody enters any
        // more, and the arena is not free before the transfer has stopped.
        g.close();
        assert!(!g.is_open() && g.busy());
        drop(dma);
        assert!(!g.busy() && g.enter().is_none());
        // The next upload.
        g.open();
        drop(g.enter().expect("open again"));
        assert!(g.is_open() && !g.busy());
    }

    /// RAM-1, 2026-12-25 (seen on the player, 4 of 4): a bulk `fput` whose
    /// host was killed, then any card command: the card task looked every
    /// 500 us whether the USB task had left the gate, and each look evicted
    /// the code line the USB task needed for its next instruction. It never
    /// left, and the watchdog reset the player. The wait is for the gate's
    /// own call now; this walks every order in which it can come, and none
    /// is lost.
    ///
    /// The card task preempts the USB task between any two of its steps, so
    /// it runs here at every point: before the leave, between the leave and
    /// the call, right after the signal, and later.
    #[test]
    fn regress_upload_end_polled_for_the_usb_task() {
        use super::upload::{Gate, Left};
        use core::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};
        /// The latched signal, and the waiter: 0 not begun, 1 asleep, 2 done.
        static LEFT: AtomicBool = AtomicBool::new(false);
        static WAITER: AtomicU8 = AtomicU8::new(0);
        static EARLY: AtomicBool = AtomicBool::new(false);
        struct Signal;
        impl Left for Signal {
            fn left() {
                if EARLY.load(SeqCst) {
                    run();
                }
                LEFT.store(true, SeqCst);
                // The wake-up preempts the USB task at once, still in its
                // leave.
                wake();
            }
        }
        static GATE: Gate<Signal> = Gate::new();
        /// `end_staging`: close, then `while busy { left.wait() }`, up to
        /// where it sleeps.
        fn run() {
            GATE.close();
            while GATE.busy() {
                if !LEFT.swap(false, SeqCst) {
                    WAITER.store(1, SeqCst);
                    return;
                }
            }
            WAITER.store(2, SeqCst);
        }
        /// What the executor does: a sleeper runs on when the signal is set.
        fn wake() {
            if WAITER.load(SeqCst) == 1 && LEFT.swap(false, SeqCst) {
                run();
            }
        }
        // stale: signals of earlier leaves are still latched. leaves: the
        // USB task comes and goes that often (chunks) before the last time.
        for (stale, leaves, at) in
            [false, true].into_iter().flat_map(|s| (0..3).flat_map(move |l| (0..3).map(move |a| (s, l, a))))
        {
            LEFT.store(stale, SeqCst);
            WAITER.store(0, SeqCst);
            EARLY.store(false, SeqCst);
            GATE.open();
            for _ in 0..leaves {
                drop(GATE.enter().expect("open"));
            }
            let inside = GATE.enter().expect("open");
            if at == 0 {
                run();
                assert_eq!(WAITER.load(SeqCst), 1, "it waits while somebody is inside");
            }
            EARLY.store(at == 1, SeqCst);
            drop(inside);
            wake();
            if at == 2 {
                run();
            }
            assert_eq!(WAITER.load(SeqCst), 2, "stale {stale}, leaves {leaves}, order {at}");
            assert!(!GATE.busy() && GATE.enter().is_none());
        }
    }

    /// A bulk upload's pieces cover the file exactly, half 0 first, the
    /// halves in turn, none longer than a half.
    #[test]
    fn bulk_upload_pieces() {
        use upload::{STAGE_HALF, pieces};
        assert_eq!(pieces(0).count(), 0);
        assert_eq!(pieces(1).collect::<std::vec::Vec<_>>(), [(0, 1)]);
        let h = STAGE_HALF;
        assert_eq!(pieces(2 * h as u64 + 5).collect::<std::vec::Vec<_>>(), [(0, h), (1, h), (0, 5)]);
        let total = 4 * 1024 * 1024 + 123;
        assert_eq!(pieces(total).map(|(_, n)| n as u64).sum::<u64>(), total);
        assert!(pieces(total).all(|(_, n)| n > 0 && n <= h));
    }

    /// Regression: `dev playdir` while a track played was ignored (AU-5,
    /// 2026-11-24, found on the player: the card task reads commands only
    /// between tracks, so the new folder never started).
    #[test]
    fn regress_playdir_during_playback_stops_the_track() {
        assert!(stops_track_first(b"playdir /.orpheus/test/gapless-mp3"));
        for other in [&b"status"[..], b"playdir", b"play /a.mp3", b"stop", b"fm on"] {
            assert!(!stops_track_first(other), "{other:?}");
        }
    }

    #[test]
    fn info_roundtrip() {
        let i = Info { version: VERSION, layout: 1, uptime_ms: 1234, battery_mv: 3900, ..Default::default() };
        assert_eq!(Info::from_bytes(&i.to_bytes()), Some(i));
    }

    #[test]
    fn usb_words() {
        assert_eq!(usb::Counters::from_words(&[0; 24]), None);
        let mut w = [0u32; usb::WORDS];
        w[usb::W_SETUPS] = 7;
        w[usb::W_REINITS] = 2;
        w[usb::W_LAST_ERROR] = u32::from(usb::ERR_OVERTAKEN) | 125 << 8;
        w[usb::W_STATE] = usb::Counters::state_word(true, false, true, 3);
        let c = usb::Counters::from_words(&w).unwrap();
        assert_eq!((c.setups, c.reinits, c.last_error, c.last_error_s), (7, 2, usb::ERR_OVERTAKEN, 125));
        assert!(c.vbus && !c.setup_waiting && c.wedged);
        assert_eq!(c.failed_recoveries, 3);
        assert_eq!(usb::error_name(c.last_error), "overtaken");
        assert_eq!(usb::error_name(200), "?");
    }
}
