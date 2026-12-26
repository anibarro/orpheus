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
//! `card bench paced [secs] [grow]` (feature `card-trace`): the writes of a
//! WAV recording, and which card operations took 50 ms and more.
//!
//! Reply: `bench w=<KB/s> r=<KB/s> mib=<n> bad=<words> clk=<level> sd=<kHz>`
//! or `bench failed <step> state=<SD_STATE> cmd=<index>`.

use atj2157_hal::time;
use orpheus_fs::{OpenMode, Volume};
use yoton_bsp::card::Card;

use crate::audio::reply;

const PIECE: usize = 32 * 1024;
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
    let n = yoton_bsp::card::SLOW_N.swap(0, Relaxed) as usize;
    let slots = &yoton_bsp::card::SLOW;
    for k in n.saturating_sub(slots.len())..n {
        let Some([a, b, c]) = slots.get(k % slots.len()) else { continue };
        let (a, b) = (a.load(Relaxed), b.load(Relaxed));
        let mut l = atj2157_hal::log::LineBuf::new();
        l.push_str(if a >> 31 != 0 { "card: w " } else { "card: r " }).push_u32(a & 0x7FFF_FFFF);
        l.push_str("+").push_u32(b >> 16).push_str(" ").push_u32(b & 0xFFFF);
        l.push_str(" @").push_u32(c.load(Relaxed));
        l.emit();
    }
}

/// `card bench paced [secs] [grow]` (`card-trace`): the test file written at
/// the pace of a WAV recording (44.1 kHz stereo: 8 KiB every 46.4 ms), its
/// clusters reserved first (`grow`: found as it grows, as `rec.rs` does).
/// Reply: `paced writes=N slow=N longest=US reserve=US late=MS`, the most the
/// writer was behind; the slow operations are in the log.
#[cfg(feature = "card-trace")]
#[inline(never)]
async fn paced(vol: &mut Volume<'static, Card>, arena: &mut [u8], args: &str) {
    const CHUNK: usize = 8 * 1024;
    let mut it = args.split_whitespace();
    let secs: u64 = it.next().and_then(|a| a.parse().ok()).unwrap_or(60).clamp(1, 180);
    let grow = it.next() == Some("grow");
    let Some(buf) = arena.get_mut(..CHUNK) else { return };
    fill(buf, 0);
    let n = secs * 176_400 / CHUNK as u64;
    let (mut longest, mut late, mut slow, mut reserve, mut ok) = (0u64, 0u64, 0u32, 0u64, false);
    yoton_bsp::card::SLOW_N.store(0, core::sync::atomic::Ordering::Relaxed);
    if let Ok(mut f) = vol.open(PATH, OpenMode::Truncate).await {
        ok = true;
        if !grow {
            let t0 = time::now_us();
            ok = vol.reserve(&mut f, n * CHUNK as u64).await.is_ok() && vol.flush().await.is_ok();
            reserve = time::now_us() - t0;
        }
        let start = time::now_us();
        for k in 0..n {
            let due = start + k * CHUNK as u64 * 1_000_000 / 176_400;
            let now = time::now_us();
            if now < due {
                // WAITS: rest
                embassy_time::Timer::after_micros(due - now).await;
            } else {
                late = late.max(now - due);
                // WAITS: rest
                embassy_time::Timer::after_millis(1).await;
            }
            let t0 = time::now_us();
            ok &= vol.write(&mut f, buf).await.is_ok();
            let took = time::now_us() - t0;
            longest = longest.max(took);
            slow += u32::from(took >= 50_000);
        }
        let _ = vol.close(f).await;
    }
    let _ = vol.remove(PATH).await;
    let _ = vol.flush().await;
    slow_log();
    reply(|w| {
        w.s(if ok { b"paced writes=" } else { b"paced FAILED writes=" }).u(n);
        w.s(b" slow=").u(u64::from(slow)).s(b" longest=").u(longest);
        w.s(b" reserve=").u(reserve).s(b" late=").u(late / 1000);
    });
}

/// KB/s of `bytes` in `us`.
fn kbps(bytes: u64, us: u64) -> u64 {
    bytes * 1000 / us.max(1)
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
    let pieces = mib * (1024 * 1024 / PIECE as u32);
    let bytes = u64::from(pieces) * PIECE as u64;
    let mut failed: Option<&[u8]> = None;
    // Microseconds of the writes, then of the reads; words that differ.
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
    let (tw, tr) = (us[0], us[1]);
    let st = vol.device().stats();
    let _ = vol.remove(PATH).await;
    let _ = vol.flush().await;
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
            .u(kbps(bytes, tw))
            .s(b" r=")
            .u(kbps(bytes, tr))
            .s(b" mib=")
            .u(u64::from(mib))
            .s(b" bad=")
            .u(u64::from(bad))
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
