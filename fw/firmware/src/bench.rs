//! `card bench [MiB] [hs [XX]]` (PERF-SD): the card's throughput through
//! the file system, measured in the card task. A test file of `MiB` MiB
//! (default 8, at most 256), `/.orpheus/test/bench.bin` (the folder the
//! suite's fixtures use), is written and read
//! back in 32 KiB pieces (the file system turns whole sectors of a cluster
//! run into one multi-block transfer straight into the piece), the data
//! checked, the file removed. The rates count the pieces' own time: the
//! card task rests 2 ms after each piece (thread mode must run: a 16 MiB
//! run without rests starved the UI into the watchdog, 2026-11-27). With
//! `hs` the card runs at its high-speed clock for the run
//! (`Card::high_speed`), with `hs XX` and the delay chains `XX` (hex,
//! `SD_CTL` bits 23:16; U-SD-1), and is re-initialised to the default
//! clock after.
//!
//! `card bench late [n]` (feature `card-late`): writes that leave the card
//! busy.
//!
//! `card bench paced [secs] [piece KiB] [open KiB] [KB/s] [off]` (feature
//! `card-trace`): the writes of a recording, and how long they took.
//!
//! Reply: `bench w=<KB/s> r=<KB/s> mib=<n> bad=<words> clk=<level> sd=<kHz>`
//! or `bench failed <step> state=<SD_STATE> cmd=<index>`.

use atj2157_hal::time;
use orpheus_fs::{OpenMode, Volume};
use yoton_bsp::card::Card;

use crate::audio::reply;

pub const PIECE: usize = 32 * 1024;
pub const PIECES_A_MIB: u32 = 1024 * 1024 / PIECE as u32;
const PATH: &str = "/.orpheus/test/bench.bin";

/// Word `i` of piece `k`: never the same twice in a file of ≤ 256 MiB.
fn word(k: u32, i: u32) -> u32 {
    (k << 13 | i) ^ 0xA5C3_0F96
}

fn fill(buf: &mut [u8], k: u32) {
    for (i, w) in buf.chunks_exact_mut(4).enumerate() {
        w.copy_from_slice(&word(k, i as u32).to_le_bytes());
    }
}

/// Words of `buf` that differ from piece `k`.
fn check(buf: &[u8], k: u32) -> u32 {
    buf.chunks_exact(4).enumerate().filter(|(i, w)| **w != word(k, *i as u32).to_le_bytes()).count() as u32
}

/// `card: w LBA+BLOCKS MS @END` for the operations `yoton_bsp::card::SLOW`
/// holds.
#[cfg(feature = "card-trace")]
#[inline(never)]
pub(crate) fn slow_log() {
    use core::sync::atomic::Ordering::Relaxed;
    let n = yoton_bsp::card::SLOW.n.swap(0, Relaxed) as usize;
    let slots = &yoton_bsp::card::SLOW.at;
    for k in n.saturating_sub(slots.len())..n {
        let Some([a, b, c, d]) = slots.get(k % slots.len()) else { continue };
        let a = a.load(Relaxed);
        let mut l = atj2157_hal::log::LineBuf::new();
        l.push_str(if a >> 31 != 0 { "card: w " } else { "card: r " }).push_u32(a & 0x7FFF_FFFF);
        l.push_str("+").push_u32(b.load(Relaxed)).push_str(" ").push_u32(c.load(Relaxed) / 1000);
        l.push_str(" @").push_u32(d.load(Relaxed) / 1000);
        l.emit();
    }
}

