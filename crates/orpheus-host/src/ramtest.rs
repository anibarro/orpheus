//! Tests on a player with its original firmware that write nothing to its
//! flash: the new boot record run from RAM, and whether the boot ROM goes on
//! when a payload returns to it (`fw/payloads/ramtest`; run on a player
//! 2026-12-30: the record works, the ROM does not go on); and the monitor
//! that keeps the USB connection for the web page (`fw/payloads/monitor`).

use anyhow::{Result, anyhow, bail};
use orpheus_proto::bootrec;
use orpheus_proto::hash::crc32;
use orpheus_proto::layout::{NOR_SIZE, SECTOR, STAGE2_LOAD, dual};
use orpheus_proto::norread;
use orpheus_proto::norwrite::JEDEC;
use orpheus_proto::ramtest::{
    ARGS, ARM, DATA, DONE, LOAD, OP_RETURN, OP_START, PIECE, RECORD, REPORT, REPORT_WORDS,
};

use crate::adfu::{Link, Mode};
use crate::rombackup::{ram, read, words};
use crate::transport::{Progress, Transport, quiet};

const STEP: usize = 0x200;

/// The images the tests load.
pub struct Images<'a> {
    pub norread: &'a [u8],
    pub ramtest: &'a [u8],
    /// The packed boot record.
    pub stage1: &'a [u8],
}

/// What starting the record from RAM showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    /// It moved itself, read stage 2's (empty) place and came back.
    Yes,
    /// The player came back, but the record's traces are not in its RAM.
    NoTrace,
}

/// What returning to the ROM showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Returned {
    /// The ROM answered on the same connection, every time.
    Yes { ipsr: u32 },
    /// It answers no more (or the piece was wrong): the page needs a
    /// monitor of its own.
    No,
}

async fn boot_sectors<T: Transport>(d: &mut Link<T>, i: &Images<'_>) -> Result<Vec<u8>> {
    let mut b = read(d, i.norread, 0, 0x1_0000, &mut quiet).await?;
    b.extend(read(d, i.norread, dual::BOOT_SECTOR, SECTOR, &mut quiet).await?);
    Ok(b)
}

async fn load<T: Transport>(d: &mut Link<T>, i: &Images<'_>, op: u32) -> Result<()> {
    d.write_verify(LOAD, i.ramtest, STEP).await?;
    d.write_verify(REPORT, &words(&[0; REPORT_WORDS]), STEP).await?;
    d.write_verify(ARGS, &words(&[ARM, op]), STEP).await
}

/// Jump into the record in RAM, on the ROM's own link; the player leaves the
/// bus and does what the record does. Writes no flash.
pub async fn launch<T: Transport>(d: &mut Link<T>, i: &Images<'_>) -> Result<()> {
    if d.mode().await != Some(Mode::Rom) {
        bail!("the player is not in its boot ROM's recovery mode");
    }
    if !bootrec::valid(i.stage1) || i.stage1.len() != bootrec::LEN {
        bail!("the boot record in this program is not valid");
    }
    d.write_verify(RECORD, i.stage1, STEP).await?;
    load(d, i, OP_START).await?;
    let _ = d.jump(LOAD).await;
    Ok(())
}

/// [`launch`], and wait for recovery mode to come back.
pub(crate) async fn start_from_ram<T: Transport>(d: &mut Link<T>, i: &Images<'_>) -> Result<()> {
    launch(d, i).await?;
    d.t.reattach().await
}

/// Start the boot record from RAM. Only on a player without a stage 2: the
/// record must then end in USB recovery.
pub async fn start_record<T: Transport>(d: &mut Link<T>, i: &Images<'_>) -> Result<Started> {
    if !bootrec::valid(i.stage1) || i.stage1.len() != bootrec::LEN {
        bail!("the boot record in this program is not valid");
    }
    let before = boot_sectors(d, i).await?;
    if before[0x1_0000..].iter().any(|b| *b != 0xFF) {
        bail!("the place of boot stage 2 is not empty: this test is for a player with its original firmware");
    }
    start_from_ram(d, i).await?;
    // The record ran at RUN and read stage 2's place to STAGE2_LOAD.
    let moved = ram(d, bootrec::RUN, bootrec::LEN).await? == i.stage1;
    let looked = ram(d, STAGE2_LOAD, bootrec::STAGE2_LEN).await?.iter().all(|b| *b == 0xFF);
    if boot_sectors(d, i).await? != before {
        bail!("the flash reads differently after the test: please report this before anything else");
    }
    Ok(if moved && looked { Started::Yes } else { Started::NoTrace })
}

