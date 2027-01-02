//! `xtask dev stage` / `install-stage2`: put orpheus into the free NOR
//! region (dual-boot layout, 02 §2.4). Nothing below 0x762000 is written.

use anyhow::{Context, Result, bail};
use orpheus_host::native::nor;
use orpheus_proto::bootrec;
use orpheus_proto::hash::{crc32, sum32};
use orpheus_proto::layout::{NOR_SIZE, SECTOR, dual, full};
use orpheus_proto::slot::{LAYOUT_DUAL, LAYOUT_FULL, SlotHeader};

use super::boot::Stage1;
use super::{backup_verify, to_ymon};
use crate::args::Args;
use crate::util::log;

/// Wrap a resident-only flat image (and an optional page store) in a YFW1
/// slot image.
pub fn slot_image(resident: &[u8], pages: &[u8], code_pages: u32, rodata_pages: u32) -> Vec<u8> {
    let res_off = 0x1000u32;
    let pages_off = (res_off + resident.len() as u32).div_ceil(0x1000) * 0x1000;
    let mut h = SlotHeader {
        layout: LAYOUT_DUAL,
        resident_off: res_off,
        resident_len: resident.len() as u32,
        load_addr: 0x0010_0000,
        entry: 0x0010_0001,
        resident_sum: sum32(resident),
        pages_off,
        code_pages,
        rodata_pages,
        pages_crc: crc32(pages),
        res_off: 0,
        res_len: 0,
        verified: 0xFFFF_FFFF,
        build_id: [0; 16],
        rodata_code_pages: 0,
        ..Default::default()
    };
    let id = crc32(resident).to_le_bytes();
    h.build_id[..4].copy_from_slice(&id);
    let mut out = vec![0xFFu8; pages_off as usize + pages.len()];
    out[..128].copy_from_slice(&h.to_bytes());
    out[res_off as usize..res_off as usize + resident.len()].copy_from_slice(resident);
    out[pages_off as usize..].copy_from_slice(pages);
    out
}

/// The orpheus NOR payload (`fw/payloads/norprog`), built and flattened.
pub fn norprog_payload() -> Result<Vec<u8>> {
    let b = crate::build::build_fw("payload-norprog", "payload-norprog", true, None)?;
    let (img, base) = crate::build::flatten(&b.elf)?;
    if base != orpheus_proto::mem::YMON_PAYLOAD || img.len() > 0x1800 {
        bail!("NOR payload invalid: base {base:#x}, {} bytes", img.len());
    }
    Ok(img)
}

/// Which layout the player has: full when slot A of the full layout holds
/// a valid header.
pub fn player_layout(d: &mut orpheus_host::adfu::Adfu) -> Result<u32> {
    let (h, _) = nor::read(d, full::SLOT_A, 128)?;
    Ok(if SlotHeader::from_bytes(&h).is_ok() { LAYOUT_FULL } else { LAYOUT_DUAL })
}

/// Set the layout id in a slot image's header (and its CRC).
fn set_layout(slot: &mut [u8], layout: u32) -> Result<()> {
    let mut h = SlotHeader::from_bytes(&slot[..128]).map_err(|e| anyhow::anyhow!("slot header: {e:?}"))?;
    h.layout = layout;
    slot[..128].copy_from_slice(&h.to_bytes());
    Ok(())
}

fn read_slot(what: &str) -> Result<Vec<u8>> {
    Ok(if what.ends_with(".yfw") {
        std::fs::read(what)?
    } else {
        let bin = if what.ends_with(".bin") {
            std::fs::read(what)?
        } else {
            std::fs::read(crate::build::build_bringup(what, true)?.bin)?
        };
        slot_image(&bin, &[], 0, 0)
    })
}