/// `card bench paced [secs] [piece KiB] [open KiB] [KB/s] [off]`
/// (`card-trace`): the test file's reserved clusters written at the pace of a
/// recording. A piece of 4-32 KiB each time so much sound would be there,
/// from an address that is a multiple of the larger of piece and `open` (with
/// `off` 7 blocks beside one). `open` 0: every piece a write of its own, as
/// the file system does it; else one multi-block write for so many KiB, the
/// pieces of one `open` of 64 KiB together, those of a larger one each in
/// its time. Reply: pieces, how many took over 100, 250 and 1,000 ms, the
/// longest and the mean of the others (us), the most it was behind (ms), the
/// longest and mean end of an open write (us), the reservation (us).
#[cfg(feature = "card-trace")]
#[inline(never)]
async fn paced(vol: &mut Volume<'static, Card>, arena: &mut [u8], args: &str) {
    let mut it = args.split_whitespace();
    let mut num = |d: u32| it.next().and_then(|a| a.parse::<u32>().ok()).unwrap_or(d);
    let secs = u64::from(num(60).clamp(1, 180));
    let piece = num(8).clamp(4, 32) as usize * 1024;
    let open = num(0).min(4096) as usize * 1024;
    let rate = u64::from(num(176).clamp(8, 1_000)) * 1_000;
    let off = args.trim_end().ends_with("off");
    let Some(buf) = arena.get_mut(..piece) else { return };
    fill(buf, 0);
    // What is sent at once, and an address's multiple.
    let open = open / piece * piece;
    let unit = if open == 64 * 1024 { open } else { piece };
    let align = (piece.max(open.min(64 * 1024)) / 512) as u32;
    let whole = piece.max(open) as u64;
    let bytes = (secs * rate).div_ceil(whole) * whole;
    let n = bytes / unit as u64;
    let (mut over, mut longest, mut late, mut rest, mut few) = ([0u32; 3], 0u64, 0u64, 0u64, 0u64);
    let (mut end_max, mut end_sum, mut ends, mut at, mut ok) = (0u64, 0u64, 0u64, 0u32, false);
    yoton_bsp::card::SLOW.n.store(0, core::sync::atomic::Ordering::Relaxed);
    let t0 = time::now_us();
    let file = vol.open(PATH, OpenMode::Truncate).await;
    let mut reserve = 0;
    if let Ok(mut f) = file {
        let room = bytes + 2 * 64 * 1024;
        let run = if vol.reserve(&mut f, room).await.is_ok() && vol.flush().await.is_ok() {
            vol.first_run(&f).await.ok().flatten()
        } else {
            None
        };
        reserve = time::now_us() - t0;
        // Only inside the file's own clusters, in one piece.
        if let Some((lba, sectors)) = run
            && u64::from(sectors) * 512 >= room
        {
            ok = true;
            at = lba.next_multiple_of(align) + if off { 7 } else { 0 };
            let start = time::now_us();
            for k in 0..n {
                let due = start + (k + 1) * unit as u64 * 1_000_000 / rate;
                let now = time::now_us();
                late = late.max(now.saturating_sub(due));
                // WAITS: rest
                embassy_time::Timer::after_micros(due.saturating_sub(now).max(1_000)).await;
                let to = at + (k * unit as u64 / 512) as u32;
                let sd = vol.device().driver();
                let t0 = time::now_us();
                if open == 0 {
                    ok &= sd.write(to, buf).await.is_ok();
                } else {
                    for i in 0..(unit / piece) as u64 {
                        let sent = (k * unit as u64 + i * piece as u64) % open as u64;
                        ok &= if sent == 0 {
                            sd.open_write(to, (open / 512) as u32, buf).await.is_ok()
                        } else {
                            sd.next_piece(buf).await.is_ok()
                        };
                        if ok && sent + piece as u64 == open as u64 {
                            let t1 = time::now_us();
                            ok &= sd.end_write().await.is_ok();
                            let e = time::now_us() - t1;
                            end_max = end_max.max(e);
                            end_sum += e;
                            ends += 1;
                        }
                    }
                }
                let took = time::now_us() - t0;
                longest = longest.max(took);
                for (o, ms) in over.iter_mut().zip([100, 250, 1_000]) {
                    *o += u32::from(took > ms * 1_000);
                }
                if took <= 100_000 {
                    rest += took;
                    few += 1;
                }
                if !ok {
                    break;
                }
            }
        }
        let st = vol.device().stats();
        if !ok {
            let _ = vol.device().reinit().await;
            let mut l = atj2157_hal::log::LineBuf::new();
            l.push_str("paced: failed state=").push_u32(st.last_err_state);
            l.push_str(" cmd=").push_u32(st.last_err_cmd);
            l.emit();
        }
        let _ = vol.close(f).await;
    }
    let _ = vol.remove(PATH).await;
    let _ = vol.flush().await;
    slow_log();
    let lay = vol.layout();
    reply(|w| {
        w.s(if ok { b"paced n=" } else { b"paced FAILED n=" }).u(n).s(b" lba=").u(u64::from(at));
        for (name, v) in [b" o100=" as &[u8], b" o250=", b" o1000="].into_iter().zip(over) {
            w.s(name).u(u64::from(v));
        }
        w.s(b" longest=").u(longest).s(b" mean=").u(rest / few.max(1)).s(b" late=").u(late / 1000);
        w.s(b" end=").u(end_max).s(b"/").u(end_sum / ends.max(1)).s(b" reserve=").u(reserve);
        w.s(b" vol");
        for v in lay {
            w.s(b" ").u(u64::from(v));
        }
    });
}

