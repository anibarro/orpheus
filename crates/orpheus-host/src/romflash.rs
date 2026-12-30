//! Writing the flash through the boot ROM alone, with this repository's
//! writers (`fw/payloads/norwrite`, `norwrite0`; the contract is
//! `orpheus_proto::norwrite`).
//!
//! The functions here carry out single steps; the range guards, the
//! sector-0 permit, the comparison before and the read-back after are
//! [`crate::nor`]'s, which is the only way in.

use anyhow::{Result, bail};
use orpheus_proto::hash::crc32;
use orpheus_proto::layout::SECTOR;
use orpheus_proto::norwrite::{
    self as w, ARG_WORDS, ARGS, ARM, ARM0, Args, BUF, CHUNK, OP_BITS, OP_ERASE, OP_RESTORE, OP_WRITE, REPORT,
    REPORT_WORDS, Report,
};

use crate::adfu::Link;
use crate::rombackup::run;
use crate::transport::{Progress, Transport};

/// Runs of one piece before giving up, when nothing had been written.
const TRIES: usize = 3;

fn reason(error: u32) -> &'static str {
    match error {
        w::REFUSED => "the player refused the request",
        w::BAD_DATA => "the data arrived damaged",
        w::WRONG_CHIP => "the flash chip does not answer as the YM03's",
        w::NO_STAGE2 => "there is no stage 2 to start",
        w::VERIFY => "the flash did not take the data",
        _ => "the flash did not answer",
    }
}

async fn step<T: Transport>(d: &mut Link<T>, image: &[u8], a: Args, data: &[u8]) -> Result<Report> {
    let words: [u32; ARG_WORDS] = a.words();
    let mut tries = 0;
    loop {
        // The writer checks its CRC over the data before it erases anything.
        d.write(BUF, data).await?;
        let r = run::<T, REPORT_WORDS>(d, image, (ARGS, &words), REPORT).await?;
        let Some(r) = Report::from_words(&r) else {
            bail!("the writer did not finish at {:#x}", a.addr);
        };
        if r.error == w::OK && (r.addr, r.len) == (a.addr, a.len) {
            return Ok(r);
        }
        tries += 1;
        if r.error != w::BAD_DATA || tries == TRIES {
            let what = if w::untouched(r.error) { " (nothing was written there)" } else { "" };
            bail!("writing the flash at {:#x} failed: {}{what}", a.addr, reason(r.error));
        }
    }
}

/// Write sector-aligned `data`; `cur` is what the flash holds there now,
/// and pieces that hold the data already are not sent.
pub(crate) async fn write<T: Transport>(
    d: &mut Link<T>,
    writer: &[u8],
    addr: u32,
    data: &[u8],
    cur: &[u8],
    progress: Progress<'_>,
) -> Result<()> {
    let n = CHUNK as usize;
    for (i, piece) in data.chunks(n).enumerate() {
        let o = i * n;
        if cur.get(o..o + piece.len()) != Some(piece) {
            let crc = crc32(piece);
            let a = Args { arm: ARM, op: OP_WRITE, addr: addr + o as u32, len: piece.len() as u32, crc };
            let r = step(d, writer, a, piece).await?;
            if r.crc != crc {
                bail!("the flash at {:#x} holds something else than was written", a.addr);
            }
        }
        progress("write", (o + piece.len()) as u64, data.len() as u64);
    }
    Ok(())
}

/// Erase at most [`CHUNK`] bytes; the sectors that were not blank.
pub(crate) async fn erase<T: Transport>(d: &mut Link<T>, writer: &[u8], addr: u32, len: u32) -> Result<u32> {
    Ok(step(d, writer, Args { arm: ARM, op: OP_ERASE, addr, len, crc: 0 }, &[]).await?.erased)
}

/// Clear bits inside one page.
pub(crate) async fn bits<T: Transport>(d: &mut Link<T>, writer: &[u8], addr: u32, data: &[u8]) -> Result<()> {
    let a = Args { arm: ARM, op: OP_BITS, addr, len: data.len() as u32, crc: crc32(data) };
    step(d, writer, a, data).await.map(|_| ())
}

/// Sector 0 whole, with the writer made for it.
pub(crate) async fn write_sector0<T: Transport>(d: &mut Link<T>, writer0: &[u8], data: &[u8]) -> Result<()> {
    let op = if orpheus_proto::bootrec::valid(data) { OP_WRITE } else { OP_RESTORE };
    let a = Args { arm: ARM0, op, addr: 0, len: SECTOR, crc: crc32(data) };
    step(d, writer0, a, data).await.map(|_| ())
}