pub fn cmd_stage(args: &mut Args) -> Result<String> {
    let what = args.positional("IMAGE.bin, IMAGE.yfw or bring-up name")?;
    let mut slot = read_slot(&what)?;
    backup_verify()?;
    let payload = norprog_payload()?;
    let mut d = to_ymon()?;
    if player_layout(&mut d)? == LAYOUT_FULL {
        if slot.len() as u32 > full::SLOT_A_SIZE {
            bail!("slot image {} bytes > full slot A {} bytes", slot.len(), full::SLOT_A_SIZE);
        }
        set_layout(&mut slot, LAYOUT_FULL)?;
        nor::write_full(&mut d, &payload, full::SLOT_A, &slot, &mut |s| log(s))?;
        return Ok(format!("staged {} bytes into full slot A at {:#x}", slot.len(), full::SLOT_A));
    }
    if slot.len() as u32 > dual::SLOT_A_SIZE {
        bail!("slot image {} bytes > slot A {} bytes", slot.len(), dual::SLOT_A_SIZE);
    }
    nor::write(&mut d, dual::SLOT_A, &slot, &mut |s| log(s))?;
    Ok(format!("staged {} bytes into slot A at {:#x}", slot.len(), dual::SLOT_A))
}

/// Switch to the full layout (02 §2.4, decision D-2): firmware into full
/// slot A over the stock firmware, then erase the rest of the stock
/// firmware and the old dual-boot slot. Sector 0, the settings store, the
/// vault, the boot sector and the vendor data above 0x7E0000 stay.
pub fn cmd_install_full(args: &mut Args) -> Result<String> {
    if !args.flag("i-have-a-backup") {
        bail!("install-full erases the stock firmware; pass --i-have-a-backup (decision D-2)");
    }
    let what = args.next_positional().unwrap_or_else(|| "target/orpheus/firmware.yfw".into());
    let mut slot = read_slot(&what)?;
    if slot.len() as u32 > full::SLOT_A_SIZE {
        bail!("slot image {} bytes > full slot A {} bytes", slot.len(), full::SLOT_A_SIZE);
    }
    set_layout(&mut slot, LAYOUT_FULL)?;
    backup_verify()?;
    let before = crate::util::root().join("local/nor-before-full.bin");
    if std::fs::metadata(&before).map(|m| m.len()).unwrap_or(0) != u64::from(NOR_SIZE) {
        bail!(
            "no dump of the current NOR in local/nor-before-full.bin; run `xtask dev nordump 0 0x800000 local/nor-before-full.bin` first"
        );
    }
    // Stage 2 must be the one that tries the full-layout slots.
    let s2 = crate::build::stage2()?;
    let payload = norprog_payload()?;
    let mut d = to_ymon()?;
    let (cur, _) = nor::read(&mut d, dual::STAGE2, s2.len())?;
    if !same_stage2(&cur, &s2) {
        bail!(
            "stage 2 in NOR is not the current build (it may not know the full layout); run `xtask dev install-stage2` first"
        );
    }
    log("writing the firmware into full slot A (over the stock firmware)");
    nor::write_full(&mut d, &payload, full::SLOT_A, &slot, &mut |s| log(s))?;
    let start = (full::SLOT_A + slot.len() as u32).div_ceil(SECTOR) * SECTOR;
    log(&format!(
        "erasing the rest of the stock firmware and the old slot: {start:#x}..{:#x}",
        dual::SETTINGS
    ));
    nor::erase_full(&mut d, &payload, start, dual::SETTINGS - start, &mut |s| log(s))?;
    Ok(format!(
        "full layout installed: firmware {} bytes at {:#x}; {start:#x}..{:#x} erased; settings, vault, boot sector kept",
        slot.len(),
        full::SLOT_A,
        dual::SETTINGS
    ))
}