/// KB/s of `bytes` in `us`.
fn kbps(bytes: u64, us: u64) -> u64 {
    bytes * 1000 / us.max(1)
}

/// What [`pass`] measured.
pub struct Pass {
    /// The step that failed.
    pub failed: Option<&'static [u8]>,
    /// Microseconds of the writes, then of the reads.
    us: [u64; 2],
    /// Words that came back different.
    pub bad: u32,
}

impl Pass {
    /// KB/s of the writes (0) or the reads (1).
    pub fn rate(&self, pieces: u32, phase: usize) -> u32 {
        let us = self.us.get(phase).copied().unwrap_or(0);
        u32::try_from(kbps(u64::from(pieces) * PIECE as u64, us)).unwrap_or(u32::MAX)
    }
}

/// `pieces` pieces written to the test file and read back; the file is
/// removed after (also Diagnostics › Card speed, `crate::care`).
pub async fn pass(vol: &mut Volume<'static, Card>, buf: &mut [u8], pieces: u32) -> Pass {
    let mut failed: Option<&[u8]> = None;
    let mut us = [0u64; 2];
    let mut bad = 0u32;
    // One open file: written, rewound, read (each `Volume` call is a
    // future of its own in this state machine: the code window is full).
    match vol.open(PATH, OpenMode::Truncate).await {
        Ok(mut f) => {
            'run: for (phase, t) in us.iter_mut().enumerate() {
                f.set_position(0);
                for k in 0..pieces {
                    if phase == 0 {
                        fill(buf, k);
                    }
                    let t0 = time::now_us();
                    let ok = if phase == 0 {
                        vol.write(&mut f, buf).await.is_ok()
                    } else {
                        vol.read(&mut f, buf).await.ok() == Some(PIECE)
                    };
                    *t += time::now_us() - t0;
                    if !ok {
                        failed = Some(if phase == 0 { b"write" } else { b"read" });
                        break 'run;
                    }
                    if phase == 1 {
                        bad += check(buf, k);
                    }
                    // WAITS: rest
                    embassy_time::Timer::after_millis(2).await;
                }
            }
            let _ = vol.close(f).await;
        }
        Err(_) => failed = Some(b"create"),
    }
    let _ = vol.remove(PATH).await;
    let _ = vol.flush().await;
    Pass { failed, us, bad }
}

pub async fn card_bench(vol: &mut Volume<'static, Card>, arena: &mut [u8], args: &str) {
    #[cfg(feature = "card-late")]
    if let Some(a) = args.trim_start().strip_prefix("late") {
        return late(vol, arena, a).await;
    }
    #[cfg(feature = "card-trace")]
    if let Some(a) = args.trim_start().strip_prefix("paced") {
        return paced(vol, arena, a).await;
    }
    let mut it = args.split_whitespace();
    let mib: u32 = it.next().and_then(|a| a.parse().ok()).unwrap_or(8).clamp(1, 256);
    let hs = it.next() == Some("hs");
    let delays = it.next().and_then(|t| u8::from_str_radix(t, 16).ok());
    let Some(buf) = arena.get_mut(..PIECE) else { return };
    let khz = if hs { vol.device().high_speed(50_000).await.unwrap_or(0) } else { 24_000 };
    if let Some(d) = delays {
        Card::set_timing(d);
    }
    let pieces = mib * PIECES_A_MIB;
    let r = pass(vol, buf, pieces).await;
    let mut failed = r.failed;
    let st = vol.device().stats();
    if hs && vol.device().reinit().await.is_err() {
        failed = failed.or(Some(b"reinit"));
    }
    let lvl = atj2157_hal::clock::current() as u64;
    reply(|w| {
        if let Some(step) = failed {
            w.s(b"bench failed ")
                .s(step)
                .s(b" state=")
                .u(u64::from(st.last_err_state))
                .s(b" cmd=")
                .u(u64::from(st.last_err_cmd));
            return;
        }
        w.s(b"bench w=")
            .u(u64::from(r.rate(pieces, 0)))
            .s(b" r=")
            .u(u64::from(r.rate(pieces, 1)))
            .s(b" mib=")
            .u(u64::from(mib))
            .s(b" bad=")
            .u(u64::from(r.bad))
            .s(b" clk=")
            .u(lvl)
            .s(b" sd=")
            .u(u64::from(khz));
    });
}

