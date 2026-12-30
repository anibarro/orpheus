//! The whole flash chip through the boot ROM alone: no `ymon`, no payload
//! of another project, nothing that can erase or program.
//!
//! The ROM loads `fw/payloads/norread` into RAM and jumps to it; the reader
//! copies one piece of the NOR to RAM and re-enters the ROM's USB recovery,
//! so the USB device leaves the bus and returns after every piece
//! (`orpheus_proto::norread`, [`Transport::reattach`]). Under this
//! repository's monitor (`orpheus_proto::monitor`) the same payloads run
//! without that: a web page keeps its connection.

use anyhow::{Result, bail};
use orpheus_proto::hash::crc32;
use orpheus_proto::layout::NOR_SIZE;
use orpheus_proto::monitor::HOOK;
use orpheus_proto::norread::{ARGS, Args, BUF_START, CHUNK, LOAD, OK, REPORT, REPORT_WORDS, Report};

use crate::adfu::{Link, Mode};
use crate::flows::JEDEC;
use crate::transport::{Progress, Transport};

/// Runs of one piece before giving up.
const TRIES: usize = 3;
/// A payload's image ends below this (`fw/payloads/rom/payload.ld`).
const PAYLOAD_END: u32 = orpheus_proto::norwrite::LOAD_END;

pub(crate) async fn ram<T: Transport>(d: &mut Link<T>, addr: u32, len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let n = (len - out.len()).min(d.steps().1);
        out.extend_from_slice(&d.read(addr + out.len() as u32, n).await?);
    }
    Ok(out)
}

pub(crate) fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// The boot ROM's recovery mode or this repository's monitor answers.
pub(crate) async fn rom_answers<T: Transport>(d: &mut Link<T>) -> Result<()> {
    match d.mode().await {
        Some(Mode::Rom | Mode::Monitor) => Ok(()),
        Some(Mode::Ymon) => bail!("another tool's monitor is running: unplug the player and start again"),
        None => bail!("the player's recovery mode does not answer"),
    }
}