/// `restore vendor [--verify]`: compare the NOR with the stock backup, or
/// write back every differing sector (sector 0 with the reference repo's
/// sector-0 payload) — the way back from the full layout.
pub fn cmd_restore_vendor(args: &mut Args) -> Result<String> {
    let verify = args.flag("verify");
    backup_verify()?;
    let backup = std::fs::read(super::DUMPS.join("nor_backup_8m.bin")).context("read the stock backup")?;
    let mut d = to_ymon()?;
    let (cur, _) = nor::read(&mut d, 0, NOR_SIZE as usize)?;
    let diff: Vec<u32> = (0..NOR_SIZE / SECTOR)
        .filter(|&i| {
            let r = (i * SECTOR) as usize..((i + 1) * SECTOR) as usize;
            cur[r.clone()] != backup[r]
        })
        .map(|i| i * SECTOR)
        .collect();
    if verify {
        if diff.is_empty() {
            return Ok("NOR equals the stock backup".into());
        }
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &a in &diff {
            match runs.last_mut() {
                Some(r) if r.1 == a => r.1 = a + SECTOR,
                _ => runs.push((a, a + SECTOR)),
            }
        }
        for (a, b) in &runs {
            log(&format!("  differs: {a:#x}..{b:#x}"));
        }
        return Ok(format!("{} sectors differ from the stock backup", diff.len()));
    }
    if !args.flag("i-have-a-backup") {
        bail!("restore vendor rewrites the whole chip including sector 0; pass --i-have-a-backup");
    }
    // The vendor data above 0x7E0000 is never written by orpheus; where it
    // differs from the backup, the stock firmware updated it after the
    // backup was taken (checked on 2026-11-24), so the newer data stays.
    let payload = norprog_payload()?;
    for &a in diff.iter().filter(|&&a| a != 0 && a < full::FREE_END) {
        let r = a as usize..(a + SECTOR) as usize;
        nor::write_full(&mut d, &payload, a, &backup[r], &mut |_| {})?;
    }
    log(&format!(
        "{} sectors restored above sector 0",
        diff.iter().filter(|&&a| a != 0 && a < full::FREE_END).count()
    ));
    if diff.first() == Some(&0) {
        // Sector 0 last: until then stage 1 + stage 2 keep USB recovery.
        nor::write_sector0(&mut d, &backup[..SECTOR as usize], &backup, &mut |s| log(s))?;
    }
    Ok("stock firmware restored; the player boots it on the next reset".into())
}

/// After an install without a restart (the installer is kept until then).
pub const HELD: &str = "Until then its Update screen says \"Another update is running\"";

/// `update FILE.ofw`: install into the inactive slot through the running
/// firmware's developer channel (UPD-1), reboot, and check that the new
/// build answers. No ADFU, no NOR payloads; the firmware's guards apply.
pub fn cmd_update(args: &mut Args) -> Result<String> {
    use orpheus_host::devchan::{DevChannel, check_file};
    use std::time::Duration;
    let path = args.positional("FILE.ofw")?;
    let reboot = !args.flag("no-reboot");
    let stop_after = args.value("stop-after").map(|s| crate::args::num(&s)).transpose()?;
    let no_pauses = args.flag("no-pauses");
    let file = std::fs::read(&path).with_context(|| format!("read {path}"))?;
    let (h, _) = check_file(&file)?;
    log(&format!(
        "{}: version {}, {} bytes, SHA-256 checked",
        path,
        h.version_str().unwrap_or("?"),
        h.image_len
    ));
    let mut d = DevChannel::open(Duration::from_secs(3))?;
    d.link.pauses = !no_pauses;
    let t0 = std::time::Instant::now();
    let mut last = 0u64;
    let slot = d.update_part(&file, stop_after.map(|n| n as usize), &mut |what, done, total| {
        if done >= last + 0x4_0000 || done == total {
            last = done;
            log(&format!("  {what} {done} / {total}"));
        }
    })?;
    let Some(slot) = slot else {
        // `--stop-after`: the write path measured, nothing committed.
        let n = stop_after.unwrap_or(0);
        let secs = t0.elapsed().as_secs_f32();
        return Ok(format!(
            "stopped after {n} bytes in {secs:.1} s ({:.1} KB/s), aborted (nothing committed)",
            n as f32 / 1000.0 / secs.max(0.001)
        ));
    };
    let name = ["A", "B"].get(usize::from(slot)).copied().unwrap_or("?");
    log(&format!("written and verified into slot {name} in {:.1} s", t0.elapsed().as_secs_f32()));
    if !reboot {
        return Ok(format!(
            "slot {name} holds {}; it starts at the next reboot. {HELD}",
            h.version_str().unwrap_or("?")
        ));
    }
    d.reboot(orpheus_proto::devchan::REBOOT_NORMAL);
    std::thread::sleep(Duration::from_secs(2));
    let d = DevChannel::open(Duration::from_secs(30))?;
    let info = d.info()?;
    if info.build_id != h.build_id {
        bail!(
            "the player came back with another build ({}): the new one did not start; it may fall back (boot counter)",
            hex(&info.build_id)
        );
    }
    Ok(format!("running {} from slot {name}", h.version_str().unwrap_or("?")))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn payloads_from_disk() -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let ymon = std::fs::read(orpheus_host::adfu::payload_path("ymon.bin")).context("ymon.bin")?;
    let nordump = std::fs::read(orpheus_host::adfu::payload_path("nordump.bin")).context("nordump.bin")?;
    Ok((ymon, nordump, norprog_payload()?))
}