/// When [`late`] first looks at the card after a write, in ms.
#[cfg(feature = "card-late")]
const LOOKS_MS: [u32; 5] = [0, 1, 10, 50, 300];

/// `card bench late [n]` (BOOK-GAP): may a write leave the card busy
/// (`yoton_bsp::card::LateWrites`; with the feature `card-late`)? `n` times (default 1,000, about two
/// minutes): one sector, or 4 KiB, written in place into
/// `/.orpheus/test/bench.bin` as a late write; nothing sent to the card for
/// 0, 1, 10, 50 or 300 ms; then a look whether it is busy, and every
/// millisecond until it is not; then the status (`sync`; every third time
/// left to the read) and the data read back and compared.
///
/// Reply: `late n=<n> bad=<words> err=<failed> stuck=<busy for a second>
/// busy=<of the looks at 0/1/10/50/300 ms, how many saw it busy>
/// longest=<ms> write=<longest, us> sync=<longest, us>`.
#[cfg(feature = "card-late")]
async fn late(vol: &mut Volume<'static, Card>, arena: &mut [u8], args: &str) {
    const BLOCKS: u32 = 64;
    let n: u32 = args.trim().parse().unwrap_or(1000).clamp(1, 10_000);
    let Some((buf, back)) = arena.get_mut(..8192).and_then(|a| a.split_at_mut_checked(4096)) else { return };
    let (mut bad, mut errs, mut stuck) = (0u32, 0u32, 0u32);
    let mut seen = [0u32; LOOKS_MS.len()];
    let (mut longest, mut write_us, mut sync_us) = (0u64, 0u64, 0u64);
    let mut ran = 0;
    if let Ok(mut f) = vol.open(PATH, OpenMode::Truncate).await {
        // The file's clusters first, so that a write below is one command.
        let mut ok = true;
        for k in 0..BLOCKS {
            fill(buf, k);
            ok &= vol.write(&mut f, buf).await.is_ok();
        }
        ok &= vol.write_entry(&mut f).await.is_ok();
        while ok && vol.write_back_one().await.unwrap_or(false) {}
        while ok && ran < n {
            let k = ran as usize % LOOKS_MS.len();
            let len = if (ran / 5).is_multiple_of(2) { 512 } else { 4096 };
            let at = u64::from(ran * 37 % BLOCKS) * 4096;
            fill(&mut buf[..len], ran);
            f.set_position(at);
            let t0 = time::now_us();
            let wrote = {
                let _late = yoton_bsp::card::LateWrites::enter();
                vol.write(&mut f, &buf[..len]).await.is_ok()
            };
            write_us = write_us.max(time::now_us() - t0);
            if LOOKS_MS[k] > 0 {
                // WAITS: hardware (the card, left alone)
                embassy_time::Timer::after_millis(u64::from(LOOKS_MS[k])).await;
            }
            if yoton_bsp::card::busy() {
                seen[k] += 1;
                while yoton_bsp::card::busy() {
                    // WAITS: hardware (the card)
                    embassy_time::Timer::after_millis(1).await;
                }
                let held = (time::now_us() - t0) / 1000;
                longest = longest.max(held);
                stuck += u32::from(held >= u64::from(yoton_bsp::card::BUSY_MS));
            }
            let mut good = wrote;
            if !ran.is_multiple_of(3) {
                let t1 = time::now_us();
                good &= orpheus_fs::BlockDevice::sync(vol.device()).await.is_ok();
                sync_us = sync_us.max(time::now_us() - t1);
            }
            f.set_position(at);
            good &= vol.read(&mut f, &mut back[..len]).await.ok() == Some(len);
            errs += u32::from(!good);
            if good {
                bad += check(&back[..len], ran);
            }
            ran += 1;
            // WAITS: rest
            embassy_time::Timer::after_millis(2).await;
        }
        let _ = vol.close(f).await;
    }
    // (A failure the reads left for a `sync`.)
    errs += u32::from(vol.flush().await.is_err());
    let _ = vol.remove(PATH).await;
    let _ = vol.flush().await;
    reply(|w| {
        w.s(b"late n=").u(u64::from(ran)).s(b" bad=").u(u64::from(bad)).s(b" err=").u(u64::from(errs));
        w.s(b" stuck=").u(u64::from(stuck)).s(b" busy=");
        for (i, s) in seen.into_iter().enumerate() {
            w.s(if i == 0 { b"" } else { b"/" }).u(u64::from(s));
        }
        w.s(b" longest=").u(longest).s(b" write=").u(write_us).s(b" sync=").u(sync_us);
    });
}

