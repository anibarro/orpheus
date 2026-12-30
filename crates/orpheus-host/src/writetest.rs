//! The first write on a player with its original firmware: one block that
//! is empty in its backup and in the chip, written, read back and erased
//! again, with the whole chip compared before and after. Run only with the
//! yes of the player's owner.

use anyhow::{Result, bail};
use orpheus_proto::bootrec;
use orpheus_proto::layout::{NOR_SIZE, SECTOR, STAGE2_LOAD, dual, full};
use orpheus_proto::mailbox::{ADDR_ADFU, BASE, BootInfo, OFF_BOOT_INFO, PATH_ADFU_NOIMAGE};

use crate::adfu::{Link, Mode};
use crate::flows::{ChipKind, classify, restore};
use crate::nor::{self, Payloads, Sector0Permit};
use crate::ramtest::{Images, start_from_ram};
use crate::rombackup::{ram, read};
use crate::transport::{Progress, Transport, quiet};

/// The block: inside the range the original firmware leaves erased, away
/// from its data and from stage 2's place.
pub const AT: u32 = 0x0076_3000;

const STAGE2_SECTOR: u32 = dual::BOOT_SECTOR;
const BOOT_INFO: u32 = BASE + OFF_BOOT_INFO as u32;
/// Stage 2's answer when there is no Orpheus to start.
const NO_IMAGE: u32 = BootInfo { path: PATH_ADFU_NOIMAGE, attempt: 0, keys: 0 }.to_word();

/// What is written: every byte value, no two pages alike.
#[must_use]
pub fn pattern() -> Vec<u8> {
    (0..SECTOR).map(|i| (i ^ (i >> 8).wrapping_mul(37)) as u8).collect()
}

async fn chip<T: Transport>(d: &mut Link<T>, p: &Payloads<'_>, progress: Progress<'_>) -> Result<Vec<u8>> {
    Ok(nor::read(d, p, 0, NOR_SIZE as usize, progress).await?.0)
}

/// Write the block, check it, erase it, check the whole chip. After an
/// interrupted run the same call finishes the job.
pub async fn one_block<T: Transport>(
    d: &mut Link<T>,
    p: &Payloads<'_>,
    backup: &[u8],
    progress: Progress<'_>,
) -> Result<()> {
    let (at, end, top) = (AT as usize, (AT + SECTOR) as usize, full::FREE_END as usize);
    if classify(backup) != ChipKind::Stock {
        bail!("the backup does not show the original firmware");
    }
    if backup[at..end].iter().any(|b| *b != 0xFF) {
        bail!("the block at {AT:#x} is not empty in the backup: nothing was written");
    }
    // The original firmware changes its own area from `top` on.
    let same = |now: &[u8]| now[..at] == backup[..at] && now[end..top] == backup[end..top];
    nor::ready(d, p).await?;
    let before = chip(d, p, &mut |_, n, all| progress("compare with the backup", n, all)).await?;
    if !same(&before) {
        bail!("the player's flash does not match this backup: nothing was written");
    }
    let written = nor::write_dual(d, p, AT, &pattern(), &mut |_, _, _| {}).await;
    // Whatever became of the write, the block is left empty.
    let erased = nor::erase_full(d, p, AT, SECTOR, &mut |_, _, _| {}).await;
    written?;
    if erased? != 1 {
        bail!("the block did not hold what was written");
    }
    let after = chip(d, p, &mut |_, n, all| progress("compare again", n, all)).await?;
    if !same(&after) || after[at..end] != backup[at..end] || after[top..] != before[top..] {
        bail!("the flash differs after the test: keep the player connected and report this");
    }
    Ok(())
}

/// The rehearsal's sectors, all in the range the original firmware leaves
/// erased: a run of 32 (two reads of the comparison), one alone, and stage
/// 2's place, which a restore writes last.
pub const REHEARSAL: [(u32, u32); 3] = [(AT, 32), (0x007D_0000, 1), (STAGE2_SECTOR, 1)];