/// `slots`: what full slots A and B hold, and stage 2's record of the last
/// start (ADFU, reads only).
pub fn cmd_slots() -> Result<String> {
    let (ymon, nordump, norprog) = payloads_from_disk()?;
    let p = nor_payloads(&ymon, &nordump, &norprog);
    let mut d = to_ymon()?;
    let (_, _, mb) = super::read_persistent(&mut d)?;
    log(&format!("stage 2: {}", describe_boot(&mb)));
    let s = orpheus_host::transport::block_on(orpheus_host::flows::slots(&mut d.link, &p))?;
    Ok(format!("slot A: {:?}; slot B: {:?}; switch possible: {}", s.a, s.b, s.can_switch))
}

/// Stage 2's boot-info and counter words in words (T-6): which slot the
/// last firmware start used, after which slots failed.
pub fn describe_boot(mb: &orpheus_proto::mailbox::Mailbox) -> String {
    use orpheus_proto::boot::slot_name;
    use orpheus_proto::mailbox::{self as m, BootInfo};
    let names = |mask: u8| -> String {
        (0..3u8).filter(|i| mask & 1 << i != 0).map(slot_name).collect::<Vec<_>>().join(", ")
    };
    let Some(i) = BootInfo::from_word(mb.boot_info) else {
        return format!("no boot-info word ({:#010x})", mb.boot_info);
    };
    let start = |i: BootInfo| {
        let mut s = format!("slot {}, start {} of {}", slot_name(i.keys), i.tries(), m::BOOT_COUNT_LIMIT);
        if i.tripped() != 0 {
            s.push_str(&format!(", fallback: {} failed {} starts", names(i.tripped()), m::BOOT_COUNT_LIMIT));
        }
        s
    };
    let what = match i.path {
        m::PATH_FIRMWARE => format!("started firmware from {}", start(i)),
        m::PATH_ADFU_MAILBOX if i.attempt != 0 => {
            format!("USB recovery on request; the start before: {}", start(i))
        }
        m::PATH_ADFU_MAILBOX => "USB recovery on request".into(),
        m::PATH_ADFU_KEY => "USB recovery (Next key)".into(),
        m::PATH_ADFU_COUNTER => format!("USB recovery: every slot failed ({})", names(i.tripped())),
        m::PATH_ADFU_NOIMAGE => "USB recovery: no valid slot".into(),
        m::PATH_ADFU_PANIC => "USB recovery: stage 2 panicked".into(),
        m::PATH_STAGE1 => "stage 1 started, stage 2 has not decided".into(),
        m::PATH_ADFU_HUNG => "USB recovery: the start before it hung in stage 1 or 2".into(),
        m::PATH_ADFU_NOSTAGE2 => "USB recovery: stage 1 found no whole stage 2".into(),
        p => format!("path {p}"),
    };
    let (tripped, tries) = orpheus_proto::boot::parse_count(mb.boot_count);
    if tripped != 0 || tries != 0 {
        format!(
            "{what}; counter now: {tries} tries, tripped {}",
            if tripped == 0 { "-".into() } else { names(tripped) }
        )
    } else {
        what
    }
}

