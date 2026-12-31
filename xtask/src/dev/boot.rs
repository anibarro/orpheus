//! BOOT-1: exchanging the boot record (sector 0) of a player that already
//! starts through our stages, the tests before it (`stage1-ramtest`, which
//! writes no flash) and after it (`boot-restarts`).
//!
//! The decisions are plain functions with tests; the commands only collect
//! what they decide on. Every write goes through `nor::write_sector0`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use orpheus_host::adfu::{Adfu, Mode};
use orpheus_host::devchan::DevChannel;
use orpheus_host::device::{self, State};
use orpheus_host::native::nor;
use orpheus_host::ramtest::{Images, launch};
use orpheus_host::rombackup;
use orpheus_host::transport::block_on;
use orpheus_proto::layout::{NOR_SIZE, SECTOR, dual};
use orpheus_proto::mailbox::{self, BootInfo, Mailbox};
use orpheus_proto::{bootrec, devchan};
use sha2::{Digest, Sha256};

use super::stage::describe_boot;
use crate::args::Args;
use crate::util::{log, root};

/// A battery this full (about 60 %) carries the player through the write if
/// the cable comes off; the firmware's own limits lie far below.
const MIN_BATTERY_MV: u16 = 3900;
/// The firmware calls a start healthy after 30 s.
const MIN_UPTIME_MS: u32 = 60_000;
/// PMU `WAKE_PD`: bit 30 follows the supply on the cable (docs/hw/system.md §3).
const WAKE_PD: u32 = 0xC001_0028;
const DC5V: u32 = 1 << 30;

/// The two stages 1 there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1 {
    /// Ours, `fw/boot/stage1`.
    Orpheus,
    /// The companion repository's, which has started players from power-off.
    Ym03boot1,
}

impl Stage1 {
    /// `--stage1`; there is no default.
    pub fn from_args(args: &mut Args) -> Result<Self> {
        match args.value("stage1").as_deref() {
            Some("orpheus") => Ok(Self::Orpheus),
            Some("ym03boot1") => Ok(Self::Ym03boot1),
            _ => bail!("say which boot record: --stage1 orpheus or --stage1 ym03boot1"),
        }
    }

    /// Its 512-byte record.
    pub fn record(self) -> Result<Vec<u8>> {
        if self == Self::Orpheus {
            return crate::build::stage1();
        }
        let raw = std::fs::read(orpheus_host::adfu::payload_path("ym03boot1.raw"))
            .context("read stage 1 (`make ym03boot1.raw` in the companion repository's payloads/)")?;
        pack_companion(&raw)
    }
}

fn pack_companion(raw: &[u8]) -> Result<Vec<u8>> {
    let rec = bootrec::pack(raw).filter(|_| raw[..16].iter().all(|&b| b == 0));
    Ok(rec.with_context(|| format!("stage 1 image invalid ({} bytes)", raw.len()))?.to_vec())
}

/// What the running firmware says about itself before it is left.
#[derive(Clone, Copy, Debug)]
struct Running {
    uptime_ms: u32,
    battery_mv: u16,
    mb: Mailbox,
}

impl Running {
    fn read(d: &DevChannel) -> Result<Self> {
        let i = d.info()?;
        let b = d.peek(mailbox::BASE, mailbox::SIZE)?;
        let mb = Mailbox::from_bytes(&b).context("the mailbox did not arrive")?;
        Ok(Self { uptime_ms: i.uptime_ms, battery_mv: i.battery_mv, mb })
    }

    fn charged(&self) -> Result<()> {
        ensure!(
            self.battery_mv >= MIN_BATTERY_MV,
            "the battery is at {} mV; charge it to {MIN_BATTERY_MV} mV first",
            self.battery_mv
        );
        Ok(())
    }

    /// Started by stage 2 at the first try, and long enough ago.
    fn healthy(&self) -> Result<()> {
        ensure!(
            self.uptime_ms >= MIN_UPTIME_MS,
            "the firmware runs for {} s only; wait until it is a minute",
            self.uptime_ms / 1000
        );
        let i = BootInfo::from_word(self.mb.boot_info);
        ensure!(
            i.is_some_and(|i| i.path == mailbox::PATH_FIRMWARE && i.tries() == 1 && i.tripped() == 0)
                && self.mb.boot_count == 0,
            "this was not a clean start: {}",
            describe_boot(&self.mb)
        );
        Ok(())
    }
}