/// Blocks read per trial of [`hs_scan`], at each of [`SCAN_LBAS`].
const SCAN_BLOCKS: usize = 64;
/// Where [`hs_scan`] reads (spread over the card; read only).
const SCAN_LBAS: [u32; 4] = [0, 32_768, 1_048_576, 8_000_000];

/// A word hash of `buf` (FNV-1a over words).
fn hash(buf: &[u8]) -> u32 {
    buf.chunks_exact(4).fold(0x811C_9DC5u32, |h, w| {
        (h ^ u32::from_le_bytes([w[0], w[1], w[2], w[3]])).wrapping_mul(0x0100_0193)
    })
}

/// `card timing [kHz] [clks]` (U-SD-1, PERF-SD round 2): read-only
/// trials of the card's high-speed timing. The blocks at [`SCAN_LBAS`] are
/// read at the default clock first; then for every delay chain setting
/// (`SD_CTL` bits 23:16, RDELAY 0–15 × WDELAY 15, 8, 4, 0) the card is
/// re-initialised, switched to high speed at the fastest clock ≤ `kHz`
/// (default 50,000: 48 MHz), and the same blocks read again and compared.
/// With `clks`, `SD_EN.CLKS` is set too. The card ends re-initialised at
/// the default clock.
///
/// Reply: `hs scan sd=<kHz> clks=<0|1> w<W>:<16 marks>…` with one mark
/// per RDELAY: `.` same data, `x` different data, `e` a failed command,
/// `-` the card refused the switch, `r` the re-initialisation failed; then
/// `best=<delays> <KB/s>` for the first setting whose reads all matched
/// (the time of its reads).
pub async fn hs_scan(vol: &mut Volume<'static, Card>, arena: &mut [u8], args: &str) {
    let mut it = args.split_whitespace();
    let max_khz: u32 = it.next().and_then(|a| a.parse().ok()).unwrap_or(50_000);
    let clks = it.next() == Some("clks");
    let Some(buf) = arena.get_mut(..SCAN_BLOCKS * 512) else { return };
    let card = vol.device();
    let mut want = [0u32; SCAN_LBAS.len()];
    for (w, &lba) in want.iter_mut().zip(&SCAN_LBAS) {
        let (s, _) = buf.as_chunks_mut::<512>();
        if orpheus_fs::BlockDevice::read(card, lba, s).await.is_err() {
            reply(|w| {
                w.s(b"hs scan failed: reference read");
            });
            return;
        }
        *w = hash(buf);
    }
    const WDELAYS: [u8; 4] = [15, 8, 4, 0];
    let mut marks = [[b'?'; 16]; WDELAYS.len()];
    let (mut khz, mut best) = (0u32, None::<(u8, u64)>);
    for (row, &wd) in marks.iter_mut().zip(&WDELAYS) {
        for (rd, m) in row.iter_mut().enumerate() {
            let delays = (rd as u8) << 4 | wd;
            if card.reinit().await.is_err() {
                *m = b'r';
                continue;
            }
            khz = match card.high_speed(max_khz).await {
                Ok(k) if k > 25_000 => k,
                _ => {
                    *m = b'-';
                    continue;
                }
            };
            Card::set_timing(delays);
            Card::set_clks(clks);
            *m = b'.';
            let t0 = time::now_us();
            for (&w, &lba) in want.iter().zip(&SCAN_LBAS) {
                let (s, _) = buf.as_chunks_mut::<512>();
                if orpheus_fs::BlockDevice::read(card, lba, s).await.is_err() {
                    *m = b'e';
                    break;
                }
                if hash(buf) != w {
                    *m = b'x';
                }
            }
            if *m == b'.' && best.is_none() {
                best = Some((delays, time::now_us() - t0));
            }
            // WAITS: rest
            embassy_time::Timer::after_millis(2).await;
        }
    }
    let _ = card.reinit().await;
    reply(|w| {
        w.s(b"hs scan sd=").u(u64::from(khz)).s(b" clks=").u(u64::from(clks));
        for (row, &wd) in marks.iter().zip(&WDELAYS) {
            w.s(b" w").u(u64::from(wd)).s(b":").s(row);
        }
        if let Some((d, us)) = best {
            w.s(b" best=").u(u64::from(d)).s(b" ").u(kbps((SCAN_LBAS.len() * SCAN_BLOCKS * 512) as u64, us));
        }
    });
}