fn nor_payloads<'a>(ymon: &'a [u8], nordump: &'a [u8], norprog: &'a [u8]) -> orpheus_host::nor::Payloads<'a> {
    orpheus_host::nor::Payloads::Ymon { ymon, nordump, norprog, norprog0: None }
}

/// `switch-slot`: make stage 2 start the other full-layout slot (at most
/// two writes to the slots' header sectors; `orpheus_update::slots::switch`).
pub fn cmd_switch_slot() -> Result<String> {
    backup_verify()?;
    let (ymon, nordump, norprog) = payloads_from_disk()?;
    let p = nor_payloads(&ymon, &nordump, &norprog);
    let mut d = to_ymon()?;
    orpheus_host::transport::block_on(orpheus_host::flows::switch_slot(&mut d.link, &p))?;
    let s = orpheus_host::transport::block_on(orpheus_host::flows::slots(&mut d.link, &p))?;
    Ok(format!("switched; slot A: {:?}; slot B: {:?} (`xtask dev reset` starts it)", s.a, s.b))
}

/// Whether the player's stage 2 `cur` is the build `new`. Its sum (header
/// word 1) is newer than the stages installed before 2026-12-30, which hold
/// zero there; the code is what counts.
fn same_stage2(cur: &[u8], new: &[u8]) -> bool {
    cur.len() == new.len()
        && cur.len() > 8
        && cur[..4] == new[..4]
        && cur[8..] == new[8..]
        && (cur[4..8] == new[4..8] || cur[4..8] == [0; 4])
}

/// Stage 2's sector with `stage2` in it and the rest as it is. Its first
/// 1 KiB is the vendor boot record's copy, or blank on a player that the
/// Install page set up; anything else is not a sector we know.
fn stage2_sector(cur: &[u8], stage2: &[u8]) -> Result<Vec<u8>> {
    if cur[2] != bootrec::TYPE_512 && cur[..0x400].iter().any(|b| *b != 0xFF) {
        bail!(
            "vendor boot record copy at 0x7DF000 looks wrong (byte 2 = {:#x}); not touching the sector",
            cur[2]
        );
    }
    let mut sector = cur.to_vec();
    sector[0x400..0x800].fill(0xFF);
    sector[0x400..0x400 + stage2.len()].copy_from_slice(stage2);
    Ok(sector)
}

pub fn cmd_install_stage2(_args: &mut Args) -> Result<String> {
    let img = crate::build::stage2()?;
    backup_verify()?;
    let (ymon, nordump, norprog) = payloads_from_disk()?;
    let p = nor_payloads(&ymon, &nordump, &norprog);
    let mut d = to_ymon()?;
    let (cur, _) = nor::read(&mut d, dual::BOOT_SECTOR, 0x1000)?;
    let sector = stage2_sector(&cur, &img)?;
    let old_s2 = &cur[0x400..0x800];
    std::fs::write(crate::util::root().join("local/stage2-previous.bin"), old_s2)
        .context("save old stage 2")?;
    orpheus_host::transport::block_on(orpheus_host::flows::write_stage2(&mut d.link, &p, &sector))
        .context("stage 2 may be missing: keep the player connected and run the same command again")?;
    Ok(format!(
        "stage 2 ({} bytes) installed at 0x7DF400; previous one saved in local/stage2-previous.bin",
        img.len()
    ))
}

/// The two sectors `install-boot` writes.
#[derive(Debug)]
struct BootSectors {
    /// Stage 2's sector: the vendor boot record (descrambled), stage 2.
    boot: Vec<u8>,
    /// Sector 0: stage 1, then the vendor bytes from `0x200` on, unchanged.
    sector0: Vec<u8>,
}