/// The restart into recovery went through the stage 2 in the flash, and the
/// start before it, by the same stage 2, was the firmware's.
fn came_through_stage2(mb: &Mailbox) -> Result<()> {
    ensure!(
        BootInfo::from_word(mb.boot_info)
            .is_some_and(|i| i.path == mailbox::PATH_ADFU_MAILBOX && i.tries() != 0),
        "stage 2 did not bring the player here from its firmware: {}",
        describe_boot(mb)
    );
    Ok(())
}

/// Sector 0 with `record` in it, for the player that `now` (the whole chip)
/// and `backup` show. `pending`: the sector an earlier run was writing when
/// it was cut; only then may sector 0 be anything but a whole record of ours
/// before this player's own bytes. Returns whether that is so, too.
fn plan_swap(now: &[u8], backup: &[u8], record: &[u8], pending: Option<&[u8]>) -> Result<(Vec<u8>, bool)> {
    let (s, len) = (SECTOR as usize, bootrec::LEN);
    ensure!(now.len() == NOR_SIZE as usize && backup.len() == NOR_SIZE as usize, "not a whole-chip image");
    ensure!(record.len() == len && bootrec::valid(record), "the new boot record is not valid");
    let mut want = backup[..s].to_vec();
    want[..len].copy_from_slice(record);
    // These bytes are scrambled differently in each player (01 §9).
    let kept = |sector: &[u8]| sector[len..s] == backup[len..s];
    let whole = bootrec::valid(&now[..len]) && kept(&now[..s]);
    if !whole {
        let torn = pending.is_some_and(|p| {
            // An erase and a program cut half-way only leave more bits set.
            p.len() == s && kept(p) && now[..s].iter().zip(p).skip(len).all(|(n, p)| n & p == *p)
        });
        ensure!(
            torn,
            "sector 0 holds neither a boot record of ours before this player's own bytes (is it another \
             player?) nor the rest of an interrupted write"
        );
    }
    let two = &now[dual::STAGE2 as usize..][..bootrec::STAGE2_LEN];
    ensure!(
        bootrec::stage2_ok(two) && two[4..8] != [0; 4],
        "no stage 2 with a sum in the flash: run `install-stage2` first, and let it start the player"
    );
    Ok((want, !whole))
}

/// After the write: `now` and `again` are two reads of the chip.
fn check_swap(before: &[u8], now: &[u8], again: &[u8], want: &[u8]) -> Result<()> {
    let s = SECTOR as usize;
    ensure!(now == again, "two reads of the flash differ");
    ensure!(now[..s] == *want, "sector 0 does not hold what was written");
    if let Some(at) = before.iter().zip(now).skip(s).position(|(a, b)| a != b) {
        bail!("the flash changed outside sector 0, at {:#x}", at + s);
    }
    Ok(())
}

fn hash(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}

fn proofs() -> PathBuf {
    root().join("local/stage1-ramtest.txt")
}

fn pending_path() -> PathBuf {
    root().join("local/sector0-pending.bin")
}

fn whose(now: &[u8], ours: &[u8], companion: &[u8]) -> &'static str {
    match now {
        n if n == ours => "orpheus, this build",
        n if n == companion => "ym03boot1",
        n if bootrec::valid(n) => "ANOTHER one: neither this build's nor today's ym03boot1",
        _ => "not whole",
    }
}

/// The runs from RAM a boot record needs before it goes to sector 0.
const RUNS: [&str; 3] = ["start", "marked", "hang"];

fn missing_runs(proofs: &str, hash: &str) -> Vec<&'static str> {
    RUNS.into_iter().filter(|r| !proofs.lines().any(|l| l == format!("{hash} {r}"))).collect()
}