/// Fill [`REHEARSAL`] and let the installer's own [`restore`] bring the
/// backup back. The boot record is equal throughout, so it is not written
/// (and `p` need not hold its writer). After an interrupted run the same
/// call finishes the job. Returns the sectors restored.
pub async fn rehearse_restore<T: Transport>(
    d: &mut Link<T>,
    p: &Payloads<'_>,
    backup: &[u8],
    progress: Progress<'_>,
) -> Result<u32> {
    if classify(backup) != ChipKind::Stock {
        bail!("the backup does not show the original firmware");
    }
    let Some(permit) = Sector0Permit::new(backup, true) else { bail!("the backup is not of the whole chip") };
    let ours = |a: u32| REHEARSAL.iter().any(|(s, n)| (*s..s + n * SECTOR).contains(&a));
    let sector = |chip: &[u8], a: u32| chip[a as usize..(a + SECTOR) as usize].to_vec();
    let all = || (0..full::FREE_END / SECTOR).map(|i| i * SECTOR);
    if all().any(|a| ours(a) && sector(backup, a).iter().any(|b| *b != 0xFF)) {
        bail!("the rehearsal's blocks are not empty in the backup: nothing was written");
    }
    nor::ready(d, p).await?;
    let before = chip(d, p, &mut |_, n, all| progress("compare with the backup", n, all)).await?;
    if let Some(a) = all().find(|a| !ours(*a) && sector(&before, *a) != sector(backup, *a)) {
        bail!("the player's flash does not match this backup at {a:#x}: nothing was written");
    }
    let mut filled = Ok(());
    for (at, n) in REHEARSAL {
        let data: Vec<u8> = (0..n).flat_map(|i| pattern().into_iter().map(move |b| b ^ i as u8)).collect();
        filled = nor::write_dual(d, p, at, &data, &mut |_, done, all| progress("fill", done, all)).await;
        if filled.is_err() {
            break;
        }
    }
    // Whatever became of the filling, the backup is brought back.
    let restored = restore(d, p, backup, &permit, progress).await;
    filled?;
    let restored = restored?;
    if restored != REHEARSAL.iter().map(|(_, n)| n).sum::<u32>() {
        bail!("the restore wrote {restored} blocks, not the rehearsal's");
    }
    let after = chip(d, p, &mut |_, n, all| progress("compare again", n, all)).await?;
    let top = full::FREE_END as usize;
    if after[..top] != backup[..top] || after[top..] != before[top..] {
        bail!("the flash differs after the test: keep the player connected and report this");
    }
    Ok(restored)
}

/// Stage 2's sector as an install writes it.
fn stage2_sector(stage2: &[u8]) -> Result<Vec<u8>> {
    if !bootrec::stage2_ok(stage2) {
        bail!("the boot stage 2 in this program is not valid");
    }
    let mut s = vec![0xFF; SECTOR as usize];
    s[(dual::STAGE2 - STAGE2_SECTOR) as usize..][..stage2.len()].copy_from_slice(stage2);
    Ok(s)
}

/// Compare everything below `0x7E0000` but stage 2's sector with the backup.
async fn check_but_stage2<T: Transport>(
    d: &mut Link<T>,
    p: &Payloads<'_>,
    backup: &[u8],
    progress: Progress<'_>,
) -> Result<()> {
    let (at, end, top) = (STAGE2_SECTOR as usize, (STAGE2_SECTOR + SECTOR) as usize, full::FREE_END as usize);
    if classify(backup) != ChipKind::Stock || backup[at..end].iter().any(|b| *b != 0xFF) {
        bail!("the backup does not show the original firmware with stage 2's place empty");
    }
    nor::ready(d, p).await?;
    let now = chip(d, p, &mut |_, n, all| progress("compare with the backup", n, all)).await?;
    if now[..at] != backup[..at] || now[end..top] != backup[end..top] {
        bail!("the player's flash does not match this backup");
    }
    Ok(())
}

/// The start of Orpheus tried without the boot record, step 1: stage 2 in
/// its place. The original firmware does not look there and still starts.
pub async fn chain_put<T: Transport>(
    d: &mut Link<T>,
    p: &Payloads<'_>,
    backup: &[u8],
    stage2: &[u8],
    progress: Progress<'_>,
) -> Result<()> {
    let sector = stage2_sector(stage2)?;
    check_but_stage2(d, p, backup, progress).await?;
    nor::write_dual(d, p, STAGE2_SECTOR, &sector, &mut |_, _, _| {}).await
}