/// Plan the boot sectors for a player that still holds the firmware in
/// `backup`. Refuses when the chip `cur` differs from the backup anywhere
/// below the vendor data except in the two sectors themselves (an
/// interrupted run can be repeated): then it is another player, or not the
/// stock firmware any more.
fn plan_boot(
    cur: &[u8],
    backup: &[u8],
    descrambled: &[u8],
    stage1: &[u8],
    stage2: &[u8],
) -> Result<BootSectors> {
    let sector = SECTOR as usize;
    if [cur, backup, descrambled].iter().any(|c| c.len() != NOR_SIZE as usize) {
        bail!("not a whole-chip image");
    }
    if !bootrec::valid(descrambled) {
        bail!("the descrambled backup does not start with a valid boot record");
    }
    if stage1.len() != bootrec::LEN || !bootrec::valid(stage1) {
        bail!("stage 1 record invalid ({} bytes)", stage1.len());
    }
    if !bootrec::stage2_ok(stage2) {
        bail!("stage 2 image invalid ({} bytes)", stage2.len());
    }
    for a in (SECTOR..full::FREE_END).step_by(sector) {
        let r = a as usize..a as usize + sector;
        if a != dual::BOOT_SECTOR && cur[r.clone()] != backup[r] {
            bail!("the player differs from the backup at {a:#x}: not writing its boot sectors");
        }
    }
    let mut boot = vec![0xFF; sector];
    boot[..0x400].copy_from_slice(&descrambled[..0x400]);
    boot[0x400..0x400 + stage2.len()].copy_from_slice(stage2);
    let mut sector0 = backup[..sector].to_vec();
    sector0[..bootrec::LEN].copy_from_slice(stage1);
    Ok(BootSectors { boot, sector0 })
}

/// `install-boot --i-have-a-backup --stage1 orpheus|ym03boot1`. On a player
/// that already starts through our stages: only the boot record is
/// exchanged ([`super::boot::swap`], with every check there). On one with
/// the stock firmware: both boot stages. Stage 2 first, sector 0 last: until then the stock
/// firmware starts, from then on USB recovery until `install-full` wrote
/// the firmware. `restore vendor` undoes it.
///
/// Beside `orpheus_host::flows::first_install` (the Install page, FORK-2) on
/// purpose: this is the developers' way over ymon, whose hash file and whole
/// `restore vendor` every other `dev` command relies on, and it leaves the
/// descrambled vendor record beside stage 2, which the dual-boot layout and
/// the Rockbox port use. What the two share is the record's format and
/// checks (`bootrec`), stage 2 (`build::stage2`) and the write guards (`nor`).
pub fn cmd_install_boot(args: &mut Args) -> Result<String> {
    if !args.flag("i-have-a-backup") {
        bail!("install-boot rewrites the boot record (sector 0); pass --i-have-a-backup");
    }
    let choice = Stage1::from_args(args)?;
    let check_only = args.flag("check");
    backup_verify()?;
    let read = |n: &str| std::fs::read(super::DUMPS.join(n)).with_context(|| format!("read {n}"));
    let backup = read("nor_backup_8m.bin")?;
    let descrambled = read("nor_descrambled_8m.bin")?;
    if let Some(done) = super::boot::swap(choice, &backup, check_only)? {
        return Ok(done);
    }
    let stage1 = choice.record()?;
    let stage2 = crate::build::stage2()?;
    let payload = norprog_payload()?;
    let mut d = to_ymon()?;
    let (cur, jedec) = nor::read(&mut d, 0, NOR_SIZE as usize)?;
    if jedec != orpheus_host::flows::JEDEC {
        bail!("unexpected flash chip (JEDEC {jedec:06x}); not a YM03?");
    }
    let plan = plan_boot(&cur, &backup, &descrambled, &stage1, &stage2)?;
    if check_only {
        return Ok("every check passed; nothing was written".into());
    }
    log("the player matches the backup; writing stage 2, then the boot record");
    nor::write_full(&mut d, &payload, dual::BOOT_SECTOR, &plan.boot, &mut |s| log(s))?;
    nor::write_sector0(&mut d, &plan.sector0, &backup, &mut |s| log(s))?;
    Ok("boot stages installed; the player starts in USB recovery until `install-full` (or `restore vendor`)"
        .into())
}

