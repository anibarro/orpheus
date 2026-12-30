//! The first write on a player with its original firmware: one block that
//! is empty in its backup and in the chip, written, read back and erased
//! again, with the whole chip compared before and after. Run only with the
//! yes of the player's owner.

use anyhow::{Result, bail};
use orpheus_proto::layout::{NOR_SIZE, SECTOR, full};

use crate::adfu::Link;
use crate::flows::{ChipKind, classify};
use crate::nor::{self, Payloads};
use crate::transport::{Progress, Transport};

/// The block: inside the range the original firmware leaves erased, away
/// from its data and from stage 2's place.
pub const AT: u32 = 0x0076_3000;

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
}