/// Let a payload return to the ROM three times. After [`Returned::No`] the
/// player may have to be reset.
pub async fn return_to_rom<T: Transport>(d: &mut Link<T>, i: &Images<'_>) -> Result<Returned> {
    let want = read(d, i.norread, 0, PIECE, &mut quiet).await?;
    let mut ipsr = 0;
    for _ in 0..3 {
        load(d, i, OP_RETURN).await?;
        d.write_verify(DATA, &[0; STEP], STEP).await?;
        // From here on a failure is an answer, not an error.
        if d.jump(LOAD).await.is_err() || d.mode().await != Some(Mode::Rom) {
            return Ok(Returned::No);
        }
        let Ok(r) = d.read(REPORT, 4 * REPORT_WORDS).await else { return Ok(Returned::No) };
        let r: Vec<u32> = r.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        if r[0] != DONE || r[4] != JEDEC || r[5] != crc32(&want) {
            return Ok(Returned::No);
        }
        match ram(d, DATA, PIECE as usize).await {
            Ok(got) if got == want => ipsr = r[1],
            _ => return Ok(Returned::No),
        }
    }
    Ok(Returned::Yes { ipsr })
}

/// Start the monitor, move data through the player's memory, and read the
/// whole flash with the reader run by the monitor again and again, all in
/// one connection. Returns the flash's content.
pub async fn monitor_link<T: Transport>(
    d: &mut Link<T>,
    monitor: &[u8],
    norread: &[u8],
    progress: Progress<'_>,
) -> Result<Vec<u8>> {
    d.ensure_monitor(monitor).await?;
    let mut x = 1u32;
    for _ in 0..4 {
        let data: Vec<u8> = (0..0x1_0000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (x >> 16) as u8
            })
            .collect();
        d.write(RECORD, &data).await?;
        if ram(d, RECORD, data.len()).await? != data {
            bail!("data written to the player's memory came back changed");
        }
    }
    read(d, norread, 0, NOR_SIZE, progress).await
}

/// The flash chip as the last run of the reader found it.
pub async fn last_report<T: Transport>(d: &mut Link<T>) -> Result<norread::Report> {
    let b = d.read(norread::REPORT, 4 * norread::REPORT_WORDS).await?;
    let mut w = [0u32; norread::REPORT_WORDS];
    for (w, b) in w.iter_mut().zip(b.chunks_exact(4)) {
        *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    norread::Report::from_words(&w).ok_or_else(|| anyhow!("the reader left no report"))
}

/// Whether the monitor still answers.
pub async fn monitor_answers<T: Transport>(d: &mut Link<T>) -> bool {
    d.mode().await == Some(Mode::Monitor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{self, MockPlayer};
    use crate::transport::block_on;

    #[test]
    fn the_monitor_reads_everything_in_one_connection() {
        let mut d = Link::new(MockPlayer::stock(4));
        let before = d.t.chip();
        let (m, r) = (mock::payload(mock::TAG_MONITOR), mock::payload(mock::TAG_NORREAD));
        assert!(block_on(monitor_link(&mut d, &m, &r, &mut quiet)).unwrap() == before);
        let mut d = Link::new(d.t);
        assert!(block_on(monitor_answers(&mut d)));
        assert_eq!(block_on(last_report(&mut d)).unwrap().jedec, JEDEC);
        assert!(d.t.chip() == before && (d.t.nor.ops, d.t.reattached) == (0, 0));
        // Something else at the monitor's place: said, not waited for.
        let mut d = Link::new(MockPlayer::stock(4));
        let e = block_on(monitor_link(&mut d, &r, &r, &mut quiet)).unwrap_err();
        assert!(e.to_string().contains("did not start"), "{e}");
    }

    #[test]
    fn both_tests_leave_the_flash_alone() {
        let (r, t, s) = (mock::payload(mock::TAG_NORREAD), mock::payload(mock::TAG_RAMTEST), mock::stage1());
        let i = Images { norread: &r, ramtest: &t, stage1: &s };
        let mut d = Link::new(MockPlayer::stock(4));
        let before = d.t.chip();
        assert_eq!(block_on(start_record(&mut d, &i)).unwrap(), Started::Yes);
        let n = d.t.reattached;
        assert_eq!(block_on(return_to_rom(&mut d, &i)).unwrap(), Returned::Yes { ipsr: 0 });
        assert_eq!(d.t.reattached, n + 1, "only the comparison's reader restarted the ROM");
        d.t.returns = false;
        assert_eq!(block_on(return_to_rom(&mut d, &i)).unwrap(), Returned::No);
        assert!(d.t.chip() == before && d.t.nor.ops == 0);
        // Not a stock player, or a damaged record: refused before the start.
        let mut d = Link::new(MockPlayer::stock(4));
        d.t.nor.load(dual::STAGE2, &mock::stage2());
        assert!(block_on(start_record(&mut d, &i)).unwrap_err().to_string().contains("not empty"));
        let bad = Images { stage1: &s[..500], ..i };
        assert!(block_on(start_record(&mut d, &bad)).is_err());
    }
}