/// Step 2, on the ROM's own link: the boot record started from RAM must
/// find stage 2 in the flash and start it; stage 2 must find no Orpheus and
/// enter USB recovery. Writes no flash.
pub async fn chain_start<T: Transport>(d: &mut Link<T>, i: &Images<'_>, stage2: &[u8]) -> Result<()> {
    if d.mode().await != Some(Mode::Rom) {
        bail!("the player is not in its boot ROM's recovery mode");
    }
    if !bootrec::valid(i.stage1) || i.stage1.len() != bootrec::LEN {
        bail!("the boot record in this program is not valid");
    }
    if read(d, i.norread, STAGE2_SECTOR, SECTOR, &mut quiet).await? != stage2_sector(stage2)? {
        bail!("stage 2 is not in its place in the flash");
    }
    // Its mailbox, counter and answer: as after a start without power.
    d.write_verify(ADDR_ADFU, &[0; 12], 12).await?;
    start_from_ram(d, i).await?;
    let info = u32::from_le_bytes(ram(d, BOOT_INFO, 4).await?.try_into().unwrap_or_default());
    // Stage 2 read slot headers over the first 128 bytes of stage 1's copy.
    let one = ram(d, bootrec::RUN, bootrec::LEN).await?[128..] == i.stage1[128..];
    let two = ram(d, STAGE2_LOAD, stage2.len()).await? == stage2;
    if !one || !two || info != NO_IMAGE {
        bail!("it did not run as expected: stage 1 {one}, stage 2 {two}, its answer {info:#010x}");
    }
    Ok(())
}

