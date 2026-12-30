//! The first write on a player with its original firmware: one block that
//! is empty in its backup and in the chip, written, read back and erased
//! again, with the whole chip compared before and after. Run only with the
//! yes of the player's owner.

use anyhow::{Result, bail};
use orpheus_proto::layout::{NOR_SIZE, SECTOR, dual, full};

use crate::adfu::Link;
use crate::flows::{ChipKind, classify, restore};
use crate::nor::{self, Payloads, Sector0Permit};
use crate::transport::{Progress, Transport};

/// The block: inside the range the original firmware leaves erased, away
/// from its data and from stage 2's place.
pub const AT: u32 = 0x0076_3000;

const STAGE2_SECTOR: u32 = dual::BOOT_SECTOR;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{self, MockPlayer};
    use crate::transport::{block_on, quiet};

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
}