/// Run the freshly built stage 2 from RAM (as stage 1 would: loaded at
/// 0x102400, entered at +0x11) to prove its paths before it goes to NOR.
/// `--adfu` sets the mailbox ADFU word first.
pub fn cmd_stage2_ramtest(args: &mut Args) -> Result<String> {
    let adfu = args.flag("adfu");
    let img = crate::build::stage2()?;
    let base = orpheus_proto::layout::STAGE2_LOAD;
    let mut d = to_ymon()?;
    let mut mb = orpheus_proto::mailbox::Mailbox::default();
    if adfu {
        mb.adfu = orpheus_proto::mailbox::ADFU_MAGIC;
    }
    d.write(orpheus_proto::mailbox::BASE, &mb.to_bytes())?;
    d.write(orpheus_proto::result::BASE, &[0u8; orpheus_proto::result::SIZE])?;
    d.write(orpheus_proto::fault::BASE, &[0u8; orpheus_proto::fault::SIZE])?;
    d.write_verify(base, &img, 0x200)?;
    d.jump(base + 0x10)?;
    d.close();
    log("stage 2 started from RAM; watching the bus");
    let t0 = std::time::Instant::now();
    let mut last = orpheus_host::device::State::Ymon;
    while t0.elapsed() < std::time::Duration::from_secs(40) {
        let s = orpheus_host::device::state();
        if s != last {
            log(&format!("  {:5.1} s: {}", t0.elapsed().as_secs_f32(), s.name()));
            last = s;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(format!("final state: {}", last.name()))
}

#[cfg(test)]
mod boot_tests {
    use super::*;

    fn chip() -> (Vec<u8>, Vec<u8>) {
        let mut raw: Vec<u8> = (0..NOR_SIZE).map(|i| (i ^ (i >> 9)) as u8).collect();
        raw[dual::BOOT_SECTOR as usize..full::FREE_END as usize].fill(0xFF);
        let mut plain = vec![0x5A; NOR_SIZE as usize];
        plain[..bootrec::LEN].copy_from_slice(&bootrec::pack(&[0x5A; bootrec::LEN]).unwrap());
        (raw, plain)
    }

    fn stages() -> (Vec<u8>, Vec<u8>) {
        let mut s1 = vec![0u8; 304];
        s1[16..].fill(0x47);
        let mut s2 = orpheus_proto::layout::STAGE2_MAGIC.to_le_bytes().to_vec();
        s2.resize(900, 0x33);
        (bootrec::pack(&s1).unwrap().to_vec(), bootrec::seal_stage2(&s2).unwrap().to_vec())
    }

    /// 2026-12-22: no command could install the boot stages on a player
    /// with the stock firmware (`install-stage2` wants the vendor record
    /// copy the reference player had from the Rockbox port).
    #[test]
    fn regress_boot_stages_on_a_stock_player() {
        let (raw, plain) = chip();
        let (s1, s2) = stages();
        let p = plan_boot(&raw, &raw, &plain, &s1, &s2).unwrap();
        assert!(bootrec::valid(&p.sector0));
        assert_eq!(p.sector0[4..16], [0; 12]);
        assert_eq!(p.sector0[..512], s1);
        assert_eq!(p.sector0[512..], raw[512..4096], "vendor bytes after the record stay");
        assert_eq!(p.boot[..0x400], plain[..0x400]);
        // What `install-stage2` checks before it replaces stage 2 later.
        assert_eq!(p.boot[2], 0xA5);
        assert_eq!(p.boot[0x400..0x400 + s2.len()], s2);
        assert!(p.boot[0x400 + 900..].iter().all(|&b| b == 0xFF));
        assert_eq!((p.boot.len(), p.sector0.len()), (4096, 4096));
    }

    /// FORK-2, 2026-12-30: with stage 2's new sum `install-full` would have
    /// called a player's stage 2 of the same code outdated.
    #[test]
    fn regress_a_stage2_without_a_sum_is_the_same_build() {
        let (_, new) = stages();
        let mut old = new.clone();
        old[4..8].fill(0);
        assert!(new[4..8] != [0; 4] && same_stage2(&old, &new) && same_stage2(&new, &new));
        for i in [0, 4, 8, 899, 1023] {
            let mut other = new.clone();
            other[i] ^= 1;
            assert!(!same_stage2(&other, &new), "byte {i}");
        }
        assert!(!same_stage2(&new[..1000], &new));
    }

    /// FORK-2, 2026-12-30: `install-stage2` refused a player that the Install
    /// page had set up, because the page leaves the vendor record copy blank.
    #[test]
    fn regress_stage2_can_be_replaced_after_an_install_from_the_page() {
        let (_, s2) = stages();
        let mut sector = vec![0xFF; SECTOR as usize];
        sector[0x400..0x800].fill(0x11);
        sector[0x900] = 7;
        let new = stage2_sector(&sector, &s2).unwrap();
        assert!(new[..0x400].iter().all(|b| *b == 0xFF));
        assert_eq!((&new[0x400..0x800], new[0x900]), (&s2[..], 7));
        // The reference player's: the copy stays as it is.
        sector[..0x400].fill(0x22);
        sector[2] = 0xA5;
        assert_eq!(stage2_sector(&sector, &s2).unwrap()[..0x400], sector[..0x400]);
        sector[2] = 0x6F;
        assert!(stage2_sector(&sector, &s2).is_err());
    }

    #[test]
    fn boot_stages_only_over_the_backed_up_firmware() {
        let (raw, plain) = chip();
        let (s1, s2) = stages();
        let with = |at: usize| {
            let mut c = raw.clone();
            c[at] ^= 1;
            plan_boot(&c, &raw, &plain, &s1, &s2)
        };
        assert!(with(0x1000).is_err());
        assert!(with(0x7D_EFFF).is_err());
        // A torn earlier run, and vendor data the stock firmware updates.
        assert!(with(0).is_ok());
        assert!(with(dual::BOOT_SECTOR as usize + 5).is_ok());
        assert!(with(full::FREE_END as usize).is_ok());
        let mut bad = plain.clone();
        bad[100] ^= 1;
        assert!(plan_boot(&raw, &raw, &bad, &s1, &s2).is_err());
        assert!(plan_boot(&raw, &raw, &plain, &[0; 513], &s2).is_err());
        assert!(plan_boot(&raw, &raw, &plain, &[1; 304], &s2).is_err());
        assert!(plan_boot(&raw, &raw, &plain, &s1, &s2[1..]).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::describe_boot;
    use orpheus_proto::boot::count_word;
    use orpheus_proto::mailbox::{BootInfo, Mailbox};

    fn mb(info: u32, count: u32) -> Mailbox {
        Mailbox { boot_info: info, boot_count: count, ..Mailbox::default() }
    }

    #[test]
    fn boot_descriptions() {
        let b = |path, attempt, keys| BootInfo { path, attempt, keys }.to_word();
        assert_eq!(describe_boot(&mb(b(1, 1, 0), 0)), "started firmware from slot A, start 1 of 3");
        assert_eq!(
            describe_boot(&mb(b(1, 0x11, 1), count_word(1, 1))),
            "started firmware from slot B, start 1 of 3, fallback: A failed 3 starts; counter now: 1 tries, tripped A"
        );
        assert_eq!(
            describe_boot(&mb(b(4, 0x11, 1), 0)),
            "USB recovery on request; the start before: slot B, start 1 of 3, fallback: A failed 3 starts"
        );
        assert_eq!(describe_boot(&mb(b(4, 0, 0), 0)), "USB recovery on request");
        assert_eq!(describe_boot(&mb(b(5, 0x30, 0), 0)), "USB recovery: every slot failed (A, B)");
        assert_eq!(describe_boot(&mb(0, 0)), "no boot-info word (0x00000000)");
    }
}