/// `install-boot` on a player that starts through our stages (`Ok(None)`: it
/// holds the original boot record, which is the other case).
pub fn swap(choice: Stage1, backup: &[u8], check_only: bool) -> Result<Option<String>> {
    let record = choice.record()?;
    std::fs::metadata(orpheus_host::adfu::payload_path("norprog0.bin"))
        .context("the sector-0 payload is missing")?;
    let reader = crate::build::rom_payload("payload-norread")?;
    let pending = std::fs::read(pending_path()).ok();
    let running = match device::state() {
        State::Yotonrs => Some(Running::read(&DevChannel::open(Duration::from_secs(3))?)?),
        // After a write that failed the player is better not restarted.
        State::Ymon if pending.is_none() => {
            bail!("the player is in a tool's monitor: `xtask dev reset`, then again")
        }
        _ => None,
    };
    if let Some(r) = &running {
        log(&format!(
            "firmware up {} s, battery {} mV, {}",
            r.uptime_ms / 1000,
            r.battery_mv,
            describe_boot(&r.mb)
        ));
        r.charged()?;
    }
    let mut d = device::to_adfu(&mut |s| log(s), Duration::from_secs(90))?;
    let (_, _, mb) = super::read_persistent(&mut d)?;
    log(&format!("stage 2: {}", describe_boot(&mb)));
    ensure!(
        d.mode() == Some(Mode::Ymon) || !block_on(rombackup::protected(&mut d.link, &reader))?,
        "the flash chip is write-protected: nothing was written"
    );
    d.ensure_ymon()?;
    ensure!(d.read_u32(WAKE_PD)? & DC5V != 0, "no supply on the cable: nothing was written");
    let (now, jedec) = nor::read(&mut d, 0, NOR_SIZE as usize)?;
    ensure!(jedec == orpheus_host::flows::JEDEC, "unexpected flash chip (JEDEC {jedec:06x}); not a YM03?");
    if now[..SECTOR as usize] == backup[..SECTOR as usize] {
        return Ok(None);
    }
    log(&format!(
        "boot record in sector 0: {} ({}…)",
        whose(&now[..bootrec::LEN], &Stage1::Orpheus.record()?, &Stage1::Ym03boot1.record()?),
        &hash(&now[..bootrec::LEN])[..16]
    ));
    let (want, resumed) = plan_swap(&now, backup, &record, pending.as_deref())?;
    if choice == Stage1::Orpheus && !resumed {
        let r =
            running.context("the firmware must run when this begins: `xtask dev reset`, wait a minute")?;
        r.healthy()?;
        came_through_stage2(&mb)?;
    }
    if choice == Stage1::Orpheus {
        let missing = missing_runs(&std::fs::read_to_string(proofs()).unwrap_or_default(), &hash(&record));
        ensure!(missing.is_empty(), "this very stage 1 has not run from RAM yet: {}", missing.join(", "));
    }
    let id = &hash(&record)[..16];
    if now[..SECTOR as usize] == want[..] {
        let _ = std::fs::remove_file(pending_path()); // an earlier run's
        return Ok(Some(format!(
            "{choice:?} ({id}…) is in sector 0 already; nothing was written; `xtask dev reset` starts it"
        )));
    }
    if check_only {
        return Ok(Some(format!(
            "every check passed for {choice:?} ({id}…); nothing was written; `xtask dev reset` starts it"
        )));
    }
    std::fs::create_dir_all(root().join("local"))?;
    if !resumed {
        std::fs::write(root().join("local/sector0-previous.bin"), &now[..SECTOR as usize])?;
    }
    std::fs::write(pending_path(), &want)?;
    log("writing sector 0; do not unplug the player");
    nor::write_sector0(&mut d, &want, backup, &mut |s| log(s))
        .context("sector 0 may be torn: keep the player connected and run the same command again")?;
    let (a, _) = nor::read(&mut d, 0, NOR_SIZE as usize)?;
    let (b, _) = nor::read(&mut d, 0, NOR_SIZE as usize)?;
    check_swap(&now, &a, &b, &want).context(
        "do NOT restart the player: keep it connected and run `install-boot … --stage1 ym03boot1`",
    )?;
    std::fs::remove_file(pending_path())?;
    Ok(Some(format!(
        "{choice:?} ({id}…) is in sector 0, read back twice, nothing else changed; the old sector is in \
         local/sector0-previous.bin; `xtask dev reset` starts the player with it"
    )))
}