/// Let the monitor or the ROM run `image` with `args`, and fetch its report
/// of `N` words (after the ROM: once the player is back on the bus).
pub(crate) async fn run<T: Transport, const N: usize>(
    d: &mut Link<T>,
    image: &[u8],
    (args_at, args): (u32, &[u32]),
    report_at: u32,
) -> Result<[u32; N]> {
    if image.is_empty() || image.len() > (args_at.min(PAYLOAD_END) - LOAD) as usize {
        bail!("the payload's image has {} bytes", image.len());
    }
    // It is still there from the run before, unless the ROM or a restart
    // overwrote it: never jump to anything else.
    let step = d.steps().0;
    if ram(d, LOAD, image.len()).await? != image {
        d.write_verify(LOAD, image, step).await?;
    }
    d.write_verify(report_at, &words(&[0; N]), step).await?;
    d.write_verify(args_at, &words(args), step).await?;
    if d.monitor {
        d.run_payload().await?;
    } else {
        // No monitor to go back to, whatever an earlier one left there.
        d.write_verify(HOOK, &[0; 4], step).await?;
        // The device may leave the bus before the status arrives.
        let _ = d.jump(LOAD).await;
        d.t.reattach().await?;
    }
    let b = d.read(report_at, 4 * N).await?;
    let mut w = [0u32; N];
    for (w, b) in w.iter_mut().zip(b.chunks_exact(4)) {
        *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    Ok(w)
}

/// Read one piece.
async fn piece<T: Transport>(
    d: &mut Link<T>,
    reader: &[u8],
    addr: u32,
    len: u32,
) -> Result<(Vec<u8>, Report)> {
    let args = Args { addr, len, dst: BUF_START };
    let w = run::<T, REPORT_WORDS>(d, reader, (ARGS, &args.words()), REPORT).await?;
    let Some(r) = Report::from_words(&w) else { bail!("the reader did not finish at {addr:#x}") };
    if r.error != OK || (r.addr, r.len) != (addr, len) {
        bail!("the reader could not read the flash at {addr:#x} (code {:#x})", r.error);
    }
    if r.jedec != JEDEC {
        bail!("unexpected flash chip (JEDEC {:06x}, expected {JEDEC:06x}); not a YM03?", r.jedec);
    }
    Ok((ram(d, BUF_START, len as usize).await?, r))
}

/// Read `[addr, addr + len)`. Every piece is checked against the CRC the
/// reader computed on the player, and read again if it differs.
pub async fn read<T: Transport>(
    d: &mut Link<T>,
    reader: &[u8],
    addr: u32,
    len: u32,
    progress: Progress<'_>,
) -> Result<Vec<u8>> {
    if addr > NOR_SIZE || len > NOR_SIZE - addr {
        bail!("{addr:#x}+{len:#x} is not inside the flash");
    }
    rom_answers(d).await?;
    let mut out = Vec::with_capacity(len as usize);
    while out.len() < len as usize {
        let at = addr + out.len() as u32;
        let n = (len - out.len() as u32).min(CHUNK);
        let mut tries = 0;
        let data = loop {
            let (data, r) = piece(d, reader, at, n).await?;
            if crc32(&data) == r.crc {
                break data;
            }
            tries += 1;
            if tries == TRIES {
                bail!("the data read at {at:#x} arrived damaged {TRIES} times; check the cable");
            }
        };
        out.extend_from_slice(&data);
        progress("read", out.len() as u64, u64::from(len));
    }
    Ok(out)
}

/// Whether the chip protects blocks against writing: asked before the first
/// write, so that a flow never stops half-way at a block that stays as it is.
pub async fn protected<T: Transport>(d: &mut Link<T>, reader: &[u8]) -> Result<bool> {
    rom_answers(d).await?;
    Ok(piece(d, reader, 0, 0x100).await?.1.protected())
}

/// The whole chip, read twice from the NOR; refused unless both agree.
pub async fn backup<T: Transport>(d: &mut Link<T>, reader: &[u8], progress: Progress<'_>) -> Result<Vec<u8>> {
    let all = u64::from(NOR_SIZE);
    let first = read(d, reader, 0, NOR_SIZE, &mut |_, n, _| progress("first read", n, 2 * all)).await?;
    let second =
        read(d, reader, 0, NOR_SIZE, &mut |_, n, _| progress("second read", all + n, 2 * all)).await?;
    if let Some(i) = first.iter().zip(&second).position(|(a, b)| a != b) {
        bail!("the two reads of the flash differ at {i:#x}: no backup was made; try again");
    }
    if first.iter().all(|b| *b == first[0]) {
        bail!("the flash reads as {:#04x} everywhere: that is no backup", first[0]);
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{self, MockPlayer};
    use crate::transport::{block_on, quiet};

    fn stock() -> (MockPlayer, Vec<u8>) {
        (MockPlayer::stock(4), mock::payload(mock::TAG_NORREAD))
    }

    #[test]
    fn whole_chip_through_the_rom_only() {
        let (m, reader) = stock();
        let want = m.chip();
        let mut d = Link::new(m);
        let got = block_on(backup(&mut d, &reader, &mut quiet)).unwrap();
        assert_eq!(got, want);
        assert_eq!(d.t.chip(), want, "nothing written");
        assert_eq!((d.t.violations, d.t.nor.ops, d.t.ymon), (0, 0, false));
        assert_eq!(d.t.reattached, 2 * NOR_SIZE.div_ceil(CHUNK) as usize);
    }

    #[test]
    fn a_differing_second_read_is_no_backup() {
        let (m, reader) = stock();
        let mut d = Link::new(m);
        d.t.flip_after = Some((NOR_SIZE.div_ceil(CHUNK) as usize, 0x12_3456));
        let e = block_on(backup(&mut d, &reader, &mut quiet)).unwrap_err();
        assert!(e.to_string().contains("differ at 0x123456"), "{e}");
    }

    #[test]
    fn a_damaged_transfer_is_read_again_and_a_dead_reader_reported() {
        let (mut m, reader) = stock();
        let want = m.chip()[..0x100].to_vec();
        m.flaky_read = true;
        let mut d = Link::new(m);
        let got = block_on(read(&mut d, &reader, 0, 0x100, &mut quiet)).unwrap();
        assert_eq!(got, want);
        let e = block_on(read(&mut d, b"something else", 0, 0x100, &mut quiet)).unwrap_err();
        assert!(e.to_string().contains("did not finish"), "{e}");
    }
}