/// Step 3: stage 2's place empty again and everything as in the backup.
pub async fn chain_remove<T: Transport>(
    d: &mut Link<T>,
    p: &Payloads<'_>,
    backup: &[u8],
    progress: Progress<'_>,
) -> Result<()> {
    check_but_stage2(d, p, backup, progress).await?;
    nor::erase_full(d, p, STAGE2_SECTOR, SECTOR, &mut |_, _, _| {}).await?;
    let after = chip(d, p, &mut |_, n, all| progress("compare again", n, all)).await?;
    if after[..full::FREE_END as usize] != backup[..full::FREE_END as usize] {
        bail!("the flash differs after the test: keep the player connected and report this");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{self, MockPlayer};
    use crate::transport::block_on;

    #[test]
    fn one_block_and_nothing_else_even_when_cut() {
        let i = [mock::TAG_MONITOR, mock::TAG_NORREAD, mock::TAG_NORWRITE].map(mock::payload);
        let p = Payloads::Rom { monitor: Some(&i[0]), norread: &i[1], norwrite: &i[2], norwrite0: None };
        let bk = MockPlayer::stock(4).chip();
        let mut d = Link::new(MockPlayer::stock(4));
        d.t.nor.data[full::FREE_END as usize + 5] ^= 1; // the original firmware ran
        let before = d.t.chip();
        block_on(one_block(&mut d, &p, &bk, &mut quiet)).unwrap();
        let ops = d.t.nor.ops;
        assert_eq!((ops, d.t.violations, d.t.chip() == before), (17, 0, true), "16 pages and an erase");
        for cut in 0..ops {
            d.t.nor.ops = 0;
            d.t.nor.cut_after = Some(cut);
            assert!(block_on(one_block(&mut d, &p, &bk, &mut quiet)).is_err());
            d.t.nor.power_on();
            d.t.monitor = false;
            let (now, a) = (d.t.chip(), AT as usize);
            assert!(now[..a] == before[..a] && now[a + 0x1000..] == before[a + 0x1000..], "cut {cut}");
            block_on(one_block(&mut d, &p, &bk, &mut quiet)).unwrap();
            assert!(d.t.chip() == before, "cut {cut}");
        }
        // Another player's backup, or a block in use: nothing is written.
        let mut used = bk.clone();
        used[AT as usize + 9] = 0;
        d.t.nor.ops = 0;
        for b in [MockPlayer::stock(6).chip(), used] {
            assert!(block_on(one_block(&mut d, &p, &b, &mut quiet)).is_err());
        }
        assert_eq!(d.t.nor.ops, 0);
    }

    #[test]
    fn the_rehearsal_restores_the_backup_even_when_cut() {
        let i = [mock::TAG_MONITOR, mock::TAG_NORREAD, mock::TAG_NORWRITE].map(mock::payload);
        let p = Payloads::Rom { monitor: Some(&i[0]), norread: &i[1], norwrite: &i[2], norwrite0: None };
        let bk = MockPlayer::stock(4).chip();
        let mut d = Link::new(MockPlayer::stock(4));
        d.t.nor.data[full::FREE_END as usize + 5] ^= 1;
        let before = d.t.chip();
        assert_eq!(block_on(rehearse_restore(&mut d, &p, &bk, &mut quiet)).unwrap(), 34);
        let ops = d.t.nor.ops;
        assert_eq!((ops, d.t.violations, d.t.chip() == before), (34 * 17, 0, true));
        for cut in [0, 1, 200, 543, 544, 545, 560, ops - 1] {
            d.t.nor.ops = 0;
            d.t.nor.cut_after = Some(cut);
            assert!(block_on(rehearse_restore(&mut d, &p, &bk, &mut quiet)).is_err());
            d.t.nor.power_on();
            d.t.monitor = false;
            let now = d.t.chip();
            assert!(now[..AT as usize] == before[..AT as usize], "cut {cut}: the original firmware is whole");
            block_on(rehearse_restore(&mut d, &p, &bk, &mut quiet)).unwrap();
            assert!(d.t.chip() == before, "cut {cut}");
        }
        d.t.nor.ops = 0;
        let mut used = bk.clone();
        used[STAGE2_SECTOR as usize + 9] = 0;
        for b in [MockPlayer::stock(6).chip(), used] {
            assert!(block_on(rehearse_restore(&mut d, &p, &b, &mut quiet)).is_err());
        }
        assert_eq!(d.t.nor.ops, 0);
    }

    #[test]
    fn stage_2_is_started_without_a_boot_record_and_removed() {
        let t = [mock::TAG_MONITOR, mock::TAG_NORREAD, mock::TAG_NORWRITE, mock::TAG_RAMTEST];
        let t = t.map(mock::payload);
        let p = Payloads::Rom { monitor: Some(&t[0]), norread: &t[1], norwrite: &t[2], norwrite0: None };
        let (s1, s2) = (mock::stage1(), mock::stage2());
        let i = Images { norread: &t[1], ramtest: &t[3], stage1: &s1 };
        let bk = MockPlayer::stock(4).chip();
        let mut d = Link::new(MockPlayer::stock(4));
        // Without stage 2 in the flash it is not even started.
        assert!(block_on(chain_start(&mut d, &i, &s2)).is_err());
        block_on(chain_put(&mut d, &p, &bk, &s2, &mut quiet)).unwrap();
        // Not over the monitor's link.
        assert!(block_on(chain_start(&mut d, &i, &s2)).is_err());
        d.t.boot();
        let mut d = Link::new(d.t);
        block_on(chain_start(&mut d, &i, &s2)).unwrap();
        // Put twice (an interrupted run) is fine; another player is refused.
        block_on(chain_put(&mut d, &p, &bk, &s2, &mut quiet)).unwrap();
        let ops = d.t.nor.ops;
        let other = MockPlayer::stock(6).chip();
        assert!(block_on(chain_put(&mut d, &p, &other, &s2, &mut quiet)).is_err());
        assert!(block_on(chain_put(&mut d, &p, &bk, &s2[..900], &mut quiet)).is_err());
        assert!(block_on(chain_remove(&mut d, &p, &other, &mut quiet)).is_err());
        assert_eq!(d.t.nor.ops, ops);
        block_on(chain_remove(&mut d, &p, &bk, &mut quiet)).unwrap();
        assert!(d.t.chip() == bk && (d.t.violations, d.t.sector0_writes) == (0, 0));
    }
}