/// The player's address on the bus, as firmware or in recovery. It changes
/// with every connection, however short the gap.
fn address() -> Option<u8> {
    use orpheus_host::native::find;
    find(devchan::DEV_VID, devchan::DEV_PID)
        .or_else(|| find(devchan::ADFU_VID, devchan::ADFU_PID))
        .map(|i| i.device_address())
}

/// Wait until the player, last seen at `before`, is on the bus again.
/// Returns what it shows and the seconds since the call.
fn comes_back(before: Option<u8>, limit: Duration) -> Result<(State, f32)> {
    let t0 = Instant::now();
    while t0.elapsed() < limit {
        if address().is_some_and(|a| Some(a) != before) {
            let secs = t0.elapsed().as_secs_f32();
            std::thread::sleep(Duration::from_millis(500));
            let s = device::state();
            if matches!(s, State::Yotonrs | State::AdfuRom) {
                return Ok((s, secs));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("the player did not come back within {limit:?}; wait two minutes, then ask the owner")
}

/// The developer channel answers a moment after the device appears.
fn channel() -> Result<DevChannel> {
    std::thread::sleep(Duration::from_secs(2));
    DevChannel::open(Duration::from_secs(5))
}

/// `record` with an endless loop where it has just left its mark.
fn hanging(record: &[u8]) -> Result<Vec<u8>> {
    // `movs r7, #3`: the three tries begin.
    let at: Vec<usize> = (16..bootrec::LEN).step_by(2).filter(|a| record[*a..*a + 2] == [3, 0x27]).collect();
    ensure!(at.len() == 1, "stage 1 changed: {} places for the loop", at.len());
    let mut r = record.to_vec();
    r[at[0]..at[0] + 2].copy_from_slice(&[0xFE, 0xE7]); // b .
    r[..16].fill(0);
    Ok(bootrec::pack(&r).context("the changed record does not fit")?.to_vec())
}

/// `stage1-ramtest [--marked | --hang]`: our stage 1, the very bytes meant
/// for sector 0, started from RAM. Writes no flash.
pub fn cmd_stage1_ramtest(args: &mut Args) -> Result<String> {
    let (marked, hang) = (args.flag("marked"), args.flag("hang"));
    ensure!(!(marked && hang), "one of --marked and --hang");
    let record = crate::build::stage1()?;
    let ramtest = crate::build::rom_payload("payload-ramtest")?;
    let norread = crate::build::rom_payload("payload-norread")?;
    let run = if hang { hanging(&record)? } else { record.clone() };
    let mut d = device::to_adfu(&mut |s| log(s), Duration::from_secs(90))?;
    ensure!(d.mode() == Some(Mode::Rom), "a monitor runs: `xtask dev reset`, wait a minute, then again");
    let read =
        |d: &mut Adfu, at, len| block_on(rombackup::read(&mut d.link, &norread, at, len, &mut |_, _, _| {}));
    let two = read(&mut d, dual::STAGE2, bootrec::STAGE2_LEN as u32)?;
    ensure!(bootrec::stage2_ok(&two) && two[4..8] != [0; 4], "no stage 2 with a sum in the flash");
    let guarded = read(&mut d, 0, bootrec::LEN as u32)? == record;
    // As after power-on: no mark, no request, no counted start.
    let mark = BootInfo { path: mailbox::PATH_STAGE1, attempt: 0, keys: 0 }.to_word();
    let (seen, info) = if marked { (bootrec::SEEN_MAGIC, mark) } else { (0, 0) };
    d.write_verify(mailbox::ADDR_ADFU, &[0; 12], 12)?;
    d.write_verify(mailbox::BASE + mailbox::OFF_BOOT_INFO as u32, &info.to_le_bytes(), 4)?;
    d.write_verify(bootrec::SEEN, &seen.to_le_bytes(), 4)?;
    d.write_verify(bootrec::RUN, &vec![0; bootrec::LEN], 0x200)?;
    log("starting stage 1 from RAM");
    let before = address();
    block_on(launch(&mut d.link, &Images { norread: &norread, ramtest: &ramtest, stage1: &run }))?;
    d.close();
    let (state, secs) = comes_back(before, Duration::from_secs(90))?;
    let (mb, seen) = if state == State::Yotonrs {
        let c = channel()?;
        let w = c.peek(bootrec::SEEN, 4)?;
        (Running::read(&c)?.mb, w)
    } else {
        let mut d = Adfu::open(Duration::from_secs(5))?;
        (super::read_persistent(&mut d)?.2, d.read(bootrec::SEEN, 4)?)
    };
    let recovery = marked || hang && guarded;
    let result = format!("back after {secs:.1} s as {}: {}", state.name(), describe_boot(&mb));
    judge(recovery, hang, state, &mb, &seen, secs).with_context(|| result.clone())?;
    let name = RUNS[if marked {
        1
    } else if hang {
        2
    } else {
        0
    }];
    std::fs::create_dir_all(root().join("local"))?;
    let mut all = std::fs::read_to_string(proofs()).unwrap_or_default();
    all += &format!("{} {name}\n", hash(&record));
    std::fs::write(proofs(), all)?;
    let next = if recovery { "; `xtask dev reset` starts the firmware" } else { "" };
    Ok(format!("{name} passed, {result}{next}"))
}

/// Whether the player did what stage 1 from RAM must lead to.
fn judge(recovery: bool, hang: bool, state: State, mb: &Mailbox, seen: &[u8], secs: f32) -> Result<()> {
    let i = BootInfo::from_word(mb.boot_info).context("no boot-info word")?;
    ensure!(seen == bootrec::SEEN_MAGIC.to_le_bytes(), "stage 1's word did not stay in RAM");
    if recovery {
        ensure!(
            state == State::AdfuRom && i.path == mailbox::PATH_ADFU_HUNG,
            "expected recovery after a hang"
        );
    } else {
        ensure!(state == State::Yotonrs && i.path == mailbox::PATH_FIRMWARE, "expected the firmware");
    }
    // The ROM and stage 1 set 11.2 s; the loop ran if it took most of that.
    ensure!(!hang || secs > 8.0, "back too early for a watchdog reset: it did not hang");
    Ok(())
}

/// `boot-restarts N`: N restarts of each kind (by the firmware, by the
/// watchdog after a hang, into recovery and back), each a clean first start.
pub fn cmd_restarts(args: &mut Args) -> Result<String> {
    let n: u32 = args.positional("N")?.parse().context("how many of each kind")?;
    let mut out = String::new();
    for kind in ["normal", "watchdog", "recovery"] {
        let mut times: Vec<f32> = Vec::new();
        for i in 1..=n {
            let c = DevChannel::open(Duration::from_secs(5)).context("the firmware must run")?;
            let wait = 35_000u32.saturating_sub(c.info()?.uptime_ms);
            // Until the firmware has marked the start as good.
            std::thread::sleep(Duration::from_millis(u64::from(wait)));
            let mut before = address();
            match kind {
                "normal" => c.reboot(devchan::REBOOT_NORMAL),
                "watchdog" => {
                    // The firmware stops answering: no status comes back.
                    let _ = c.control_out(devchan::REQ_TEST, 0, 0, b"hang");
                }
                _ => {
                    drop(c);
                    let mut d = device::to_adfu(&mut |_| {}, Duration::from_secs(90))?;
                    came_through_stage2(&super::read_persistent(&mut d)?.2)?;
                    d.ensure_ymon()?;
                    before = address();
                    d.reset();
                }
            }
            let (state, secs) = comes_back(before, Duration::from_secs(90))?;
            ensure!(state == State::Yotonrs, "{kind} {i}: the player is in {}", state.name());
            let r = Running::read(&channel()?)?;
            let first = BootInfo::from_word(r.mb.boot_info)
                .is_some_and(|b| b.path == mailbox::PATH_FIRMWARE && b.tries() == 1 && b.tripped() == 0);
            ensure!(first, "{kind} {i}: {}", describe_boot(&r.mb));
            log(&format!("{kind} {i} of {n}: back after {secs:.1} s, {}", describe_boot(&r.mb)));
            times.push(secs);
        }
        let (a, b) = times.iter().fold((f32::MAX, 0f32), |(a, b), t| (a.min(*t), b.max(*t)));
        out += &format!("{kind}: {n} of {n}, {a:.1} to {b:.1} s; ");
    }
    Ok(out.trim_end_matches("; ").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = SECTOR as usize;

    fn record(fill: u8) -> Vec<u8> {
        let mut r = vec![fill; bootrec::LEN];
        r[..16].fill(0);
        bootrec::pack(&r).unwrap().to_vec()
    }

    /// A player with a boot record of ours and a stage 2 with its sum.
    fn player() -> (Vec<u8>, Vec<u8>) {
        let backup: Vec<u8> = (0..NOR_SIZE).map(|i| (i ^ (i >> 9)) as u8).collect();
        let mut now = backup.clone();
        now[..bootrec::LEN].copy_from_slice(&record(1));
        let mut two = orpheus_proto::layout::STAGE2_MAGIC.to_le_bytes().to_vec();
        two.resize(900, 0x33);
        let at = dual::STAGE2 as usize;
        now[at..at + bootrec::STAGE2_LEN].copy_from_slice(&bootrec::seal_stage2(&two).unwrap());
        (now, backup)
    }

    #[test]
    fn only_the_record_changes_and_the_way_back_is_the_same() {
        let (now, backup) = player();
        let (want, resumed) = plan_swap(&now, &backup, &record(2), None).unwrap();
        assert!(!resumed);
        assert_eq!((&want[..512], &want[512..]), (&record(2)[..], &backup[512..S]));
        let mut after = now.clone();
        after[..S].copy_from_slice(&want);
        assert_eq!(plan_swap(&after, &backup, &record(1), None).unwrap().0, now[..S]);
        check_swap(&now, &after, &after, &want).unwrap();
        for at in [0, 700, S, dual::VAULT as usize, 0x7E_0000, NOR_SIZE as usize - 1] {
            let mut bad = after.clone();
            bad[at] ^= 1;
            assert!(check_swap(&now, &bad, &bad, &want).is_err(), "{at:#x}");
            assert!(check_swap(&now, &after, &bad, &want).is_err(), "{at:#x}");
        }
    }

    #[test]
    fn another_player_a_bad_record_or_a_missing_stage_2_is_refused() {
        let (now, backup) = player();
        let with = |at: usize, v: u8| {
            let mut c = now.clone();
            c[at] ^= v;
            plan_swap(&c, &backup, &record(2), None)
        };
        assert!(with(0x3000, 1).is_ok(), "Orpheus itself is no part of this");
        for at in [100, 512, S - 1, dual::STAGE2 as usize, dual::STAGE2 as usize + 500] {
            assert!(with(at, 1).is_err(), "{at:#x}");
        }
        let mut old = now.clone();
        old[dual::STAGE2 as usize + 4..][..4].fill(0);
        assert!(bootrec::stage2_ok(&old[dual::STAGE2 as usize..][..bootrec::STAGE2_LEN]));
        assert!(plan_swap(&old, &backup, &record(2), None).is_err(), "a stage 2 without a sum");
        let mut bad = record(2);
        bad[40] ^= 1;
        assert!(plan_swap(&now, &backup, &bad, None).is_err());
        assert!(plan_swap(&now[1..], &backup, &record(2), None).is_err());
    }

    #[test]
    fn an_interrupted_write_is_finished_and_nothing_else_torn_is_touched() {
        let (now, backup) = player();
        let want = plan_swap(&now, &backup, &record(2), None).unwrap().0;
        // Page by page; from two pages on the record itself is valid.
        for done in [0, 256, 512, 1024, S - 256] {
            let mut torn = now.clone();
            torn[..S].fill(0xFF);
            torn[..done].copy_from_slice(&want[..done]);
            assert_eq!(bootrec::valid(&torn[..512]), done >= 512);
            assert!(plan_swap(&torn, &backup, &record(2), None).is_err());
            for r in [1, 2] {
                let (to, resumed) = plan_swap(&torn, &backup, &record(r), Some(&want)).unwrap();
                assert!(resumed && to[..512] == record(r) && to[512..] == want[512..], "{done}");
            }
            let mut other = want.clone();
            other[600] ^= 1;
            assert!(plan_swap(&torn, &backup, &record(2), Some(&other)).is_err());
        }
        let mut zero = now.clone();
        zero[..S].fill(0);
        assert!(plan_swap(&zero, &backup, &record(2), Some(&want)).is_err());
    }

    fn running(uptime_ms: u32, battery_mv: u16, attempt: u8, boot_count: u32) -> Running {
        let boot_info = BootInfo { path: mailbox::PATH_FIRMWARE, attempt, keys: 0 }.to_word();
        Running { uptime_ms, battery_mv, mb: Mailbox { boot_info, boot_count, ..Mailbox::default() } }
    }

    #[test]
    fn the_firmware_must_be_well_and_the_battery_full_enough() {
        let good = running(60_000, 3900, 1, 0);
        good.healthy().unwrap();
        good.charged().unwrap();
        assert!(running(60_000, 3899, 1, 0).charged().is_err());
        assert!(running(60_000, 0, 1, 0).charged().is_err());
        for bad in [running(59_999, 3900, 1, 0), running(60_000, 3900, 2, 0), running(60_000, 3900, 0x11, 0)]
        {
            assert!(bad.healthy().is_err());
        }
        assert!(running(60_000, 3900, 1, orpheus_proto::boot::count_word(0, 1)).healthy().is_err());
        let came = |path, attempt| {
            let boot_info = BootInfo { path, attempt, keys: 0 }.to_word();
            came_through_stage2(&Mailbox { boot_info, ..Mailbox::default() }).is_ok()
        };
        assert!(came(mailbox::PATH_ADFU_MAILBOX, 1));
        assert!(!came(mailbox::PATH_ADFU_MAILBOX, 0) && !came(mailbox::PATH_ADFU_KEY, 1));
        assert!(came_through_stage2(&Mailbox::default()).is_err());
    }

    #[test]
    fn the_record_in_the_chip_is_named() {
        let (a, b, c) = (record(1), record(2), record(3));
        assert_eq!(whose(&a, &a, &b), "orpheus, this build");
        assert_eq!(whose(&b, &a, &b), "ym03boot1");
        assert!(whose(&c, &a, &b).starts_with("ANOTHER"));
        assert_eq!(whose(&[0xFF; 512], &a, &b), "not whole");
    }

    #[test]
    fn each_boot_record_needs_its_own_three_runs() {
        assert_eq!(missing_runs("", "ab"), RUNS);
        assert_eq!(missing_runs("ab start\ncd marked\nab hang\n", "ab"), ["marked"]);
        assert!(missing_runs("ab start\nab marked\nab hang\n", "ab").is_empty());
    }

    #[test]
    fn a_run_from_ram_is_judged_by_what_the_player_did() {
        let ok = bootrec::SEEN_MAGIC.to_le_bytes();
        let mb = |path| Mailbox {
            boot_info: BootInfo { path, attempt: 1, keys: 0 }.to_word(),
            ..Mailbox::default()
        };
        let (fw, hung) = (mb(mailbox::PATH_FIRMWARE), mb(mailbox::PATH_ADFU_HUNG));
        judge(false, false, State::Yotonrs, &fw, &ok, 3.0).unwrap();
        judge(false, true, State::Yotonrs, &fw, &ok, 13.0).unwrap();
        judge(true, false, State::AdfuRom, &hung, &ok, 2.0).unwrap();
        judge(true, true, State::AdfuRom, &hung, &ok, 13.0).unwrap();
        assert!(judge(false, true, State::Yotonrs, &fw, &ok, 3.0).is_err(), "it did not hang");
        assert!(judge(false, false, State::Yotonrs, &fw, &[0; 4], 3.0).is_err());
        assert!(judge(true, false, State::Yotonrs, &fw, &ok, 3.0).is_err());
        assert!(judge(false, false, State::AdfuRom, &hung, &ok, 3.0).is_err());
        assert!(judge(true, false, State::AdfuRom, &mb(mailbox::PATH_ADFU_NOIMAGE), &ok, 3.0).is_err());
    }

    #[test]
    fn the_hanging_record_is_whole_and_differs_in_one_place() {
        let mut r = record(1);
        r[200..202].copy_from_slice(&[3, 0x27]);
        r[..16].fill(0);
        let r = bootrec::pack(&r).unwrap().to_vec();
        let h = hanging(&r).unwrap();
        assert!(bootrec::valid(&h));
        let differ: Vec<usize> = (16..512).filter(|i| h[*i] != r[*i]).collect();
        assert_eq!(differ, [200, 201]);
        assert!(hanging(&record(1)).is_err());
    }
}
